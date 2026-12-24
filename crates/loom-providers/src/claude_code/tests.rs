use super::*;
use serde_json::json;

#[test]
fn rate_limit_windows_become_rounded_percentages() {
    let window = |name: &str, utilization: Option<f64>| loom_harness::RateLimitWindow {
        name: name.into(),
        utilization,
        resets_at: None,
        status: None,
    };
    let limits = usage_limits(
        "allowed_warning".into(),
        true,
        vec![
            window("a", Some(0.876)),
            window("b", Some(-1.0)),
            window("c", Some(f64::NAN)),
            window("d", None),
        ],
        1_700_000_000,
    );
    assert_eq!(limits.status, "allowed_warning");
    assert!(limits.using_overage);
    assert_eq!(limits.reported_at, Some(1_700_000_000));
    let percents: Vec<_> = limits.windows.iter().map(|w| w.used_percent).collect();
    assert_eq!(percents, vec![Some(88), Some(0), None, None]);
}

#[test]
fn text_after_a_tool_call_starts_a_new_paragraph() {
    let mut reply = ReplyText::default();
    // A tool call before any text adds no gap.
    reply.tool_call();
    assert_eq!(reply.delta("Checking ".into()), "Checking ");
    assert_eq!(reply.delta("the code.".into()), "the code.");
    assert_eq!(reply.delta(String::new()), "");
    reply.tool_call();
    assert_eq!(reply.delta("Found it.".into()), "\n\nFound it.");
    assert_eq!(reply.delta(" Next".into()), " Next");
    reply.tool_call();
    assert_eq!(reply.delta("\nList:\n".into()), "\nList:\n");
    reply.tool_call();
    assert_eq!(reply.delta("Done.".into()), "\nDone.");
}

#[test]
fn a_session_with_nothing_new_continues_from_the_journal() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    provider.claude_session = Some("s-1".to_owned());
    // The reply the last turn counted was never kept, as when that turn was
    // cancelled, so the transcript stops at the message the CLI already saw.
    provider.delivered = 3;
    let (prompt, system) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        message(MessageRole::User, "three"),
    ]));
    assert!(prompt.contains("[User] one"), "{prompt}");
    assert!(prompt.ends_with("\n\nthree"), "{prompt}");
    assert_eq!(provider.claude_session, None);
    assert_eq!(system, None);
}

#[test]
fn a_fresh_session_whose_last_turn_is_a_reply_asks_to_continue() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
    ]));
    assert!(prompt.contains("[Assistant] two"), "{prompt}");
    assert!(prompt.contains("continue from where it stops"), "{prompt}");
}

fn tagged(role: MessageRole, text: &str, session: &str) -> ModelMessage {
    let mut message = message(role, text);
    message.provider_session = Some(session.to_owned());
    message
}

#[test]
fn a_fresh_provider_resumes_the_conversation_its_last_reply_recorded() {
    // As after a worker restart: the provider is new, the reply is not parked.
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        tagged(MessageRole::Assistant, "two", "claude-code:s-5"),
        message(MessageRole::User, "three"),
    ]));
    assert_eq!(prompt, "three");
    assert_eq!(provider.claude_session.as_deref(), Some("s-5"));
    assert_eq!(provider.delivered, 2);
}

#[test]
fn a_conversation_another_harness_or_an_older_reply_recorded_is_not_resumed() {
    for messages in [
        vec![
            message(MessageRole::User, "one"),
            tagged(MessageRole::Assistant, "two", "antigravity:s-5"),
            message(MessageRole::User, "three"),
        ],
        // A later reply from another provider: the CLI never saw it.
        vec![
            message(MessageRole::User, "one"),
            tagged(MessageRole::Assistant, "two", "claude-code:s-5"),
            message(MessageRole::User, "three"),
            message(MessageRole::Assistant, "four"),
            message(MessageRole::User, "five"),
        ],
        vec![
            message(MessageRole::User, "one"),
            tagged(MessageRole::Assistant, "two", "claude-code:"),
            message(MessageRole::User, "three"),
        ],
    ] {
        let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
        let (prompt, _) = provider.next_prompt(&request(messages));
        assert!(prompt.contains("[User] one"), "{prompt}");
        assert_eq!(provider.claude_session, None);
    }
}

#[test]
fn a_blocked_account_says_why_and_a_warned_one_does_not() {
    let window = |name: &str, status: Option<&str>, resets_at| UsageLimitWindow {
        name: name.to_owned(),
        used_percent: Some(100),
        resets_at,
        status: status.map(str::to_owned),
    };
    let limits = |status: &str, window| UsageLimits {
        status: status.to_owned(),
        windows: vec![window],
        using_overage: false,
        reported_at: None,
    };
    assert_eq!(
        limit_reached_message(&limits(
            "allowed",
            window("five_hour", Some("allowed"), None)
        )),
        None
    );
    assert_eq!(
        limit_reached_message(&limits(
            "allowed_warning",
            window("five_hour", Some("allowed_warning"), None)
        )),
        None,
        "a warning still leaves the account room to run"
    );
    assert_eq!(
        limit_reached_message(&limits(
            "rejected",
            window("five_hour", Some("rejected"), None)
        ))
        .as_deref(),
        Some("Claude Code usage limit reached: the 5-hour window is used up")
    );
    // The account status alone names a window, and its reset time is given.
    let now = loom_core::Timestamp::now().as_unix_millis() / 1_000;
    let blocked = limit_reached_message(&limits(
        "rejected",
        window("seven_day", None, Some(now + 3_600 + 720)),
    ))
    .unwrap();
    assert_eq!(
        blocked,
        "Claude Code usage limit reached: the Weekly window resets in about 1h 12m"
    );
    assert_eq!(
        limit_reached_message(&UsageLimits {
            status: "rejected".to_owned(),
            ..UsageLimits::default()
        })
        .as_deref(),
        Some("Claude Code usage limit reached")
    );
}

