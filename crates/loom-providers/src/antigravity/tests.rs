use super::*;

fn descriptor(model: &str) -> ModelDescriptor {
    antigravity_descriptor(&format!("{MODEL_PREFIX}{model}"), "Antigravity")
}

fn message(role: MessageRole, text: &str) -> ModelMessage {
    ModelMessage::new(role, text)
}

fn request(messages: Vec<ModelMessage>) -> ModelRequest {
    ModelRequest {
        model: ModelId::new(ANTIGRAVITY_DEFAULT_MODEL),
        messages,
        tools: Vec::new(),
        options: Default::default(),
    }
}

#[test]
fn the_model_id_names_the_agy_model() {
    assert_eq!(model_of("antigravity:default"), None);
    assert_eq!(
        model_of("antigravity:gemini-pro").as_deref(),
        Some("gemini-pro")
    );
    assert_eq!(model_of("claude-code:opus"), None);
}

#[test]
fn the_catalog_puts_the_default_first() {
    let models = catalog(&[AcpModelCatalogEntry {
        id: "gemini-pro".to_owned(),
        display_name: "Gemini Pro".to_owned(),
        description: None,
    }]);
    let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["antigravity:default", "antigravity:gemini-pro"]);
    assert_eq!(models[1].display_name, "Antigravity · Gemini Pro");
    assert!(!models[1].capabilities.tool_calling);
}

#[test]
fn a_failed_turn_says_whether_the_plan_or_the_sign_in_is_to_blame() {
    assert_eq!(
        turn_error("RESOURCE_EXHAUSTED: quota exceeded").code,
        ErrorCode::ProviderRateLimited
    );
    assert_eq!(
        turn_error("Authentication required").code,
        ErrorCode::ProviderAuthentication
    );
    assert!(
        turn_error("Authentication required")
            .message
            .contains("agy acp --login")
    );
    let other = turn_error("boom");
    assert_eq!(other.code, ErrorCode::ProviderUnavailable);
    assert_eq!(other.message, "Antigravity failed: boom");
}

#[test]
fn usage_keeps_the_largest_running_total() {
    let mut usage = TokenUsage::default();
    add_usage(
        &mut usage,
        &AcpUsageUpdate {
            input_tokens: Some(10),
            output_tokens: Some(4),
            cached_input_tokens: None,
            ..AcpUsageUpdate::default()
        },
    );
    add_usage(
        &mut usage,
        &AcpUsageUpdate {
            input_tokens: Some(8),
            output_tokens: Some(6),
            cached_input_tokens: Some(2),
            ..AcpUsageUpdate::default()
        },
    );
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.cached_input_tokens
        ),
        (10, 6, 2)
    );
}

#[test]
fn a_fresh_conversation_with_history_gets_a_labelled_recap() {
    let mut provider = AntigravityProvider::new(descriptor("default"), "agy");
    let prompt = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        message(MessageRole::User, "three"),
    ]));
    assert!(prompt.contains("[User] one"), "{prompt}");
    assert!(prompt.contains("[Assistant] two"), "{prompt}");
    assert!(prompt.ends_with("\n\nthree"), "{prompt}");
}

#[test]
fn a_continued_conversation_sends_only_what_agy_has_not_seen() {
    let mut provider = AntigravityProvider::new(descriptor("default"), "agy");
    provider.acp_session = Some("s-1".to_owned());
    provider.delivered = 2;
    let prompt = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        message(MessageRole::User, "three"),
    ]));
    assert_eq!(prompt, "three");
}

#[test]
fn a_parked_call_names_the_conversation_to_load() {
    let mut provider = AntigravityProvider::new(descriptor("default"), "agy");
    let mut parked = message(MessageRole::Assistant, "");
    parked.tool_calls = vec![ToolCall {
        id: ToolCallId::new(),
        name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
        arguments: serde_json::json!({"tool": "execute", "input": {}, ACP_SESSION_ARGUMENT: "s-7"}),
    }];
    provider.restore_parked_session(&[message(MessageRole::User, "go"), parked]);
    assert_eq!(provider.acp_session.as_deref(), Some("s-7"));
    assert_eq!(provider.delivered, 2);
}

#[test]
fn a_provider_without_a_workspace_refuses_to_stream() {
    let mut provider = AntigravityProvider::new(descriptor("default"), "agy");
    let error = provider
        .stream(
            &request(vec![message(MessageRole::User, "hi")]),
            &CancellationToken::default(),
            &mut loom_model::CollectingSink::default(),
        )
        .unwrap_err();
    assert!(error.message.contains("working directory"), "{error:?}");
}

#[test]
fn a_missing_binary_is_reported_by_the_health_check() {
    let mut provider = AntigravityProvider::new(descriptor("default"), "/nonexistent/agy");
    assert_eq!(
        provider.health_check().unwrap_err().code,
        ErrorCode::ProviderUnavailable
    );
}

