use futures_util::StreamExt;

use super::*;

pub struct OpenAiCompatibleProvider {
    pub endpoint: String,
    pub api_key: String,
    pub descriptor: ModelDescriptor,
    pub stream_timeouts: StreamTimeouts,
    /// The Loom session this provider serves, when it was created for one.
    /// Sent as [`OPENCODE_SESSION_HEADER`] so a gateway that keeps upstream
    /// affinity per conversation can follow one Loom session's requests.
    pub session_id: Option<String>,
}

/// The header an OpenAI-compatible gateway reads to keep one conversation on
/// one upstream session. OpenCode Go requires it on every chat request.
pub const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

/// Deadlines for a streamed completion.
///
/// A streamed reply has no total deadline: a reasoning model can think and
/// write for many minutes. Instead the response headers must arrive within
/// `response`, and once the body is streaming some bytes (an event or a
/// `: keep-alive` comment) must arrive at least every `idle`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamTimeouts {
    /// Deadline for the response status and headers.
    pub response: Duration,
    /// Longest silence tolerated between two body chunks of a streamed
    /// reply. A buffered (non-SSE) body, or an error body, must arrive in full
    /// within it.
    pub idle: Duration,
}

impl Default for StreamTimeouts {
    fn default() -> Self {
        Self {
            response: Duration::from_secs(120),
            idle: Duration::from_secs(180),
        }
    }
}

/// How often a wait on the provider re-checks the cancellation token, so an
/// interrupt does not have to wait for the next chunk or a deadline.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Maximum buffered bytes for a single unterminated SSE line before failing
/// the stream instead of growing memory without bound.
const MAX_SSE_LINE_BUFFER_BYTES: usize = 16 * 1024 * 1024;

/// Redacts credential values echoed back in upstream HTTP error bodies (for
/// example `Bearer <token>`, `token <value>`, or `sk-...` / `ghp_...` keys).
pub(crate) fn redact_error_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &input[i..];
        let keyword_len = if rest
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
        {
            Some(7)
        } else if rest
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("token "))
        {
            Some(6)
        } else {
            None
        };
        if let Some(len) = keyword_len {
            out.push_str(&rest[..len]);
            i += len;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                out.push(bytes[i] as char);
                i += 1;
            }
            let start = i;
            while i < bytes.len() && !is_secret_delimiter(bytes[i]) {
                i += 1;
            }
            if i > start {
                out.push_str("[redacted]");
            }
            continue;
        }
        let prefixed_secret = rest.starts_with("sk-")
            || rest.starts_with("ghp_")
            || rest.starts_with("gho_")
            || rest.starts_with("ghu_")
            || rest.starts_with("ghs_");
        if prefixed_secret && (i == 0 || is_secret_delimiter(bytes[i - 1]) || bytes[i - 1] == b':')
        {
            while i < bytes.len() && !is_secret_delimiter(bytes[i]) {
                i += 1;
            }
            out.push_str("[redacted]");
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_secret_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'<' | b'>'
        )
}