#[test]
fn a_silent_turn_is_reported_with_what_the_limits_said() {
    let limits = |used_percent| UsageLimits {
        status: "allowed_warning".to_owned(),
        windows: vec![UsageLimitWindow {
            name: "five_hour".to_owned(),
            used_percent,
            resets_at: None,
            status: None,
        }],
        using_overage: false,
        reported_at: None,
    };
    assert_eq!(
        empty_turn_message(None),
        "Claude Code ended the turn without a reply"
    );
    assert_eq!(
        empty_turn_message(Some(&limits(Some(81)))),
        "Claude Code ended the turn without a reply; it last reported the 5-hour window \
         81% used"
    );
    assert_eq!(
        empty_turn_message(Some(&limits(None))),
        "Claude Code ended the turn without a reply"
    );
}

fn descriptor(alias: &str) -> ModelDescriptor {
    ProviderConfig::claude_code("claude")
        .models
        .into_iter()
        .find(|model| model.id.as_str() == format!("{MODEL_PREFIX}{alias}"))
        .unwrap()
}

fn request(messages: Vec<ModelMessage>) -> ModelRequest {
    ModelRequest {
        model: ModelId::new("claude-code:sonnet"),
        messages,
        tools: Vec::new(),
        options: Default::default(),
    }
}

fn message(role: MessageRole, text: &str) -> ModelMessage {
    ModelMessage::new(role, text)
}

#[test]
fn the_model_id_names_the_cli_alias() {
    let provider = |alias| ClaudeCodeProvider::new(descriptor(alias), "claude");
    assert_eq!(provider("sonnet").alias().as_deref(), Some("sonnet"));
    assert_eq!(provider("opus").alias().as_deref(), Some("opus"));
    assert_eq!(provider("default").alias(), None);
}

#[test]
fn a_first_turn_sends_the_user_message_and_the_system_text() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let (prompt, system) = provider.next_prompt(&request(vec![
        message(MessageRole::System, "be brief"),
        message(MessageRole::User, "fix it"),
    ]));
    assert_eq!(prompt, "fix it");
    assert_eq!(system.as_deref(), Some("be brief"));
}

#[test]
fn a_fresh_conversation_with_history_gets_a_labelled_recap() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let (prompt, system) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        message(MessageRole::User, "three"),
    ]));
    assert!(prompt.contains("[User] one") && prompt.contains("[Assistant] two"));
    assert!(prompt.ends_with("\n\nthree"));
    assert_eq!(system, None);
}

/// A parked permission call and its answer, as the runtime keeps them.
fn decided(tool: &str, input: serde_json::Value, answer: &str) -> [ModelMessage; 2] {
    parked_call(json!({"tool": tool, "input": input}), answer)
}

/// A parked permission call that recorded the CLI's session and the directory
/// its shell was in.
fn parked(
    tool: &str,
    input: serde_json::Value,
    shell_cwd: Option<&str>,
    answer: &str,
) -> [ModelMessage; 2] {
    let mut arguments = json!({"tool": tool, "input": input, "claude_session": "s-1"});
    if let Some(dir) = shell_cwd {
        arguments["shell_cwd"] = json!(dir);
    }
    parked_call(arguments, answer)
}

fn parked_call(arguments: serde_json::Value, answer: &str) -> [ModelMessage; 2] {
    let call = ToolCall {
        id: ToolCallId::new(),
        name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
        arguments,
    };
    let mut asked = message(MessageRole::Assistant, "");
    asked.tool_calls = vec![call.clone()];
    let mut answered = message(MessageRole::Tool, answer);
    answered.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answered.tool_call_id = Some(call.id);
    [asked, answered]
}

#[test]
fn a_recap_names_tool_calls_and_skips_empty_turns() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let mut called = message(MessageRole::Assistant, "Checking.");
    called.tool_calls = vec![ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: json!({"command": "git status"}),
    }];
    let [asked, answered] = decided("Bash", json!({"command": "make"}), "approved");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "  "),
        called,
        message(MessageRole::Tool, "clean"),
        asked,
        answered,
        message(MessageRole::Assistant, "Built."),
        message(MessageRole::User, "two"),
    ]));
    assert!(
        prompt.contains("[Assistant] Checking.\n[Assistant called run_command: git status]"),
        "{prompt}"
    );
    assert!(prompt.contains("[Assistant called Bash: make]"), "{prompt}");
    assert!(
        !prompt.contains("[Assistant] \n") && !prompt.contains("[Assistant]  "),
        "{prompt}"
    );
    assert!(
        prompt.contains("[Tool result] clean"),
        "a short result says what a call found: {prompt}"
    );
    assert!(
        !prompt.contains("[Tool result] approved"),
        "a decision is not a tool result: {prompt}"
    );
    assert!(prompt.ends_with("two"), "{prompt}");
}

#[test]
fn a_recap_keeps_a_short_result_and_leaves_out_an_empty_one() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let mut empty = message(MessageRole::Tool, "   ");
    empty.name = Some("run_command".to_owned());
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        empty,
        message(MessageRole::Tool, "nothing to commit\nworking tree clean"),
        message(MessageRole::Assistant, "three"),
        message(MessageRole::User, "four"),
    ]));
    assert!(
        prompt.contains("[Tool result] nothing to commit"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("working tree clean") && !prompt.contains("[Tool result] \n"),
        "one short line only: {prompt}"
    );

    let long = "x".repeat(SUMMARY_BYTES * 2);
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        message(MessageRole::Tool, &long),
        message(MessageRole::Assistant, "four"),
        message(MessageRole::User, "five"),
    ]));
    assert!(
        prompt.contains(&format!("[Tool result] {}…", "x".repeat(SUMMARY_BYTES))),
        "the long result is cut to one line: {prompt}"
    );
}

