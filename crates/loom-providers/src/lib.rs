use std::{
    collections::BTreeMap,
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use loom_core::{AgentSessionId, ErrorCode, LoomError, Result, Timestamp, ToolCallId};
pub use loom_model::{
    ANTIGRAVITY_PROVIDER_ID, CLAUDE_CODE_PROVIDER_ID, CredentialRef, CredentialReference,
    DECIDER_DISPLAY_NAME, DECIDER_PROVIDER_ID, DEEPSEEK_API_ENDPOINT, DEEPSEEK_DEFAULT_MODEL,
    DEEPSEEK_MAX_OUTPUT_TOKENS, DEEPSEEK_PROVIDER_ID, DeciderSource, GITHUB_COPILOT_API_ENDPOINT,
    GITHUB_COPILOT_CREDENTIAL_REF, GITHUB_COPILOT_DEFAULT_MODEL, GITHUB_COPILOT_PROVIDER_ID,
    GITHUB_REPOSITORY_CREDENTIAL_REF, ModelProvider, OPENAI_API_ENDPOINT,
    OPENAI_COMPATIBLE_CREDENTIAL_REF, OPENAI_COMPATIBLE_PROVIDER_ID, OPENAI_DEFAULT_MODEL,
    OPENAI_PROVIDER_ID, OPENCODE_DECIDER_ENDPOINT, OPENCODE_DECIDER_MODEL, ProviderConfig,
    ProviderDescriptor, ProviderHealth, ProviderHealthState, ProviderKind, ProviderSummary,
    ProviderUsageKey, ProviderUsageRecord, ProviderUsageSummary, TYPESAFE_DECIDER_ENDPOINT,
    TYPESAFE_DECIDER_MODEL, UnavailableProvider, UsageLedger, UsageLimits, declared_context_window,
    deterministic_descriptor, estimate_tokens, github_copilot_descriptor,
};
use loom_model::{
    CancellationToken, DecisionProvider, FinishReason, MessageRole, ModelCapabilities,
    ModelDescriptor, ModelId, ModelMessage, ModelRequest, ModelStreamEvent, ModelStreamSink,
    ProviderId, StreamFlow, TokenUsage, ToolCall,
};
use serde::Deserialize;

mod antigravity;
mod claude_code;
mod credential;
mod decider;
mod deterministic;
mod errors;
mod github;
mod http;
mod openai;
mod registry;
mod response;
mod retry;
mod tool_arguments;

/// Optional environment variable overriding the per-provider cap on warm
/// harness subprocesses (`agy acp`, `claude`) retained between turns.
pub const MAX_KEPT_HARNESS_PROCESSES_ENV: &str = "LOOM_MAX_KEPT_HARNESS_PROCESSES";

pub(crate) fn parse_max_kept_harness_processes(raw: &str, default: usize) -> usize {
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|value| *value >= 1)
        .map(|value| value.min(32))
        .unwrap_or(default)
}

pub(crate) fn max_kept_harness_processes(default: usize) -> usize {
    std::env::var(MAX_KEPT_HARNESS_PROCESSES_ENV)
        .ok()
        .map(|raw| parse_max_kept_harness_processes(&raw, default))
        .unwrap_or(default)
}

pub(crate) fn path_matches_session_id(path: &Path, session_id_text: &str) -> bool {
    path.components()
        .any(|component| component.as_os_str() == session_id_text)
}

/// Evicts idle or expired Claude Code and Antigravity subprocesses from the
/// process-wide harness pools. Passing `Duration::ZERO` reclaims every
/// non-pending idle subprocess immediately (used under host memory pressure).
pub fn evict_idle_harness_processes(min_idle: Duration) -> usize {
    claude_code::live::evict_idle(min_idle) + antigravity::live::evict_idle(min_idle)
}

/// Terminates any kept Claude Code or Antigravity subprocess associated with
/// `session_id` (called when a session is archived or deleted).
pub fn evict_harness_processes_for_session(session_id: AgentSessionId) -> usize {
    claude_code::live::evict_for_session(session_id)
        + antigravity::live::evict_for_session(session_id)
}

/// Terminates and drains every kept Claude Code and Antigravity subprocess in
/// the process-wide harness pools. Call during worker process exit.
pub fn shutdown_live_harness_pools() {
    claude_code::live::shutdown_all();
    antigravity::live::shutdown_all();
}

pub use antigravity::AntigravityProvider;
pub use claude_code::ClaudeCodeProvider;
pub use credential::*;
pub use decider::*;
pub use deterministic::*;
pub use errors::*;
pub use github::*;
pub use http::*;
pub use openai::*;
pub use registry::*;
pub use response::*;
pub use retry::*;
pub use tool_arguments::*;