impl OpenAiCompatibleProvider {
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<ModelId>,
    ) -> Self {
        let model = model.into();
        Self::with_descriptor(
            endpoint,
            api_key,
            ModelDescriptor {
                id: model,
                provider: ProviderId::new("openai-compatible"),
                display_name: "OpenAI-compatible model".to_owned(),
                context_window: None,
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: ModelCapabilities {
                    streaming: false,
                    tool_calling: true,
                    vision: false,
                    json_mode: true,
                },
            },
        )
    }

    pub fn with_descriptor(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        descriptor: ModelDescriptor,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            descriptor,
            stream_timeouts: StreamTimeouts::default(),
            session_id: None,
        }
    }

    /// Names the Loom session this provider serves. Its id is sent as a header
    /// on every chat request, so the gateway sees a stable conversation id that
    /// outlives a single run of the session.
    #[must_use]
    pub fn with_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Replaces the streaming deadlines (used by tests and slow endpoints).
    #[must_use]
    pub fn with_stream_timeouts(mut self, stream_timeouts: StreamTimeouts) -> Self {
        self.stream_timeouts = stream_timeouts;
        self
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

impl ModelProvider for OpenAiCompatibleProvider {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<()> {
        if request.model != self.descriptor.id {
            return Err(LoomError::invalid_request(format!(
                "request model '{}' does not match provider model '{}'",
                request.model.as_str(),
                self.descriptor.id.as_str()
            )));
        }
        cancel.check()?;
        let mut payload = serde_json::json!({
            "model": request.model.as_str(),
            "messages": messages_json(request),
            "stream": false
        });
        if !request.tools.is_empty() {
            payload["tools"] = serde_json::Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        serde_json::json!({
                            "type": "function",
                            "function": {
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.input_schema
                            }
                        })
                    })
                    .collect(),
            );
        }
        if let Some(temperature) = request.options.temperature {
            payload["temperature"] = serde_json::json!(temperature);
        }
        if let Some(max_output_tokens) = request.options.max_output_tokens {
            payload["max_tokens"] = serde_json::json!(max_output_tokens);
        }
        if !request.options.stop_sequences.is_empty() {
            payload["stop"] = serde_json::json!(request.options.stop_sequences);
        }

        let authorization = if self.api_key.is_empty() {
            String::new()
        } else {
            bearer_header(&self.api_key)
        };
        let session = self
            .session_id
            .as_deref()
            .map(|session| (OPENCODE_SESSION_HEADER, session));
        send_openai_request(
            OpenAiRequest {
                endpoint: &self.endpoint,
                authorization: &authorization,
                headers: session.as_slice(),
                payload,
                provider: self.descriptor.provider.as_str(),
                call_ids: None,
                timeouts: self.stream_timeouts,
            },
            cancel,
            sink,
        )
    }

    fn health_check(&mut self) -> Result<()> {
        let provider = self.descriptor.provider.as_str();
        let headers = if self.api_key.trim().is_empty() {
            Vec::new()
        } else {
            vec![("Authorization", bearer_header(&self.api_key))]
        };
        let (status, _) = run_async(request_json(
            reqwest::Method::GET,
            &health_endpoint(&self.endpoint),
            &headers,
            None,
        ))?;
        if status >= 400 {
            return Err(normalize_provider_error(provider, status));
        }
        Ok(())
    }
}

pub struct OllamaProvider {
    pub inner: OpenAiCompatibleProvider,
}

impl OllamaProvider {
    pub fn new(endpoint: impl Into<String>, model: impl Into<ModelId>) -> Self {
        let model = model.into();
        let descriptor = ModelDescriptor {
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
        Self::with_descriptor(endpoint, descriptor)
    }

    pub fn with_descriptor(endpoint: impl Into<String>, descriptor: ModelDescriptor) -> Self {
        let endpoint = ollama_chat_endpoint(endpoint.into());
        Self {
            inner: OpenAiCompatibleProvider::with_descriptor(endpoint, "", descriptor),
        }
    }

    pub fn endpoint(&self) -> &str {
        self.inner.endpoint()
    }
}

impl ModelProvider for OllamaProvider {
    fn descriptor(&self) -> &ModelDescriptor {
        self.inner.descriptor()
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<()> {
        self.inner.stream(request, cancel, sink)
    }

    fn count_tokens(&self, request: &ModelRequest) -> u64 {
        self.inner.count_tokens(request)
    }

    fn health_check(&mut self) -> Result<()> {
        self.inner.health_check()
    }
}

pub fn openai_request_payload(request: &ModelRequest) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "model": request.model.as_str(),
        "messages": messages_json(request),
        "stream": false
    });
    if !request.tools.is_empty() {
        payload["tools"] = serde_json::Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    serde_json::json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema
                        }
                    })
                })
                .collect(),
        );
    }
    if let Some(temperature) = request.options.temperature {
        payload["temperature"] = serde_json::json!(temperature);
    }
    if let Some(max_output_tokens) = request.options.max_output_tokens {
        payload["max_tokens"] = serde_json::json!(max_output_tokens);
    }
    if !request.options.stop_sequences.is_empty() {
        payload["stop"] = serde_json::json!(request.options.stop_sequences);
    }
    payload
}