#[test]
fn a_message_typed_during_an_approval_reaches_the_cli_with_the_decision() {
    let mut provider =
        ClaudeCodeProvider::new(descriptor("sonnet"), "claude").with_workspace("/work/root");
    let [asked, answered] = decided("Bash", json!({"command": "make"}), "approved");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "build it"),
        asked,
        answered,
        message(MessageRole::User, "status?"),
    ]));
    assert!(
        prompt.contains("[User] build it\n\n[Assistant called Bash: make]"),
        "{prompt}"
    );
    assert!(prompt.contains("[Loom] The user approved Bash"), "{prompt}");
    assert!(
        prompt.contains("The working directory is /work/root."),
        "{prompt}"
    );
    // The message typed while the call waited is asked to be answered after it,
    // and it comes after the note, which names the call to deal with first.
    assert!(
        prompt.contains(
            "The person wrote this while the call waited for approval. Answer it once you have \
             dealt with that call:\nstatus?"
        ),
        "{prompt}"
    );
    assert!(prompt.ends_with("status?"), "{prompt}");
    assert!(
        prompt.find("[Loom] The user approved Bash").unwrap() < prompt.find("status?").unwrap(),
        "{prompt}"
    );

    // A continued conversation hears both too, with the same order.
    provider.claude_session = Some("s-1".to_owned());
    provider.delivered = 2;
    let [asked, answered] = decided("Bash", json!({"command": "make"}), "denied");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "build it"),
        asked,
        answered,
        message(MessageRole::User, "status?"),
        message(MessageRole::User, "and then?"),
    ]));
    assert!(
        prompt.starts_with("[Loom] The user declined Bash"),
        "{prompt}"
    );
    assert!(
        prompt.contains(
            "The person wrote these while the call waited for approval. Answer them once you \
             have dealt with that call:\nstatus?\n\nand then?"
        ),
        "{prompt}"
    );
    assert!(prompt.ends_with("and then?"), "{prompt}");
    assert!(!prompt.contains("[User] build it"), "{prompt}");
}

#[test]
fn a_decided_call_is_answered_before_the_messages_after_it() {
    // The decision is unseen, so the CLI is told both about it and about what
    // the person wrote after it, in that order.
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    provider.claude_session = Some("s-1".to_owned());
    provider.delivered = 2;
    let [asked, answered] = decided("Bash", json!({"command": "make"}), "approved");
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "build it"),
        asked,
        answered,
        message(MessageRole::User, "status?"),
    ]));
    assert!(
        prompt.starts_with("[Loom] The user approved Bash"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Answer it once you have dealt with that call:\nstatus?"),
        "{prompt}"
    );
    assert_eq!(provider.claude_session.as_deref(), Some("s-1"));
}

#[test]
fn a_continued_conversation_sends_only_what_the_cli_has_not_seen() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    provider.claude_session = Some("s-1".to_owned());
    provider.delivered = 2;
    let messages = vec![
        message(MessageRole::User, "one"),
        message(MessageRole::Assistant, "two"),
        message(MessageRole::User, "three"),
        message(MessageRole::Tool, "ignored"),
        message(MessageRole::User, "four"),
    ];
    let (prompt, system) = provider.next_prompt(&request(messages));
    assert_eq!(prompt, "three\n\nfour");
    assert_eq!(system, None);
    assert_eq!(provider.claude_session.as_deref(), Some("s-1"));

    // Messages the CLI had seen are gone: start over from the journal.
    let (prompt, _) = provider.next_prompt(&request(vec![message(MessageRole::User, "x")]));
    assert_eq!(prompt, "x");
    assert_eq!(provider.claude_session, None);
}

#[test]
fn tool_calls_are_summarised_on_one_short_line() {
    assert_eq!(
        tool_summary("Bash", &json!({"command": "ls -la\nrm x"})),
        "→ Bash: ls -la\n"
    );
    assert_eq!(tool_summary("Task", &json!({})), "→ Task\n");
    let long = "é".repeat(SUMMARY_BYTES);
    let summary = tool_summary("Read", &json!({"file_path": long}));
    assert!(summary.ends_with("…\n") && summary.len() < SUMMARY_BYTES + 16);
}