const GITHUB_OAUTH_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
/// The Copilot login only performs Copilot model calls, so it asks for no
/// scope that would let the resulting credential write to a repository.
const GITHUB_COPILOT_OAUTH_SCOPE: &str = "read:user repo";
/// The GitHub CLI OAuth app's public client id. A device flow against it
/// yields a repository-scoped user token for clone, push, and pull requests,
/// unlike the Copilot app token, which is limited to Copilot model access.
///
/// It is also the default client id of a worker's GitHub sign-in, which asks
/// only for `read:user`, so a deployment without its own OAuth app works.
pub const GITHUB_REPOSITORY_OAUTH_CLIENT_ID: &str = "178c6fc778ccc68e1d6a";
/// `workflow` is a separate grant from `repo`: GitHub refuses to create or
/// update anything under `.github/workflows/` unless the pushed credential
/// carries it, so a credential without it can push every other file in a
/// change and still be rejected wholesale for the workflow file. Requesting it
/// here is what makes a CI change pushable; an already stored credential has to
/// be renewed by repeating the device login.
const GITHUB_REPOSITORY_OAUTH_SCOPE: &str = "read:user repo workflow";
const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// The only scope an identity sign-in asks for: enough to read the numeric
/// account id and login, and nothing that could touch a repository.
pub const GITHUB_IDENTITY_OAUTH_SCOPE: &str = "read:user";
const GITHUB_COPILOT_TOKEN_URL: &str = "https://api.github.com/copilot_internal/v2/token";
const GITHUB_COPILOT_EDITOR_VERSION: &str = "vscode/1.96.2";
const GITHUB_COPILOT_PLUGIN_VERSION: &str = "copilot-chat/0.26.7";
const GITHUB_COPILOT_USER_AGENT: &str = "GitHubCopilotChat/0.26.7";
const GITHUB_API_VERSION: &str = "2025-04-01";
/// Total deadline for a short, buffered provider request (health checks, token
/// exchanges, model discovery). Never applied to a streamed completion: a long
/// reply can legitimately stream for many minutes.
const PROVIDER_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// How long opening a TCP/TLS connection to a provider may take.
const PROVIDER_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn internal_lock_error(resource: &str) -> LoomError {
    LoomError::new(
        ErrorCode::Internal,
        format!("{resource} lock was poisoned"),
        true,
    )
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        thread,
        time::{Duration, Instant},
    };

    use loom_model::CollectingSink;

    use super::*;

    #[test]
    fn github_copilot_gpt_6_models_use_the_responses_endpoint() {
        assert!(uses_responses_endpoint("gpt-5.6-luna"));
        assert!(uses_responses_endpoint("gpt-6-luna"));
        assert!(uses_responses_endpoint("gpt-6-astra"));
        assert!(!uses_responses_endpoint("gpt-4o"));
    }

    #[test]
    fn request_payloads_preserve_options_and_convert_tool_messages() {
        let call = ToolCall {
            id: ToolCallId::new(),
            name: "read_file".to_owned(),
            arguments: serde_json::json!({"path":"README.md"}),
        };
        let mut assistant = ModelMessage::new(MessageRole::Assistant, "");
        assistant.tool_calls.push(call.clone());
        let mut tool = ModelMessage::new(MessageRole::Tool, "file contents");
        tool.tool_call_id = Some(call.id);
        let mut request = ModelRequest {
            model: ModelId::new("gpt-6-luna"),
            messages: vec![
                ModelMessage::new(MessageRole::System, "system"),
                ModelMessage::new(MessageRole::User, "hello"),
                assistant,
                tool,
            ],
            tools: Vec::new(),
            options: Default::default(),
        };
        request.options.max_output_tokens = Some(128);

        let payload = responses_request_payload(&request);
        assert_eq!(payload["max_output_tokens"], 128);
        assert_eq!(payload["input"][0]["role"], "system");
        assert_eq!(payload["input"][1]["content"][0]["type"], "input_text");
        assert_eq!(payload["input"][2]["type"], "function_call");
        assert_eq!(payload["input"][3]["type"], "function_call_output");
        assert_eq!(payload["input"][3]["output"], "file contents");

        request.model = ModelId::new("fixture/model");
        request.options.temperature = Some(0.25);
        request.options.max_output_tokens = Some(64);
        request.options.stop_sequences = vec!["STOP".to_owned()];
        let payload = openai_request_payload(&request);
        assert_eq!(payload["temperature"], 0.25);
        assert_eq!(payload["max_tokens"], 64);
        assert_eq!(payload["stop"][0], "STOP");
        assert_eq!(
            payload["messages"][2]["tool_calls"][0]["function"]["name"],
            "read_file"
        );

        request.tools.push(loom_model::ToolDefinition {
            name: "search".to_owned(),
            description: "Search files".to_owned(),
            input_schema: serde_json::json!({"type":"object"}),
        });
        assert_eq!(
            responses_request_payload(&request)["tools"][0]["name"],
            "search"
        );
        assert_eq!(
            openai_request_payload(&request)["tools"][0]["function"]["name"],
            "search"
        );
    }

    /// Regression: OpenCode Zen serves the claude models over an
    /// Anthropic-messages backend, which rejects a request carrying a
    /// per-message participant name ("messages[4].name: anthropic-messages
    /// cannot preserve named conversation participants"). The body Loom puts on
    /// the wire must leave the name out for such a route, and keep it for a
    /// route whose wire can carry it.
    #[test]
    fn an_anthropic_route_reaches_the_wire_without_a_message_name() {
        let body = r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#;
        for (model, name_on_the_wire) in [
            ("opencode-go/claude-sonnet-4-5", false),
            ("fixture/model", true),
        ] {
            let (endpoint, server) = serve_capturing_request(body);
            let descriptor = ModelDescriptor {
                id: ModelId::new(model),
                provider: ProviderId::new("fixture"),
                display_name: "Fixture model".to_owned(),
                context_window: None,
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: ModelCapabilities::default(),
            };
            let mut provider = OpenAiCompatibleProvider::with_descriptor(endpoint, "", descriptor);
            let mut tool = ModelMessage::new(MessageRole::Tool, "file contents");
            tool.name = Some("read_file".to_owned());
            tool.tool_call_id = Some(ToolCallId::new());
            let request = ModelRequest {
                model: ModelId::new(model),
                messages: vec![tool],
                tools: Vec::new(),
                options: Default::default(),
            };
            collect(&mut provider, &request);
            let sent = server
                .join()
                .expect("fixture server thread panicked")
                .expect("fixture server failed");
            let sent: serde_json::Value = serde_json::from_str(
                sent.split_once("\r\n\r\n")
                    .expect("fixture request has no body")
                    .1,
            )
            .expect("fixture request body is not JSON");
            assert_eq!(
                sent["messages"][0].get("name").is_some(),
                name_on_the_wire,
                "unexpected name on the wire for {model}: {sent}"
            );
        }
    }

    #[test]
    fn provider_usage_and_status_helpers_handle_empty_and_extreme_values() {
        assert_eq!(
            decode_tool_arguments("read_file", "  ").unwrap(),
            serde_json::json!({})
        );
        assert_eq!(
            finish_reason_from_str("function_call"),
            FinishReason::ToolCall
        );
        assert_eq!(finish_reason_from_str("length"), FinishReason::Length);
        assert_eq!(finish_reason_from_str("cancelled"), FinishReason::Cancelled);
        assert_eq!(finish_reason_from_str("unexpected"), FinishReason::Error);

        let usage = openai_usage(&serde_json::json!({
            "input_tokens": 12,
            "output_tokens": 8,
            "prompt_tokens_details": {"cached_tokens": 3}
        }));
        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.output_tokens, 8);
        assert_eq!(usage.cached_input_tokens, 3);
        assert_eq!(
            responses_usage(&serde_json::json!({"input_tokens": 4, "output_tokens": 2}))
                .output_tokens,
            2
        );
        assert_eq!(cost_for_usage(&usage, 1_000, 2_000), 28);
        assert_eq!(cost_for_usage(&usage, u64::MAX, u64::MAX), u64::MAX / 1_000);
        assert_eq!(
            health_endpoint("https://example.test/v1/chat/completions"),
            "https://example.test/v1/models"
        );
        let provider = ProviderId::new("fixture");
        let model = ModelId::new("fixture/model");
        let mut ledger = UsageLedger::default();
        ledger.record(provider.clone(), model.clone(), usage.clone(), 28);
        ledger.record(provider.clone(), model.clone(), usage, 28);
        assert_eq!(ledger.aggregates.len(), 1);
        assert_eq!(ledger.summary(Some(&provider), Some(&model)).requests, 2);
        assert_eq!(ledger.summary(None, None).input_tokens, 24);
        assert_eq!(ledger.session_usage().cost_micros, 56);
        assert_eq!(
            serde_json::from_value::<UsageLedger>(serde_json::to_value(&ledger).unwrap()).unwrap(),
            ledger
        );
        assert_eq!(
            health_endpoint("https://example.test/status"),
            "https://example.test/status"
        );
        assert_eq!(
            trim_endpoint("https://example.test/api///"),
            "https://example.test/api"
        );
        assert_eq!(
            ollama_chat_endpoint("http://localhost:11434///".to_owned()),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            ollama_chat_endpoint("http://localhost/v1/chat/completions/".to_owned()),
            "http://localhost/v1/chat/completions"
        );
        assert_eq!(bearer_header("secret"), "Bearer secret");
        let oauth_error = oauth_response_error(OAuthTokenResponse {
            access_token: None,
            error: Some("access_denied".to_owned()),
            error_description: Some("user cancelled".to_owned()),
        });
        assert_eq!(oauth_error.code, ErrorCode::ProviderAuthentication);
        assert!(oauth_error.message.contains("user cancelled"));

        for (status, code, retryable) in [
            (401, ErrorCode::ProviderAuthentication, false),
            (425, ErrorCode::ProviderRateLimited, true),
            (503, ErrorCode::ProviderUnavailable, true),
            (400, ErrorCode::ProviderInvalidResponse, false),
        ] {
            let error = normalize_provider_error("fixture", status);
            assert_eq!(error.code, code);
            assert_eq!(error.retryable, retryable);
        }
    }

    #[test]
    fn responses_stream_decoder_handles_events_and_rejects_malformed_streams() {
        let mut decoder = StreamDecoder::responses("copilot".to_owned());
        let mut call_ids = BTreeMap::new();
        let mut sink = CollectingSink::default();

        assert_eq!(
            decoder
                .accept(
                    &serde_json::json!({"type":"response.output_text.delta", "delta":""}),
                    &mut call_ids,
                    &mut sink,
                )
                .unwrap(),
            StreamFlow::Continue
        );
        decoder
            .accept(
                &serde_json::json!({"type":"response.output_text.delta", "delta":"hello"}),
                &mut call_ids,
                &mut sink,
            )
            .unwrap();
        decoder
            .accept(
                &serde_json::json!({"type":"response.output_item.done"}),
                &mut call_ids,
                &mut sink,
            )
            .unwrap();
        decoder
            .accept(
                &serde_json::json!({"type":"response.output_item.done", "item":{"type":"message"}}),
                &mut call_ids,
                &mut sink,
            )
            .unwrap();
        decoder
            .accept(
                &serde_json::json!({
                    "type":"response.output_item.done",
                    "item":{"type":"function_call", "name":"read_file", "call_id":"call-1", "arguments":"{\"path\":\"README.md\"}"}
                }),
                &mut call_ids,
                &mut sink,
            )
            .unwrap();
        decoder
            .accept(
                &serde_json::json!({
                    "type":"response.completed",
                    "response":{"status":"completed", "usage":{"input_tokens":3, "output_tokens":2}}
                }),
                &mut call_ids,
                &mut sink,
            )
            .unwrap();
        decoder.finish(&mut sink).unwrap();

        assert!(
            matches!(sink.events.first(), Some(ModelStreamEvent::TextDelta { text }) if text == "hello")
        );
        assert!(sink.events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta { call }
                if call.name == "read_file" && call.arguments["path"] == "README.md"
        )));
        assert!(sink.events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::Usage { usage } if usage.input_tokens == 3 && usage.output_tokens == 2
        )));
        assert!(matches!(
            sink.events.last(),
            Some(ModelStreamEvent::Completed {
                reason: FinishReason::Stop
            })
        ));

        let mut malformed_call = StreamDecoder::responses("copilot".to_owned());
        assert!(
            malformed_call
                .accept(
                    &serde_json::json!({
                        "type":"response.output_item.done",
                        "item":{"type":"function_call", "arguments":"{}"}
                    }),
                    &mut BTreeMap::new(),
                    &mut CollectingSink::default(),
                )
                .is_err()
        );
        let mut stream_error = StreamDecoder::responses("copilot".to_owned());
        let error = stream_error
            .accept(
                &serde_json::json!({"type":"error", "message":"upstream failed"}),
                &mut BTreeMap::new(),
                &mut CollectingSink::default(),
            )
            .unwrap_err();
        assert!(error.message.contains("upstream failed"));
    }

    #[test]
    fn responses_stream_decoder_preserves_failure_and_incomplete_details() {
        for (event, expected) in [
            (
                serde_json::json!({
                    "type":"response.failed",
                    "response":{"status":"failed", "error":{"message":"model overloaded"}}
                }),
                "copilot request failed: model overloaded",
            ),
            (
                serde_json::json!({
                    "type":"response.incomplete",
                    "response":{"status":"incomplete", "incomplete_details":{"reason":"max_output_tokens"}}
                }),
                "copilot response was incomplete: max_output_tokens",
            ),
        ] {
            let mut decoder = StreamDecoder::responses("copilot".to_owned());
            let mut sink = CollectingSink::default();
            decoder
                .accept(&event, &mut BTreeMap::new(), &mut sink)
                .unwrap();
            decoder.finish(&mut sink).unwrap();
            assert!(matches!(
                sink.events.last(),
                Some(ModelStreamEvent::Completed {
                    reason: FinishReason::ErrorWithMessage { message }
                }) if message == expected
            ));
        }

        let mut decoder = StreamDecoder::responses("copilot".to_owned());
        let mut sink = CollectingSink::default();
        decoder
            .accept(
                &serde_json::json!({
                    "type":"response.output_text.delta",
                    "delta":"partial answer"
                }),
                &mut BTreeMap::new(),
                &mut sink,
            )
            .unwrap();
        decoder
            .accept(
                &serde_json::json!({
                    "type":"response.incomplete",
                    "response":{
                        "status":"incomplete",
                        "incomplete_details":{"reason":"max_output_tokens"},
                        "usage":{"input_tokens":17,"output_tokens":3}
                    }
                }),
                &mut BTreeMap::new(),
                &mut sink,
            )
            .unwrap();
        decoder.finish(&mut sink).unwrap();
        assert!(matches!(
            sink.events.as_slice(),
            [
                ModelStreamEvent::TextDelta { text },
                ModelStreamEvent::Usage { usage },
                ModelStreamEvent::Completed {
                    reason: FinishReason::ErrorWithMessage { message }
                }
            ] if text == "partial answer"
                && usage.input_tokens == 17
                && usage.output_tokens == 3
                && message == "copilot response was incomplete: max_output_tokens"
        ));
    }

    #[test]
    fn chat_stream_decoder_emits_tool_usage_and_completion_or_reports_bad_arguments() {
        let mut decoder = StreamDecoder::chat_completions("fixture".to_owned());
        let mut sink = CollectingSink::default();
        decoder
            .accept(
                &serde_json::json!({
                    "choices":[{"delta":{"tool_calls":[
                        {"index":0,"function":{"name":"read_", "arguments":"{\"path\":"}},
                        {"index":0,"function":{"name":"file", "arguments":"\"README.md\"}"}}
                    ]}}],
                    "usage":{"prompt_tokens":5,"completion_tokens":4}
                }),
                &mut BTreeMap::new(),
                &mut sink,
            )
            .unwrap();
        decoder.finish(&mut sink).unwrap();
        assert!(sink.events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta { call }
                if call.name == "read_file" && call.arguments["path"] == "README.md"
        )));
        assert!(matches!(
            sink.events.last(),
            Some(ModelStreamEvent::Completed {
                reason: FinishReason::ToolCall
            })
        ));

        let mut malformed = StreamDecoder::chat_completions("fixture".to_owned());
        let mut malformed_sink = CollectingSink::default();
        malformed
            .accept(
                &serde_json::json!({"choices":[{"delta":{"tool_calls":[
                    {"index":0,"function":{"name":"read_file","arguments":"{"}},
                    {"index":1,"function":{"name":"list_files","arguments":"{}"}}
                ]}}]}),
                &mut BTreeMap::new(),
                &mut malformed_sink,
            )
            .unwrap();
        malformed.finish(&mut malformed_sink).unwrap();
        assert!(matches!(
            malformed_sink.events.first(),
            Some(ModelStreamEvent::InvalidToolCall { name, reason })
                if name == "read_file"
                    && reason.contains("read_file")
                    && reason.contains("1 bytes")
                    && reason.contains("cut off")
        ));
        assert!(
            malformed_sink.events.iter().any(|event| matches!(
                event,
                ModelStreamEvent::ToolCallDelta { call } if call.name == "list_files"
            )),
            "an undecodable call must not stop the calls that follow it: {:?}",
            malformed_sink.events
        );

        let missing_name = StreamDecoder {
            tool_calls: BTreeMap::from([(0, PartialToolCall::default())]),
            ..StreamDecoder::chat_completions("fixture".to_owned())
        };
        assert!(missing_name.finish(&mut CollectingSink::default()).is_err());
    }

    #[test]
    fn stream_decoders_surface_provider_reasoning_deltas() {
        for field in ["reasoning_content", "reasoning"] {
            let mut decoder = StreamDecoder::chat_completions("fixture".to_owned());
            let mut sink = CollectingSink::default();
            decoder
                .accept(
                    &serde_json::json!({"choices":[{"delta":{field:"thinking..."}}]}),
                    &mut BTreeMap::new(),
                    &mut sink,
                )
                .unwrap();
            assert!(sink.events.iter().any(|event| matches!(
                event,
                ModelStreamEvent::ReasoningDelta { text } if text == "thinking..."
            )));
        }

        let mut decoder = StreamDecoder::responses("fixture".to_owned());
        let mut sink = CollectingSink::default();
        decoder
            .accept(
                &serde_json::json!({
                    "type": "response.reasoning_summary_text.delta",
                    "delta": "weighing options",
                }),
                &mut BTreeMap::new(),
                &mut sink,
            )
            .unwrap();
        assert!(sink.events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ReasoningDelta { text } if text == "weighing options"
        )));
    }

    #[test]
    fn empty_reasoning_is_surfaced_so_it_can_be_echoed_back() {
        // DeepSeek reasoning models return an empty reasoning_content about half
        // the time. The field must still be recorded, because a follow-up
        // request that omits it is rejected with HTTP 400.
        for field in ["reasoning_content", "reasoning"] {
            let mut decoder = StreamDecoder::chat_completions("fixture".to_owned());
            let mut sink = CollectingSink::default();
            decoder
                .accept(
                    &serde_json::json!({"choices":[{"delta":{field:""}}]}),
                    &mut BTreeMap::new(),
                    &mut sink,
                )
                .unwrap();
            assert!(sink.events.iter().any(|event| matches!(
                event,
                ModelStreamEvent::ReasoningDelta { text } if text.is_empty()
            )));
        }
    }

    #[test]
    fn discovery_limits_are_per_model_and_validate_advertised_values() {
        assert_eq!(
            discovered_context_window(&serde_json::json!({"context_length": 8192})),
            Some(8192)
        );
        assert_eq!(
            discovered_context_window(
                &serde_json::json!({"capabilities": {"limits": {"max_context_window_tokens": 64000, "max_prompt_tokens": 32000}}})
            ),
            Some(64000)
        );
        let limits = serde_json::json!({
            "capabilities": {"limits": {
                "max_context_window_tokens": 64000,
                "max_prompt_tokens": 32000,
                "max_output_tokens": 8192
            }}
        });
        assert_eq!(discovered_input_tokens(&limits), Some(32_000));
        assert_eq!(discovered_output_tokens(&limits), Some(8_192));
        // OpenCode Go/Zen catalogs advertise limits in models.dev style.
        let opencode = serde_json::json!({
            "limit": {"context": 500_000, "input": 400_000, "output": 128_000}
        });
        assert_eq!(discovered_context_window(&opencode), Some(500_000));
        assert_eq!(discovered_input_tokens(&opencode), Some(400_000));
        assert_eq!(discovered_output_tokens(&opencode), Some(128_000));
        // The smallest valid candidate wins when a catalog reports both shapes.
        let both = serde_json::json!({
            "context_length": 1_000_000,
            "limit": {"context": 500_000}
        });
        assert_eq!(discovered_context_window(&both), Some(500_000));
        for model in [
            serde_json::json!({}),
            serde_json::json!({"context_length": 0}),
            serde_json::json!({"context_length": -1}),
            serde_json::json!({"context_length": u64::MAX}),
            serde_json::json!({"context_length": "8192"}),
            serde_json::json!({"limit": {"context": 0}}),
            serde_json::json!({"limit": {"context": -1}}),
            serde_json::json!({"limit": {"context": "8192"}}),
        ] {
            assert_eq!(discovered_context_window(&model), None);
        }
    }

    #[test]
    fn discovery_input_and_output_caps_ignore_invalid_values() {
        // Zero, negative, non-numeric, oversized, and missing caps are all
        // ignored, so a catalog cannot advertise a prompt or completion cap of
        // zero and silently disable the runtime budget.
        for model in [
            serde_json::json!({}),
            serde_json::json!({"limit": {}}),
            serde_json::json!({"limit": {"context": 500_000}}),
            serde_json::json!({"limit": {"input": 0, "output": 0}}),
            serde_json::json!({"limit": {"input": -1, "output": -1}}),
            serde_json::json!({"limit": {"input": "400000", "output": "128000"}}),
            serde_json::json!({"limit": {"input": u64::MAX, "output": u64::MAX}}),
            serde_json::json!({"capabilities": {"limits": {
                "max_prompt_tokens": 0, "max_output_tokens": 0
            }}}),
            serde_json::json!({"capabilities": {"limits": {
                "max_prompt_tokens": -1, "max_output_tokens": -2
            }}}),
        ] {
            assert_eq!(discovered_input_tokens(&model), None, "{model}");
            assert_eq!(discovered_output_tokens(&model), None, "{model}");
        }

        // An invalid candidate in one shape does not hide a valid sibling in
        // another shape, and the smallest valid candidate still wins.
        let mixed = serde_json::json!({
            "capabilities": {"limits": {"max_prompt_tokens": 32_000, "max_output_tokens": 8_192}},
            "limit": {"input": 0, "output": -1}
        });
        assert_eq!(discovered_input_tokens(&mixed), Some(32_000));
        assert_eq!(discovered_output_tokens(&mixed), Some(8_192));
    }

    #[test]
    fn github_copilot_discovery_lists_only_models_with_tool_call_support() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut token_stream, _) = listener.accept().unwrap();
            read_request_headers(&mut token_stream).unwrap();
            write_response(
                &mut token_stream,
                "application/json",
                &format!(r#"{{"token":"copilot-token","endpoints":{{"api":"http://{address}"}}}}"#),
            )
            .unwrap();

            let (mut models_stream, _) = listener.accept().unwrap();
            read_request_headers(&mut models_stream).unwrap();
            write_response(
                &mut models_stream,
                "application/json",
                r#"{"data":[
                    {"id":"agentic-model","capabilities":{"supports":{"tool_calls":true},"limits":{"max_context_window_tokens":64000,"max_prompt_tokens":32000,"max_output_tokens":8192}}},
                    {"id":"chat-model","capabilities":{"supports":{"tool_calls":false}}},
                    {"id":"unknown-model","capabilities":{"supports":{}}}
                ]}"#,
            )
            .unwrap();
        });
        let descriptor = github_copilot_descriptor();
        let provider = GitHubCopilotProvider::with_endpoints(
            format!("http://{address}"),
            format!("http://{address}/token"),
            "github-token",
            descriptor,
        );

        let models = provider.discover_models().unwrap();
        assert_eq!(models[0].context_window, Some(64_000));
        assert_eq!(models[0].max_input_tokens, Some(32_000));
        assert_eq!(models[0].max_output_tokens, Some(8_192));

        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["agentic-model"]
        );
        server.join().unwrap();
    }

    /// Serves one Copilot token exchange and one `/models` response, so a test
    /// can drive discovery through the registry the way a device login does.
    fn serve_copilot_catalog(
        models: &'static str,
    ) -> (
        String,
        String,
        thread::JoinHandle<std::result::Result<(), String>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut token_stream, _) = listener.accept().map_err(|error| error.to_string())?;
            read_request_headers(&mut token_stream)?;
            write_response(
                &mut token_stream,
                "application/json",
                &format!(r#"{{"token":"copilot-token","endpoints":{{"api":"http://{address}"}}}}"#),
            )?;

            let (mut models_stream, _) = listener.accept().map_err(|error| error.to_string())?;
            read_request_headers(&mut models_stream)?;
            write_response(&mut models_stream, "application/json", models)?;
            Ok(())
        });
        (
            format!("http://{address}"),
            format!("http://{address}/token"),
            server,
        )
    }

    fn copilot_model_ids(registry: &ProviderRegistry) -> Vec<String> {
        registry
            .models()
            .unwrap()
            .iter()
            .map(|model| model.id.as_str().to_owned())
            .collect()
    }

    #[test]
    fn copilot_login_registers_the_discovered_model_catalog() {
        let (api_endpoint, token_endpoint, server) = serve_copilot_catalog(
            r#"{"data":[
                {"id":"gpt-6-astra","capabilities":{"supports":{"tool_calls":true}}},
                {"id":"gpt-6-sol","capabilities":{"supports":{"tool_calls":true}}},
                {"id":"chat-only","capabilities":{"supports":{"tool_calls":false}}}
            ]}"#,
        );
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));

        registry
            .configure_github_copilot_at("github-secret".to_owned(), api_endpoint, token_endpoint)
            .unwrap();
        server.join().unwrap().unwrap();

        assert_eq!(copilot_model_ids(&registry), ["gpt-6-astra", "gpt-6-sol"]);
    }

    #[test]
    fn copilot_catalog_survives_a_persist_and_restore() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let (api_endpoint, token_endpoint, server) = serve_copilot_catalog(
            r#"{"data":[
                {"id":"gpt-6-astra","capabilities":{"supports":{"tool_calls":true}}},
                {"id":"gpt-6-sol","capabilities":{"supports":{"tool_calls":true}}}
            ]}"#,
        );
        let registry = ProviderRegistry::with_credentials(credentials.clone());
        registry
            .configure_github_copilot_at(
                "github-secret".to_owned(),
                api_endpoint.clone(),
                token_endpoint,
            )
            .unwrap();
        server.join().unwrap().unwrap();
        let persisted = registry.export_configs().unwrap();

        let restored = ProviderRegistry::with_credentials(credentials);
        restored.restore_configs(persisted).unwrap();

        assert_eq!(copilot_model_ids(&restored), ["gpt-6-astra", "gpt-6-sol"]);
        assert_eq!(
            restored.export_configs().unwrap()[0].endpoint,
            Some(api_endpoint)
        );
    }

    #[test]
    fn copilot_discovery_failure_keeps_the_placeholder_model() {
        let (token_endpoint, server) =
            serve_once(r#"{"error":"unauthorized"}"#, "application/json");
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));

        registry
            .configure_github_copilot_at(
                "github-secret".to_owned(),
                "http://127.0.0.1:1",
                token_endpoint,
            )
            .unwrap();
        server.join().unwrap().unwrap();

        assert_eq!(copilot_model_ids(&registry), [GITHUB_COPILOT_DEFAULT_MODEL]);
    }

    #[test]
    fn copilot_startup_refreshes_the_catalog_of_a_restored_credential() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials
            .store(
                &CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF),
                "github-secret".to_owned(),
            )
            .unwrap();
        let (api_endpoint, token_endpoint, server) = serve_copilot_catalog(
            r#"{"data":[
                {"id":"gpt-6-astra","capabilities":{"supports":{"tool_calls":true}}}
            ]}"#,
        );
        let mut persisted =
            ProviderConfig::github_copilot(CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF));
        persisted.endpoint = Some(api_endpoint.clone());
        let registry = ProviderRegistry::with_credentials(credentials);
        registry.restore_configs(vec![persisted]).unwrap();
        assert_eq!(copilot_model_ids(&registry), [GITHUB_COPILOT_DEFAULT_MODEL]);

        registry
            .refresh_github_copilot_models_at(token_endpoint)
            .unwrap();
        server.join().unwrap().unwrap();

        assert_eq!(copilot_model_ids(&registry), ["gpt-6-astra"]);
    }

    fn collect(provider: &mut impl ModelProvider, request: &ModelRequest) -> Vec<ModelStreamEvent> {
        let mut sink = CollectingSink::default();
        provider
            .stream(request, &CancellationToken::new(), &mut sink)
            .unwrap();
        sink.events
    }

    fn serve_once(
        body: &'static str,
        content_type: &'static str,
    ) -> (String, thread::JoinHandle<std::result::Result<(), String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            read_request_headers(&mut stream)?;
            write_response(&mut stream, content_type, body)?;
            Ok(())
        });
        (format!("http://{address}/v1/chat/completions"), server)
    }

    /// Serves one request and returns everything the client sent, so a fixture
    /// can assert on the headers of a request rather than on its body alone.
    fn serve_capturing_request(
        body: &'static str,
    ) -> (
        String,
        thread::JoinHandle<std::result::Result<String, String>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_with_body(&mut stream)?;
            write_response(&mut stream, "application/json", body)?;
            Ok(request)
        });
        (format!("http://{address}/v1/chat/completions"), server)
    }

    /// Serves one GitHub device-authorization request against a local fixture
    /// and returns the endpoint plus a handle yielding the received request.
    fn serve_device_authorization() -> (
        String,
        thread::JoinHandle<std::result::Result<String, String>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_with_body(&mut stream)?;
            write_response(
                &mut stream,
                "application/json",
                concat!(
                    r#"{"device_code":"device-code","user_code":"ABCD-1234","#,
                    r#""verification_uri":"https://github.com/login/device","#,
                    r#""expires_in":900,"interval":5}"#
                ),
            )?;
            Ok(request)
        });
        (format!("http://{address}/login/device/code"), server)
    }

    /// Reads a request up to and including its `Content-Length` body, so a
    /// fixture can assert on the JSON the client sent rather than on headers
    /// alone.
    fn read_request_with_body(stream: &mut TcpStream) -> std::result::Result<String, String> {
        let headers = read_request_headers(stream)?;
        let body_length = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or_default();
        let Some(body_start) = headers.find("\r\n\r\n").map(|position| position + 4) else {
            return Ok(headers);
        };
        let mut request = headers.into_bytes();
        let mut chunk = [0_u8; 1024];
        while request.len() - body_start < body_length {
            let read = stream.read(&mut chunk).map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
        }
        String::from_utf8(request).map_err(|error| error.to_string())
    }

    /// Accepts one connection, failing instead of blocking past `deadline`.
    fn accept_before(
        listener: &TcpListener,
        deadline: Instant,
    ) -> std::result::Result<TcpStream, String> {
        loop {
            match listener.accept() {
                Ok((stream, _)) => return Ok(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err("timed out waiting for a provider connection".to_owned());
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }

    fn read_request_headers(stream: &mut TcpStream) -> std::result::Result<String, String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.len() > 64 * 1024 {
                return Err("request headers exceeded fixture limit".to_owned());
            }
        }
        Ok(String::from_utf8_lossy(&request).into_owned())
    }

    fn write_response(
        stream: &mut TcpStream,
        content_type: &str,
        body: &str,
    ) -> std::result::Result<(), String> {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(response.as_bytes())
            .map_err(|error| error.to_string())?;
        stream.flush().map_err(|error| error.to_string())
    }

    /// Serves one streamed completion whose body is written as `(delay, bytes)`
    /// pieces, so a test controls how long the stream lasts and where it stalls.
    fn serve_slow_stream(
        pieces: Vec<(Duration, &'static str)>,
    ) -> (String, thread::JoinHandle<std::result::Result<(), String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            read_request_headers(&mut stream)?;
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                )
                .map_err(|error| error.to_string())?;
            for (delay, bytes) in pieces {
                thread::sleep(delay);
                // The client may have given up on a stalled stream already.
                if stream.write_all(bytes.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Ok(())
        });
        (format!("http://{address}/v1/chat/completions"), server)
    }

    fn fixture_request() -> ModelRequest {
        ModelRequest {
            model: ModelId::new("fixture/model"),
            messages: vec![ModelMessage::new(MessageRole::User, "write a long answer")],
            tools: Vec::new(),
            options: Default::default(),
        }
    }

    /// Regression: a streamed reply used to carry a 120 s *total* request
    /// timeout, so every DeepSeek reply that streamed for longer than two
    /// minutes died with a bare "transport failed". The deadlines here are
    /// scaled down: the stream lasts several times the idle timeout and must
    /// still complete, because bytes (events and `: keep-alive` comments)
    /// keep arriving.
    #[test]
    fn openai_compatible_stream_may_outlast_its_deadlines_while_data_keeps_arriving() {
        let tick = Duration::from_millis(150);
        let mut pieces = Vec::new();
        for _ in 0..12 {
            pieces.push((tick, ": keep-alive\n\n"));
            pieces.push((
                tick,
                "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n",
            ));
        }
        pieces.push((
            tick,
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        ));
        let (endpoint, server) = serve_slow_stream(pieces);
        let mut provider =
            OpenAiCompatibleProvider::new(endpoint, "", ModelId::new("fixture/model"))
                .with_stream_timeouts(StreamTimeouts {
                    response: Duration::from_millis(600),
                    idle: Duration::from_millis(600),
                });
        let started = Instant::now();
        let events = collect(&mut provider, &fixture_request());
        let elapsed = started.elapsed();
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
        assert!(
            elapsed > Duration::from_millis(1_800),
            "the fixture stream should outlast the deadlines, took {elapsed:?}"
        );
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                ModelStreamEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "x".repeat(12));
    }

    /// A stream that goes silent is abandoned after the idle timeout with an
    /// error that says why, instead of hanging or saying only "transport
    /// failed".
    #[test]
    fn openai_compatible_stream_reports_a_stalled_stream_with_its_cause() {
        let (endpoint, server) = serve_slow_stream(vec![
            (
                Duration::ZERO,
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            ),
            (Duration::from_secs(2), "data: [DONE]\n\n"),
        ]);
        let mut provider =
            OpenAiCompatibleProvider::new(endpoint, "", ModelId::new("fixture/model"))
                .with_stream_timeouts(StreamTimeouts {
                    response: Duration::from_secs(2),
                    idle: Duration::from_millis(300),
                });
        let mut sink = CollectingSink::default();
        let started = Instant::now();
        let error = provider
            .stream(&fixture_request(), &CancellationToken::new(), &mut sink)
            .expect_err("a stalled stream must fail");
        assert!(started.elapsed() < Duration::from_millis(1_500));
        assert_eq!(error.code, ErrorCode::ProviderUnavailable);
        assert!(error.retryable);
        assert!(
            error.message.contains("no data for 0.3s"),
            "unexpected message: {}",
            error.message
        );
        assert!(matches!(
            sink.events.first(),
            Some(ModelStreamEvent::TextDelta { text }) if text == "partial"
        ));
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn openai_compatible_provider_emits_text_before_the_stream_ends() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"par\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"tial\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":",
            "{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":",
            "{\"arguments\":\"\\\"README.md\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n"
        );
        let (endpoint, server) = serve_once(body, "text/event-stream");
        let mut provider =
            OpenAiCompatibleProvider::new(endpoint, "", ModelId::new("fixture/model"));
        let request = ModelRequest {
            model: ModelId::new("fixture/model"),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let mut seen = Vec::new();
        provider
            .stream(&request, &CancellationToken::new(), &mut |event| {
                seen.push(event);
                Ok(StreamFlow::Continue)
            })
            .unwrap_or_else(|error| panic!("provider stream failed: {error:?}"));
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
        assert!(matches!(
            seen.first(),
            Some(ModelStreamEvent::TextDelta { text }) if text == "par"
        ));
        assert!(matches!(
            seen.get(1),
            Some(ModelStreamEvent::TextDelta { text }) if text == "tial"
        ));
        assert!(seen.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta { call }
                if call.name == "read_file" && call.arguments["path"] == "README.md"
        )));
        assert!(seen.iter().any(|event| matches!(
            event,
            ModelStreamEvent::Usage { usage } if usage.input_tokens == 7
        )));
        assert!(matches!(
            seen.last(),
            Some(ModelStreamEvent::Completed {
                reason: FinishReason::ToolCall
            })
        ));
    }

    #[test]
    fn a_cancelled_token_stops_a_provider_before_it_sends() {
        let mut provider = DeterministicProvider::demo();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = provider
            .stream(
                &ModelRequest {
                    model: ModelId::new("deterministic/demo"),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    options: Default::default(),
                },
                &cancel,
                &mut CollectingSink::default(),
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::RequestCancelled);
    }

    #[test]
    fn a_sink_can_stop_a_stream_early() {
        let mut provider = DeterministicProvider::demo();
        let mut seen = 0_usize;
        provider
            .stream(
                &ModelRequest {
                    model: ModelId::new("deterministic/demo"),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    options: Default::default(),
                },
                &CancellationToken::new(),
                &mut |_event| {
                    seen += 1;
                    Ok(StreamFlow::Stop)
                },
            )
            .unwrap();
        assert_eq!(seen, 1);
    }

    #[test]
    fn deterministic_provider_streams_tool_calls_and_completion() {
        let mut provider = DeterministicProvider::demo();
        let request = ModelRequest {
            model: ModelId::new("deterministic/demo"),
            messages: Vec::new(),
            tools: Vec::new(),
            options: Default::default(),
        };

        let first = collect(&mut provider, &request);
        assert!(matches!(
            first.get(1),
            Some(ModelStreamEvent::ToolCallDelta { call })
                if call.name == "list_files"
        ));
        let final_step = (0..3)
            .map(|_| collect(&mut provider, &request))
            .last()
            .unwrap();
        assert!(final_step.iter().any(|event| {
            matches!(
                event,
                ModelStreamEvent::Completed {
                    reason: FinishReason::Stop
                }
            )
        }));
    }

    #[test]
    fn openai_compatible_response_normalization_reports_malformed_tool_arguments() {
        let body = serde_json::json!({
            "choices": [{
                "message": {
                    "tool_calls": [{
                        "function": {"name": "read_file", "arguments": "not-json"}
                    }]
                }
            }]
        });
        let events = normalize_openai_response(&body).unwrap();
        assert!(matches!(
            events.first(),
            Some(ModelStreamEvent::InvalidToolCall { name, reason })
                if name == "read_file"
                    && reason.contains("read_file")
                    && reason.contains(&format!("{} bytes", "not-json".len()))
        ));
        assert!(matches!(
            events.last(),
            Some(ModelStreamEvent::Completed { .. })
        ));
    }

    #[test]
    fn openai_response_normalization_validates_envelopes_and_argument_shapes() {
        for body in [
            serde_json::json!({}),
            serde_json::json!({"choices": []}),
            serde_json::json!({"choices": [{}]}),
        ] {
            assert_eq!(
                normalize_openai_response(&body).unwrap_err().code,
                ErrorCode::ProviderInvalidResponse
            );
        }
        for tool_call in [serde_json::json!({}), serde_json::json!({"function": {}})] {
            let body = serde_json::json!({
                "choices": [{"message": {"tool_calls": [tool_call]}}]
            });
            assert_eq!(
                normalize_openai_response(&body).unwrap_err().code,
                ErrorCode::ProviderInvalidResponse
            );
        }

        // A non-object argument payload is reported per call instead of
        // failing the completion.
        let events = normalize_openai_response(&serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": "read_file", "arguments": 7}}
            ]}}]
        }))
        .unwrap();
        assert!(matches!(
            events.first(),
            Some(ModelStreamEvent::InvalidToolCall { name, reason })
                if name == "read_file" && reason.contains("JSON number")
        ));

        let events = normalize_openai_response(&serde_json::json!({
            "choices": [{"message": {
                "content": "",
                "tool_calls": [{"function": {"name": "read_file"}}]
            }, "finish_reason": null}]
        }))
        .unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events.first(),
            Some(ModelStreamEvent::ToolCallDelta { call })
                if call.name == "read_file" && call.arguments == serde_json::json!({})
        ));
        assert!(matches!(
            events.last(),
            Some(ModelStreamEvent::Completed {
                reason: FinishReason::Stop
            })
        ));
    }

    #[test]
    fn responses_normalization_covers_text_tool_usage_and_reports_invalid_calls() {
        let mut call_ids = BTreeMap::new();
        let events = normalize_responses_response(
            &serde_json::json!({
                "status": "completed",
                "output": [
                    {"type":"message","content":[{"text":"answer"},{"text": 4}]},
                    {"type":"function_call","call_id":"call-1","name":"read_file","arguments":"{\"path\":\"README.md\"}"},
                    {"type":"unknown"}
                ],
                "usage":{"input_tokens":10,"output_tokens":3,"input_tokens_details":{"cached_tokens":2}}
            }),
            &mut call_ids,
        )
        .unwrap();
        assert!(matches!(events[0], ModelStreamEvent::TextDelta { ref text } if text == "answer"));
        assert!(
            matches!(events[1], ModelStreamEvent::ToolCallDelta { ref call } if call.name == "read_file" && call.arguments["path"] == "README.md")
        );
        assert!(
            matches!(events[2], ModelStreamEvent::Usage { ref usage } if usage.cached_input_tokens == 2)
        );
        assert!(matches!(
            events[3],
            ModelStreamEvent::Completed {
                reason: FinishReason::Stop
            }
        ));

        assert_eq!(
            normalize_responses_response(
                &serde_json::json!({"output": [{"type":"function_call"}]}),
                &mut call_ids
            )
            .unwrap_err()
            .code,
            ErrorCode::ProviderInvalidResponse
        );
        let events = normalize_responses_response(
            &serde_json::json!({"output": [
                {"type":"function_call","name":"read_file","arguments":"invalid"},
                {"type":"function_call","call_id":"call-2","name":"list_files","arguments":"{}"}
            ]}),
            &mut call_ids,
        )
        .unwrap();
        assert!(matches!(
            events.first(),
            Some(ModelStreamEvent::InvalidToolCall { name, reason })
                if name == "read_file"
                    && reason.contains("read_file")
                    && reason.contains("7 bytes")
        ));
        assert!(
            events.iter().any(|event| matches!(
                event,
                ModelStreamEvent::ToolCallDelta { call } if call.name == "list_files"
            )),
            "an undecodable call must not stop the calls that follow it: {events:?}"
        );
        assert!(matches!(
            normalize_responses_response(&serde_json::json!({"status":"failed"}), &mut call_ids)
                .unwrap()
                .last(),
            Some(ModelStreamEvent::Completed {
                reason: FinishReason::Error
            })
        ));
    }

    #[test]
    fn registry_lists_deterministic_and_local_models_without_secrets() {
        let registry = ProviderRegistry::demo();
        let models = registry.list_models().unwrap();
        assert!(
            models
                .iter()
                .any(|model| model.provider.as_str() == "deterministic")
        );
        assert!(
            models
                .iter()
                .any(|model| model.provider.as_str() == "ollama")
        );
        let openai_registry =
            ProviderRegistry::configured(Arc::new(InMemoryCredentialStore::default())).unwrap();
        let openai = openai_registry
            .list_providers()
            .unwrap()
            .into_iter()
            .find(|provider| provider.id.as_str() == OPENAI_PROVIDER_ID)
            .expect("OpenAI should be a distinct configured provider");
        assert_eq!(openai.kind, ProviderKind::OpenAi);
        assert_eq!(openai.display_name, "OpenAI");
        assert!(openai.api_key_configurable);
        assert_eq!(
            openai.models[0].id.as_str(),
            std::env::var("LOOM_OPENAI_MODEL").unwrap_or_else(|_| OPENAI_DEFAULT_MODEL.to_owned())
        );
        let deepseek = openai_registry
            .list_providers()
            .unwrap()
            .into_iter()
            .find(|provider| provider.id.as_str() == DEEPSEEK_PROVIDER_ID)
            .expect("DeepSeek should be a distinct configured provider");
        assert_eq!(deepseek.kind, ProviderKind::DeepSeek);
        assert_eq!(deepseek.display_name, "DeepSeek");
        assert!(deepseek.api_key_configurable);
        assert_eq!(
            deepseek.models[0].id.as_str(),
            std::env::var("LOOM_DEEPSEEK_MODEL")
                .unwrap_or_else(|_| DEEPSEEK_DEFAULT_MODEL.to_owned())
        );
        let serialized = serde_json::to_string(&registry.list_providers().unwrap()).unwrap();
        assert!(!serialized.contains("Bearer"));
    }

    #[test]
    fn unconfigured_official_api_providers_stay_out_of_the_model_catalog() {
        let registry =
            ProviderRegistry::configured(Arc::new(InMemoryCredentialStore::default())).unwrap();

        let provider_ids = registry
            .list_providers()
            .unwrap()
            .into_iter()
            .map(|provider| provider.id)
            .collect::<Vec<_>>();
        assert!(
            provider_ids
                .iter()
                .any(|id| id.as_str() == OPENAI_PROVIDER_ID),
            "OpenAI must remain visible for API-key setup"
        );
        assert!(
            provider_ids
                .iter()
                .any(|id| id.as_str() == DEEPSEEK_PROVIDER_ID),
            "DeepSeek must remain visible for API-key setup"
        );

        let models = registry.list_models().unwrap();
        assert!(
            !models
                .iter()
                .any(|model| model.provider.as_str() == DEEPSEEK_PROVIDER_ID),
            "DeepSeek seed models must not appear before a key is configured"
        );

        registry
            .configure_api_key_provider(
                &ProviderId::new(DEEPSEEK_PROVIDER_ID),
                "deepseek-key".to_owned(),
            )
            .unwrap();
        assert!(
            registry
                .list_models()
                .unwrap()
                .iter()
                .any(|model| model.provider.as_str() == DEEPSEEK_PROVIDER_ID),
            "DeepSeek models must appear once a key is configured"
        );
    }

    #[test]
    fn the_decider_is_offered_keyless_and_kept_out_of_the_model_catalog() {
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        registry.register_decider(DeciderSource::OpenCode).unwrap();

        let provider = registry
            .list_providers()
            .unwrap()
            .into_iter()
            .find(|provider| provider.id.as_str() == DECIDER_PROVIDER_ID)
            .expect("the decider is offered so that a key can be stored for it");
        assert_eq!(provider.credential_id, None);
        assert!(provider.api_key_configurable);
        assert_eq!(provider.models[0].id.as_str(), OPENCODE_DECIDER_MODEL);
        // Without a key the decider cannot answer, which is the gate every Jev
        // surface is resolved against.
        assert!(!registry.decider_available().unwrap());
        assert!(
            !registry
                .list_models()
                .unwrap()
                .iter()
                .any(|model| model.provider.as_str() == DECIDER_PROVIDER_ID),
            "a decision model must never reach the catalog a run selects from"
        );
    }

    #[test]
    fn a_stored_decider_key_enables_it_without_cataloguing_its_model() {
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        registry.register_decider(DeciderSource::TypeSafe).unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(DECIDER_PROVIDER_ID),
                "decider-test-key".to_owned(),
            )
            .unwrap();

        assert!(registry.decider_available().unwrap());
        let provider = registry
            .list_providers()
            .unwrap()
            .into_iter()
            .find(|provider| provider.id.as_str() == DECIDER_PROVIDER_ID)
            .unwrap();
        assert_eq!(provider.models[0].id.as_str(), TYPESAFE_DECIDER_MODEL);
        assert!(
            !registry
                .list_models()
                .unwrap()
                .iter()
                .any(|model| model.provider.as_str() == DECIDER_PROVIDER_ID)
        );
        // The key stays in the credential store: the summary carries a reference
        // and the exported configuration carries none.
        assert!(
            !serde_json::to_string(&provider)
                .unwrap()
                .contains("decider-test-key")
        );
        assert!(
            !serde_json::to_string(&registry.export_configs().unwrap())
                .unwrap()
                .contains("decider-test-key")
        );
    }

    #[test]
    fn a_decider_client_is_built_only_once_a_key_resolves() {
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        registry.register_decider(DeciderSource::TypeSafe).unwrap();

        assert!(
            registry.decider().unwrap().is_none(),
            "a keyless decider must not produce a client that cannot answer"
        );

        registry
            .configure_api_key_provider(
                &ProviderId::new(DECIDER_PROVIDER_ID),
                "decider-test-key".to_owned(),
            )
            .unwrap();
        let decider = registry.decider().unwrap().unwrap();
        assert_eq!(decider.descriptor().model.as_str(), TYPESAFE_DECIDER_MODEL);
        assert_eq!(decider.descriptor().provider.as_str(), DECIDER_PROVIDER_ID);
    }

    #[test]
    fn discovering_decider_models_reports_the_declared_model_without_a_call() {
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        registry.register_decider(DeciderSource::OpenCode).unwrap();

        let models = registry
            .discover_models(&ProviderId::new(DECIDER_PROVIDER_ID))
            .unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id.as_str(), OPENCODE_DECIDER_MODEL);
    }

    #[test]
    fn openai_api_key_is_stored_by_the_worker_and_redacted_from_provider_summaries() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials.clone());
        registry
            .register(ProviderConfig::openai(OPENAI_DEFAULT_MODEL))
            .unwrap();
        let scoped_credentials = Arc::new(InMemoryCredentialStore::default());
        registry
            .scope_api_key_credentials(scoped_credentials.clone())
            .unwrap();

        registry
            .configure_api_key_provider(
                &ProviderId::new(OPENAI_PROVIDER_ID),
                "openai-test-secret".to_owned(),
            )
            .unwrap();

        let provider = registry.list_providers().unwrap().remove(0);
        let reference = CredentialRef::new(provider.credential_id.as_deref().unwrap());
        assert_eq!(
            scoped_credentials.resolve(&reference).unwrap(),
            "openai-test-secret"
        );
        assert!(!format!("{provider:?}").contains("openai-test-secret"));
        assert!(
            !serde_json::to_string(&registry.export_configs().unwrap())
                .unwrap()
                .contains("openai-test-secret")
        );
    }

    #[test]
    fn removing_an_api_key_drops_the_secret_and_leaves_the_provider_available() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials.clone());
        registry
            .register(ProviderConfig::openai(OPENAI_DEFAULT_MODEL))
            .unwrap();
        let provider_id = ProviderId::new(OPENAI_PROVIDER_ID);
        registry
            .configure_api_key_provider(&provider_id, "first-key".to_owned())
            .unwrap();
        let first = registry.list_providers().unwrap().remove(0);
        let first_reference = CredentialRef::new(first.credential_id.clone().unwrap());
        assert_eq!(credentials.resolve(&first_reference).unwrap(), "first-key");

        // Rotating the key drops the installation-scoped secret it replaced.
        registry
            .configure_api_key_provider(&provider_id, "second-key".to_owned())
            .unwrap();
        assert!(credentials.resolve(&first_reference).is_err());
        let second = registry.list_providers().unwrap().remove(0);
        let second_reference = CredentialRef::new(second.credential_id.clone().unwrap());
        assert_eq!(
            credentials.resolve(&second_reference).unwrap(),
            "second-key"
        );

        assert!(registry.remove_api_key_provider(&provider_id).unwrap());
        assert!(credentials.resolve(&second_reference).is_err());
        let removed = registry.list_providers().unwrap().remove(0);
        assert_eq!(removed.id, provider_id);
        assert!(removed.credential_id.is_none());
        assert!(!removed.is_usable());
        assert!(!registry.remove_api_key_provider(&provider_id).unwrap());
    }

    #[test]
    fn openai_model_discovery_uses_official_models_shape_and_filters_unsupported_models() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_headers(&mut stream)?;
            if !request.starts_with("GET /v1/models ")
                || !request.contains("Bearer openai-discovery-key")
            {
                return Err("OpenAI model request had an unexpected path or credential".to_owned());
            }
            write_response(
                &mut stream,
                "application/json",
                r#"{"data":[{"id":"gpt-4.1"},{"id":"text-embedding-3-small"},{"id":"o3-mini"},{"id":"gpt-6-astra"},{"id":"gpt-6-sol"},{"id":"gpt-6-luna"},{"id":"gpt-6-audio"}]}"#,
            )
        });
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials);
        let mut config = ProviderConfig::openai(OPENAI_DEFAULT_MODEL);
        config.endpoint = Some(format!("http://{address}/v1/chat/completions"));
        registry.register(config).unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(OPENAI_PROVIDER_ID),
                "openai-discovery-key".to_owned(),
            )
            .unwrap();

        let models = registry
            .discover_models(&ProviderId::new(OPENAI_PROVIDER_ID))
            .unwrap();

        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            [
                "gpt-4.1",
                "o3-mini",
                "gpt-6-astra",
                "gpt-6-sol",
                "gpt-6-luna"
            ]
        );
        // The official API publishes no window, so discovery falls back to the
        // declared family table (or, for the configured model, its descriptor).
        assert_eq!(models[0].context_window, Some(1_047_576));
        assert_eq!(models[1].context_window, Some(200_000));
        assert_eq!(models[2].context_window, Some(128_000));
        assert_eq!(models[3].context_window, Some(128_000));
        assert_eq!(models[4].context_window, Some(128_000));
        // An id outside the table never gains a window.
        assert_eq!(declared_context_window("fixture-model"), None);
        server
            .join()
            .expect("fixture server panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn a_gateway_request_identifies_loom_and_the_session_it_serves() {
        const BODY: &str =
            r#"{"choices":[{"message":{"content":"gateway fixture"},"finish_reason":"stop"}]}"#;
        let session = AgentSessionId::new();
        let provider_id = ProviderId::new("opencode-go");
        let (endpoint, server) = serve_capturing_request(BODY);
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        registry
            .configure_openai_compatible_provider(
                provider_id.clone(),
                endpoint,
                vec![ModelId::new("qwen3.8-flash"), ModelId::new("glm-5.3-flash")],
            )
            .unwrap();
        registry
            .configure_api_key_provider(&provider_id, "gateway-key".to_owned())
            .unwrap();
        let model = ModelId::for_provider(&provider_id, &ModelId::new("glm-5.3-flash"));
        let request = ModelRequest {
            model: model.clone(),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let mut provider = registry
            .create_provider_for_session(session, &model, 0, None)
            .unwrap();
        provider
            .stream_collected(&request, &CancellationToken::new())
            .unwrap();
        let sent = server
            .join()
            .expect("fixture server panicked")
            .expect("fixture server failed")
            .to_ascii_lowercase();
        // OpenCode Go refuses a generic HTTP-library agent.
        assert!(
            sent.contains(&format!("user-agent: loom/{}", env!("CARGO_PKG_VERSION"))),
            "{sent}"
        );
        // One Loom session keeps one upstream conversation.
        assert!(
            sent.contains(&format!("x-opencode-session: {session}")),
            "{sent}"
        );
        assert!(sent.contains("authorization: bearer gateway-key"), "{sent}");

        // A provider built without a session sends no conversation header, so
        // only a run that knows its session can claim an upstream conversation.
        let (endpoint, server) = serve_capturing_request(BODY);
        let mut plain = OpenAiCompatibleProvider::with_descriptor(
            endpoint,
            "gateway-key",
            registry.describe_model(&model).unwrap(),
        );
        collect(&mut plain, &request);
        let sent = server
            .join()
            .expect("fixture server panicked")
            .expect("fixture server failed")
            .to_ascii_lowercase();
        assert!(!sent.contains("x-opencode-session"), "{sent}");
        assert!(
            sent.contains(&format!("user-agent: loom/{}", env!("CARGO_PKG_VERSION"))),
            "{sent}"
        );
    }

    #[test]
    fn configured_openai_provider_serves_a_model_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_with_body(&mut stream)?;
            let body: serde_json::Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["model"], "gpt-4o");
            if !request.starts_with("POST /v1/chat/completions ")
                || !request.contains("Bearer openai-request-key")
            {
                return Err(
                    "OpenAI completion request had an unexpected path or credential".to_owned(),
                );
            }
            write_response(
                &mut stream,
                "application/json",
                r#"{"choices":[{"message":{"content":"OpenAI fixture"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
            )
        });
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        // Copilot sorts before OpenAI and exposes the same real raw ID.
        let mut copilot = ProviderConfig::github_copilot(CredentialRef::new("missing-copilot"));
        copilot.models[0].id = ModelId::new("gpt-4o");
        registry.register(copilot).unwrap();
        let mut config = ProviderConfig::openai("gpt-4o");
        config.endpoint = Some(format!("http://{address}/v1/chat/completions"));
        registry.register(config).unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(OPENAI_PROVIDER_ID),
                "openai-request-key".to_owned(),
            )
            .unwrap();
        let request = ModelRequest {
            model: ModelId::for_provider(
                &ProviderId::new(OPENAI_PROVIDER_ID),
                &ModelId::new("gpt-4o"),
            ),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let mut provider = registry.create_provider(&request.model).unwrap();
        let events = provider
            .stream_collected(&request, &CancellationToken::new())
            .unwrap();
        assert!(events.iter().any(|event| matches!(event, ModelStreamEvent::TextDelta { text } if text == "OpenAI fixture")));
        server
            .join()
            .expect("fixture server panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn deepseek_provider_defaults_use_the_official_endpoint_and_model() {
        let config = ProviderConfig::deepseek(DEEPSEEK_DEFAULT_MODEL);
        assert_eq!(config.kind, ProviderKind::DeepSeek);
        assert_eq!(config.endpoint.as_deref(), Some(DEEPSEEK_API_ENDPOINT));
        assert_eq!(config.display_name, "DeepSeek");
        assert!(config.credential.is_none());
        assert_eq!(config.models[0].id.as_str(), DEEPSEEK_DEFAULT_MODEL);
        assert_eq!(
            config.models[0].max_output_tokens,
            Some(DEEPSEEK_MAX_OUTPUT_TOKENS)
        );
        assert!(config.models[0].capabilities.tool_calling);
    }

    #[test]
    fn restore_configs_backfills_missing_model_output_limits() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials);
        registry
            .register(ProviderConfig::deepseek(DEEPSEEK_DEFAULT_MODEL))
            .unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(DEEPSEEK_PROVIDER_ID),
                "deepseek-key".to_owned(),
            )
            .unwrap();

        // Simulate a configuration persisted before the provider advertised its
        // maximum output tokens.
        let mut configs = registry.export_configs().unwrap();
        for config in &mut configs {
            for model in &mut config.models {
                model.max_output_tokens = None;
            }
        }
        registry.restore_configs(configs).unwrap();

        let restored = registry
            .describe_model(&ModelId::new(DEEPSEEK_DEFAULT_MODEL))
            .unwrap();
        assert_eq!(restored.max_output_tokens, Some(DEEPSEEK_MAX_OUTPUT_TOKENS));
    }

    #[test]
    fn restore_configs_backfills_missing_model_context_windows() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials);
        registry
            .register(ProviderConfig::openai(OPENAI_DEFAULT_MODEL))
            .unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(OPENAI_PROVIDER_ID),
                "openai-key".to_owned(),
            )
            .unwrap();

        // Simulate a configuration persisted before the model declared a
        // context window.
        let mut configs = registry.export_configs().unwrap();
        for config in &mut configs {
            for model in &mut config.models {
                model.context_window = None;
            }
        }
        registry.restore_configs(configs).unwrap();

        let restored = registry
            .describe_model(&ModelId::new(OPENAI_DEFAULT_MODEL))
            .unwrap();
        assert_eq!(
            restored.context_window,
            declared_context_window(OPENAI_DEFAULT_MODEL)
        );
        assert_eq!(restored.context_window, Some(128_000));
    }

    #[test]
    fn restore_configs_backfills_windows_of_discovered_deepseek_models() {
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        registry
            .register(ProviderConfig::deepseek(DEEPSEEK_DEFAULT_MODEL))
            .unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(DEEPSEEK_PROVIDER_ID),
                "deepseek-key".to_owned(),
            )
            .unwrap();
        // A model discovered before discovery filled the window was stored
        // without one.
        let mut configs = registry.export_configs().unwrap();
        for config in &mut configs {
            if config.kind == ProviderKind::DeepSeek {
                let mut pro = config.models[0].clone();
                pro.id = ModelId::new("deepseek-v4-pro");
                pro.context_window = None;
                config.models.push(pro);
            }
        }
        registry.restore_configs(configs).unwrap();

        let restored = registry
            .describe_model(&ModelId::new("deepseek-v4-pro"))
            .unwrap();
        assert_eq!(
            restored.context_window,
            Some(loom_model::DEEPSEEK_CONTEXT_WINDOW)
        );
    }

    fn antigravity_model_ids(registry: &ProviderRegistry) -> Vec<String> {
        registry
            .list_models()
            .unwrap()
            .into_iter()
            .filter(|model| model.provider.as_str() == ANTIGRAVITY_PROVIDER_ID)
            .map(|model| model.id.as_str().to_owned())
            .collect()
    }

    fn registry_with_configured_antigravity() -> ProviderRegistry {
        ProviderRegistry::configured_from(Arc::new(InMemoryCredentialStore::default()), |key| {
            (key == ANTIGRAVITY_BINARY_ENV).then(|| "/opt/agy".to_owned())
        })
        .unwrap()
    }

    #[test]
    fn restore_configs_keeps_the_discovered_antigravity_catalog() {
        let registry = registry_with_configured_antigravity();
        let mut persisted = ProviderConfig::antigravity("/old/agy");
        persisted.models.push(loom_model::antigravity_descriptor(
            "antigravity:gemini-4-neon-high",
            "Antigravity · Gemini Neon (High)",
        ));

        registry.restore_configs(vec![persisted]).unwrap();

        assert_eq!(
            antigravity_model_ids(&registry),
            ["antigravity:default", "antigravity:gemini-4-neon-high"]
        );
        let config = registry
            .export_configs()
            .unwrap()
            .into_iter()
            .find(|config| config.id.as_str() == ANTIGRAVITY_PROVIDER_ID)
            .unwrap();
        assert_eq!(config.endpoint.as_deref(), Some("/opt/agy"));
    }

    #[test]
    fn restore_configs_discards_a_mangled_antigravity_catalog() {
        let registry = registry_with_configured_antigravity();
        let mut wrong_provider = ProviderConfig::antigravity("/opt/agy");
        wrong_provider.models[0].provider = ProviderId::new("openai");
        let mut missing_default = ProviderConfig::antigravity("/opt/agy");
        missing_default.models = vec![loom_model::antigravity_descriptor(
            "antigravity:gemini-4-neon-high",
            "Antigravity · Gemini Neon (High)",
        )];

        registry
            .restore_configs(vec![wrong_provider, missing_default])
            .unwrap();

        assert_eq!(antigravity_model_ids(&registry), ["antigravity:default"]);
    }

    #[test]
    fn every_supported_openai_model_declares_a_context_window() {
        // Adding a model to the accepted OpenAI catalog without a declared window
        // would silently budget it with the unknown-model fallback.
        for model in OPENAI_SUPPORTED_MODELS {
            assert!(openai_model_supported(model), "{model}");
            assert!(
                declared_context_window(model).is_some(),
                "{model} is accepted by the OpenAI catalog but declares no context window"
            );
        }
    }

    #[test]
    fn configured_deepseek_provider_serves_a_model_request_with_its_api_key() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_headers(&mut stream)?;
            if !request.starts_with("POST /chat/completions ")
                || !request.contains("Bearer deepseek-request-key")
            {
                return Err(
                    "DeepSeek completion request had an unexpected path or credential".to_owned(),
                );
            }
            write_response(
                &mut stream,
                "application/json",
                r#"{"choices":[{"message":{"content":"DeepSeek fixture"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
            )
        });
        let registry =
            ProviderRegistry::with_credentials(Arc::new(InMemoryCredentialStore::default()));
        let mut config = ProviderConfig::deepseek("fixture-model");
        config.endpoint = Some(format!("http://{address}/chat/completions"));
        config.models[0].id = ModelId::new("fixture-model");
        registry.register(config).unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(DEEPSEEK_PROVIDER_ID),
                "deepseek-request-key".to_owned(),
            )
            .unwrap();

        let provider = registry
            .list_providers()
            .unwrap()
            .into_iter()
            .find(|provider| provider.id.as_str() == DEEPSEEK_PROVIDER_ID)
            .expect("DeepSeek provider should be listed");
        assert_eq!(provider.kind, ProviderKind::DeepSeek);
        assert_eq!(provider.display_name, "DeepSeek");
        assert!(provider.api_key_configurable);
        assert!(provider.credential_id.is_some());

        let request = ModelRequest {
            model: ModelId::new("fixture-model"),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let mut provider = registry.create_provider(&request.model).unwrap();
        let events = provider
            .stream_collected(&request, &CancellationToken::new())
            .unwrap();
        assert!(events.iter().any(
            |event| matches!(event, ModelStreamEvent::TextDelta { text } if text == "DeepSeek fixture")
        ));
        server
            .join()
            .expect("fixture server panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn deepseek_model_discovery_lists_all_advertised_models() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_headers(&mut stream)?;
            if !request.starts_with("GET /models ")
                || !request.contains("Bearer deepseek-discovery-key")
            {
                return Err(
                    "DeepSeek model request had an unexpected path or credential".to_owned(),
                );
            }
            write_response(
                &mut stream,
                "application/json",
                r#"{"data":[{"id":"deepseek-flash"},{"id":"deepseek-v4-pro"}]}"#,
            )
        });
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials);
        let mut config = ProviderConfig::deepseek(DEEPSEEK_DEFAULT_MODEL);
        config.endpoint = Some(format!("http://{address}/chat/completions"));
        registry.register(config).unwrap();
        registry
            .configure_api_key_provider(
                &ProviderId::new(DEEPSEEK_PROVIDER_ID),
                "deepseek-discovery-key".to_owned(),
            )
            .unwrap();

        let models = registry
            .discover_models(&ProviderId::new(DEEPSEEK_PROVIDER_ID))
            .unwrap();

        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["deepseek-flash", "deepseek-v4-pro"]
        );
        assert_eq!(
            models[0].context_window,
            Some(1_000_000),
            "configured limits should carry over to discovered models"
        );
        // The official API publishes no window, so a model the provider did not
        // declare still gets the DeepSeek window instead of the 8,192 fallback.
        assert_eq!(
            models[1].context_window,
            Some(loom_model::DEEPSEEK_CONTEXT_WINDOW)
        );
        server
            .join()
            .expect("fixture server panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn registry_validates_provider_and_model_configuration_and_supports_catalog_updates() {
        let registry = ProviderRegistry::new();
        let credential = CredentialRef::new("fixture-token");
        let model = ModelDescriptor {
            id: ModelId::new("fixture/model"),
            provider: ProviderId::new("fixture"),
            display_name: "Fixture model".to_owned(),
            context_window: Some(8_000),
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities::default(),
        };

        assert!(
            registry
                .register(ProviderConfig::openai_compatible(
                    "",
                    "empty",
                    "http://localhost/v1",
                    model.clone(),
                    None
                ))
                .is_err()
        );
        let mut no_models = ProviderConfig::deterministic();
        no_models.models.clear();
        assert!(registry.register(no_models).is_err());
        assert!(
            registry
                .register(ProviderConfig::openai_compatible(
                    "fixture",
                    "fixture",
                    "http://localhost/v1",
                    model.clone(),
                    Some(CredentialRef::new("  ")),
                ))
                .is_err()
        );
        assert!(registry.register(ProviderConfig::deterministic()).is_ok());
        let mut wrong_deterministic = ProviderConfig::deterministic();
        wrong_deterministic.models[0].id = ModelId::new("deterministic/other");
        assert!(registry.register(wrong_deterministic).is_err());

        registry
            .register(ProviderConfig::openai_compatible(
                "fixture",
                "Fixture provider",
                "http://localhost/v1/chat/completions",
                model.clone(),
                Some(credential),
            ))
            .unwrap();
        assert!(
            registry
                .add_model(&ProviderId::new("missing"), model.clone())
                .is_err()
        );
        let mut empty_id = model.clone();
        empty_id.id = ModelId::new(" ");
        assert!(
            registry
                .add_model(&ProviderId::new("fixture"), empty_id)
                .is_err()
        );
        assert!(
            registry
                .add_model(&ProviderId::new("fixture"), model.clone())
                .is_err()
        );
        let second = ModelDescriptor {
            id: ModelId::new("fixture/second"),
            provider: ProviderId::new("fixture"),
            display_name: "Second model".to_owned(),
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities::default(),
        };
        registry
            .add_model(&ProviderId::new("fixture"), second.clone())
            .unwrap();
        assert!(registry.describe_model(&second.id).is_ok());
        assert!(
            registry
                .describe_model(&ModelId::new("missing/model"))
                .is_err()
        );
        assert!(registry.pricing(&ModelId::new("fixture/model")).is_ok());
        assert!(
            registry
                .create_provider(&ModelId::new("missing/model"))
                .is_err()
        );
        assert!(
            registry
                .health(&ProviderId::new("missing"))
                .unwrap()
                .checked_at
                .is_none()
        );
    }

    #[test]
    fn registry_restores_the_persisted_copilot_catalog() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials
            .store(
                &CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF),
                "github-secret".to_owned(),
            )
            .unwrap();
        let persisted_model = |id: &str, provider: &str| ModelDescriptor {
            id: ModelId::new(id),
            provider: ProviderId::new(provider),
            display_name: id.to_owned(),
            context_window: Some(128_000),
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities::default(),
        };
        let mut persisted =
            ProviderConfig::github_copilot(CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF));
        persisted.models = vec![
            persisted_model("gpt-6-astra", GITHUB_COPILOT_PROVIDER_ID),
            persisted_model("gpt-6-sol", GITHUB_COPILOT_PROVIDER_ID),
        ];

        let registry = ProviderRegistry::with_credentials(credentials.clone());
        registry.restore_configs(vec![persisted.clone()]).unwrap();
        assert_eq!(copilot_model_ids(&registry), ["gpt-6-astra", "gpt-6-sol"]);
        assert!(registry.create_provider(&ModelId::new("gpt-6-sol")).is_ok());

        // A saved list whose entries belong to another provider is no Copilot
        // catalog, so it restores as the placeholder instead of cataloguing a
        // model that cannot be called. A configuration whose credential is gone
        // is dropped entirely.
        let mut mangled = persisted;
        mangled.models = vec![persisted_model("gpt-4o", OPENAI_PROVIDER_ID)];
        let strict = ProviderRegistry::with_credentials(credentials.clone());
        strict
            .restore_configs(vec![
                mangled,
                ProviderConfig::github_copilot(CredentialRef::new("missing")),
            ])
            .unwrap();
        assert_eq!(copilot_model_ids(&strict), [GITHUB_COPILOT_DEFAULT_MODEL]);
        assert_eq!(strict.list_providers().unwrap().len(), 1);

        // A one-model discovered catalog still replaces the placeholder, so an
        // account whose only agentic model is not the placeholder keeps it.
        let single = ProviderRegistry::with_credentials(credentials);
        single
            .register_github_copilot(CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF))
            .unwrap();
        let mut one_model =
            ProviderConfig::github_copilot(CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF));
        one_model.models = vec![persisted_model("gpt-6-astra", GITHUB_COPILOT_PROVIDER_ID)];
        single.restore_configs(vec![one_model]).unwrap();
        assert_eq!(copilot_model_ids(&single), ["gpt-6-astra"]);
    }

    #[test]
    fn github_repository_authenticator_uses_the_cli_app() {
        let repository = GitHubCopilotAuthenticator::repository();
        assert_eq!(repository.client_id, GITHUB_REPOSITORY_OAUTH_CLIENT_ID);
        assert_eq!(repository.scope, GITHUB_REPOSITORY_OAUTH_SCOPE);
        assert_eq!(
            GitHubCopilotAuthenticator::default().client_id,
            GITHUB_OAUTH_CLIENT_ID
        );
        assert_eq!(
            GitHubCopilotAuthenticator::default().scope,
            GITHUB_COPILOT_OAUTH_SCOPE
        );
    }

    /// Serves one GitHub token exchange against a local fixture and returns the
    /// endpoint plus a handle yielding the received request body.
    fn serve_token_exchange() -> (
        String,
        thread::JoinHandle<std::result::Result<String, String>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request = read_request_with_body(&mut stream)?;
            write_response(
                &mut stream,
                "application/json",
                r#"{"access_token":"identity-token","token_type":"bearer"}"#,
            )?;
            Ok(request)
        });
        (format!("http://{address}/login/oauth/access_token"), server)
    }

    #[test]
    fn github_identity_login_asks_only_for_the_read_user_scope() {
        let identity = GitHubCopilotAuthenticator::identity();
        assert_eq!(identity.client_id, GITHUB_REPOSITORY_OAUTH_CLIENT_ID);
        assert_eq!(identity.scope, "read:user");
        assert_eq!(identity.scope, GITHUB_IDENTITY_OAUTH_SCOPE);
        assert_eq!(
            identity.access_token_url,
            "https://github.com/login/oauth/access_token"
        );
        // A deployment may point the flow at its own OAuth app.
        assert_eq!(
            GitHubCopilotAuthenticator::identity()
                .with_client_id("own-client-id")
                .client_id,
            "own-client-id"
        );

        let (endpoint, server) = serve_device_authorization();
        let device = GitHubCopilotAuthenticator::identity()
            .with_device_code_url(endpoint)
            .begin()
            .unwrap();
        assert_eq!(device.user_code, "ABCD-1234");
        let request = server.join().unwrap().unwrap();
        assert!(
            request.contains(r#""scope":"read:user""#),
            "identity login must ask only for read:user, got: {request}"
        );
        assert!(
            !request.contains("repo") && !request.contains("workflow"),
            "identity login must not ask for repository access, got: {request}"
        );
    }

    #[test]
    fn github_identity_login_polls_a_token_exchange_endpoint_override() {
        let (endpoint, server) = serve_token_exchange();
        let authenticator = GitHubCopilotAuthenticator::identity()
            .with_device_code_url("http://127.0.0.1:1/unused")
            .with_access_token_url(endpoint);
        let token = authenticator
            .poll(&GitHubDeviceCode {
                user_code: "ABCD-1234".to_owned(),
                verification_uri: "https://github.com/login/device".to_owned(),
                expires_in: 60,
                interval: 5,
                device_code: "device-code".to_owned(),
            })
            .unwrap();
        assert_eq!(token, "identity-token");
        let request = server.join().unwrap().unwrap();
        assert!(
            request.contains(r#""device_code":"device-code""#),
            "{request}"
        );
        assert!(
            request.contains(r#""client_id":"178c6fc778ccc68e1d6a""#),
            "{request}"
        );
    }

    #[test]
    fn github_repository_login_requests_the_workflow_scope() {
        let (repository_endpoint, repository_server) = serve_device_authorization();
        let device = GitHubCopilotAuthenticator::repository()
            .with_device_code_url(repository_endpoint)
            .begin()
            .unwrap();
        assert_eq!(device.user_code, "ABCD-1234");
        assert_eq!(device.expires_in, 900);
        let request = repository_server.join().unwrap().unwrap();
        assert!(
            request.contains(r#""scope":"read:user repo workflow""#),
            "repository login must request workflow, got: {request}"
        );

        let (copilot_endpoint, copilot_server) = serve_device_authorization();
        GitHubCopilotAuthenticator::default()
            .with_device_code_url(copilot_endpoint)
            .begin()
            .unwrap();
        let request = copilot_server.join().unwrap().unwrap();
        assert!(
            request.contains(r#""scope":"read:user repo""#),
            "Copilot login must keep its repository-read scopes, got: {request}"
        );
        assert!(
            !request.contains("workflow"),
            "the Copilot login must not request workflow, got: {request}"
        );
    }

    #[test]
    fn github_account_token_prefers_repository_access() {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let registry = ProviderRegistry::with_credentials(credentials);
        // The Copilot endpoints are injected so the login's model discovery
        // stays off the network; this test only asserts the stored token.
        let (token_endpoint, server) =
            serve_once(r#"{"error":"unauthorized"}"#, "application/json");
        registry
            .configure_github_copilot_at(
                "copilot-secret".to_owned(),
                "http://127.0.0.1:1",
                token_endpoint,
            )
            .unwrap();
        server.join().unwrap().unwrap();
        assert_eq!(registry.github_account_token().unwrap(), "copilot-secret");

        registry
            .configure_github_repository("repository-secret".to_owned())
            .unwrap();
        assert_eq!(
            registry.github_repository_token().unwrap(),
            "repository-secret"
        );
        assert_eq!(
            registry.github_account_token().unwrap(),
            "repository-secret"
        );

        assert!(
            registry
                .configure_github_repository("  ".to_owned())
                .is_err()
        );
    }

    #[test]
    fn legacy_api_key_configs_migrate_to_separate_backend_credential_files() {
        let root = std::env::temp_dir().join(format!(
            "loom-credential-migration-{}",
            loom_core::RequestId::new()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let legacy_path = root.join("legacy.json");
        let shared = Arc::new(FileCredentialStore::open(&legacy_path).unwrap());
        let old_reference = CredentialRef::new("legacy-openai-key");
        shared
            .store(&old_reference, "legacy-secret-value".to_owned())
            .unwrap();

        let make_registry = || {
            let registry = ProviderRegistry::with_credentials(shared.clone());
            let provider_id = ProviderId::new("openai-compatible");
            registry
                .register(ProviderConfig::openai_compatible(
                    provider_id.clone(),
                    "OpenAI-compatible",
                    "http://127.0.0.1:8000/v1/chat/completions",
                    ModelDescriptor {
                        id: ModelId::new("openai-compatible/model"),
                        provider: provider_id,
                        display_name: "Model".to_owned(),
                        context_window: None,
                        max_input_tokens: None,
                        max_output_tokens: None,
                        capabilities: ModelCapabilities::default(),
                    },
                    Some(old_reference.clone()),
                ))
                .unwrap();
            registry
        };
        let first = make_registry();
        let second = make_registry();
        let first_scoped =
            Arc::new(FileCredentialStore::open(root.join("first.credentials.json")).unwrap());
        let second_scoped =
            Arc::new(FileCredentialStore::open(root.join("second.credentials.json")).unwrap());
        first
            .scope_api_key_credentials(first_scoped.clone())
            .unwrap();
        second
            .scope_api_key_credentials(second_scoped.clone())
            .unwrap();

        let mut first_configs = first.export_configs().unwrap();
        let mut second_configs = second.export_configs().unwrap();
        assert!(
            first
                .migrate_api_key_credentials(&mut first_configs)
                .unwrap()
        );
        assert!(
            second
                .migrate_api_key_credentials(&mut second_configs)
                .unwrap()
        );
        first.restore_configs(first_configs).unwrap();
        second.restore_configs(second_configs).unwrap();

        let first_reference = first.list_providers().unwrap()[0]
            .credential_id
            .clone()
            .unwrap();
        let second_reference = second.list_providers().unwrap()[0]
            .credential_id
            .clone()
            .unwrap();
        assert_ne!(first_reference, second_reference);
        assert_eq!(
            first_scoped
                .resolve(&CredentialRef::new(first_reference))
                .unwrap(),
            "legacy-secret-value"
        );
        assert_eq!(
            second_scoped
                .resolve(&CredentialRef::new(second_reference))
                .unwrap(),
            "legacy-secret-value"
        );
        assert_eq!(
            shared.resolve(&old_reference).unwrap(),
            "legacy-secret-value"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn registry_health_check_records_healthy_and_degraded_results() {
        let registry = ProviderRegistry::new();
        let provider_id = ProviderId::new("fixture");
        let model = ModelDescriptor {
            id: ModelId::new("fixture/model"),
            provider: provider_id.clone(),
            display_name: "Fixture model".to_owned(),
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities::default(),
        };

        let (endpoint, server) =
            serve_once(r#"{"data":[{"id":"fixture/model"}]}"#, "application/json");
        registry
            .register_openai_compatible(
                provider_id.clone(),
                "Fixture",
                format!("{endpoint}/chat/completions"),
                model.clone(),
                None,
            )
            .unwrap();
        let healthy = registry.check_health(&provider_id).unwrap();
        assert_eq!(healthy.state, ProviderHealthState::Healthy);
        assert_eq!(healthy.consecutive_failures, 0);
        server.join().unwrap().unwrap();

        let failed_registry = ProviderRegistry::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let unavailable_address = listener.local_addr().unwrap();
        drop(listener);
        failed_registry
            .register_openai_compatible(
                provider_id.clone(),
                "Fixture",
                format!("http://{unavailable_address}/v1/chat/completions"),
                model,
                None,
            )
            .unwrap();
        let degraded = failed_registry.check_health(&provider_id).unwrap();
        assert_eq!(degraded.state, ProviderHealthState::Degraded);
        assert_eq!(degraded.consecutive_failures, 1);
        assert!(degraded.last_error.is_some());

        assert!(
            failed_registry
                .check_health(&ProviderId::new("missing"))
                .is_err()
        );
        let empty_registry = ProviderRegistry::new();
        let mut empty_provider = ProviderConfig::ollama("http://127.0.0.1:1", "fixture/model");
        empty_provider.models.clear();
        empty_registry.register(empty_provider).unwrap_err();
    }

    #[test]
    fn provider_status_codes_are_normalized_without_response_body_or_keys() {
        let error = normalize_provider_error("openai", 429);
        assert_eq!(error.code, ErrorCode::ProviderRateLimited);
        assert!(error.retryable);
        assert!(!error.message.contains("secret"));
    }

    #[test]
    fn rate_limited_responses_keep_their_code_and_retry_hint_with_a_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            read_request_headers(&mut stream)?;
            let body = r#"{"error":{"message":"Rate limit reached","type":"rate_limit_error"}}"#;
            let response = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 12\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .map_err(|error| error.to_string())?;
            stream.flush().map_err(|error| error.to_string())
        });
        let mut provider = OpenAiCompatibleProvider::new(
            format!("http://{address}/v1/chat/completions"),
            "rate-limit-key",
            ModelId::new("fixture/model"),
        );
        let request = ModelRequest {
            model: ModelId::new("fixture/model"),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let error = provider
            .stream(&request, &CancellationToken::new(), &mut |_| {
                Ok(StreamFlow::Continue)
            })
            .expect_err("a 429 with a body must fail");
        // The status-derived code and retryability must survive the body; the
        // explanation and `Retry-After` are appended for diagnostics.
        assert_eq!(error.code, ErrorCode::ProviderRateLimited);
        assert!(error.retryable);
        assert!(error.message.contains("Rate limit reached"));
        assert!(error.message.contains("retry after 12"));
        // The hint is also carried structurally so the retry loop can honor it.
        assert_eq!(error.retry_after, Some(Duration::from_secs(12)));
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn openai_compatible_provider_works_against_a_local_fixture() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request_text = read_request_headers(&mut stream)?;
            if !request_text.contains("raw-key-never-in-events") {
                return Err("fixture request did not contain the expected API key".to_owned());
            }
            let body = r#"{"choices":[{"message":{"content":"fixture response"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#;
            write_response(&mut stream, "application/json", body)
        });
        let mut provider = OpenAiCompatibleProvider::new(
            format!("http://{address}/v1/chat/completions"),
            "raw-key-never-in-events",
            ModelId::new("fixture/model"),
        );
        let events = collect(
            &mut provider,
            &ModelRequest {
                model: ModelId::new("fixture/model"),
                messages: vec![ModelMessage::new(MessageRole::User, "hello")],
                tools: Vec::new(),
                options: Default::default(),
            },
        );
        assert!(events.iter().any(|event| {
            matches!(
                event,
                ModelStreamEvent::TextDelta { text } if text == "fixture response"
            )
        }));
        assert!(events.iter().any(|event| {
            matches!(
                event,
                ModelStreamEvent::Usage { usage }
                    if usage.input_tokens == 3 && usage.output_tokens == 2
            )
        }));
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
        let redacted_error = normalize_transport_error("fixture", "Bearer raw-key-never-in-events");
        assert!(!redacted_error.message.contains("raw-key-never-in-events"));
    }

    #[test]
    fn openai_compatible_provider_retries_transient_failures_before_the_first_event() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<usize, String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let mut served = 0;
            while served < 3 {
                let mut stream = accept_before(&listener, deadline)?;
                read_request_headers(&mut stream)?;
                if served < 2 {
                    let error = r#"{"error":{"message":"try again"}}"#;
                    let response = format!(
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}",
                        error.len()
                    );
                    stream
                        .write_all(response.as_bytes())
                        .map_err(|error| error.to_string())?;
                    stream.flush().map_err(|error| error.to_string())?;
                } else {
                    write_response(&mut stream, "text/event-stream", body)?;
                }
                served += 1;
            }
            Ok(served)
        });
        let mut provider = OpenAiCompatibleProvider::new(
            format!("http://{address}/v1/chat/completions"),
            "",
            ModelId::new("fixture/model"),
        );
        let request = ModelRequest {
            model: ModelId::new("fixture/model"),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let mut sink = CollectingSink::default();
        stream_with_retry(
            &mut provider,
            &request,
            &CancellationToken::new(),
            &mut sink,
            RetryPolicy {
                max_retries: 5,
                base_delay: Duration::ZERO,
                max_delay: Duration::ZERO,
            },
        )
        .unwrap_or_else(|error| panic!("retry wrapper failed: {error:?}"));
        assert_eq!(server.join().unwrap().unwrap(), 3);
        assert!(sink.events.iter().any(|event| {
            matches!(event, ModelStreamEvent::TextDelta { text } if text == "recovered")
        }));
    }

    #[test]
    fn registry_discovers_models_with_a_credential_reference() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request_text = read_request_headers(&mut stream)?;
            if !request_text.contains("discovery-key") {
                return Err("fixture request did not contain the expected discovery key".to_owned());
            }
            let body = r#"{"data":[{"id":"discovered/model"},{"id":"gpt-4.1"}]}"#;
            write_response(&mut stream, "application/json", body)
        });
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials.insert(CredentialRef::new("gateway-key"), "discovery-key");
        let registry = ProviderRegistry::with_credentials(credentials);
        let descriptor = ModelDescriptor {
            id: ModelId::new("configured/model"),
            provider: ProviderId::new("gateway"),
            display_name: "Configured model".to_owned(),
            context_window: Some(4_096),
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities {
                tool_calling: true,
                ..Default::default()
            },
        };
        registry
            .register(
                ProviderConfig::openai_compatible(
                    "gateway",
                    "Fixture gateway",
                    format!("http://{address}/v1/chat/completions"),
                    descriptor,
                    Some(CredentialRef::new("gateway-key")),
                )
                .with_pricing(100, 200),
            )
            .unwrap();
        let models = registry
            .discover_models(&ProviderId::new("gateway"))
            .unwrap();
        assert_eq!(models[0].id.as_str(), "discovered/model");
        assert_eq!(models[0].context_window, None);
        // The declared OpenAI family table is not applied to a gateway, which
        // may serve the same model name with a different real window.
        assert_eq!(models[1].id.as_str(), "gpt-4.1");
        assert_eq!(models[1].context_window, None);
        assert_eq!(models[0].provider.as_str(), "gateway");
        assert_eq!(
            registry.pricing(&ModelId::new("discovered/model")).unwrap(),
            (100, 200)
        );
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn registry_discovers_opencode_style_model_limits() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || -> std::result::Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let request_text = read_request_headers(&mut stream)?;
            if !request_text.contains("discovery-key") {
                return Err("fixture request did not contain the expected key".to_owned());
            }
            // OpenCode Go/Zen serve a models.dev style limit object.
            let body = r#"{"data":[{"id":"gpt-6-luna","limit":{"context":1000000,"input":900000,"output":128000}},{"id":"grok-4.7","limit":{"context":500000,"input":500000,"output":500000}}]}"#;
            write_response(&mut stream, "application/json", body)
        });
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials.insert(CredentialRef::new("opencode-key"), "discovery-key");
        let registry = ProviderRegistry::with_credentials(credentials);
        let descriptor = ModelDescriptor {
            id: ModelId::new("opencode/model"),
            provider: ProviderId::new("opencode"),
            display_name: "OpenCode model".to_owned(),
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities {
                tool_calling: true,
                ..Default::default()
            },
        };
        registry
            .register(ProviderConfig::openai_compatible(
                "opencode",
                "OpenCode Zen",
                format!("http://{address}/v1/chat/completions"),
                descriptor,
                Some(CredentialRef::new("opencode-key")),
            ))
            .unwrap();
        let models = registry
            .discover_models(&ProviderId::new("opencode"))
            .unwrap();
        assert_eq!(models[0].id.as_str(), "gpt-6-luna");
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert_eq!(models[0].max_input_tokens, Some(900_000));
        assert_eq!(models[0].max_output_tokens, Some(128_000));
        assert_eq!(models[1].id.as_str(), "grok-4.7");
        assert_eq!(models[1].context_window, Some(500_000));
        assert_eq!(models[1].max_input_tokens, Some(500_000));
        assert_eq!(models[1].max_output_tokens, Some(500_000));
        server
            .join()
            .expect("fixture server thread panicked")
            .expect("fixture server failed");
    }

    #[test]
    fn ollama_uses_the_openai_compatible_local_chat_endpoint() {
        let provider = OllamaProvider::new("http://127.0.0.1:11434/", ModelId::new("llama3.2"));
        assert_eq!(
            provider.endpoint(),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(provider.descriptor().provider.as_str(), "ollama");
    }

    #[test]
    fn file_credential_store_round_trips_secrets_without_exposing_them_in_debug() {
        let path =
            std::env::temp_dir().join(format!("loom-credentials-test-{}.json", std::process::id()));
        let store = FileCredentialStore::open(&path).unwrap();
        store
            .store(&CredentialRef::new("test"), "secret-value".to_owned())
            .unwrap();
        assert_eq!(
            store.resolve(&CredentialRef::new("test")).unwrap(),
            "secret-value"
        );
        assert!(!format!("{store:?}").contains("secret-value"));
        let reopened = FileCredentialStore::open(&path).unwrap();
        assert_eq!(
            reopened.resolve(&CredentialRef::new("test")).unwrap(),
            "secret-value"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn credential_store_handles_missing_entries_removal_and_malformed_files() {
        let suffix = loom_core::ToolCallId::new().to_string();
        let directory = std::env::temp_dir().join(format!("loom-credential-errors-{suffix}"));
        let path = directory.join("credentials.json");
        let store = FileCredentialStore::open(&path).unwrap();
        let reference = CredentialRef::new("provider");
        assert_eq!(
            store.resolve(&reference).unwrap_err().code,
            ErrorCode::ProviderAuthentication
        );
        assert!(!store.remove(&reference).unwrap());
        store
            .insert(reference.clone(), "secret".to_owned())
            .unwrap();
        assert!(store.remove(&reference).unwrap());
        assert_eq!(
            FileCredentialStore::open(&path)
                .unwrap()
                .resolve(&reference)
                .unwrap_err()
                .code,
            ErrorCode::ProviderAuthentication
        );
        fs::write(&path, b"not-json").unwrap();
        assert_eq!(
            FileCredentialStore::open(&path).unwrap_err().code,
            ErrorCode::MalformedPayload
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn github_copilot_exchanges_github_token_before_chat_completion() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut token_stream, _) = listener.accept().unwrap();
            let token_request = read_request_headers(&mut token_stream).unwrap();
            assert!(token_request.lines().any(|line| {
                line.to_ascii_lowercase()
                    .starts_with("authorization: token ")
            }));
            let token_body =
                format!(r#"{{"token":"copilot-token","endpoints":{{"api":"http://{address}"}}}}"#);
            write_response(&mut token_stream, "application/json", &token_body).unwrap();

            let (mut chat_stream, _) = listener.accept().unwrap();
            let chat_request = read_request_headers(&mut chat_stream)
                .unwrap()
                .to_ascii_lowercase();
            assert!(
                chat_request
                    .lines()
                    .any(|line| line.starts_with("authorization: bearer "))
            );
            assert!(chat_request.contains("editor-version: vscode/1.96.2"));
            let chat_body = r#"{"choices":[{"message":{"content":"copilot response"},"finish_reason":"stop"}]}"#;
            write_response(&mut chat_stream, "application/json", chat_body).unwrap();
        });
        let descriptor = ModelDescriptor {
            id: ModelId::new("gpt-4o"),
            provider: ProviderId::new(GITHUB_COPILOT_PROVIDER_ID),
            display_name: "GitHub Copilot".to_owned(),
            context_window: Some(128_000),
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities::default(),
        };
        let mut provider = GitHubCopilotProvider::with_endpoints(
            format!("http://{address}"),
            format!("http://{address}/token"),
            "github-token",
            descriptor,
        );
        let events = collect(
            &mut provider,
            &ModelRequest {
                model: ModelId::new("gpt-4o"),
                messages: vec![ModelMessage::new(MessageRole::User, "hello")],
                tools: Vec::new(),
                options: Default::default(),
            },
        );
        assert!(events.iter().any(|event| {
            matches!(
                event,
                ModelStreamEvent::TextDelta { text } if text == "copilot response"
            )
        }));
        server.join().unwrap();
    }
}