pub fn uses_responses_endpoint(model: &str) -> bool {
    model.starts_with("gpt-5") || model.starts_with("gpt-6")
}

pub fn responses_request_payload(request: &ModelRequest) -> serde_json::Value {
    let input = request
        .messages
        .iter()
        .flat_map(|message| {
            if message.role == MessageRole::Tool {
                vec![serde_json::json!({
                    "type": "function_call_output",
                    "call_id": message
                        .tool_call_id
                        .map(|id| id.to_string())
                        .unwrap_or_default(),
                    "output": message.content
                })]
            } else if !message.tool_calls.is_empty() {
                message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        serde_json::json!({
                                "type": "function_call",
                                "call_id": call.id.to_string(),
                                "name": call.name,
                                "arguments": call.arguments.to_string()
                        })
                    })
                    .collect::<Vec<_>>()
            } else {
                let content_type = if message.role == MessageRole::Assistant {
                    "output_text"
                } else {
                    "input_text"
                };
                vec![serde_json::json!({
                    "role": match message.role {
                        MessageRole::System => "system",
                        MessageRole::User => "user",
                        MessageRole::Assistant => "assistant",
                        MessageRole::Tool => unreachable!(),
                    },
                    "content": [{
                        "type": content_type,
                        "text": message.content
                    }]
                })]
            }
        })
        .collect::<Vec<_>>();
    let mut payload = serde_json::json!({
        "model": request.model.as_str(),
        "input": input,
        "stream": false
    });
    if !request.tools.is_empty() {
        payload["tools"] = serde_json::Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    serde_json::json!({
                        "type": "function",
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema
                    })
                })
                .collect(),
        );
    }
    if let Some(max_output_tokens) = request.options.max_output_tokens {
        payload["max_output_tokens"] = serde_json::json!(max_output_tokens);
    }
    payload
}

/// Sends an OpenAI-shaped request and forwards every decoded event to `sink`.
///
/// The request asks for server-sent events. When the endpoint honours that, the
/// body is decoded chunk by chunk and text reaches the sink while the completion
/// is still being produced; the cancellation token is checked between chunks so
/// Parameters for [`send_openai_request`].
pub struct OpenAiRequest<'a> {
    pub endpoint: &'a str,
    pub authorization: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub payload: serde_json::Value,
    pub provider: &'a str,
    pub call_ids: Option<&'a mut BTreeMap<String, ToolCallId>>,
    pub timeouts: StreamTimeouts,
}

/// an interrupt does not have to wait for the completion. When the endpoint
/// answers with a complete JSON document instead (declared by its content type),
/// the document is normalized and emitted in one pass.
pub fn send_openai_request(
    mut request: OpenAiRequest<'_>,
    cancel: &CancellationToken,
    sink: &mut dyn ModelStreamSink,
) -> Result<()> {
    let responses_api = request.provider.contains("responses");
    request.payload["stream"] = serde_json::Value::Bool(true);
    if !responses_api {
        request.payload["stream_options"] = serde_json::json!({"include_usage": true});
    }
    run_async(send_openai_request_async(
        request,
        responses_api,
        cancel,
        sink,
    ))
}