#[test]
fn a_provider_without_a_workspace_refuses_to_stream() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    let error = provider
        .stream(
            &request(vec![message(MessageRole::User, "hi")]),
            &CancellationToken::default(),
            &mut |_| Ok(StreamFlow::Continue),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude")
        .with_workspace(std::env::temp_dir());
    let error = provider
        .stream(
            &request(vec![message(MessageRole::System, "only system")]),
            &CancellationToken::default(),
            &mut |_| Ok(StreamFlow::Continue),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[test]
fn the_registry_offers_the_provider_when_the_operator_names_a_binary() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let without = ProviderRegistry::configured_from(credentials.clone(), |_| None).unwrap();
    assert!(
        without
            .list_providers()
            .unwrap()
            .iter()
            .all(|provider| provider.id.as_str() != CLAUDE_CODE_PROVIDER_ID)
    );

    let with = ProviderRegistry::configured_from(credentials, |name| {
        (name == CLAUDE_CODE_BINARY_ENV).then(|| " /opt/claude ".to_owned())
    })
    .unwrap();
    let provider = with
        .list_providers()
        .unwrap()
        .into_iter()
        .find(|provider| provider.id.as_str() == CLAUDE_CODE_PROVIDER_ID)
        .expect("registered");
    assert_eq!(provider.kind, ProviderKind::ClaudeCode);
    assert!(provider.is_usable());
    let models = with.list_models().unwrap();
    assert!(
        models.iter().any(
            |model| model.id.as_str() == "claude-code:opus" && !model.capabilities.tool_calling
        )
    );
    // The registry builds the provider that runs the configured binary.
    let built = with
        .create_provider(&ModelId::new("claude-code:opus"))
        .unwrap();
    assert_eq!(built.descriptor().id.as_str(), "claude-code:opus");
}

#[test]
fn only_a_plain_leading_cd_names_a_directory() {
    assert_eq!(
        led_directory("cd repositories/loom && gh issue view 442"),
        Some("repositories/loom")
    );
    assert_eq!(led_directory("  cd /tmp; ls"), Some("/tmp"));
    assert_eq!(led_directory("cd ../other\nls"), Some("../other"));
    for ignored in [
        "cd",
        "cdrom x",
        "cd - >/dev/null",
        "cd \"$HOME\" && ls",
        "cd ~/work",
        "cd *.rs",
        "ls && cd x",
        "cargo cd x",
    ] {
        assert_eq!(led_directory(ignored), None, "{ignored}");
    }
}

#[test]
fn a_relative_cd_is_resolved_against_the_directory_it_started_in() {
    assert_eq!(
        resolve(Path::new("/work/root"), "repositories/loom"),
        PathBuf::from("/work/root/repositories/loom")
    );
    assert_eq!(
        resolve(Path::new("/work/root/repositories/loom"), "../other"),
        PathBuf::from("/work/root/repositories/other")
    );
    assert_eq!(
        resolve(Path::new("/work/root"), "/tmp/x"),
        PathBuf::from("/tmp/x")
    );
}

#[test]
fn a_parked_call_is_replayed_verbatim_in_the_directory_it_asked_in() {
    let mut provider =
        ClaudeCodeProvider::new(descriptor("sonnet"), "claude").with_workspace("/work/root");
    let command = "cd /work/root/repositories/loom && sed -n 440,500p crates/loom-harness/src/\
                   claude_code.rs";
    let [asked, answered] = parked(
        "Bash",
        json!({"command": command}),
        Some("/work/root/repositories/loom"),
        CLAUDE_CODE_PERMISSION_APPROVED,
    );
    let (prompt, _) = provider.next_prompt(&request(vec![
        message(MessageRole::User, "look at the harness"),
        asked,
        answered,
    ]));
    // The input is the one that was asked about, byte for byte: the leading
    // `cd` is part of the command and is not dropped.
    assert!(
        prompt.contains(&format!("this input: {{\"command\":\"{command}\"}}")),
        "{prompt}"
    );
    // The directory the shell was in is stated, and the resumed CLI is started
    // there so the call runs where it was asked.
    assert!(
        prompt.contains("The working directory is /work/root/repositories/loom."),
        "{prompt}"
    );
    assert_eq!(provider.claude_session.as_deref(), Some("s-1"));
    assert_eq!(
        provider.shell_cwd.as_deref(),
        Some(Path::new("/work/root/repositories/loom"))
    );
}

#[test]
fn a_parked_call_without_a_recorded_directory_falls_back_to_the_workspace() {
    let mut provider =
        ClaudeCodeProvider::new(descriptor("sonnet"), "claude").with_workspace("/work/root");
    let [asked, answered] = decided("Bash", json!({"command": "make"}), "approved");
    let (prompt, _) = provider.next_prompt(&request(vec![asked, answered]));
    assert!(
        prompt.contains("The working directory is /work/root."),
        "{prompt}"
    );
    // A directory that is no longer there is not started in.
    provider.shell_cwd = Some(PathBuf::from("/nonexistent/loom"));
    assert_eq!(
        provider.spawn_cwd(Path::new("/work/root")),
        PathBuf::from("/work/root")
    );
}

#[test]
fn a_directory_outside_the_workspace_is_not_started_in() {
    let workspace = std::env::temp_dir().join(format!("loom-cwd-{}", std::process::id()));
    let inside = workspace.join("repo");
    std::fs::create_dir_all(&inside).unwrap();
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "claude");
    // An existing directory outside the workspace falls back to the workspace.
    provider.shell_cwd = Some(std::env::temp_dir());
    assert_eq!(provider.spawn_cwd(&workspace), workspace);
    // A sibling whose name only shares the prefix is outside too.
    provider.shell_cwd = Some(PathBuf::from(format!("{}-other", workspace.display())));
    assert_eq!(provider.spawn_cwd(&workspace), workspace);
    // A directory inside the workspace is kept.
    provider.shell_cwd = Some(inside.clone());
    assert_eq!(provider.spawn_cwd(&workspace), inside);
    std::fs::remove_dir_all(&workspace).unwrap();
}

