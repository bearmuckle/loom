use super::*;
use loom_protocol::WorkspaceChangeKind;

#[test]
fn a_low_detail_read_asks_for_replies_only() {
    let request = session_events_request(
        AgentSessionId::new(),
        None,
        None,
        OutputDetail::Low.activity_detail(false),
    );
    let ClientRequest::Events(EventsRequest::GetSessionEvents {
        activity_detail, ..
    }) = request.request
    else {
        panic!("expected a session events request");
    };
    assert_eq!(activity_detail, loom_protocol::ActivityDetail::Replies);
}

#[test]
fn source_labels_stay_short_and_name_the_owner() {
    assert_eq!(
        source_context_label("https://github.com/bearmuckle/loom.git"),
        "bearmuckle/loom"
    );
    assert_eq!(
        source_context_label("git@github.com:bearmuckle/loom.git"),
        "bearmuckle/loom"
    );
    assert_eq!(source_context_label("/home/bjorn/src/loom"), "src/loom");
    assert_eq!(source_context_label("/srv/project/"), "srv/project");
    assert_eq!(source_context_label("loom"), "loom");
    assert_eq!(source_context_label("   "), "Unknown source");
}

#[test]
fn relative_time_buckets() {
    let now = 1_000_000_000u64;
    assert_eq!(relative_time(now, now), "just now");
    assert_eq!(relative_time(now - 60_000, now), "1m ago");
    assert_eq!(relative_time(now - 120_000, now), "2m ago");
    assert_eq!(relative_time(now - 3_600_000, now), "1h ago");
    assert_eq!(relative_time(now - 86_400_000, now), "1d ago");
    assert_eq!(relative_time(now - 604_800_000, now), "1w ago");
}

#[test]
fn sizing_and_formatting_helpers() {
    assert_eq!(composer_height("", false), 28.0);
    assert_eq!(composer_height("a\nb", false), 48.0);
    // Both layouts clamp a long draft to their own maximum height.
    assert_eq!(composer_height(&"x\n".repeat(20), false), 168.0);
    assert_eq!(composer_height("", true), 44.0);
    assert_eq!(composer_height("a\nb", true), 64.0);
    assert_eq!(composer_height(&"x\n".repeat(20), true), 184.0);
    assert_eq!(format_bytes(None), "n/a");
    assert_eq!(format_bytes(Some(1024)), "1.0 KiB");
    assert_eq!(format_bytes(Some(1 << 20)), "1.0 MiB");
    assert_eq!(format_bytes(Some(1 << 30)), "1.0 GiB");
    assert_eq!(format_percentage(None), "n/a");
    assert_eq!(format_percentage(Some(50)), "50%");
    assert_eq!(format_percentage(Some(101)), "n/a");
    assert_eq!(format_duration(500), "500ms");
    assert_eq!(format_duration(1_500), "1.5s");
    assert_eq!(format_duration(65_000), "1m 5s");
}

#[test]
fn labels_and_pulse_adjustments() {
    assert_eq!(run_state_label(None), "Ready");
    assert_eq!(run_state_label(Some(AgentRunState::Executing)), "Working");
    assert_eq!(run_state_label(Some(AgentRunState::Completed)), "Complete");
    assert_eq!(change_kind_label(WorkspaceChangeKind::Created), "New");
    assert_eq!(change_kind_label(WorkspaceChangeKind::Deleted), "Removed");
    assert_eq!(change_kind_label(WorkspaceChangeKind::Modified), "Updated");
    assert_eq!(adjusted_cpu_pulse_threshold(50, 100), 100);
    assert_eq!(adjusted_cpu_pulse_threshold(10, -100), 0);
}

#[test]
fn run_queue_timeout_steps_in_minutes_and_clamps() {
    assert_eq!(adjusted_run_admission_timeout_secs(1800, 5), 2100);
    assert_eq!(adjusted_run_admission_timeout_secs(1800, -5), 1500);
    assert_eq!(
        adjusted_run_admission_timeout_secs(loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS, 5),
        loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS
    );
    assert_eq!(
        adjusted_run_admission_timeout_secs(loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS, -5),
        loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS
    );
}