async fn send_openai_request_async(
    request: OpenAiRequest<'_>,
    responses_api: bool,
    cancel: &CancellationToken,
    sink: &mut dyn ModelStreamSink,
) -> Result<()> {
    let OpenAiRequest {
        endpoint,
        authorization,
        headers,
        payload,
        provider,
        call_ids,
        timeouts,
    } = request;
    let client = shared_http_client()?;
    // No `.timeout(..)` here: reqwest's request timeout covers the whole body,
    // so it cut off every reply that streamed longer than its deadline. The
    // header and idle deadlines below bound a stalled stream instead.
    let mut request = client
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .json(&payload);
    if !authorization.is_empty() {
        request = request.header("Authorization", authorization);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    cancel.check()?;
    let response = match wait_cancellable(request.send(), timeouts.response, cancel).await? {
        Some(response) => response.map_err(|error| transport_error(provider, &error))?,
        None => {
            return Err(normalize_transport_error(
                provider,
                &format!(
                    "no response headers within {}s",
                    timeouts.response.as_secs_f64()
                ),
            ));
        }
    };
    let status = response.status();
    if !status.is_success() {
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned);
        let detail = wait_cancellable(response.text(), timeouts.idle, cancel)
            .await?
            .and_then(std::result::Result::ok)
            .unwrap_or_default();
        let detail = redact_error_secrets(&detail)
            .chars()
            .take(512)
            .collect::<String>();
        // Keep the status-derived code and retryability — a 429 is
        // `ProviderRateLimited` and a 5xx is `ProviderUnavailable` — even when
        // the provider sends an explanation body, and append the redacted
        // detail and retry hint for diagnostics.
        let mut error = normalize_provider_error(provider, status.as_u16());
        if let Some(retry_after) = retry_after {
            error = error.with_retry_after(parse_retry_after(&retry_after));
            error.message = format!("{}; retry after {retry_after}", error.message);
        }
        if !detail.trim().is_empty() {
            error.message = format!("{}: {detail}", error.message);
        }
        return Err(error);
    }
    let event_stream = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
    let mut own_call_ids = BTreeMap::new();
    let call_ids = call_ids.unwrap_or(&mut own_call_ids);
    if !event_stream {
        let Some(body) = wait_cancellable(response.json(), timeouts.idle, cancel).await? else {
            return Err(normalize_transport_error(
                provider,
                &format!(
                    "the response body did not arrive within {}s",
                    timeouts.idle.as_secs_f64()
                ),
            ));
        };
        let body: serde_json::Value = body.map_err(|error| {
            LoomError::new(
                ErrorCode::ProviderInvalidResponse,
                format!("{provider} returned a response that was not valid JSON: {error}"),
                false,
            )
        })?;
        let events = if responses_api {
            normalize_responses_response(&body, call_ids)?
        } else {
            normalize_openai_response(&body)?
        };
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        return Ok(());
    }
    let mut decoder = if responses_api {
        StreamDecoder::responses(provider.to_owned())
    } else {
        StreamDecoder::chat_completions(provider.to_owned())
    };
    let mut stream = std::pin::pin!(response.bytes_stream());
    // Buffer raw bytes until `\n` (`0x0A`, which never appears inside a
    // multi-byte UTF-8 sequence) so UTF-8 code points split across TCP chunks
    // are decoded intact rather than corrupted into replacement characters.
    let mut buffer: Vec<u8> = Vec::new();
    'outer: loop {
        let Some(chunk) = wait_cancellable(stream.next(), timeouts.idle, cancel).await? else {
            return Err(normalize_transport_error(
                provider,
                &format!(
                    "the stream sent no data for {}s",
                    timeouts.idle.as_secs_f64()
                ),
            ));
        };
        let Some(chunk) = chunk else {
            break;
        };
        cancel.check()?;
        let chunk = chunk.map_err(|error| transport_error(provider, &error))?;
        if buffer.len().saturating_add(chunk.len()) > MAX_SSE_LINE_BUFFER_BYTES {
            return Err(LoomError::new(
                ErrorCode::ProviderInvalidResponse,
                format!(
                    "{provider} sent an SSE event line exceeding {} bytes",
                    MAX_SSE_LINE_BUFFER_BYTES
                ),
                false,
            ));
        }
        buffer.extend_from_slice(&chunk);
        while let Some(index) = buffer.iter().position(|&byte| byte == b'\n') {
            let line_bytes = buffer.drain(..=index).collect::<Vec<u8>>();
            let line = String::from_utf8_lossy(&line_bytes[..index])
                .trim_end_matches('\r')
                .to_owned();
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload.is_empty() {
                continue;
            }
            if payload == "[DONE]" {
                break 'outer;
            }
            let chunk: serde_json::Value = serde_json::from_str(payload).map_err(|error| {
                LoomError::new(
                    ErrorCode::ProviderInvalidResponse,
                    format!("{provider} sent an event that was not valid JSON: {error}"),
                    false,
                )
            })?;
            if decoder.accept(&chunk, call_ids, sink)? == StreamFlow::Stop {
                return Ok(());
            }
        }
    }
    decoder.finish(sink)
}