/// A stand-in `claude` that plays one scripted turn. One test, because a script
/// written moments ago must not race another thread's `fork`.
#[cfg(unix)]
#[test]
fn a_turn_streams_text_reasoning_usage_and_resumes_the_conversation() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-provider-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let args_file = dir.join("args.txt");
    let count_file = dir.join("runs.txt");
    let script = dir.join("claude");
    let body = format!(
        r#"#!/bin/sh
echo "$@" >> '{args}'
printf 'env:%s|%s|%s\n' "${{CARGO_TARGET_DIR}}" "${{CARGO_INCREMENTAL}}" "${{CARGO_PROFILE_DEV_DEBUG}}" >> '{args}'
n=$(( $(cat '{count}' 2>/dev/null || echo 0) + 1 ))
echo "$n" > '{count}'
if [ "$n" -ge 3 ]; then
printf '%s\n' '{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","isUsingOverage":false,"unifiedWindows":{{"seven_day":{{"utilization":1.0,"resetsAt":1795566000,"status":"rejected"}}}}}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"","session_id":"s-9"}}'
exit 0
fi
read first
echo "$first" >> '{args}'
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"s-9","tools":[]}}'
printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"thinking_delta","thinking":"hm"}}}}}}'
printf '%s\n' '{{"type":"rate_limit_event","rate_limit_info":{{"status":"allowed","isUsingOverage":false,"unifiedWindows":{{"five_hour":{{"utilization":0.07,"resetsAt":1795566000,"status":"allowed"}}}}}}}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{"command":"ls"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"tool_use_id":"t1","type":"tool_result","content":"boom","is_error":true}}]}}}}'
printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"done"}}}},"parent_tool_use_id":null}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"s-9","usage":{{"input_tokens":3,"output_tokens":5,"cache_read_input_tokens":7,"cache_creation_input_tokens":11}}}}'
"#,
        args = args_file.display(),
        count = count_file.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut provider = ClaudeCodeProvider::new(descriptor("opus"), &script);
    provider.bind_workspace(&dir);
    let build_cache = dir.join("build-cache");
    provider.bind_build_cache(Some(&build_cache));
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "list files")]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();

    let text: String = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "done");
    let reasoning: String = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::ReasoningDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(reasoning.contains("hm"), "{reasoning}");
    assert!(reasoning.contains("→ Bash: ls"), "{reasoning}");
    assert!(reasoning.contains("✗ boom"), "{reasoning}");
    let mut limits = sink
        .events
        .iter()
        .find_map(|event| match event {
            ModelStreamEvent::Limits { limits } => Some(limits.clone()),
            _ => None,
        })
        .expect("the rate-limit line becomes a limits event");
    assert!(limits.reported_at.is_some());
    limits.reported_at = None;
    assert_eq!(
        limits,
        UsageLimits {
            status: "allowed".into(),
            windows: vec![UsageLimitWindow {
                name: "five_hour".into(),
                used_percent: Some(7),
                resets_at: Some(1_795_566_000),
                status: Some("allowed".into()),
            }],
            using_overage: false,
            reported_at: None,
        }
    );
    assert!(sink.events.contains(&ModelStreamEvent::Usage {
        usage: TokenUsage {
            input_tokens: 14,
            output_tokens: 5,
            cached_input_tokens: 7,
        },
    }));
    assert_eq!(
        sink.events.last(),
        Some(&ModelStreamEvent::Completed {
            reason: FinishReason::Stop
        })
    );
    assert_eq!(provider.claude_session.as_deref(), Some("s-9"));
    assert_eq!(provider.delivered, 2);
    // The reply records the conversation, so a provider built after a
    // restart can resume it.
    assert!(sink.events.contains(&ModelStreamEvent::ProviderSession {
        id: "claude-code:s-9".to_owned()
    }));

    // The request the script saw: the alias, the first prompt, and the first line.
    let seen = std::fs::read_to_string(&args_file).unwrap();
    assert!(seen.contains("--model opus"), "{seen}");
    assert!(seen.contains("--permission-mode acceptEdits"), "{seen}");
    assert!(seen.contains("list files"), "{seen}");
    // The CLI's builds land in the session cache, bounded like the tool's own.
    let expected_env = format!("env:{}|0|0", build_cache.to_string_lossy());
    assert!(
        seen.contains(&expected_env),
        "the CLI must build into '{}': {seen}",
        build_cache.display()
    );

    // A second turn continues the CLI's conversation.
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![
                message(MessageRole::User, "list files"),
                message(MessageRole::Assistant, "done"),
                message(MessageRole::User, "again"),
            ]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let seen = std::fs::read_to_string(&args_file).unwrap();
    assert!(seen.contains("--resume s-9"), "{seen}");
    assert!(seen.contains("again"), "{seen}");

    // A turn cancelled before it starts ends as cancelled without running the
    // CLI, so the blocked turn below is the script's third run.
    let token = CancellationToken::default();
    token.cancel();
    let error = provider
        .stream(
            &request(vec![
                message(MessageRole::User, "list files"),
                message(MessageRole::Assistant, "done"),
                message(MessageRole::User, "again"),
                message(MessageRole::Assistant, "done"),
                message(MessageRole::User, "third"),
            ]),
            &token,
            &mut |_| Ok(StreamFlow::Continue),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RequestCancelled);

    // A blocked account fails the turn with the reason, instead of ending it
    // as a completed turn with no reply, and the limits still reach the sink.
    let mut sink = loom_model::CollectingSink::default();
    let error = provider
        .stream(
            &request(vec![
                message(MessageRole::User, "list files"),
                message(MessageRole::Assistant, "done"),
                message(MessageRole::User, "again"),
                message(MessageRole::Assistant, "done"),
                message(MessageRole::User, "third"),
                message(MessageRole::Assistant, "done"),
                message(MessageRole::User, "fourth"),
            ]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ProviderUnavailable);
    assert!(
        error
            .message
            .starts_with("Claude Code usage limit reached: the Weekly window"),
        "{}",
        error.message
    );
    assert!(
        sink.events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::Limits { limits } if limits.status == "rejected"
        )),
        "the rejected limits reach the card before the turn fails"
    );
    assert!(
        !sink
            .events
            .iter()
            .any(|event| matches!(event, ModelStreamEvent::Completed { .. })),
        "a blocked turn never reports completion"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_binary_is_reported_by_the_health_check() {
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), "/nonexistent/claude");
    let error = provider.health_check().unwrap_err();
    assert_eq!(error.code, ErrorCode::ProviderUnavailable);
    provider.reset();
    assert_eq!(provider.delivered, 0);
}

#[cfg(unix)]
#[test]
fn a_tool_that_needs_approval_ends_the_turn_and_runs_once_approved() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-approval-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("log.txt");
    let script = dir.join("claude");
    // Both turns ask for the same command; the second also sees the answer.
    let body = format!(
        r#"#!/bin/sh
echo "$@" >> '{log}'
case "$*" in
  *'--resume gone'*) echo "No conversation found with session ID: gone" >&2; exit 1;;
esac
read first
echo "$first" >> '{log}'
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"s-4","tools":[]}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_4","name":"Bash","input":{{"command":"make"}}}}]}}}}'
printf '%s\n' '{{"type":"control_request","request_id":"r1","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"make"}}}}}}'
while read line; do
  echo "$line" >> '{log}'
  case "$line" in
    *'"behavior":"allow"'*)
      printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_4","content":"ok","is_error":false}}]}}}}'
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s-4","usage":{{}}}}'
      exit 0;;
    *'"behavior":"deny"'*) ;;
    *interrupt*)
      printf '%s\n' '{{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s-4","usage":{{}}}}'
      exit 0;;
  esac