#[test]
fn composer_token_replacement() {
    assert_eq!(replace_command_token("/old rest", "new"), "/new rest");
    assert_eq!(replace_command_token("/old", "new"), "/new ");
    assert_eq!(replace_last_token("hello wo", "world"), "hello world");
    assert_eq!(replace_last_token("", "world"), "world");
}

#[test]
fn tool_helpers() {
    assert_eq!(tool_element_id(1, 2), (1u64 << 32) | 2);
    assert_eq!(tool_group_label("read_file", 3), "Read 3 files");
    assert_eq!(tool_group_label("unknown", 2), "unknown × 2");
    assert_eq!(reasoning_preview("  a   b  "), "a b");
    let long = "x".repeat(120);
    assert!(reasoning_preview(&long).ends_with('…'));
    assert_eq!(compact_activity_text("abcdef", 3), "abc…");
    assert_eq!(compact_activity_text("ab", 3), "ab");
}

#[test]
fn search_hits_are_counted_and_shown_without_expanding() {
    let output = "src/lib.rs:12:let needle = 1;\nsrc/lib.rs-13-context\nsrc/main.rs:4:needle()\n";
    assert_eq!(search_hit_count(output), 2);
    // Context lines and content containing colons are not matches.
    assert_eq!(search_hit_count("src/lib.rs-13-let x: u32\n"), 0);
    assert_eq!(search_hit_count(""), 0);

    let part = |title: &str, detail: Option<&str>, output: Option<&str>| ToolPart {
        id: ToolCallId::new(),
        name: "search_text".to_owned(),
        title: title.to_owned(),
        status: ToolPartStatus::Completed,
        detail: detail.map(str::to_owned),
        output: output.map(str::to_owned),
        elapsed_ms: None,
        approval_pending: false,
        policy: None,
    };

    assert_eq!(
        tool_display_title(&part("Search \"needle\"", None, Some(output))),
        "Search \"needle\" · 2 hits"
    );
    // A restored title is generic; the query survives in the detail line.
    assert_eq!(
        tool_display_title(&part("Search text", Some("\"needle\""), Some(output))),
        "Search \"needle\" · 2 hits"
    );
    assert_eq!(
        tool_display_title(&part("Search \"needle\"", None, Some(""))),
        "Search \"needle\" · no hits"
    );
    // Without a result body the query still shows, with no count to invent.
    assert_eq!(
        tool_display_title(&part("Search \"needle\"", None, None)),
        "Search \"needle\""
    );
    // A query-less search has nothing to summarize and keeps its title.
    assert_eq!(
        tool_display_title(&part("Search text", None, None)),
        "Search text"
    );
}

#[test]
fn command_display_is_one_truncated_line() {
    let part = |detail: Option<&str>| ToolPart {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        title: "Run tests".to_owned(),
        status: ToolPartStatus::Completed,
        detail: detail.map(str::to_owned),
        output: Some("test result: ok".to_owned()),
        elapsed_ms: None,
        approval_pending: false,
        policy: None,
    };

    assert_eq!(
        tool_display_title(&part(Some("cargo test --workspace\nDirectory: repo"))),
        "cargo test --workspace"
    );
    // Long commands are cut to keep the row on one line.
    let long = format!("mytool {}", "x".repeat(200));
    let title = tool_display_title(&part(Some(&long)));
    assert!(title.ends_with('…'));
    assert_eq!(title.chars().count(), COMMAND_TITLE_LIMIT + 1);
    // Without a command line the human title is the fallback.
    assert_eq!(tool_display_title(&part(None)), "Run tests");
    // The command is the row title, so expansion only adds the rest.
    assert_eq!(
        tool_display_detail(&part(Some("cargo test --workspace\nDirectory: repo"))).as_deref(),
        Some("Directory: repo")
    );
    assert_eq!(tool_display_detail(&part(Some("cargo test"))), None);
    // Other tools keep their detail untouched.
    let read = ToolPart {
        id: ToolCallId::new(),
        name: "read_file".to_owned(),
        title: "Read src/lib.rs".to_owned(),
        status: ToolPartStatus::Completed,
        detail: Some("Lines 10–20".to_owned()),
        output: None,
        elapsed_ms: None,
        approval_pending: false,
        policy: None,
    };
    assert_eq!(tool_display_detail(&read).as_deref(), Some("Lines 10–20"));
}