/// Awaits `future` for at most `limit`, re-checking `cancel` every
/// [`CANCEL_POLL_INTERVAL`]. Returns `Ok(None)` when the deadline passes.
async fn wait_cancellable<F: std::future::Future>(
    future: F,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<Option<F::Output>> {
    let mut future = std::pin::pin!(future);
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        cancel.check()?;
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        let slice = (deadline - now).min(CANCEL_POLL_INTERVAL);
        if let Ok(output) = tokio::time::timeout(slice, future.as_mut()).await {
            return Ok(Some(output));
        }
    }
}

/// Incremental decoder for the two OpenAI-shaped event streams Loom speaks.
pub struct StreamDecoder {
    pub provider: String,
    pub responses_api: bool,
    pub tool_calls: BTreeMap<u64, PartialToolCall>,
    pub usage: Option<TokenUsage>,
    pub finish_reason: Option<FinishReason>,
    pub completed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PartialToolCall {
    pub name: String,
    pub arguments: String,
}

impl StreamDecoder {
    pub fn chat_completions(provider: String) -> Self {
        Self {
            provider,
            responses_api: false,
            tool_calls: BTreeMap::new(),
            usage: None,
            finish_reason: None,
            completed: false,
        }
    }

    pub fn responses(provider: String) -> Self {
        Self {
            provider,
            responses_api: true,
            tool_calls: BTreeMap::new(),
            usage: None,
            finish_reason: None,
            completed: false,
        }
    }