done
"#,
        log = log.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    let user = message(MessageRole::User, "build it");
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![user.clone()]),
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
        .expect("the turn asks for approval");
    assert_eq!(call.name, CLAUDE_CODE_PERMISSION_TOOL);
    assert_eq!(call.arguments["tool"], "Bash");
    assert_eq!(call.arguments["input"], json!({"command": "make"}));
    assert_eq!(call.arguments["claude_session"], "s-4");
    // The call the CLI asked about is kept, so the resumed turn can hold it to
    // reporting the result of that exact call.
    assert_eq!(call.arguments["claude_tool_use"], "toolu_4");
    assert_eq!(
        sink.events.last(),
        Some(&ModelStreamEvent::Completed {
            reason: FinishReason::ToolCall
        })
    );
    assert_eq!(provider.delivered, 2);

    let mut asked = message(MessageRole::Assistant, "");
    asked.tool_calls = vec![call.clone()];
    let mut answer = message(MessageRole::Tool, CLAUDE_CODE_PERMISSION_APPROVED);
    answer.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answer.tool_call_id = Some(call.id);
    let history = vec![user, asked, answer];
    assert_eq!(
        approved_inputs(&history),
        vec![("Bash".to_owned(), json!({"command": "make"}))]
    );

    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(history.clone()),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(
        sink.events.last(),
        Some(&ModelStreamEvent::Completed {
            reason: FinishReason::Stop
        })
    );
    // The kept process is answered in place: one launch, no resume, and no
    // approval note replayed as a new user turn.
    let seen = std::fs::read_to_string(&log).unwrap();
    assert_eq!(seen.matches("--output-format").count(), 1, "{seen}");
    assert!(!seen.contains("--resume"), "{seen}");
    assert!(!seen.contains("The user approved Bash"), "{seen}");
    assert!(seen.contains("\"behavior\":\"allow\""), "{seen}");
    assert!(
        sink.events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ReasoningDelta { text } if text.contains("answered in place: approved")
        )),
        "{:?}",
        sink.events
    );

    // A rejection is told to the CLI and grants nothing.
    let mut declined = history;
    declined[2].content = "tool call rejected by the user".to_owned();
    assert!(approved_inputs(&declined).is_empty());
    let (prompt, _) = provider.next_prompt(&request(declined.clone()));
    assert!(prompt.contains("The user declined Bash"), "{prompt}");
    // A provider built for the resumed run, or after a worker restart, finds
    // the CLI session in the parked call and continues it.
    provider.reset();
    let (prompt, _) = provider.next_prompt(&request(declined.clone()));
    assert_eq!(provider.claude_session.as_deref(), Some("s-4"));
    assert!(
        prompt.starts_with("[Loom] The user declined Bash"),
        "{prompt}"
    );
    assert!(!prompt.contains("[User] build it"), "{prompt}");
    // A recorded session the CLI no longer has falls back to a recap once,
    // instead of failing every retry on the same id.
    let mut gone = declined.clone();
    gone[1].tool_calls[0].arguments["claude_session"] = json!("gone");
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    std::fs::write(&log, "").unwrap();
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(&request(gone), &CancellationToken::default(), &mut sink)
        .unwrap();
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(seen.contains("--resume gone"), "{seen}");
    assert!(seen.contains("[User] build it"), "{seen}");
    assert_eq!(provider.claude_session.as_deref(), Some("s-4"));
    // A transcript from before the session was recorded falls back to a recap.
    let mut older = declined;
    older[1].tool_calls[0]
        .arguments
        .as_object_mut()
        .unwrap()
        .remove("claude_session");
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    let (prompt, _) = provider.next_prompt(&request(older));
    assert!(provider.claude_session.is_none());
    assert!(
        prompt.contains("[User] build it") && prompt.contains("declined Bash"),
        "{prompt}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An approval the CLI answers but never runs used to complete the turn with
/// only the bare `approved` answer in the transcript, so the caller could not
/// tell that the call never executed. It must fail the turn, naming the call.
#[cfg(unix)]
#[test]
fn an_approved_call_the_cli_never_runs_is_an_error() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-unrun-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("claude");
    // The CLI asks about the command and, once allowed, ends its turn: no
    // result is ever reported for the call the person approved.
    std::fs::write(
        &script,
        r#"#!/bin/sh
read first
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-5","tools":[]}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_5","name":"Bash","input":{"command":"make"}}]}}'
printf '%s\n' '{"type":"control_request","request_id":"r5","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"make"}}}'
while read line; do
  case "$line" in
    *'"behavior":"allow"'*)
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"finished"}}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"finished","session_id":"s-5","usage":{}}'
      exit 0;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    let user = message(MessageRole::User, "build it");
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![user.clone()]),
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
        .expect("the turn asks for approval");

    // The person approves, and the resumed CLI answers in place.
    let mut asked = message(MessageRole::Assistant, "");
    asked.tool_calls = vec![call.clone()];
    let mut answer = message(MessageRole::Tool, CLAUDE_CODE_PERMISSION_APPROVED);
    answer.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answer.tool_call_id = Some(call.id);
    let history = vec![user, asked, answer];

    let mut sink = loom_model::CollectingSink::default();
    let error = provider
        .stream(&request(history), &CancellationToken::default(), &mut sink)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ProviderUnavailable);
    assert!(
        error.message.contains("approved Bash: make"),
        "the error names the call that never ran: {}",
        error.message
    );
    assert!(
        error.message.contains("no execution result"),
        "{}",
        error.message
    );
    assert!(
        !sink
            .events
            .iter()
            .any(|event| matches!(event, ModelStreamEvent::Completed { .. })),
        "a turn whose approval ran nothing never completes: {:?}",
        sink.events
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn an_approved_call_the_cli_refuses_itself_still_answers_the_caller() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-refused-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("claude");
    // The CLI asks, is allowed, and then refuses the call on its own, which it
    // reports as an outcome rather than leaving the approval unanswered.
    std::fs::write(
        &script,
        r#"#!/bin/sh
read first
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-6","tools":[]}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_6","name":"Bash","input":{"command":"make"}}]}}'
printf '%s\n' '{"type":"control_request","request_id":"r6","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"make"}}}'
while read line; do
  case "$line" in
    *'"behavior":"allow"'*)
      printf '%s\n' '{"type":"system","subtype":"permission_denied","tool_use_id":"toolu_6","tool_name":"Bash","message":"denied by settings"}'
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"not allowed"}}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"not allowed","session_id":"s-6","usage":{}}'
      exit 0;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    let user = message(MessageRole::User, "build it");
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![user.clone()]),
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
        .expect("the turn asks for approval");

    let mut asked = message(MessageRole::Assistant, "");
    asked.tool_calls = vec![call.clone()];
    let mut answer = message(MessageRole::Tool, CLAUDE_CODE_PERMISSION_APPROVED);
    answer.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answer.tool_call_id = Some(call.id);
    let history = vec![user, asked, answer];

    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(&request(history), &CancellationToken::default(), &mut sink)
        .unwrap();
    assert_eq!(
        sink.events.last(),
        Some(&ModelStreamEvent::Completed {
            reason: FinishReason::Stop
        }),
        "the CLI's own refusal is the answer, so the turn completes"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_parked_call_runs_again_in_the_directory_the_shell_moved_to() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-shell-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("repositories/loom")).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let log = dir.join("log.txt");
    let count = dir.join("runs.txt");
    let script = dir.join("claude");
    // The first run moves its shell and then asks; the second says where it was
    // started and what it was told.
    let body = format!(
        r#"#!/bin/sh
echo "launch $*" >> '{log}'
echo "started in $(pwd)" >> '{log}'
read first
echo "prompt $first" >> '{log}'
printf '%s\n' "{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-7\",\"cwd\":\"$(pwd)\",\"tools\":[]}}"
if [ ! -f '{count}' ]; then
  : > '{count}'
  printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{"command":"cd repositories/loom && cat Cargo.toml"}}}}]}}}}'
  printf '%s\n' '{{"type":"control_request","request_id":"r1","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"cargo test -p loom-harness"}}}}}}'
  while read line; do
    echo "answer $line" >> '{log}'
    case "$line" in
      *'"behavior":"allow"'*)
        printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s-7"}}'
        exit 0;;
    esac
  done