#[test]
fn only_tools_with_something_to_reveal_offer_a_disclosure() {
    let part =
        |name: &str, status: ToolPartStatus, detail: Option<&str>, output: Option<&str>| ToolPart {
            id: ToolCallId::new(),
            name: name.to_owned(),
            title: "row".to_owned(),
            status,
            detail: detail.map(str::to_owned),
            output: output.map(str::to_owned),
            elapsed_ms: None,
            approval_pending: false,
            policy: None,
        };

    // A successful read hides its output and has no range: nothing to expand.
    assert!(!tool_has_body(&part(
        "read_file",
        ToolPartStatus::Completed,
        None,
        Some("fn main() {}")
    )));
    // A range is worth expanding.
    assert!(tool_has_body(&part(
        "read_file",
        ToolPartStatus::Completed,
        Some("Lines 1–2"),
        Some("fn main() {}")
    )));
    // A workspace-derived result is still not repeated, so a failed read
    // has no body: the reason note under the row carries the error.
    assert!(!tool_has_body(&part(
        "read_file",
        ToolPartStatus::Failed,
        None,
        Some("No such file or directory")
    )));
    // A failed result that exists nowhere else is shown, so the whole error
    // behind the row's reason note can be read.
    assert!(tool_has_body(&part(
        "web_search",
        ToolPartStatus::Failed,
        None,
        Some("request failed")
    )));
    // A command without a working directory is only its own row title.
    assert!(!tool_has_body(&part(
        "run_command",
        ToolPartStatus::Completed,
        Some("cargo test"),
        Some("test result: ok")
    )));
    assert!(tool_has_body(&part(
        "run_command",
        ToolPartStatus::Completed,
        Some("cargo test\nDirectory: repo"),
        Some("test result: ok")
    )));
    // A result that exists nowhere else is always kept.
    assert!(tool_has_body(&part(
        "web_search",
        ToolPartStatus::Completed,
        None,
        Some(r#"{"results":[]}"#)
    )));
    assert!(!tool_has_body(&part(
        "web_search",
        ToolPartStatus::Completed,
        None,
        Some("")
    )));
}

#[test]
fn command_formatting() {
    assert_eq!(command_line("cargo", &["test".to_owned()]), "cargo test");
    assert_eq!(
        command_line("echo", &["hello world".to_owned()]),
        "echo 'hello world'"
    );
    assert_eq!(command_purpose("cargo", &["test".to_owned()]), "Run tests");
    assert_eq!(
        command_purpose("git", &["status".to_owned()]),
        "Inspect repository changes"
    );
    assert_eq!(
        command_purpose("sh", &["-c".to_owned(), "cargo test".to_owned()]),
        "Run tests"
    );
    assert!(command_purpose("mystery", &["sub".to_owned()]).starts_with("Run mystery"));
    assert!(is_redundant_completion_summary("Completed task: x"));
    assert!(!is_redundant_completion_summary("Did x"));
}

#[test]
fn worker_url_safety() {
    assert_eq!(
        safe_worker_url_label("wss://user:pass@host/ws?token=x"),
        "wss://host/ws"
    );
    assert!(worker_url_embeds_credential("wss://user:pass@host/ws"));
    assert!(worker_url_embeds_credential(
        "wss://host/ws?access_token=secret"
    ));
    assert!(!worker_url_embeds_credential("wss://host/ws"));
    assert!(!worker_url_embeds_credential("wss://host/ws?keep=1"));
}

#[test]
fn json_field_extraction() {
    let value = serde_json::json!({ "a": "x", "b": 2 });
    assert_eq!(string_field(&value, "a"), Some("x".to_owned()));
    assert_eq!(string_field(&value, "b"), None);
    assert_eq!(string_argument(&value, "a"), Some("x".to_owned()));
    assert_eq!(string_argument(&value, "missing"), None);
}