    pub fn accept(
        &mut self,
        chunk: &serde_json::Value,
        call_ids: &mut BTreeMap<String, ToolCallId>,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<StreamFlow> {
        if self.responses_api {
            self.accept_responses_event(chunk, call_ids, sink)
        } else {
            self.accept_chat_chunk(chunk, sink)
        }
    }

    pub fn accept_chat_chunk(
        &mut self,
        chunk: &serde_json::Value,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<StreamFlow> {
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = Some(openai_usage(usage));
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(serde_json::Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(StreamFlow::Continue);
        };
        if let Some(reason) = choice
            .get("finish_reason")
            .and_then(serde_json::Value::as_str)
        {
            self.finish_reason = Some(finish_reason_from_str(reason));
        }
        let Some(delta) = choice.get("delta") else {
            return Ok(StreamFlow::Continue);
        };
        if let Some(fragments) = delta
            .get("tool_calls")
            .and_then(serde_json::Value::as_array)
        {
            for fragment in fragments {
                let index = fragment
                    .get("index")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default();
                let entry = self.tool_calls.entry(index).or_default();
                if let Some(function) = fragment.get("function") {
                    if let Some(name) = function.get("name").and_then(serde_json::Value::as_str) {
                        entry.name.push_str(name);
                    }
                    if let Some(arguments) = function
                        .get("arguments")
                        .and_then(serde_json::Value::as_str)
                    {
                        entry.arguments.push_str(arguments);
                    }
                }
            }
        }
        // A reasoning field must be preserved even when empty: DeepSeek rejects a
        // request whose assistant turn omitted the `reasoning_content` it
        // returned, and it sometimes returns it as an empty string.
        if let Some(text) = delta
            .get("reasoning_content")
            .and_then(serde_json::Value::as_str)
        {
            return sink.emit(ModelStreamEvent::ReasoningDelta {
                text: text.to_owned(),
            });
        }
        if let Some(text) = delta.get("reasoning").and_then(serde_json::Value::as_str) {
            return sink.emit(ModelStreamEvent::ReasoningDelta {
                text: text.to_owned(),
            });
        }
        if let Some(text) = delta.get("content").and_then(serde_json::Value::as_str)
            && !text.is_empty()
        {
            return sink.emit(ModelStreamEvent::TextDelta {
                text: text.to_owned(),
            });
        }
        Ok(StreamFlow::Continue)
    }

    pub fn accept_responses_event(
        &mut self,
        chunk: &serde_json::Value,
        call_ids: &mut BTreeMap<String, ToolCallId>,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<StreamFlow> {
        match chunk.get("type").and_then(serde_json::Value::as_str) {
            Some("response.output_text.delta") => {
                let text = chunk
                    .get("delta")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if !text.is_empty() {
                    return sink.emit(ModelStreamEvent::TextDelta {
                        text: text.to_owned(),
                    });
                }
                Ok(StreamFlow::Continue)
            }
            Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
                let text = chunk
                    .get("delta")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if !text.is_empty() {
                    return sink.emit(ModelStreamEvent::ReasoningDelta {
                        text: text.to_owned(),
                    });
                }
                Ok(StreamFlow::Continue)
            }
            Some("response.output_item.done") => {
                let Some(item) = chunk.get("item") else {
                    return Ok(StreamFlow::Continue);
                };
                if item.get("type").and_then(serde_json::Value::as_str) != Some("function_call") {
                    return Ok(StreamFlow::Continue);
                }
                let event = responses_function_call(item, call_ids)?;
                sink.emit(event)
            }
            Some("response.completed" | "response.incomplete" | "response.failed") => {
                let response = chunk.get("response");
                if let Some(usage) = response
                    .and_then(|response| response.get("usage"))
                    .filter(|usage| !usage.is_null())
                {
                    self.usage = Some(responses_usage(usage));
                }
                let status = response
                    .and_then(|response| response.get("status"))
                    .and_then(serde_json::Value::as_str);
                self.finish_reason = Some(match status {
                    Some("completed") => FinishReason::Stop,
                    Some("incomplete") => {
                        let reason = response
                            .and_then(|response| response.get("incomplete_details"))
                            .and_then(|details| details.get("reason"))
                            .and_then(serde_json::Value::as_str);
                        log::error!(
                            "{} response incomplete: status={status:?}, reason={reason:?}",
                            self.provider
                        );
                        FinishReason::ErrorWithMessage {
                            message: reason.map_or_else(
                                || format!("{} response was incomplete", self.provider),
                                |reason| {
                                    format!("{} response was incomplete: {reason}", self.provider)
                                },
                            ),
                        }
                    }
                    _ => {
                        let error = response.and_then(|response| response.get("error"));
                        log::error!(
                            "{} response failed: status={status:?}, error={}",
                            self.provider,
                            error.map_or_else(
                                || "<missing>".to_owned(),
                                serde_json::Value::to_string
                            )
                        );
                        let message = error
                            .and_then(|error| error.get("message"))
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                format!("{} request failed without further details", self.provider)
                            });
                        FinishReason::ErrorWithMessage {
                            message: format!("{} request failed: {message}", self.provider),
                        }
                    }
                });
                self.completed = true;
                Ok(StreamFlow::Continue)
            }
            Some("error") => Err(LoomError::new(
                ErrorCode::ProviderInvalidResponse,
                format!(
                    "{} reported a stream error: {}",
                    self.provider,
                    chunk
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("no detail")
                ),
                false,
            )),
            _ => Ok(StreamFlow::Continue),
        }
    }

    /// Emits the events that are only known once the stream ends.
    pub fn finish(self, sink: &mut dyn ModelStreamSink) -> Result<()> {
        let mut saw_tool_call = false;
        for (_, partial) in self.tool_calls {
            if partial.name.trim().is_empty() {
                return Err(LoomError::new(
                    ErrorCode::ProviderInvalidResponse,
                    format!("{} streamed a tool call without a name", self.provider),
                    false,
                ));
            }
            let arguments = decode_tool_arguments(&partial.name, &partial.arguments);
            saw_tool_call = true;
            let flow = match arguments {
                Ok(arguments) => sink.emit(ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: ToolCallId::new(),
                        name: partial.name,
                        arguments,
                    },
                })?,
                Err(reason) => {
                    log::warn!(
                        "{} streamed a tool call whose arguments could not be decoded: {reason}",
                        self.provider
                    );
                    sink.emit(ModelStreamEvent::InvalidToolCall {
                        name: partial.name,
                        reason,
                    })?
                }
            };
            if flow == StreamFlow::Stop {
                return Ok(());
            }
        }
        if let Some(usage) = self.usage
            && sink.emit(ModelStreamEvent::Usage { usage })? == StreamFlow::Stop
        {
            return Ok(());
        }
        let reason = self.finish_reason.unwrap_or(if saw_tool_call {
            FinishReason::ToolCall
        } else {
            FinishReason::Stop
        });
        sink.emit(ModelStreamEvent::Completed { reason })?;
        Ok(())
    }
}