fi
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"t2","name":"Bash","input":{{"command":"cargo test -p loom-harness"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t2","content":"ok","is_error":false}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"resumed","session_id":"s-7"}}'
"#,
        log = log.display(),
        count = count.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![message(MessageRole::User, "check the harness")]),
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
        .expect("the turn asks for approval");
    assert_eq!(
        call.arguments["input"],
        json!({"command": "cargo test -p loom-harness"})
    );
    // The shell moved to repositories/loom before it asked, so that is the
    // directory the call was asked in.
    let shell_cwd = format!("{}/repositories/loom", dir.display());
    assert_eq!(call.arguments["shell_cwd"], json!(shell_cwd));

    // The run that finishes the call has no kept process and starts a new CLI:
    // it starts where the call was asked to run, and says so, because a fresh
    // CLI does not inherit the directory.
    let mut asked = message(MessageRole::Assistant, "");
    asked.tool_calls = vec![call.clone()];
    let mut answer = message(MessageRole::Tool, CLAUDE_CODE_PERMISSION_APPROVED);
    answer.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answer.tool_call_id = Some(call.id);
    let history = vec![
        message(MessageRole::User, "check the harness"),
        asked,
        answer,
    ];
    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    // A different pool key, as another worker instance has: no kept process.
    provider.bind_build_cache(Some(&dir.join("build-cache")));
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(&request(history), &CancellationToken::default(), &mut sink)
        .unwrap();

    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(seen.contains(&format!("started in {shell_cwd}")), "{seen}");
    assert!(seen.contains("--resume s-7"), "{seen}");
    assert!(
        seen.contains(&format!("The working directory is {shell_cwd}.")),
        "{seen}"
    );
    assert!(
        seen.contains("this input: {\"command\":\"cargo test -p loom-harness\"}"),
        "{seen}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_later_turn_reuses_the_running_process_only_for_its_own_transcript() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("log.txt");
    let script = dir.join("claude");
    let body = format!(
        r#"#!/bin/sh
echo "launch $*" >> '{log}'
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"s-9","tools":[]}}'
while read line; do
  echo "$line" >> '{log}'
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s-9","usage":{{}}}}'
done
"#,
        log = log.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launches = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches("launch ")
            .count()
    };
    let turn = |messages: Vec<ModelMessage>| {
        let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
        provider.bind_workspace(&dir);
        let mut sink = loom_model::CollectingSink::default();
        provider
            .stream(&request(messages), &CancellationToken::default(), &mut sink)
            .unwrap();
        assert_eq!(
            sink.events.last(),
            Some(&ModelStreamEvent::Completed {
                reason: FinishReason::Stop
            })
        );
    };

    // Each run builds a new provider, as the runtime does; the process stays.
    turn(vec![message(MessageRole::User, "first")]);
    turn(vec![
        message(MessageRole::User, "first"),
        message(MessageRole::Assistant, "ok"),
        message(MessageRole::User, "second"),
    ]);
    assert_eq!(launches(), 1);
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(
        seen.contains("second") && !seen.contains("[User] first"),
        "{seen}"
    );

    // The runtime may replace older history with a summary; the process still
    // serves the transcript and is sent only the new message.
    turn(vec![
        message(
            MessageRole::User,
            "Earlier conversation (lossy excerpts): first",
        ),
        message(MessageRole::User, "second"),
        message(MessageRole::Assistant, "ok"),
        message(MessageRole::User, "third"),
    ]);
    assert_eq!(launches(), 1);
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(
        seen.contains("third") && !seen.contains("lossy excerpts"),
        "{seen}"
    );

    // A transcript the process has not seen gets a process of its own.
    turn(vec![message(MessageRole::User, "elsewhere")]);
    assert_eq!(launches(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_reports_the_declared_aliases_without_an_endpoint() {
    let registry = ProviderRegistry::new();
    let config = ProviderConfig::claude_code("claude");
    let declared = config.models.clone();
    registry.register(config).unwrap();
    let found = registry
        .discover_models(&ProviderId::new(loom_model::CLAUDE_CODE_PROVIDER_ID))
        .unwrap();
    assert_eq!(found, declared);
}

#[test]
fn only_a_permission_request_the_cli_still_waits_on_is_open() {
    let ask = |id: &str| ClaudeEvent::PermissionRequest {
        request_id: id.to_owned(),
        tool_name: "Bash".to_owned(),
        input: json!({"command": id}),
        description: None,
    };
    let cancel = |id: &str| ClaudeEvent::PermissionCancelled {
        request_id: id.to_owned(),
    };
    let call = |id: &str, command: &str| ClaudeEvent::ToolUse {
        id: id.to_owned(),
        name: "Bash".to_owned(),
        input: json!({"command": command}),
        parent_tool_use_id: None,
    };
    assert_eq!(unanswered_permission(Vec::new()), None);
    assert_eq!(unanswered_permission(vec![ask("r1"), cancel("r1")]), None);
    assert_eq!(
        unanswered_permission(vec![ask("r1"), cancel("r0")]).map(|open| open.request_id),
        Some("r1".to_owned())
    );
    assert_eq!(
        unanswered_permission(vec![
            call("toolu_1", "r1"),
            ask("r1"),
            cancel("r1"),
            call("toolu_other", "else"),
            call("toolu_2", "r2"),
            ask("r2"),
        ]),
        Some(OpenRequest {
            request_id: "r2".to_owned(),
            tool: "Bash".to_owned(),
            input: json!({"command": "r2"}),
            tool_use_id: Some("toolu_2".to_owned()),
        })
    );
    assert_eq!(
        unanswered_permission(vec![ask("r3")]).and_then(|open| open.tool_use_id),
        None
    );
}

/// A background command can finish after a turn, and the CLI then starts a
/// turn of its own that asks for a tool while no Loom turn is reading. That
/// request used to be dropped with the rest of the output between turns, so
/// the CLI waited for an answer forever and the next turn never ended. It
/// must become the next turn's approval, with the new message sent after.
#[cfg(unix)]
#[test]
fn a_tool_the_cli_asks_for_between_turns_is_put_to_the_person() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("loom-claude-between-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let seen = dir.join("seen.txt");
    let asked = dir.join("asked");
    let script = dir.join("claude");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
read first
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"s-9","tools":[]}}'
printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"started"}}}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"started","session_id":"s-9","usage":{{}}}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_9","name":"Bash","input":{{"command":"wait-for-ci"}}}}]}}}}'
printf '%s\n' '{{"type":"control_request","request_id":"r9","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"wait-for-ci"}}}}}}'
touch '{asked}'
while read line; do
  case "$line" in
    *'"behavior":"allow"'*)
      printf '%s\n' '{{"type":"user","message":{{"content":[{{"tool_use_id":"toolu_9","type":"tool_result","content":"ci: done"}}]}}}}'
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ci is done","session_id":"s-9","usage":{{}}}}'
      read next
      echo "$next" >> '{seen}'
      printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"all good"}}}}}}'
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"all good","session_id":"s-9","usage":{{}}}}'
      exit 0;;
    *) echo "$line" >> '{seen}';;
  esac