/// A stand-in `agy acp` written in Python that records what it is sent.
#[cfg(unix)]
fn fake_agy(dir: &Path, scenario: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir).unwrap();
    let record = dir.join("record.jsonl");
    let script = dir.join("agy");
    let body = format!(
        r#"#!/usr/bin/env python3
import json, sys
SCEN = "{scenario}"
REC = "{record}"
def out(m):
    sys.stdout.write(json.dumps(m) + "\n"); sys.stdout.flush()
def rec(m):
    with open(REC, "a") as f: f.write(json.dumps(m) + "\n")
if sys.argv[1:] == ["--version"]:
    sys.stdout.write("1.6.1\n")
    sys.exit(0)
if sys.argv[1:] == ["probe"]:
    sys.exit(0)
if sys.argv[1:] == ["usage"]:
    if SCEN == "unsigned-health":
        sys.stderr.write("Not logged in. Please run `agy login`.\n")
        sys.exit(1)
    if SCEN == "rich":
        sys.stdout.write("Gemini Models\tWeekly Limit Remaining\t76%\t2026-12-27T20:58:56Z\nGemini Models\tFive Hour Limit Remaining\t81%\t2026-12-21T12:34:25Z\n")
        sys.exit(0)
    sys.exit(1)
if sys.argv[1:] == ["models"]:
    if SCEN == "models-cli":
        sys.stdout.write("Fetching available models...\ngemini-cli-pro\tGemini CLI Pro\ngemini-cli-flash\tGemini CLI Flash\n")
        sys.exit(0)
    sys.exit(1)
rec({{"spawn": sys.argv[1:]}})
for line in sys.stdin:
    m = json.loads(line); rec(m)
    meth, i = m.get("method"), m.get("id")
    if meth == "initialize":
        if SCEN == "resume-only":
            caps = {{"loadSession": False, "sessionCapabilities": {{"resume": {{}}}}}}
        elif SCEN == "mcp-http":
            caps = {{"loadSession": True, "mcpCapabilities": {{"http": True}}}}
        else:
            caps = {{"loadSession": True}}
        out({{"jsonrpc": "2.0", "id": i, "result": {{"protocolVersion": 1, "agentCapabilities": caps, "authMethods": [{{"id": "oauth-personal", "name": "Google"}}]}}}})
    elif meth == "authenticate":
        out({{"jsonrpc": "2.0", "id": i, "error": {{"code": -32603, "message": "No browser is available here"}}}})
    elif meth in ("session/new", "session/load", "session/resume"):
        if SCEN == "noload" and meth == "session/load":
            out({{"jsonrpc": "2.0", "id": i, "error": {{"code": -32002, "message": "conversation not found"}}}})
            continue
        if SCEN == "unsigned":
            out({{"jsonrpc": "2.0", "id": i, "error": {{"code": -32000, "message": "Authentication required"}}}})
            continue
        out({{"jsonrpc": "2.0", "id": i, "result": {{"sessionId": m["params"].get("sessionId", "s-1"), "models": {{"currentModelId": "gemini-pro", "availableModels": [{{"modelId": "gemini-pro", "name": "Gemini Pro"}}, {{"modelId": "gemini-flash", "name": "Gemini Flash"}}]}}}}}})
    elif meth == "session/set_model":
        out({{"jsonrpc": "2.0", "id": i, "result": {{}}}})
    elif meth == "session/prompt":
        sid = m["params"]["sessionId"]; text = m["params"]["prompt"][0]["text"]
        def upd(u):
            out({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": u}}}})
        if SCEN == "quota":
            out({{"jsonrpc": "2.0", "id": i, "error": {{"code": -32000, "message": "RESOURCE_EXHAUSTED: quota exceeded"}}}})
            continue
        if SCEN == "between-turns-perm" and text == "first":
            upd({{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "first done"}}}})
            out({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn"}}}})
            call = {{"toolCallId": "bg1", "title": "Run bg cmd", "kind": "execute", "rawInput": {{"command": "echo bg"}}}}
            out({{"jsonrpc": "2.0", "id": "p-bg", "method": "session/request_permission", "params": {{"sessionId": sid, "toolCall": call, "options": [{{"optionId": "allow", "name": "Allow", "kind": "allow_once"}}, {{"optionId": "reject", "name": "Reject", "kind": "reject_once"}}]}}}})
            answer = json.loads(sys.stdin.readline()); rec(answer)
            chosen = answer["result"]["outcome"].get("optionId", "cancelled")
            upd({{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "bg " + chosen}}}})
            out({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn"}}}})
            continue
        if "approve-me" in text:
            call = {{"toolCallId": "t1", "title": "Run rm x", "kind": "execute", "rawInput": {{"command": "rm x"}}}}
            upd(dict(call, sessionUpdate="tool_call", status="pending"))
            out({{"jsonrpc": "2.0", "id": "p1", "method": "session/request_permission", "params": {{"sessionId": sid, "toolCall": call, "options": [{{"optionId": "allow", "name": "Allow", "kind": "allow_once"}}, {{"optionId": "reject", "name": "Reject", "kind": "reject_once"}}]}}}})
            answer = json.loads(sys.stdin.readline()); rec(answer)
            chosen = answer["result"]["outcome"].get("optionId", "cancelled")
            upd({{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "chose " + chosen}}}})
            out({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn"}}}})
            continue
        if SCEN == "rich":
            upd({{"sessionUpdate": "plan", "entries": [{{"content": "Inspect code", "status": "completed"}}, {{"content": "Write tests", "status": "in_progress"}}]}})
            upd({{"sessionUpdate": "tool_call", "toolCallId": "t-loc", "title": "Edit file", "kind": "edit", "rawInput": {{}}, "locations": [{{"path": "src/main.rs"}}, {{"path": "src/lib.rs"}}]}})
            upd({{"sessionUpdate": "tool_call_update", "toolCallId": "t-loc", "status": "completed", "rawOutput": "updated 2 lines"}})
            upd({{"sessionUpdate": "usage_update", "used": 12000, "size": 200000, "cost": {{"amount": 0.015}}}})
            upd({{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "rich done"}}}})
            out({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn", "usage": {{"inputTokens": 100, "outputTokens": 50}}}}}})
            continue
        upd({{"sessionUpdate": "agent_thought_chunk", "content": {{"type": "text", "text": "hm"}}}})
        upd({{"sessionUpdate": "tool_call", "toolCallId": "t0", "title": "Read README", "kind": "read", "rawInput": {{}}}})
        upd({{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "echo: " + text}}}})
        out({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn", "usage": {{"inputTokens": 3, "outputTokens": 5, "cachedReadTokens": 7}}}}}})
"#,
        record = record.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Another test thread that forks while this one holds the file open for
    // writing keeps it open until it execs, and running the script meanwhile
    // fails with "text file busy". Wait until it runs.
    for _ in 0..100 {
        match std::process::Command::new(&script)
            .arg("probe")
            .stdin(std::process::Stdio::null())
            .status()
        {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break,
        }
    }
    script
}

#[cfg(unix)]
fn recorded(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("record.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(unix)]
fn text_of(sink: &loom_model::CollectingSink) -> String {
    sink.events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[cfg(unix)]
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("loom-agy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The first prompt `agy` was sent, and the conversations the sink was told.
#[cfg(unix)]
fn first_prompt_and_sessions(
    dir: &Path,
    sink: &loom_model::CollectingSink,
) -> (String, Vec<String>) {
    let prompt = recorded(dir)
        .iter()
        .find(|entry| entry["method"] == "session/prompt")
        .and_then(|entry| {
            entry["params"]["prompt"][0]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .unwrap();
    let sessions = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::ProviderSession { id } => Some(id.clone()),
            _ => None,
        })
        .collect();
    (prompt, sessions)
}

/// As after a worker restart: the last reply recorded its conversation, so a
/// new process loads it and is sent only the new message.
#[cfg(unix)]
#[test]
fn a_fresh_provider_loads_the_conversation_its_last_reply_recorded() {
    let dir = temp_dir("tagged");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    let mut reply = message(MessageRole::Assistant, "listed");
    reply.provider_session = Some("antigravity:s-old".to_owned());
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![
                message(MessageRole::User, "list"),
                reply,
                message(MessageRole::User, "next"),
            ]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert!(
        recorded(&dir)
            .iter()
            .any(|entry| entry["method"] == "session/load"
                && entry["params"]["sessionId"] == "s-old")
    );
    let (prompt, sessions) = first_prompt_and_sessions(&dir, &sink);
    assert_eq!(prompt, "next");
    assert_eq!(sessions, vec!["antigravity:s-old".to_owned()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A conversation `agy` can no longer load is replaced by a new one, which
/// is given the recap instead of only the newest message.
#[cfg(unix)]
#[test]
fn a_conversation_agy_cannot_load_is_replaced_and_given_the_recap() {
    let dir = temp_dir("noload");
    let script = fake_agy(&dir, "noload");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    let mut reply = message(MessageRole::Assistant, "listed");
    reply.provider_session = Some("antigravity:s-gone".to_owned());
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![
                message(MessageRole::User, "list"),
                reply,
                message(MessageRole::User, "next"),
            ]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let (prompt, sessions) = first_prompt_and_sessions(&dir, &sink);
    assert!(prompt.contains("[User] list"), "{prompt}");
    assert!(prompt.ends_with("next"), "{prompt}");
    assert_eq!(sessions, vec!["antigravity:s-1".to_owned()]);
    assert_eq!(provider.acp_session.as_deref(), Some("s-1"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// One test plays a whole conversation on one fake: two turns on the kept
/// process, then a call that waits for approval and is answered in place.
#[cfg(unix)]
#[test]
fn turns_stream_reuse_the_process_and_answer_approvals_in_place() {
    let dir = temp_dir("turns");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("gemini-flash"), &script);
    provider.bind_workspace(&dir);

    let mut transcript = vec![message(MessageRole::User, "hello")];
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(transcript.clone()),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(text_of(&sink), "echo: hello");
    let reasoning: String = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::ReasoningDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(reasoning.contains("hm"), "{reasoning}");
    assert!(reasoning.contains("→ Read README"), "{reasoning}");
    assert!(sink.events.iter().any(|event| matches!(
        event,
        ModelStreamEvent::Usage { usage }
            if usage.input_tokens == 3 && usage.output_tokens == 5 && usage.cached_input_tokens == 7
    )));

    // The next run's provider is new, as the runtime builds one per run.
    transcript.push(message(MessageRole::Assistant, "echo: hello"));
    transcript.push(message(MessageRole::User, "again"));
    let mut provider = AntigravityProvider::new(descriptor("gemini-flash"), &script);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(transcript.clone()),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(text_of(&sink), "echo: again");

    // A call that needs approval ends the turn with a permission call.
    transcript.push(message(MessageRole::Assistant, "echo: again"));
    transcript.push(message(MessageRole::User, "approve-me"));
    let mut provider = AntigravityProvider::new(descriptor("gemini-flash"), &script);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(transcript.clone()),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let call = sink
        .events
        .iter()
        .find_map(|event| match event {
            ModelStreamEvent::ToolCallDelta { call } => Some(call.clone()),
            _ => None,
        })
        .expect("a permission call");
    assert_eq!(call.name, CLAUDE_CODE_PERMISSION_TOOL);
    assert_eq!(call.arguments["tool"], "execute");
    assert_eq!(call.arguments["input"]["command"], "rm x");
    assert_eq!(call.arguments[ACP_SESSION_ARGUMENT], "s-1");

    // The person approves; the kept process gets the allow option in place.
    let mut parked = message(MessageRole::Assistant, "");
    parked.tool_calls = vec![call.clone()];
    transcript.push(parked);
    let mut decision = message(
        MessageRole::Tool,
        loom_model::CLAUDE_CODE_PERMISSION_APPROVED,
    );
    decision.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    decision.tool_call_id = Some(call.id);
    transcript.push(decision);
    let mut provider = AntigravityProvider::new(descriptor("gemini-flash"), &script);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(transcript.clone()),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(text_of(&sink), "chose allow");

    let record = recorded(&dir);
    let spawns: Vec<_> = record
        .iter()
        .filter(|entry| entry.get("spawn").is_some())
        .collect();
    assert_eq!(spawns.len(), 1, "one process serves every turn: {record:?}");
    assert_eq!(spawns[0]["spawn"], serde_json::json!(["acp"]));
    let prompts: Vec<_> = record
        .iter()
        .filter(|entry| entry["method"] == "session/prompt")
        .map(|entry| entry["params"]["prompt"][0]["text"].clone())
        .collect();
    assert_eq!(prompts, ["hello", "again", "approve-me"]);
    assert!(
        record
            .iter()
            .any(|entry| entry["method"] == "session/set_model"
                && entry["params"]["modelId"] == "gemini-flash")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_parked_call_after_a_restart_loads_the_conversation_and_is_told_the_decision() {
    let dir = temp_dir("restart");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir.join("elsewhere"));
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    let call = ToolCall {
        id: ToolCallId::new(),
        name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
        arguments: serde_json::json!({
            "tool": "execute",
            "input": {"command": "ls"},
            ACP_SESSION_ARGUMENT: "s-old",
        }),
    };
    let mut parked = message(MessageRole::Assistant, "");
    parked.tool_calls = vec![call.clone()];
    let mut decision = message(
        MessageRole::Tool,
        loom_model::CLAUDE_CODE_PERMISSION_APPROVED,
    );
    decision.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    decision.tool_call_id = Some(call.id);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "list"), parked, decision]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let record = recorded(&dir);
    assert!(
        record
            .iter()
            .any(|entry| entry["method"] == "session/load"
                && entry["params"]["sessionId"] == "s-old"),
        "{record:?}"
    );
    let prompt = record
        .iter()
        .find(|entry| entry["method"] == "session/prompt")
        .map(|entry| {
            entry["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .unwrap();
    assert!(
        prompt.starts_with("[Loom] The user approved execute"),
        "{prompt}"
    );
    assert!(!prompt.contains("[User] list"), "{prompt}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_used_up_plan_is_a_rate_limit() {
    let dir = temp_dir("quota");
    let script = fake_agy(&dir, "quota");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    let error = provider
        .stream(
            &request(vec![message(MessageRole::User, "hi")]),
            &CancellationToken::default(),
            &mut loom_model::CollectingSink::default(),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ProviderRateLimited);
    assert!(error.message.contains("usage limit reached"), "{error:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn an_unsigned_worker_is_told_how_to_sign_in() {
    let dir = temp_dir("unsigned");
    let script = fake_agy(&dir, "unsigned");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    let error = provider
        .stream(
            &request(vec![message(MessageRole::User, "hi")]),
            &CancellationToken::default(),
            &mut loom_model::CollectingSink::default(),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ProviderAuthentication);
    assert!(error.message.contains("agy acp --login"), "{error:?}");
    let record = recorded(&dir);
    assert!(record.iter().any(|entry| entry["method"] == "authenticate"
        && entry["params"]["methodId"] == "oauth-personal"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn discovery_lists_the_models_agy_offers() {
    let dir = temp_dir("discover");
    let script = fake_agy(&dir, "basic");
    let registry =
        ProviderRegistry::configured_from(Arc::new(InMemoryCredentialStore::default()), |key| {
            (key == crate::ANTIGRAVITY_BINARY_ENV).then(|| script.display().to_string())
        })
        .unwrap();
    let models = registry
        .discover_models(&ProviderId::new(loom_model::ANTIGRAVITY_PROVIDER_ID))
        .unwrap();
    let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "antigravity:default",
            "antigravity:gemini-pro",
            "antigravity:gemini-flash"
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Plays one approval against the real `agy` named by `LOOM_AGY_LIVE_BINARY`,
/// signed in on this machine. It uses the account's plan, so it only runs on
/// request: `cargo test -p loom-providers live_agy -- --ignored`.
#[test]
#[ignore = "needs a signed-in agy; set LOOM_AGY_LIVE_BINARY"]
fn live_agy_answers_an_approval_in_place() {
    let Some(binary) = std::env::var_os("LOOM_AGY_LIVE_BINARY") else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("loom-agy-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let mut transcript = vec![message(
        MessageRole::User,
        "Run the shell command `ls` and reply with the number of entries only.",
    )];
    let mut provider = AntigravityProvider::new(descriptor("default"), &binary);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(transcript.clone()),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let call = sink
        .events
        .iter()
        .find_map(|event| match event {
            ModelStreamEvent::ToolCallDelta { call } => Some(call.clone()),
            _ => None,
        })
        .expect("agy asks before running a command");
    assert_eq!(call.arguments["tool"], "execute");
    let mut parked = message(MessageRole::Assistant, "");
    parked.tool_calls = vec![call.clone()];
    transcript.push(parked);
    let mut decision = message(
        MessageRole::Tool,
        loom_model::CLAUDE_CODE_PERMISSION_APPROVED,
    );
    decision.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    decision.tool_call_id = Some(call.id);
    transcript.push(decision);
    let mut provider = AntigravityProvider::new(descriptor("default"), &binary);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(transcript),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let reasoning: String = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::ReasoningDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        reasoning.contains("answered in place: approved"),
        "{reasoning}"
    );
    assert!(text_of(&sink).contains('1'), "{}", text_of(&sink));
    assert!(sink.events.iter().any(|event| matches!(
        event,
        ModelStreamEvent::Usage { usage } if usage.input_tokens > 0
    )));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A CLI on the worker's `PATH` is offered without a setting; a set variable
/// picks the binary, and a blank one turns the provider off.
#[cfg(unix)]
#[test]
fn installed_harness_clis_are_found_on_the_path() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("path");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["claude", "agy"] {
        let binary = dir.join(name);
        std::fs::write(&binary, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A file that is not executable is not a CLI.
    let other = temp_dir("path-other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("agy"), "").unwrap();
    let path = std::env::join_paths([&other, &dir]).unwrap();
    let path = path.to_string_lossy().into_owned();
    let providers = |env: &[(&str, &str)]| {
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let path = path.clone();
        let registry =
            ProviderRegistry::configured_from(Arc::new(InMemoryCredentialStore::default()), {
                move |key| {
                    env.iter()
                        .find(|(name, _)| name == key)
                        .map(|(_, value)| value.clone())
                        .or_else(|| (key == "PATH").then(|| path.clone()))
                }
            })
            .unwrap();
        registry
            .configurations
            .lock()
            .unwrap()
            .values()
            .filter(|config| {
                matches!(
                    config.kind,
                    ProviderKind::ClaudeCode | ProviderKind::Antigravity
                )
            })
            .map(|config| (config.id.as_str().to_owned(), config.endpoint.clone()))
            .collect::<Vec<_>>()
    };

    let found = providers(&[]);
    assert!(found.contains(&(
        "claude-code".to_owned(),
        Some(dir.join("claude").display().to_string())
    )));
    assert!(found.contains(&(
        "antigravity".to_owned(),
        Some(dir.join("agy").display().to_string())
    )));

    let chosen = providers(&[(crate::ANTIGRAVITY_BINARY_ENV, " /opt/agy ")]);
    assert!(chosen.contains(&("antigravity".to_owned(), Some("/opt/agy".to_owned()))));

    let off = providers(&[
        (crate::ANTIGRAVITY_BINARY_ENV, " "),
        (crate::CLAUDE_CODE_BINARY_ENV, ""),
    ]);
    assert!(off.is_empty(), "{off:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn a_fresh_conversation_forwards_system_instructions_once() {
    let mut provider = AntigravityProvider::new(descriptor("default"), "agy");
    let messages = vec![
        message(MessageRole::System, "Repo uses Cargo."),
        message(MessageRole::User, "hello"),
    ];
    let fresh = provider.next_prompt(&request(messages.clone()));
    assert!(fresh.contains("[Loom session instructions]"), "{fresh}");
    assert!(fresh.contains("Repo uses Cargo."), "{fresh}");
    assert!(fresh.ends_with("\n\nhello"), "{fresh}");

    provider.acp_session = Some("s-1".to_owned());
    provider.delivered = 2;
    let continued = provider.next_prompt(&request(vec![
        message(MessageRole::System, "Repo uses Cargo."),
        message(MessageRole::User, "hello"),
        message(MessageRole::User, "follow up"),
    ]));
    assert_eq!(continued, "follow up");
}

#[test]
fn parse_models_cli_output_extracts_tab_separated_entries() {
    let output = "\
Fetching available models...\n\
gemini-4-neon-high\tGemini Neon (High)\n\
\n\
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n";
    let entries = parse_models_cli_output(output);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, "gemini-4-neon-high");
    assert_eq!(entries[0].display_name, "Gemini Neon (High)");
    assert_eq!(entries[1].id, "claude-opus-5-5-medium");
}

#[cfg(unix)]
#[test]
fn discovery_prefers_agy_models_cli_without_spawning_acp() {
    let dir = temp_dir("discover-cli");
    let script = fake_agy(&dir, "models-cli");
    let models = discover(&script).unwrap();
    let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "antigravity:default",
            "antigravity:gemini-cli-pro",
            "antigravity:gemini-cli-flash",
        ]
    );
    assert!(
        recorded(&dir).is_empty(),
        "cli discovery should not spawn `agy acp`: {:?}",
        recorded(&dir)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn switching_model_reuses_kept_process_and_calls_set_model_in_place() {
    let dir = temp_dir("switch-model");
    let script = fake_agy(&dir, "basic");
    let mut transcript = vec![message(MessageRole::User, "turn one")];

    let mut p1 = AntigravityProvider::new(descriptor("gemini-pro"), &script);
    p1.bind_workspace(&dir);
    let mut s1 = loom_model::CollectingSink::default();
    p1.stream(
        &request(transcript.clone()),
        &CancellationToken::default(),
        &mut s1,
    )
    .unwrap();
    assert_eq!(text_of(&s1), "echo: turn one");

    transcript.push(message(MessageRole::Assistant, "echo: turn one"));
    transcript.push(message(MessageRole::User, "turn two"));
    let mut p2 = AntigravityProvider::new(descriptor("gemini-flash"), &script);
    p2.bind_workspace(&dir);
    let mut s2 = loom_model::CollectingSink::default();
    p2.stream(&request(transcript), &CancellationToken::default(), &mut s2)
        .unwrap();
    assert_eq!(text_of(&s2), "echo: turn two");

    let record = recorded(&dir);
    let spawns = record.iter().filter(|e| e.get("spawn").is_some()).count();
    assert_eq!(
        spawns, 1,
        "model switch must reuse live process: {record:?}"
    );
    assert!(
        record
            .iter()
            .any(|e| e["method"] == "session/set_model" && e["params"]["modelId"] == "gemini-flash"),
        "{record:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn session_resume_is_used_when_load_session_is_unavailable() {
    let dir = temp_dir("resume-only");
    let script = fake_agy(&dir, "resume-only");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    let mut reply = message(MessageRole::Assistant, "earlier");
    reply.provider_session = Some("antigravity:s-resumed".to_owned());
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![
                message(MessageRole::User, "start"),
                reply,
                message(MessageRole::User, "continue"),
            ]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let record = recorded(&dir);
    assert!(
        record
            .iter()
            .any(|e| e["method"] == "session/resume" && e["params"]["sessionId"] == "s-resumed"),
        "{record:?}"
    );
    let (prompt, _) = first_prompt_and_sessions(&dir, &sink);
    assert_eq!(prompt, "continue");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn between_turns_permission_request_is_surfaced_instead_of_dropped() {
    let dir = temp_dir("between-turns");
    let script = fake_agy(&dir, "between-turns-perm");
    let mut transcript = vec![message(MessageRole::User, "first")];

    let mut p1 = AntigravityProvider::new(descriptor("default"), &script);
    p1.bind_workspace(&dir);
    let mut s1 = loom_model::CollectingSink::default();
    p1.stream(
        &request(transcript.clone()),
        &CancellationToken::default(),
        &mut s1,
    )
    .unwrap();
    assert_eq!(text_of(&s1), "first done");

    // Give the background permission message a brief moment to land on stdout.
    std::thread::sleep(Duration::from_millis(50));

    transcript.push(message(MessageRole::Assistant, "first done"));
    transcript.push(message(MessageRole::User, "second"));
    let mut p2 = AntigravityProvider::new(descriptor("default"), &script);
    p2.bind_workspace(&dir);
    let mut s2 = loom_model::CollectingSink::default();
    p2.stream(&request(transcript), &CancellationToken::default(), &mut s2)
        .unwrap();
    let call = s2
        .events
        .iter()
        .find_map(|event| match event {
            ModelStreamEvent::ToolCallDelta { call } => Some(call.clone()),
            _ => None,
        })
        .expect("between-turns permission should surface as an approval call");
    assert_eq!(call.name, CLAUDE_CODE_PERMISSION_TOOL);
    assert_eq!(call.arguments["tool"], "execute");
    assert_eq!(call.arguments["input"]["command"], "echo bg");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn attached_directories_are_passed_via_add_dir_flags() {
    let dir = temp_dir("add-dir");
    let extra = dir.join("extra-repo");
    std::fs::create_dir_all(&extra).unwrap();
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    provider.bind_additional_directories(std::slice::from_ref(&extra));
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "hello")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let record = recorded(&dir);
    let spawn = record
        .iter()
        .find_map(|e| e.get("spawn"))
        .expect("spawn args");
    assert_eq!(
        spawn,
        &serde_json::json!(["acp", "--add-dir", extra.to_string_lossy()])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_rfc3339_and_agy_usage_output_map_windows_and_statuses() {
    assert_eq!(
        parse_rfc3339_utc_secs("2026-12-27T20:58:56Z"),
        Some(1_798_405_136)
    );
    assert_eq!(parse_rfc3339_utc_secs("not-a-date"), None);

    let output = "\
Gemini Models\tWeekly Limit Remaining\t76%\t2026-12-27T20:58:56Z\n\
Gemini Models\tFive Hour Limit Remaining\t10%\t2026-12-21T12:34:25Z\n\
Claude and GPT models\tWeekly Limit Remaining\t100%\t\n\
Claude and GPT models\tFive Hour Limit Remaining\t0%\t2026-12-21T13:00:00Z\n";

    let gemini = parse_usage_cli_output(output, Some("gemini-4-neon-high"), 1_000).unwrap();
    assert_eq!(gemini.status, "allowed_warning");
    assert_eq!(gemini.windows.len(), 4);
    assert_eq!(gemini.windows[0].name, "gemini_five_hour");
    assert_eq!(gemini.windows[0].used_percent, Some(90));
    assert_eq!(gemini.windows[1].name, "gemini_seven_day");
    assert_eq!(gemini.windows[1].used_percent, Some(24));
    assert_eq!(gemini.windows[1].resets_at, Some(1_798_405_136));
    assert_eq!(gemini.windows[2].name, "claude_gpt_five_hour");
    assert_eq!(gemini.windows[2].used_percent, Some(100));
    assert_eq!(gemini.windows[3].name, "claude_gpt_seven_day");
    assert_eq!(gemini.windows[3].used_percent, Some(0));

    let claude = parse_usage_cli_output(output, Some("claude-opus-5-5-medium"), 1_000).unwrap();
    assert_eq!(claude.status, "rejected");
    assert_eq!(claude.windows.len(), 4);
    assert_eq!(claude.windows[0].name, "claude_gpt_five_hour");
    assert_eq!(claude.windows[0].used_percent, Some(100));
    assert_eq!(claude.windows[1].name, "claude_gpt_seven_day");
    assert_eq!(claude.windows[1].used_percent, Some(0));
    assert_eq!(claude.windows[2].name, "gemini_five_hour");

    let all = parse_usage_cli_output(output, None, 1_000).unwrap();
    assert_eq!(all.status, "rejected");
    assert_eq!(all.windows.len(), 4);
    assert_eq!(all.windows[0].name, "gemini_five_hour");
}

#[cfg(unix)]
#[test]
fn stream_emits_plan_context_usage_cost_tool_locations_and_limits() {
    let dir = temp_dir("rich");
    let script = fake_agy(&dir, "rich");
    let mut provider = AntigravityProvider::new(descriptor("gemini-pro"), &script);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "go")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();

    assert_eq!(text_of(&sink), "rich done");
    assert!(sink.events.iter().any(|e| matches!(
        e,
        ModelStreamEvent::Plan { plan } if plan.steps.len() == 2
            && plan.steps[0].description.contains("Inspect code")
            && plan.steps[1].description.contains("Write tests")
    )));
    assert!(sink.events.iter().any(|e| matches!(
        e,
        ModelStreamEvent::ContextUsage {
            used_tokens: 12_000,
            total_tokens: 200_000
        }
    )));
    assert!(sink.events.iter().any(|e| matches!(
        e,
        ModelStreamEvent::ProviderCost {
            cost_micros: 15_000
        }
    )));
    assert!(sink.events.iter().any(|e| matches!(
        e,
        ModelStreamEvent::Limits { limits }
            if limits.status == "allowed" && limits.windows.len() == 2
    )));
    let reasoning: String = sink
        .events
        .iter()
        .filter_map(|e| match e {
            ModelStreamEvent::ReasoningDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        reasoning.contains("Edit file (src/main.rs +1 more)"),
        "{reasoning}"
    );
    assert!(reasoning.contains("✓ updated 2 lines"), "{reasoning}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn health_check_reports_unsigned_in_agy_as_authentication_error() {
    let dir = temp_dir("unsigned-health");
    let script = fake_agy(&dir, "unsigned-health");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    let err = provider.health_check().unwrap_err();
    assert_eq!(err.code, ErrorCode::ProviderAuthentication);
    assert!(err.message.contains("agy acp --login"), "{err:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolve_command_spec_handles_acp_command_override_and_antigravity_acp() {
    let override_spec = resolve_command_spec(Path::new("/usr/local/bin/agy acp --sandbox"));
    assert_eq!(override_spec.program, PathBuf::from("/usr/local/bin/agy"));
    assert_eq!(override_spec.args, ["acp", "--sandbox"]);
    assert!(override_spec.supports_agy_profile_flags);

    let acp_spec = resolve_command_spec(Path::new("/opt/bin/antigravity-acp"));
    assert_eq!(acp_spec.program, PathBuf::from("/opt/bin/antigravity-acp"));
    assert_eq!(acp_spec.args, ["--stdio"]);
    assert!(!acp_spec.supports_agy_profile_flags);
}

#[test]
fn evaluate_acp_permission_respects_policy_and_destructive_gate() {
    let make_asked = |kind: &str, cmd: Option<&str>| AcpPermissionRequest {
        request_id: serde_json::json!("p1"),
        session_id: Some("s-1".to_owned()),
        tool_call_id: Some("t1".to_owned()),
        title: kind.to_owned(),
        kind: Some(kind.to_owned()),
        raw_input: cmd
            .map(|c| serde_json::json!({ "command": c }))
            .unwrap_or(serde_json::Value::Null),
        options: Vec::new(),
    };

    let auto = ApprovalPolicy::auto_approve();
    assert_eq!(
        evaluate_acp_permission(&auto, &make_asked("read", None)),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(&auto, &make_asked("edit", None)),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(&auto, &make_asked("execute", Some("cargo test"))),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(&auto, &make_asked("execute", Some("rm -rf tmp"))),
        PolicyDecision::Allow
    );

    // Auto-approve non-destructive, but gate destructive actions.
    let guarded = ApprovalPolicy {
        destructive: PolicyDecision::RequireApproval,
        ..ApprovalPolicy::auto_approve()
    };
    assert_eq!(
        evaluate_acp_permission(&guarded, &make_asked("execute", Some("cargo test"))),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(&guarded, &make_asked("execute", Some("rm -rf tmp"))),
        PolicyDecision::RequireApproval
    );
    assert_eq!(
        evaluate_acp_permission(
            &guarded,
            &make_asked("execute", Some("git push origin main"))
        ),
        PolicyDecision::RequireApproval
    );
    assert_eq!(
        evaluate_acp_permission(&guarded, &make_asked("delete", None)),
        PolicyDecision::RequireApproval
    );

    let default_policy = ApprovalPolicy::default();
    assert_eq!(
        evaluate_acp_permission(&default_policy, &make_asked("read", None)),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(&default_policy, &make_asked("edit", None)),
        PolicyDecision::RequireApproval
    );
}

#[cfg(unix)]
#[test]
fn auto_approve_and_deny_policies_answer_acp_permissions_in_place() {
    // Auto-approve answers `approve-me` (`rm x`) in place in a single turn
    // without parking a synthetic CLAUDE_CODE_PERMISSION_TOOL call.
    let dir = temp_dir("policy-allow");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    provider.bind_approval_policy(&ApprovalPolicy::auto_approve());
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "approve-me")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(text_of(&sink), "chose allow");
    assert!(
        !sink
            .events
            .iter()
            .any(|e| matches!(e, ModelStreamEvent::ToolCallDelta { .. })),
        "auto-approved permission must not park a synthetic tool call"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // With destructive gated, `rm x` parks for explicit user approval even when
    // non-destructive commands are auto-approved.
    let dir = temp_dir("policy-destructive-gate");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    provider.bind_approval_policy(&ApprovalPolicy {
        destructive: PolicyDecision::RequireApproval,
        ..ApprovalPolicy::auto_approve()
    });
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "approve-me")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert!(
        sink.events.iter().any(|e| matches!(
            e,
            ModelStreamEvent::ToolCallDelta { call } if call.name == CLAUDE_CODE_PERMISSION_TOOL
        )),
        "destructive command must still park for approval"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // PolicyDecision::Deny rejects in place without parking.
    let dir = temp_dir("policy-deny");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    provider.bind_approval_policy(&ApprovalPolicy {
        command: PolicyDecision::Deny,
        ..ApprovalPolicy::default()
    });
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "approve-me")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(text_of(&sink), "chose reject");
    assert!(
        !sink
            .events
            .iter()
            .any(|e| matches!(e, ModelStreamEvent::ToolCallDelta { .. }))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn mcp_servers_are_sent_when_acp_advertises_mcp_http_and_omitted_otherwise() {
    let server_cfg = loom_core::McpHttpServerConfig {
        name: "loom-project".to_owned(),
        url: "http://127.0.0.1:41234/mcp/session-1".to_owned(),
        bearer_token: "secret-token-123".to_owned(),
    };

    // When `mcpCapabilities.http` is advertised, `session/new` carries the HTTP MCP server.
    let dir = temp_dir("mcp-http-on");
    let script = fake_agy(&dir, "mcp-http");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    assert!(provider.supports_mcp_project_tools());
    provider.bind_workspace(&dir);
    provider.bind_mcp_servers(std::slice::from_ref(&server_cfg));
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "hello")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let new_req = recorded(&dir)
        .into_iter()
        .find(|entry| entry.get("method").and_then(|v| v.as_str()) == Some("session/new"))
        .expect("session/new recorded");
    let servers = new_req["params"]["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 1, "{new_req}");
    assert_eq!(servers[0]["type"], "http");
    assert_eq!(servers[0]["name"], "loom-project");
    assert_eq!(servers[0]["url"], "http://127.0.0.1:41234/mcp/session-1");
    assert_eq!(servers[0]["headers"][0]["name"], "Authorization");
    assert_eq!(servers[0]["headers"][0]["value"], "Bearer secret-token-123");
    let _ = std::fs::remove_dir_all(&dir);

    // When `mcpCapabilities.http` is NOT advertised, `mcpServers` stays empty.
    let dir = temp_dir("mcp-http-off");
    let script = fake_agy(&dir, "basic");
    let mut provider = AntigravityProvider::new(descriptor("default"), &script);
    provider.bind_workspace(&dir);
    provider.bind_mcp_servers(std::slice::from_ref(&server_cfg));
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "hello")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let new_req = recorded(&dir)
        .into_iter()
        .find(|entry| entry.get("method").and_then(|v| v.as_str()) == Some("session/new"))
        .expect("session/new recorded");
    assert_eq!(new_req["params"]["mcpServers"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn project_mcp_tools_classify_read_and_write_for_approval_policy() {
    let read_only_policy = ApprovalPolicy {
        read: PolicyDecision::Allow,
        write: PolicyDecision::RequireApproval,
        command: PolicyDecision::Deny,
        ..ApprovalPolicy::default()
    };
    let ask = |title: &str| AcpPermissionRequest {
        request_id: serde_json::json!(1),
        session_id: Some("s-1".to_owned()),
        tool_call_id: Some("tc-1".to_owned()),
        title: title.to_owned(),
        kind: Some("other".to_owned()),
        raw_input: serde_json::json!({}),
        options: Vec::new(),
    };
    assert_eq!(
        evaluate_acp_permission(
            &read_only_policy,
            &ask("loom-project/list_project_children")
        ),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(&read_only_policy, &ask("loom-project/review_project_child")),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(
            &read_only_policy,
            &ask("loom-project/delegate_project_task")
        ),
        PolicyDecision::RequireApproval
    );
    assert_eq!(
        evaluate_acp_permission(
            &read_only_policy,
            &ask("loom-project/integrate_project_child")
        ),
        PolicyDecision::RequireApproval
    );
    assert_eq!(
        evaluate_acp_permission(
            &read_only_policy,
            &ask("loom-project-0e7cb74b/list_project_children")
        ),
        PolicyDecision::Allow
    );
    assert_eq!(
        evaluate_acp_permission(
            &read_only_policy,
            &ask("loom-project-0e7cb74b/delegate_project_task")
        ),
        PolicyDecision::RequireApproval
    );
}