pub fn finish_reason_from_str(reason: &str) -> FinishReason {
    match reason {
        "stop" => FinishReason::Stop,
        "tool_calls" | "function_call" => FinishReason::ToolCall,
        "length" => FinishReason::Length,
        "cancelled" => FinishReason::Cancelled,
        _ => FinishReason::Error,
    }
}

pub fn openai_usage(usage: &serde_json::Value) -> TokenUsage {
    TokenUsage {
        input_tokens: usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
        output_tokens: usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
        cached_input_tokens: usage
            .get("prompt_tokens_details")
            .and_then(|details| details.get("cached_tokens"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
    }
}

pub fn responses_usage(usage: &serde_json::Value) -> TokenUsage {
    TokenUsage {
        input_tokens: usage
            .get("input_tokens")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
        output_tokens: usage
            .get("output_tokens")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
        cached_input_tokens: usage
            .get("input_tokens_details")
            .and_then(|details| details.get("cached_tokens"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
    }
}

/// Turns one Copilot Responses function call item into the event that reports
/// it.
///
/// A call without a name is a malformed envelope and stays an error. Arguments
/// that cannot be decoded are reported as `ModelStreamEvent::InvalidToolCall`
/// so the completion continues and the runtime can ask the model to resend the
/// call.
pub fn responses_function_call(
    item: &serde_json::Value,
    call_ids: &mut BTreeMap<String, ToolCallId>,
) -> Result<ModelStreamEvent> {
    let name = item
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            LoomError::new(
                ErrorCode::ProviderInvalidResponse,
                "Copilot Responses function call did not contain a name",
                false,
            )
        })?;
    let raw = item
        .get("arguments")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let arguments = match decode_tool_arguments(name, raw) {
        Ok(arguments) => arguments,
        Err(reason) => {
            log::warn!("Copilot Responses tool call '{name}' could not be decoded: {reason}");
            return Ok(ModelStreamEvent::InvalidToolCall {
                name: name.to_owned(),
                reason,
            });
        }
    };
    let remote_call_id = item
        .get("call_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let id = *call_ids.entry(remote_call_id).or_default();
    Ok(ModelStreamEvent::ToolCallDelta {
        call: ToolCall {
            id,
            name: name.to_owned(),
            arguments,
        },
    })
}

pub fn normalize_responses_response(
    body: &serde_json::Value,
    call_ids: &mut BTreeMap<String, ToolCallId>,
) -> Result<Vec<ModelStreamEvent>> {
    let mut events = Vec::new();
    if let Some(output) = body.get("output").and_then(serde_json::Value::as_array) {
        for item in output {
            match item.get("type").and_then(serde_json::Value::as_str) {
                Some("message") => {
                    if let Some(content) = item.get("content").and_then(serde_json::Value::as_array)
                    {
                        for part in content {
                            if let Some(text) = part.get("text").and_then(serde_json::Value::as_str)
                            {
                                events.push(ModelStreamEvent::TextDelta {
                                    text: text.to_owned(),
                                });
                            }
                        }
                    }
                }
                Some("function_call") => {
                    // The same decoder is used for the streamed and the buffered
                    // form of a Responses body, so an undecodable call is
                    // reported identically in both.
                    events.push(responses_function_call(item, call_ids)?);
                }
                _ => {}
            }
        }
    }
    if let Some(usage) = body.get("usage") {
        events.push(ModelStreamEvent::Usage {
            usage: TokenUsage {
                input_tokens: usage
                    .get("input_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default(),
                output_tokens: usage
                    .get("output_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default(),
                cached_input_tokens: usage
                    .get("input_tokens_details")
                    .and_then(|details| details.get("cached_tokens"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default(),
            },
        });
    }
    events.push(ModelStreamEvent::Completed {
        reason: if body.get("status").and_then(serde_json::Value::as_str) == Some("completed") {
            FinishReason::Stop
        } else {
            FinishReason::Error
        },
    });
    Ok(events)
}

#[cfg(test)]
mod batch_a_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn redact_error_secrets_masks_bearer_tokens_and_api_keys() {
        let input = "upstream rejected Authorization: Bearer sk-live-secret12345 and token ghp_abcdef987654 (raw sk-proj-xyz)";
        let redacted = redact_error_secrets(input);
        assert!(!redacted.contains("sk-live-secret12345"), "{redacted}");
        assert!(!redacted.contains("ghp_abcdef987654"), "{redacted}");
        assert!(!redacted.contains("sk-proj-xyz"), "{redacted}");
        assert!(redacted.contains("Bearer [redacted]"), "{redacted}");
        assert!(redacted.contains("token [redacted]"), "{redacted}");
    }

    #[test]
    fn openai_health_check_sends_authorization_bearer_header() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let read = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..read]).to_ascii_lowercase();
            let status = if req.contains("authorization: bearer secret-test-key") {
                "200 OK"
            } else {
                "401 Unauthorized"
            };
            let body = r#"{"data":[]}"#;
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let mut provider = OpenAiCompatibleProvider::new(
            format!("http://{addr}/v1/chat/completions"),
            "secret-test-key",
            ModelId::new("gpt-4.1"),
        );
        provider
            .health_check()
            .expect("health check must include Bearer auth header");
        server.join().unwrap();
    }

    #[test]
    fn sse_stream_preserves_multibyte_utf8_split_across_tcp_chunks() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            // Rocket emoji 🚀 is 4 UTF-8 bytes: F0 9F 9A 80. Split it across two chunks!
            let full_line = "data: {\"choices\":[{\"delta\":{\"content\":\"hi 🚀 ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let full_bytes = full_line.as_bytes();
            let split_at = full_bytes
                .windows(4)
                .position(|w| w == "🚀".as_bytes())
                .unwrap()
                + 2;
            let write_chunk = |s: &mut std::net::TcpStream, data: &[u8]| {
                s.write_all(format!("{:x}\r\n", data.len()).as_bytes())
                    .unwrap();
                s.write_all(data).unwrap();
                s.write_all(b"\r\n").unwrap();
                s.flush().unwrap();
            };
            write_chunk(&mut stream, &full_bytes[..split_at]);
            std::thread::sleep(Duration::from_millis(20));
            write_chunk(&mut stream, &full_bytes[split_at..]);
            stream.write_all(b"0\r\n\r\n").unwrap();
            stream.flush().unwrap();
        });

        struct CollectSink(String);
        impl ModelStreamSink for CollectSink {
            fn emit(&mut self, event: ModelStreamEvent) -> Result<StreamFlow> {
                if let ModelStreamEvent::TextDelta { text } = event {
                    self.0.push_str(&text);
                }
                Ok(StreamFlow::Continue)
            }
        }

        let mut provider = OpenAiCompatibleProvider::new(
            format!("http://{addr}/v1/chat/completions"),
            "test-key",
            ModelId::new("gpt-4.1"),
        );
        let request = ModelRequest {
            model: ModelId::new("gpt-4.1"),
            messages: vec![ModelMessage::new(MessageRole::User, "hello")],
            tools: Vec::new(),
            options: Default::default(),
        };
        let mut sink = CollectSink(String::new());
        provider
            .stream(&request, &CancellationToken::new(), &mut sink)
            .unwrap();
        assert_eq!(sink.0, "hi 🚀 ok");
        server.join().unwrap();
    }
}