done
"#,
            seen = seen.display(),
            asked = asked.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    let start = message(MessageRole::User, "release it");
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![start.clone()]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    // The CLI's own turn asks for the tool after this one ended.
    for _ in 0..500 {
        if asked.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(asked.exists(), "the fake CLI never asked");
    // The request is written just before the marker; let the reader take it.
    std::thread::sleep(Duration::from_millis(50));

    let reply = message(MessageRole::Assistant, "started");
    let status = message(MessageRole::User, "status?");
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![start.clone(), reply.clone(), status.clone()]),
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
        .expect("the waiting request is put to the person");
    assert_eq!(call.arguments["input"], json!({"command": "wait-for-ci"}));
    assert_eq!(
        sink.events.last(),
        Some(&ModelStreamEvent::Completed {
            reason: FinishReason::ToolCall
        })
    );

    // Approved: the CLI finishes its own turn, then answers the new message.
    let mut asked = message(MessageRole::Assistant, "");
    asked.tool_calls = vec![call.clone()];
    let mut answer = message(MessageRole::Tool, CLAUDE_CODE_PERMISSION_APPROVED);
    answer.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answer.tool_call_id = Some(call.id);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(
            &request(vec![start, reply, status, asked, answer]),
            &CancellationToken::default(),
            &mut sink,
        )
        .unwrap();
    let text: String = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("all good"), "{text}");
    let seen = std::fs::read_to_string(&seen).unwrap();
    assert!(seen.contains("status?"), "{seen}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_rejected_resume_result_falls_back_to_a_recap_keeping_parked_approval_and_user_messages() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "loom-claude-resume-err-result-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let log = dir.join("log.txt");
    let script = dir.join("claude");
    // Reject `--resume s-stale` via an `is_error: true` result event (rather
    // than exiting before emitting), then accept the fresh recap launch.
    let body = format!(
        r#"#!/bin/sh
echo "launch $*" >> '{log}'
read first
echo "prompt $first" >> '{log}'
case "$*" in
  *"--resume s-stale"*)
    printf '%s\n' '{{"type":"result","subtype":"error","is_error":true,"result":"No conversation found with session ID: s-stale"}}'
    exit 0;;
esac
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"s-fresh","tools":[]}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"t9","name":"Bash","input":{{"command":"cargo test"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t9","content":"ok","is_error":false}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ran tests and answered","session_id":"s-fresh"}}'
"#,
        log = log.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let call = ToolCall {
        id: ToolCallId::new(),
        name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
        arguments: json!({
            "tool": "Bash",
            "input": { "command": "cargo test" },
            "claude_session": "s-stale",
            "shell_cwd": dir.display().to_string(),
        }),
    };
    let mut asked = message(MessageRole::Assistant, "");
    asked.provider_session = Some("claude-code:s-stale".to_owned());
    asked.tool_calls = vec![call.clone()];
    let mut answer = message(MessageRole::Tool, CLAUDE_CODE_PERMISSION_APPROVED);
    answer.name = Some(CLAUDE_CODE_PERMISSION_TOOL.to_owned());
    answer.tool_call_id = Some(call.id);

    let history = vec![
        message(MessageRole::User, "run the suite"),
        asked,
        message(MessageRole::User, "status?"),
        message(MessageRole::User, "and check tests"),
        answer,
    ];

    let mut provider = ClaudeCodeProvider::new(descriptor("sonnet"), &script);
    provider.bind_workspace(&dir);
    let mut sink = loom_model::CollectingSink::default();
    provider
        .stream(&request(history), &CancellationToken::default(), &mut sink)
        .unwrap();

    let sessions: Vec<&str> = sink
        .events
        .iter()
        .filter_map(|event| match event {
            ModelStreamEvent::ProviderSession { id } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !sessions.contains(&"claude-code:s-stale"),
        "stale session id must not be emitted on rejected resume: {sessions:?}"
    );
    assert!(
        sessions.contains(&"claude-code:s-fresh"),
        "fresh session id must be reported after recap fallback: {sessions:?}"
    );
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(seen.contains("--resume s-stale"), "{seen}");
    assert!(
        seen.contains("[Assistant called Bash: cargo test]"),
        "{seen}"
    );
    assert!(seen.contains("[Loom] The user approved Bash"), "{seen}");
    assert!(seen.contains("status?"), "{seen}");
    assert!(seen.contains("and check tests"), "{seen}");
    assert!(
        seen.contains("while the call waited for approval"),
        "{seen}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
