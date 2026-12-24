use super::{
    AboutBackend, AboutLink, AgentActivityData, AgentActivityRecord, AgentActivityStatus,
    CompletionKind, FileActivityOperation, LOOM_REPOSITORY_URL, MAX_RUN_FAILURE_REASON_CHARS,
    ToolPart, ToolPartStatus, about_backend, about_backend_label, about_build_version,
    about_git_revision, about_links, about_platform_label, about_protocol, about_version_label,
    action_kind_label, activity_output, agent_question, approval_policy_status_text,
    change_kind_label, command_line, command_purpose, commands_matching, completion_for_value,
    disconnected_screen, endpoint_host, endpoint_label, has_block_markdown, humanize_tool_output,
    is_redundant_completion_summary, run_failure_reason, run_state_color, run_state_label,
    session_is_active, session_status_pill, source_mount_path, tool_denial_count, tool_detail,
    tool_failure_count, tool_failure_reason, tool_group_label, tool_group_status, tool_icon,
    tool_needs_attention, tool_outcome_notes, tool_part_from_activity, tool_part_from_policy,
    tool_policy_note, tool_shows_output, tool_status, tool_title, tool_title_for_activity,
    tool_usage_label, tool_usage_summary,
};
use gpui_kit::assets::IconName as AssetIconName;
use loom_core::{
    ActionKind, ActivityId, AgentSessionState, PolicyDecision, PolicyEvaluation, ProtocolVersion,
    RunId, Timestamp,
};
use loom_model::{ModelId, ToolCall};
use loom_protocol::{AgentActivityKind, AgentRunState, ApprovalPolicyApplyScope, ToolResult};
use serde_json::json;

use crate::state::{MAX_QUESTION_CHOICE_BYTES, MAX_QUESTION_CHOICES};

fn activity(data: AgentActivityData) -> AgentActivityRecord {
    AgentActivityRecord {
        id: ActivityId::new(),
        run_id: RunId::new(),
        timeline_ordinal: 0,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::ToolCall,
        status: AgentActivityStatus::Completed,
        started_at: Timestamp::from_unix_millis(0),
        completed_at: None,
        elapsed_ms: None,
        data,
    }
}

fn call(name: &str) -> ToolCall {
    ToolCall {
        id: loom_core::ToolCallId::new(),
        name: name.to_owned(),
        arguments: json!({"path":"src/lib.rs"}),
    }
}

#[test]
fn source_mount_paths_are_readable_and_unique() {
    assert_eq!(
        source_mount_path("sources", "/home/me/My Project", &[]),
        "sources/my-project"
    );
    assert_eq!(
        source_mount_path("repositories", "owner/loom.git", &[]),
        "repositories/loom"
    );
    assert_eq!(
        source_mount_path("sources", "/tmp/repo/", &[]),
        "sources/repo"
    );
    let existing = vec!["sources/repo".to_owned()];
    assert_eq!(
        source_mount_path("sources", "/tmp/repo", &existing),
        "sources/repo-2"
    );
    let existing = vec!["sources/repo".to_owned(), "sources/repo-2".to_owned()];
    assert_eq!(
        source_mount_path("sources", "/tmp/repo", &existing),
        "sources/repo-3"
    );
    assert_eq!(source_mount_path("sources", "///", &[]), "sources/source");
}

#[test]
fn command_titles_describe_the_work() {
    for (program, args, expected) in [
        ("cargo", vec!["test"], "Run tests"),
        ("cargo", vec!["clippy"], "Check code quality"),
        ("cargo", vec!["fmt"], "Format code"),
        ("cargo", vec!["check"], "Check the build"),
        ("git", vec!["diff"], "Inspect repository changes"),
        ("rg", vec!["needle"], "Search the workspace"),
        ("cat", vec!["src/lib.rs"], "Inspect workspace files"),
        ("/usr/bin/custom", vec![], "Run custom"),
    ] {
        assert_eq!(
            command_purpose(
                program,
                &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>()
            ),
            expected
        );
    }
    assert_eq!(
        command_purpose(
            "/usr/bin/bash",
            &["-lc".to_owned(), "cargo test --workspace".to_owned()]
        ),
        "Run tests"
    );
    assert_eq!(
        command_line(
            "echo",
            &["two words".to_owned(), "it's".to_owned(), "".to_owned()]
        ),
        "echo 'two words' 'it'\\''s' ''"
    );
}

#[test]
fn state_labels_and_tool_projections_cover_every_variant() {
    let session_states = [
        (AgentSessionState::Idle, "Ready"),
        (AgentSessionState::Queued, "Queued"),
        (AgentSessionState::Planning, "Planning"),
        (AgentSessionState::AwaitingApproval, "Approval"),
        (AgentSessionState::Paused, "Paused"),
        (AgentSessionState::Executing, "Working"),
        (AgentSessionState::Evaluating, "Reviewing"),
        (AgentSessionState::NeedsInput, "Input"),
        (AgentSessionState::Completed, "Done"),
        (AgentSessionState::Failed, "Failed"),
        (AgentSessionState::Cancelled, "Cancelled"),
        (AgentSessionState::Archived, "Ready"),
    ];
    for (state, label) in session_states {
        assert_eq!(session_status_pill(state, None).label, label);
    }
    assert_eq!(run_state_label(None), "Ready");
    for (state, label) in [
        (AgentRunState::Planning, "Planning"),
        (AgentRunState::Executing, "Working"),
        (AgentRunState::AwaitingApproval, "Needs approval"),
        (AgentRunState::Paused, "Paused"),
        (AgentRunState::NeedsInput, "Needs your input"),
        (AgentRunState::Evaluating, "Reviewing"),
        (AgentRunState::Completed, "Complete"),
        (AgentRunState::Failed, "Something went wrong"),
        (AgentRunState::Cancelled, "Cancelled"),
    ] {
        assert_eq!(run_state_label(Some(state)), label);
    }
    for (kind, label) in [
        (loom_protocol::WorkspaceChangeKind::Created, "New"),
        (loom_protocol::WorkspaceChangeKind::Deleted, "Removed"),
        (loom_protocol::WorkspaceChangeKind::Modified, "Updated"),
    ] {
        assert_eq!(change_kind_label(kind), label);
    }
    for (status, expected) in [
        (AgentActivityStatus::Started, ToolPartStatus::Running),
        (AgentActivityStatus::Completed, ToolPartStatus::Completed),
        (AgentActivityStatus::Failed, ToolPartStatus::Failed),
        (
            AgentActivityStatus::AwaitingApproval,
            ToolPartStatus::AwaitingApproval,
        ),
        (
            AgentActivityStatus::AwaitingInput,
            ToolPartStatus::AwaitingInput,
        ),
        (AgentActivityStatus::Cancelled, ToolPartStatus::Cancelled),
    ] {
        assert_eq!(tool_status(status), expected);
    }

    let model = activity(AgentActivityData::ModelTurn {
        model: ModelId::new("test-model"),
    });
    assert!(tool_part_from_activity(&model).is_none());
    assert_eq!(activity_output(&model), None);

    assert_eq!(tool_title("apply_patch", &json!({})), "Apply patch");

    let file = activity(AgentActivityData::File {
        call: call("read_file"),
        operation: FileActivityOperation::Read,
        path: None,
        result: None,
    });
    assert_eq!(tool_title_for_activity(&file), "Read file");
    let listed = activity(AgentActivityData::File {
        call: call("list_files"),
        operation: FileActivityOperation::List,
        path: None,
        result: Some(ToolResult::success(
            &call("list_files"),
            "src/lib.rs".to_owned(),
        )),
    });
    assert_eq!(tool_title_for_activity(&listed), "List files");
    assert_eq!(activity_output(&listed), Some("src/lib.rs"));
    let empty_result = activity(AgentActivityData::ToolCall {
        call: call("inspect"),
        result: Some(ToolResult::success(&call("inspect"), String::new())),
    });
    assert_eq!(activity_output(&empty_result), None);

    let write = activity(AgentActivityData::File {
        call: call("write_file"),
        operation: FileActivityOperation::Write,
        path: Some("src/main.rs".to_owned()),
        result: None,
    });
    assert_eq!(
        tool_part_from_activity(&write).unwrap().title,
        "Edit src/main.rs"
    );

    let search = activity(AgentActivityData::Search {
        call: call("search"),
        query: "needle".to_owned(),
        path: Some("src".to_owned()),
        result: None,
    });
    assert_eq!(tool_title_for_activity(&search), "Search \"needle\" in src");

    let command = activity(AgentActivityData::Command {
        call: call("run"),
        command: "cargo".to_owned(),
        args: vec!["test".to_owned()],
        cwd: Some("repo".to_owned()),
        result: None,
    });
    assert_eq!(tool_title_for_activity(&command), "Run tests");
    let command_part = tool_part_from_activity(&command).unwrap();
    assert_eq!(
        command_part.detail.as_deref(),
        Some("cargo test\nDirectory: repo")
    );
    for data in [
        AgentActivityData::File {
            call: call("read_file"),
            operation: FileActivityOperation::Read,
            path: Some("src/lib.rs".to_owned()),
            result: Some(ToolResult::success(
                &call("read_file"),
                "file output".to_owned(),
            )),
        },
        AgentActivityData::Search {
            call: call("search"),
            query: "needle".to_owned(),
            path: None,
            result: Some(ToolResult::success(
                &call("search"),
                "search output".to_owned(),
            )),
        },
        AgentActivityData::Command {
            call: call("run"),
            command: "cargo".to_owned(),
            args: vec!["test".to_owned()],
            cwd: None,
            result: Some(ToolResult::success(
                &call("run"),
                "command output".to_owned(),
            )),
        },
    ] {
        assert!(activity_output(&activity(data)).is_some());
    }
    assert!(is_redundant_completion_summary(
        "Completed task: fixed the bug"
    ));
    assert!(!is_redundant_completion_summary("The task was completed"));
}

#[test]
fn tool_detail_omits_empty_arguments() {
    let mut call = call("list_files");
    call.arguments = json!(null);
    assert_eq!(tool_detail(&call), None);
    call.arguments = json!({});
    assert_eq!(tool_detail(&call), None);
    // A plain path is already in the title, so no detail is needed.
    call.arguments = json!({"path": "src"});
    assert_eq!(tool_detail(&call), None);
    call.arguments = json!({"path": "src", "depth": 2, "glob": "**/*.rs"});
    assert_eq!(tool_detail(&call).as_deref(), Some("glob **/*.rs, depth 2"));
    // Unknown/extension tools still fall back to their JSON arguments.
    call.name = "mystery_tool".to_owned();
    call.arguments = json!({"path": "src"});
    assert_eq!(tool_detail(&call).as_deref(), Some("{\"path\":\"src\"}"));
}

#[test]
fn core_tools_get_readable_details_instead_of_json() {
    let mut call = call("read_file");
    call.arguments = json!({"path": "src/lib.rs"});
    assert_eq!(tool_detail(&call), None);
    call.arguments = json!({"path": "src/lib.rs", "line_start": 10, "line_end": 20});
    assert_eq!(tool_detail(&call).as_deref(), Some("Lines 10–20"));

    call.name = "search_text".to_owned();
    call.arguments = json!({"query": "needle", "path": "src", "glob": "**/*.rs", "regex": true});
    assert_eq!(
        tool_detail(&call).as_deref(),
        Some("in src, glob **/*.rs, regex")
    );

    call.name = "web_search".to_owned();
    call.arguments = json!({"query": "rust", "domains": ["doc.rust-lang.org"]});
    assert_eq!(
        tool_detail(&call).as_deref(),
        Some("Domains: doc.rust-lang.org")
    );

    call.name = "propose_plan".to_owned();
    call.arguments = json!({"steps": ["Do a", "Do b"]});
    assert_eq!(tool_detail(&call).as_deref(), Some("1. Do a\n2. Do b"));

    call.name = "ask_user".to_owned();
    call.arguments = json!({"prompt": "Which one?"});
    assert_eq!(tool_detail(&call).as_deref(), Some("Which one?"));

    call.name = "claim_goal_reached".to_owned();
    call.arguments = json!({"summary": "  The suite passes.  "});
    assert_eq!(tool_detail(&call).as_deref(), Some("The suite passes."));

    call.name = "apply_patch".to_owned();
    call.arguments = json!({
        "path": "src/lib.rs",
        "edits": [{"old_text": "a", "new_text": "b"}, {"old_text": "c", "new_text": "d"}],
    });
    assert_eq!(tool_detail(&call).as_deref(), Some("2 edits"));

    call.name = "run_command".to_owned();
    call.arguments = json!({"command": "cargo", "args": ["test"], "cwd": "repo"});
    assert_eq!(
        tool_detail(&call).as_deref(),
        Some("cargo test\nDirectory: repo")
    );
}

#[test]
fn ask_user_options_become_the_question_choices() {
    let mut call = call("ask_user");
    call.arguments = json!({
        "prompt": "  Which branch?  ",
        "options": ["main", " release", "", "main", "   "],
    });
    let question = agent_question(&call).expect("a question");
    assert_eq!(question.prompt, "Which branch?");
    // Blank and repeated options are dropped, so every choice sends exactly one
    // answer.
    assert_eq!(
        question.choices,
        vec!["main".to_owned(), "release".to_owned()]
    );

    // A question without options keeps the free-text route, and a call that is
    // not a question has no question to show.
    call.arguments = json!({"prompt": "Which branch?"});
    assert_eq!(
        agent_question(&call).expect("a question").choices,
        Vec::<String>::new()
    );
    call.arguments = json!({"prompt": "   "});
    assert!(agent_question(&call).is_none());
    call.name = "read_file".to_owned();
    call.arguments = json!({"prompt": "Which branch?"});
    assert!(agent_question(&call).is_none());

    // The bounds keep a model from flooding the question or offering an answer
    // too long to send back.
    call.name = "ask_user".to_owned();
    let over_long = "x".repeat(MAX_QUESTION_CHOICE_BYTES + 1);
    call.arguments = json!({"prompt": "Which branch?", "options": [over_long, "main"]});
    assert_eq!(
        agent_question(&call).expect("a question").choices,
        vec!["main".to_owned()]
    );
    let offered = (0..MAX_QUESTION_CHOICES + 3)
        .map(|index| format!("branch {index}"))
        .collect::<Vec<_>>();
    call.arguments = json!({"prompt": "Which branch?", "options": offered});
    let question = agent_question(&call).expect("a question");
    assert_eq!(question.choices.len(), MAX_QUESTION_CHOICES);
    assert_eq!(question.choices[0], "branch 0");
    assert_eq!(
        question.choices[MAX_QUESTION_CHOICES - 1],
        format!("branch {}", MAX_QUESTION_CHOICES - 1)
    );
}

#[test]
fn project_agent_tools_get_readable_titles_details_and_outputs() {
    let mut delegate = call("delegate_project_task");
    delegate.arguments = json!({
        "child_name": "five-second-sleep",
        "intent": "Run a single 5-second sleep command.",
    });
    assert_eq!(
        tool_title("delegate_project_task", &delegate.arguments),
        "Delegate sub-agent \"five-second-sleep\""
    );
    assert_eq!(
        tool_detail(&delegate).as_deref(),
        Some("Run a single 5-second sleep command.")
    );

    let mut wait = call("wait_for_project_children");
    wait.arguments = json!({"task_ids": ["6ee93097-0000-0000-0000-000000000000"]});
    assert_eq!(
        tool_title("wait_for_project_children", &wait.arguments),
        "Wait for 1 sub-agent"
    );
    assert_eq!(tool_detail(&wait).as_deref(), Some("Waiting on 6ee93097"));

    let output = humanize_tool_output(
        "delegate_project_task",
        r#"{"child_name":"five-second-sleep","status":"running","task_id":"6ee93097-078a-4ad1-86b7-d2cd8d0d3226"}"#,
    );
    assert!(output.contains("Created sub-agent \"five-second-sleep\" · running"));
    assert!(output.contains("6ee93097"));

    let wait_output = humanize_tool_output(
        "wait_for_project_children",
        r#"{"return_ready":true,"children":[{"child_name":"five-second-sleep","status":"completed","code_change":false}]}"#,
    );
    assert!(wait_output.contains("All selected children are return-ready"));
    assert!(wait_output.contains("five-second-sleep: completed"));

    assert_eq!(
        humanize_tool_output("run_command", "plain text output"),
        "plain text output"
    );
}

#[test]
fn tool_group_labels_describe_repeated_calls() {
    assert_eq!(tool_group_label("read_file", 4), "Read 4 files");
    assert_eq!(tool_group_label("run_command", 3), "Ran 3 commands");
    assert_eq!(tool_group_label("search_text", 5), "Searched 5 times");
    assert_eq!(
        tool_group_label("delegate_project_task", 3),
        "Delegated 3 sub-agents"
    );
    assert_eq!(
        tool_group_label("review_project_child", 2),
        "Reviewed 2 sub-agents"
    );
    assert_eq!(tool_group_label("ask_user", 2), "Asked the user 2 times");
    assert_eq!(
        tool_group_label("claim_goal_reached", 1),
        "Claimed the goal 1 times"
    );
    assert_eq!(tool_group_label("mystery_tool", 2), "mystery_tool × 2");
}

#[test]
fn a_decide_call_reads_as_jev_with_its_question_answer_and_confidence() {
    let arguments = json!({
        "state": "the diff touches two test files",
        "questions": [{
            "id": "risk",
            "instructions": "Pick the risk level the state supports.",
            "options": [{"label": "low"}, {"label": "high"}]
        }]
    });
    // The row names the model and quotes what it was asked, so a decide call is
    // never read as ordinary tool work.
    assert_eq!(
        tool_title("decide", &arguments),
        "Ask Jev \"Pick the risk level the state supports.\""
    );
    assert_eq!(tool_usage_label("decide"), "Jev");
    assert_eq!(tool_group_label("decide", 2), "Asked Jev 2 times");

    // The expanded block carries the state and the options the answer chose
    // between, because the answer is only readable next to them.
    let mut decide = call("decide");
    decide.arguments = arguments;
    let detail = tool_detail(&decide).expect("a decide call explains itself");
    assert!(
        detail.contains("State: the diff touches two test files"),
        "{detail}"
    );
    assert!(
        detail.contains("Pick the risk level the state supports.: low | high"),
        "{detail}"
    );

    let output = json!({
        "answers": {"risk": {"choice": "low", "confidence": 0.91}},
        "model": "jev-1.13",
        "usage": {"input_tokens": 12, "output_tokens": 3, "cached_input_tokens": 0}
    })
    .to_string();
    let summary = humanize_tool_output("decide", &output);
    assert_eq!(summary, "risk: low (0.91)\nJev jev-1.13 · 12 in / 3 out");

    // A result that is not a decision document keeps its own text, so a failed
    // call still says why it failed.
    assert_eq!(
        humanize_tool_output("decide", "Jev is unavailable"),
        "Jev is unavailable"
    );
}

#[test]
fn the_goal_claim_tool_reads_as_a_goal() {
    let arguments = json!({"summary": "The suite passes."});
    assert_eq!(
        tool_title("claim_goal_reached", &arguments),
        "Claim goal reached"
    );
    assert_eq!(tool_usage_label("claim_goal_reached"), "Goal");
    assert_eq!(tool_icon("claim_goal_reached"), AssetIconName::Check);
}

#[test]
fn tool_usage_summary_counts_calls_by_type_in_first_seen_order() {
    let part = |name: &str| ToolPart {
        id: loom_core::ToolCallId::new(),
        name: name.to_owned(),
        title: String::new(),
        status: ToolPartStatus::Completed,
        detail: None,
        output: None,
        elapsed_ms: None,
        approval_pending: false,
        policy: None,
    };
    let parts = [
        part("read_file"),
        part("search_text"),
        part("read_file"),
        part("run_command"),
        part("read_file"),
    ];
    let refs = parts.iter().collect::<Vec<_>>();
    assert_eq!(tool_usage_summary(&refs), "Read ×3 · Search ×1 · Run ×1");
    assert!(tool_usage_summary(&[]).is_empty());

    assert_eq!(tool_usage_label("read_file"), "Read");
    assert_eq!(tool_usage_label("mystery_tool"), "mystery_tool");
}

#[test]
fn glob_tool_gets_a_readable_title_and_no_json_detail() {
    let mut call = call("glob");
    call.arguments = json!({"pattern": "**/*.rs", "path": "crates", "max_entries": 1000});
    assert_eq!(
        tool_title("glob", &call.arguments),
        "Find \"**/*.rs\" in crates"
    );
    assert_eq!(tool_detail(&call), None);

    call.arguments = json!({"pattern": "**/*.rs"});
    assert_eq!(tool_title("glob", &call.arguments), "Find \"**/*.rs\"");
    assert_eq!(tool_detail(&call), None);

    assert_eq!(tool_title("glob", &json!({})), "Find files");
    assert_eq!(tool_group_label("glob", 2), "Matched 2 globs");
}

#[test]
fn github_tools_get_readable_titles_and_no_json_detail() {
    let mut call = call("github_list_pull_requests");
    call.arguments = json!({"repository": "owner/name", "state": "all"});
    assert_eq!(
        tool_title("github_list_pull_requests", &call.arguments),
        "List pull requests in owner/name"
    );
    assert_eq!(tool_detail(&call), None);

    call.arguments = json!({"repository": "owner/name", "number": 42});
    assert_eq!(
        tool_title("github_get_pull_request", &call.arguments),
        "Read owner/name#42"
    );
    assert_eq!(tool_detail(&call), None);

    call.arguments =
        json!({"repository": "owner/name", "title": "Fix", "head": "fix", "base": "main"});
    assert_eq!(
        tool_title("github_create_pull_request", &call.arguments),
        "Open fix -> main in owner/name"
    );
    assert_eq!(tool_detail(&call), None);

    call.arguments = json!({"repository": "owner/name", "branch": "fix"});
    assert_eq!(
        tool_title("github_push_branch", &call.arguments),
        "Push fix to owner/name"
    );
    assert_eq!(tool_detail(&call), None);

    // A target remote branch, a tag, and a delete all read differently.
    call.arguments = json!({
        "repository": "owner/name",
        "branch": "fix",
        "remote_branch": "loom/fix"
    });
    assert_eq!(
        tool_title("github_push_branch", &call.arguments),
        "Push fix to loom/fix in owner/name"
    );
    call.arguments = json!({"repository": "owner/name", "branch": "fix", "delete": true});
    assert_eq!(
        tool_title("github_push_branch", &call.arguments),
        "Delete fix from owner/name"
    );
    call.arguments = json!({"repository": "owner/name", "tag": true, "branch": "v1"});
    assert_eq!(
        tool_title("github_push_branch", &call.arguments),
        "Push tag v1 to owner/name"
    );
    assert_eq!(tool_detail(&call), None);

    // Every degenerate argument combination still reads as one line.
    for (arguments, expected) in [
        (
            json!({"repository": "owner/name", "delete": true}),
            "Delete remote ref in owner/name",
        ),
        (json!({"branch": "fix", "delete": true}), "Delete fix"),
        (json!({"delete": true}), "Delete remote ref"),
        (
            json!({"repository": "owner/name", "tag": true}),
            "Push tag to owner/name",
        ),
        (json!({"tag": true, "branch": "v1"}), "Push tag v1"),
        (json!({"tag": true}), "Push tag"),
        (
            json!({"repository": "owner/name", "remote_branch": "loom/fix"}),
            "Push to loom/fix in owner/name",
        ),
        (
            json!({"repository": "owner/name"}),
            "Push branch to owner/name",
        ),
        (
            json!({"branch": "fix", "remote_branch": "loom/fix"}),
            "Push fix to loom/fix",
        ),
        (json!({"branch": "fix"}), "Push fix"),
        (json!({"remote_branch": "loom/fix"}), "Push to loom/fix"),
        (json!({}), "Push branch"),
        (
            json!({"repository": "owner/name"}),
            "Read refs of owner/name",
        ),
        (json!({"branch": "main"}), "Read remote refs for main"),
        (json!({}), "Read remote refs"),
    ] {
        let tool = if expected.starts_with("Read") {
            "github_list_remote_refs"
        } else {
            "github_push_branch"
        };
        assert_eq!(tool_title(tool, &arguments), expected, "{arguments}");
    }

    call.arguments = json!({"repository": "owner/name", "branch": "main"});
    assert_eq!(
        tool_title("github_list_remote_refs", &call.arguments),
        "Read refs of owner/name for main"
    );
    assert_eq!(tool_detail(&call), None);
    assert_eq!(
        tool_group_label("github_list_remote_refs", 2),
        "Listed remote refs 2 times"
    );
    assert_eq!(tool_usage_label("github_list_remote_refs"), "Read refs");
    assert_eq!(tool_icon("github_list_remote_refs"), AssetIconName::List);

    call.arguments = json!({"repository": "owner/name"});
    assert_eq!(
        tool_title("github_fetch", &call.arguments),
        "Refresh origin for owner/name"
    );
    assert_eq!(tool_title("github_fetch", &json!({})), "Refresh origin");
    assert_eq!(tool_detail(&call), None);
    assert_eq!(
        tool_group_label("github_fetch", 2),
        "Refreshed origin 2 times"
    );
    assert_eq!(tool_usage_label("github_fetch"), "Fetch");
    assert_eq!(tool_icon("github_fetch"), AssetIconName::RefreshCw);

    call.arguments = json!({"repository": "owner/name", "state": "open"});
    assert_eq!(
        tool_title("github_list_issues", &call.arguments),
        "List issues in owner/name"
    );
    assert_eq!(tool_detail(&call), None);

    call.arguments = json!({"repository": "owner/name", "number": 42});
    assert_eq!(
        tool_title("github_get_issue", &call.arguments),
        "Read owner/name#42"
    );
    assert_eq!(
        tool_title("github_get_comments", &call.arguments),
        "Read comments on owner/name#42"
    );
    assert_eq!(
        tool_title("github_update_issue", &call.arguments),
        "Update owner/name#42"
    );
    assert_eq!(
        tool_title("github_comment", &call.arguments),
        "Comment on owner/name#42"
    );
    assert_eq!(
        tool_title("github_update_pull_request", &call.arguments),
        "Update owner/name#42"
    );
    assert_eq!(
        tool_title("github_mark_pull_request_ready_for_review", &call.arguments),
        "Mark owner/name#42 ready for review"
    );
    assert_eq!(
        tool_title("github_convert_pull_request_to_draft", &call.arguments),
        "Convert owner/name#42 to draft"
    );
    assert_eq!(
        tool_title("github_add_labels", &call.arguments),
        "Label owner/name#42"
    );
    assert_eq!(
        tool_title("github_remove_labels", &call.arguments),
        "Remove labels from owner/name#42"
    );
    assert_eq!(tool_detail(&call), None);

    call.arguments = json!({"repository": "owner/name", "title": "Bug"});
    assert_eq!(
        tool_title("github_create_issue", &call.arguments),
        "Open issue in owner/name"
    );
    assert_eq!(tool_detail(&call), None);

    assert_eq!(
        tool_title("github_get_pull_request", &json!({})),
        "Read pull request"
    );
    assert_eq!(
        tool_group_label("github_create_pull_request", 2),
        "Opened 2 pull requests"
    );
    assert_eq!(
        tool_group_label("github_create_issue", 2),
        "Opened 2 issues"
    );

    // Converting to draft mirrors the mark-ready tool: the arguments are
    // summarized in the title, so there is no JSON detail left to reveal.
    call.name = "github_convert_pull_request_to_draft".to_owned();
    call.arguments = json!({"repository": "owner/name", "number": 42});
    assert_eq!(tool_detail(&call), None);
    assert_eq!(
        tool_title(
            "github_convert_pull_request_to_draft",
            &json!({"repository": "owner/name"})
        ),
        "Convert pull request in owner/name to draft"
    );
    assert_eq!(
        tool_title("github_convert_pull_request_to_draft", &json!({})),
        "Convert pull request to draft"
    );
    assert_eq!(
        tool_group_label("github_convert_pull_request_to_draft", 2),
        "Converted 2 pull requests to draft"
    );
    assert_eq!(
        tool_usage_label("github_convert_pull_request_to_draft"),
        "Draft PR"
    );
    assert_eq!(
        tool_icon("github_convert_pull_request_to_draft"),
        AssetIconName::Pencil
    );
}

fn grouped_part(status: ToolPartStatus) -> ToolPart {
    ToolPart {
        id: loom_core::ToolCallId::new(),
        name: "run_command".to_owned(),
        title: "Run command".to_owned(),
        status,
        detail: None,
        output: None,
        elapsed_ms: None,
        approval_pending: false,
        policy: None,
    }
}

/// A call the workspace policy denied, with the evaluation recorded against it.
fn denied_part(action: ActionKind, reason: &str) -> ToolPart {
    tool_part_from_policy(
        &call("github_push_branch"),
        &PolicyEvaluation {
            action,
            decision: PolicyDecision::Deny,
            reason: reason.to_owned(),
        },
    )
}

#[test]
fn a_denied_call_is_a_policy_decision_with_its_action_kind_and_reason() {
    let denied = denied_part(ActionKind::Destructive, "pushing is denied by policy");
    assert_eq!(denied.status, ToolPartStatus::Denied);
    assert_eq!(denied.status.label(), "denied by policy");
    assert_ne!(denied.status.label(), ToolPartStatus::Failed.label());
    assert_eq!(
        tool_policy_note(&denied).as_deref(),
        Some("destructive action · pushing is denied by policy")
    );
    // The reason is the policy's own statement, not tool output to expand.
    assert!(!tool_shows_output(&denied));

    // A decision the run still has to act on keeps the call pending, and only a
    // denial produces the note.
    let allowed = tool_part_from_policy(
        &call("read_file"),
        &PolicyEvaluation {
            action: ActionKind::Read,
            decision: PolicyDecision::Allow,
            reason: "read_file is allowed by the workspace policy".to_owned(),
        },
    );
    assert_eq!(allowed.status, ToolPartStatus::Queued);
    assert_eq!(tool_policy_note(&allowed), None);

    // A reason the policy did not provide leaves the action kind on its own.
    assert_eq!(
        tool_policy_note(&denied_part(ActionKind::Network, "  ")).as_deref(),
        Some("network action")
    );
}

#[test]
fn a_failed_call_reports_its_reason_as_one_bounded_line() {
    let part = |status: ToolPartStatus, output: Option<&str>| ToolPart {
        id: loom_core::ToolCallId::new(),
        name: "web_search".to_owned(),
        title: "Web search".to_owned(),
        status,
        detail: None,
        output: output.map(str::to_owned),
        elapsed_ms: None,
        approval_pending: false,
        policy: None,
    };

    // Only a failure has a reason to report.
    assert_eq!(
        tool_failure_reason(&part(ToolPartStatus::Completed, Some("all clear"))),
        None
    );
    assert_eq!(
        tool_failure_reason(&part(ToolPartStatus::Failed, None)),
        None
    );
    assert_eq!(
        tool_failure_reason(&part(ToolPartStatus::Failed, Some("  \n  "))),
        None
    );
    // A denial is the policy's own decision, not a failed call.
    let mut denied = denied_part(ActionKind::Destructive, "pushing is denied by policy");
    denied.output = Some("pushing is denied by policy".to_owned());
    assert_eq!(tool_failure_reason(&denied), None);

    // A multi-line error reads as one line.
    assert_eq!(
        tool_failure_reason(&part(
            ToolPartStatus::Failed,
            Some("search backend refused the query\n  retry later   ")
        ))
        .as_deref(),
        Some("search backend refused the query retry later")
    );

    // A long error is summarized; the whole output stays expandable.
    let long = "detail ".repeat(80);
    let failed = part(ToolPartStatus::Failed, Some(&long));
    let note = tool_failure_reason(&failed).expect("the failure carries a reason");
    assert!(note.contains("[output truncated]"), "note was {note:?}");
    assert!(!note.contains('\n'), "note was {note:?}");
    assert!(note.len() < long.len(), "note was {note:?}");
    assert!(tool_shows_output(&failed));
}

#[test]
fn action_kind_labels_name_every_evaluated_kind() {
    assert_eq!(action_kind_label(ActionKind::Read), "read");
    assert_eq!(action_kind_label(ActionKind::Write), "write");
    assert_eq!(action_kind_label(ActionKind::Command), "command");
    assert_eq!(action_kind_label(ActionKind::Network), "network");
    assert_eq!(action_kind_label(ActionKind::Destructive), "destructive");
}

#[test]
fn tool_group_status_reflects_unfinished_children() {
    use ToolPartStatus::{AwaitingApproval, Cancelled, Completed, Denied, Failed, Queued, Running};

    let status = |statuses: &[ToolPartStatus]| {
        let parts = statuses
            .iter()
            .copied()
            .map(grouped_part)
            .collect::<Vec<_>>();
        let refs = parts.iter().collect::<Vec<_>>();
        tool_group_status(&refs)
    };

    assert_eq!(status(&[]), Completed);
    assert_eq!(status(&[Completed, Completed]), Completed);
    assert_eq!(status(&[Completed, Queued, Queued]), Queued);
    assert_eq!(status(&[Queued, Running]), Running);
    assert_eq!(status(&[Completed, AwaitingApproval]), Running);
    // A run that recovered from a failed call reads as done, not failed.
    assert_eq!(status(&[Completed, Failed]), Completed);
    assert_eq!(status(&[Completed, Cancelled]), Completed);
    // Nothing succeeded, so the failure (or cancellation) settles the group.
    assert_eq!(status(&[Failed, Failed]), Failed);
    assert_eq!(status(&[Failed, Cancelled]), Failed);
    assert_eq!(status(&[Cancelled, Cancelled]), Cancelled);
    assert_eq!(status(&[Failed, Running]), Running);
    assert_eq!(status(&[Failed, Queued]), Queued);
    // A denial is a decision rather than a failure, so it settles the group as
    // its own status while nothing has succeeded.
    assert_eq!(status(&[Denied]), Denied);
    assert_eq!(status(&[Denied, Denied]), Denied);
    assert_eq!(status(&[Denied, Completed]), Completed);
    assert_eq!(status(&[Denied, AwaitingApproval]), Running);
    // A failure outranks a denial when nothing succeeded; the denial is then
    // reported as an outcome note instead.
    assert_eq!(status(&[Denied, Failed]), Failed);
}

#[test]
fn tool_failure_count_only_counts_failed_calls() {
    let failed = grouped_part(ToolPartStatus::Failed);
    let denied = grouped_part(ToolPartStatus::Denied);
    let completed = grouped_part(ToolPartStatus::Completed);
    let parts = [&failed, &completed, &failed];
    assert_eq!(tool_failure_count(&parts), 2);
    assert_eq!(tool_failure_count(&[&completed]), 0);
    // A policy denial is never counted as a failure.
    assert_eq!(tool_failure_count(&[&denied, &denied]), 0);
    assert_eq!(tool_denial_count(&[&denied, &denied, &failed]), 2);
    assert_eq!(tool_denial_count(&[&completed]), 0);
}

#[test]
fn tool_outcome_notes_report_what_the_aggregate_status_does_not() {
    let failed = grouped_part(ToolPartStatus::Failed);
    let denied = grouped_part(ToolPartStatus::Denied);
    let completed = grouped_part(ToolPartStatus::Completed);

    let notes = |parts: &[&ToolPart]| {
        tool_outcome_notes(parts, tool_group_status(parts))
            .into_iter()
            .map(|(_, note)| note)
            .collect::<Vec<_>>()
    };
    assert!(notes(&[&completed, &completed]).is_empty());
    assert_eq!(notes(&[&completed, &failed]), ["1 failed"]);
    // The aggregate status already reports the failure.
    assert!(notes(&[&failed, &failed]).is_empty());
    assert_eq!(notes(&[&completed, &denied]), ["1 denied by policy"]);
    assert!(notes(&[&denied]).is_empty());
    // A denial is neither counted nor worded as a failure.
    assert_eq!(
        notes(&[&completed, &failed, &denied, &denied]),
        ["1 failed", "2 denied by policy"]
    );
}

#[test]
fn tool_needs_attention_only_for_blocking_statuses() {
    let running = grouped_part(ToolPartStatus::Running);
    let queued = grouped_part(ToolPartStatus::Queued);
    let completed = grouped_part(ToolPartStatus::Completed);
    let failed = grouped_part(ToolPartStatus::Failed);
    let awaiting_approval = grouped_part(ToolPartStatus::AwaitingApproval);
    let awaiting_input = grouped_part(ToolPartStatus::AwaitingInput);

    assert!(!tool_needs_attention(&[]));
    assert!(!tool_needs_attention(&[
        &running, &queued, &completed, &failed
    ]));
    assert!(tool_needs_attention(&[&completed, &awaiting_approval]));
    assert!(tool_needs_attention(&[&awaiting_input]));
}

#[test]
fn composer_completion_tracks_commands_and_files() {
    assert!(completion_for_value("").is_none());
    assert!(completion_for_value("hello").is_none());
    let command = completion_for_value("/rev").expect("slash opens commands");
    assert_eq!(command.kind, CompletionKind::Command);
    assert_eq!(command.query, "/rev");
    // Once the command has an argument the menu closes.
    assert!(completion_for_value("/review now").is_none());
    let file = completion_for_value("explain @src/li").expect("@ opens files");
    assert_eq!(file.kind, CompletionKind::File);
    assert_eq!(file.query, "src/li");
}

#[test]
fn command_search_matches_names_titles_and_empty_query() {
    assert!(commands_matching("").len() >= 5);
    assert!(
        commands_matching("rev")
            .iter()
            .any(|command| command.name == "review")
    );
    assert!(
        commands_matching("settings")
            .iter()
            .any(|command| command.name == "settings")
    );
    assert!(commands_matching("nonsense").is_empty());
}

#[test]
fn failed_run_reasons_are_stripped_collapsed_and_bounded() {
    let failed = |reason: &str| format!("{}{reason}", loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX);

    assert_eq!(
        run_failure_reason(Some(&failed("the provider refused the request"))),
        Some("the provider refused the request".to_owned())
    );
    // An absent summary and a summary that is not a failure record show no
    // reason at all.
    assert_eq!(run_failure_reason(None), None);
    assert_eq!(
        run_failure_reason(Some("Completed task: fixed the bug")),
        None
    );
    // The prefix alone is not a reason.
    assert_eq!(run_failure_reason(Some(&failed(""))), None);
    assert_eq!(run_failure_reason(Some(&failed(" \n\t "))), None);

    assert_eq!(
        run_failure_reason(Some(&failed("first line\n\nsecond\tline"))),
        Some("first line second line".to_owned())
    );

    let long = failed(&"x".repeat(MAX_RUN_FAILURE_REASON_CHARS + 1));
    let bounded = run_failure_reason(Some(&long)).expect("a long reason is still a reason");
    assert_eq!(bounded.chars().count(), MAX_RUN_FAILURE_REASON_CHARS + 1);
    assert!(bounded.starts_with(&"x".repeat(MAX_RUN_FAILURE_REASON_CHARS)));
    assert!(bounded.ends_with('…'));
}

#[test]
fn run_state_colors_and_activity_classification_are_distinct() {
    assert_eq!(
        run_state_color(AgentRunState::Executing),
        crate::theme::accent()
    );
    assert_eq!(
        run_state_color(AgentRunState::Failed),
        crate::theme::danger()
    );
    assert!(session_is_active(AgentSessionState::Executing));
    assert!(session_is_active(AgentSessionState::Planning));
    assert!(!session_is_active(AgentSessionState::NeedsInput));
    assert!(!session_is_active(AgentSessionState::AwaitingApproval));
    assert!(!session_is_active(AgentSessionState::Queued));
    assert!(!session_is_active(AgentSessionState::Completed));
    assert!(!session_is_active(AgentSessionState::Idle));
    assert!(!session_is_active(AgentSessionState::Archived));
}

#[test]
fn about_backend_labels_describe_every_route() {
    assert_eq!(about_backend(false, false, None), AboutBackend::Local);
    assert_eq!(
        about_backend(false, false, Some("ws://worker.example:8443/ws")),
        AboutBackend::Remote
    );
    assert_eq!(about_backend(true, false, None), AboutBackend::Demo);
    assert_eq!(
        about_backend(false, true, Some("wss://worker.example:8443/ws")),
        AboutBackend::Browser
    );
    // A demo workspace wins over any configured endpoint because nothing real
    // is connected in that mode.
    assert_eq!(
        about_backend(true, true, Some("wss://worker.example:8443/ws")),
        AboutBackend::Demo
    );

    assert_eq!(
        about_backend_label(false, false, None),
        "Local · in-process backend"
    );
    assert_eq!(
        about_backend_label(false, false, Some("ws://worker.example:8443/ws")),
        "Remote · ws://worker.example:8443"
    );
    assert_eq!(
        about_backend_label(true, false, None),
        "Demo · deterministic provider"
    );
    assert_eq!(
        about_backend_label(false, true, Some("wss://worker.example:8443/ws")),
        "Browser · wss://worker.example:8443"
    );
    assert_eq!(
        about_backend_label(false, true, None),
        "Browser · not connected"
    );
}

#[test]
fn endpoint_labels_strip_credentials_paths_and_queries() {
    let url = "wss://user:secret@worker.example:8443/ws?token=hidden";
    assert_eq!(endpoint_host(url), "worker.example:8443");
    assert_eq!(endpoint_label(url), "wss://worker.example:8443");
    assert!(!endpoint_label(url).contains("secret"));
    assert!(!endpoint_label(url).contains("hidden"));

    assert_eq!(
        endpoint_host("worker.example:8443/ws"),
        "worker.example:8443"
    );
    assert_eq!(endpoint_label("worker.example:8443"), "worker.example:8443");
    assert_eq!(endpoint_host("ws://[::1]:8443/ws"), "[::1]:8443");
    assert_eq!(endpoint_label("ws://[::1]:8443/ws"), "ws://[::1]:8443");
    assert_eq!(endpoint_host("  ws://host:1234/  "), "host:1234");
    assert_eq!(endpoint_host(""), "");
    assert_eq!(endpoint_label(""), "");
}

#[test]
fn version_and_platform_labels_handle_missing_build_metadata() {
    assert_eq!(about_version_label("0.1.0", "a1b2c3d"), "0.1.0 · a1b2c3d");
    assert_eq!(about_version_label("0.1.0", "unknown"), "0.1.0");
    assert_eq!(about_version_label("0.1.0", ""), "0.1.0");
    assert_eq!(about_version_label("0.1.0", "   "), "0.1.0");
    assert_eq!(
        about_platform_label("linux", "x86_64", false),
        "linux x86_64 · native"
    );
    assert_eq!(
        about_platform_label("macos", "aarch64", true),
        "macos aarch64 · browser"
    );
    assert!(!about_git_revision().is_empty());
    assert_eq!(
        about_version_label(about_build_version(), "unknown"),
        about_build_version()
    );
    assert!(!about_build_version().is_empty());
}

#[test]
fn protocol_labels_report_matches_mismatches_and_unknown_servers() {
    let client = ProtocolVersion::new(11, 1);

    let matched = about_protocol(client, Some(ProtocolVersion::new(11, 1)));
    assert_eq!(matched.text, "client 11.1 · server 11.1");
    assert!(!matched.mismatch);

    let older = about_protocol(client, Some(ProtocolVersion::new(11, 0)));
    assert_eq!(older.text, "client 11.1 · server 11.0");
    assert!(older.mismatch);

    let unknown = about_protocol(client, None);
    assert_eq!(unknown.text, "client 11.1 · server unknown");
    assert!(!unknown.mismatch);
}

#[test]
fn about_link_urls_are_derived_from_the_repository_constant() {
    let links = about_links();
    let urls = links.iter().map(AboutLink::url).collect::<Vec<_>>();
    assert_eq!(
        urls,
        vec![
            "https://github.com/bearmuckle/loom/tree/main/docs",
            "https://github.com/bearmuckle/loom",
            "https://github.com/bearmuckle/loom/releases",
            "https://github.com/bearmuckle/loom/security/advisories/new",
        ]
    );
    assert!(urls.iter().all(|url| url.starts_with(LOOM_REPOSITORY_URL)));
    let ids = links.iter().map(|link| link.id).collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec![
            "about-link-docs",
            "about-link-source",
            "about-link-releases",
            "about-link-security",
        ]
    );
}

#[test]
fn disconnected_screen_copy_distinguishes_first_connect_from_connection_loss() {
    let fresh = disconnected_screen(None);
    assert_eq!(fresh.heading, "No worker connected");
    assert!(!fresh.reconnect);
    assert!(fresh.details.is_none());
    // A page that never had a worker is onboarded by the card itself: its
    // primary control opens Settings, so it promises nothing automatic.
    assert_eq!(
        fresh.detail,
        "Connect a worker in Settings to open your projects."
    );

    let lost = disconnected_screen(Some("the connection closed (code 1006)"));
    assert_eq!(lost.heading, "Reconnecting to your worker");
    assert!(lost.reconnect);
    // The copy says what happened and what it means for the user's work, in
    // plain language: no internal code, no raw transport reason, and no nested
    // parentheses around a reason that already has its own.
    assert_eq!(
        lost.detail,
        "Loom lost the connection and is trying again. Your projects and sessions are unchanged."
    );
    for raw in [
        "1006",
        "(code",
        "the connection closed",
        "request_cancelled",
    ] {
        assert!(
            !lost.detail.contains(raw),
            "the disconnected copy still shows {raw}: {}",
            lost.detail
        );
    }
    // The raw reason stays behind the details affordance so it is still
    // available for debugging.
    assert_eq!(
        lost.details.as_deref(),
        Some("the connection closed (code 1006)")
    );

    // The card shows one progress line under the copy, filled in from the
    // reconnecting state, so the attempt count is never repeated elsewhere.
    let reconnecting = disconnected_screen(Some("the connection closed (code 1006)"))
        .with_progress(Some("Attempt 2 of 8 · next attempt in about 1s".to_owned()));
    assert_eq!(
        reconnecting.progress.as_deref(),
        Some("Attempt 2 of 8 · next attempt in about 1s")
    );
    assert_eq!(disconnected_screen(None).progress, None);
}

#[test]
fn block_markdown_is_detected_for_definite_bubble_widths() {
    assert!(has_block_markdown("1. first\n2. second"));
    assert!(has_block_markdown("3) third"));
    assert!(has_block_markdown("- bullet"));
    assert!(has_block_markdown("```\ncode\n```"));
    assert!(has_block_markdown("| a | b |\n| - | - |"));
    assert!(!has_block_markdown("Run the tests"));
    assert!(!has_block_markdown("Release 2.0 shipped"));
    assert!(!has_block_markdown("inline **bold** only"));
}

/// The approval-settings status text the client reports, which follows the
/// scope the backend gave rather than the local run state.
#[test]
fn approval_policy_status_text_follows_the_scope_the_backend_reported() {
    use ApprovalPolicyApplyScope::{NextRun, RunningRun};

    let base = "Automatic approvals enabled for this session";

    // Nothing is executing that could miss the change, so the wording stays as
    // it was whatever scope the backend reported.
    assert_eq!(approval_policy_status_text(base, NextRun, false), base);
    assert_eq!(approval_policy_status_text(base, RunningRun, false), base);

    // A change that does reach the running run needs no note either.
    assert_eq!(approval_policy_status_text(base, RunningRun, true), base);

    // `next_run` with a run executing: the running run keeps the policy it
    // pinned, so the point is that the change is not in effect yet.
    let text = approval_policy_status_text(base, NextRun, true);
    assert_eq!(
        text,
        "Automatic approvals enabled for this session · the change applies from the next run; \
         the running run keeps the policy it started with"
    );
    assert!(text.starts_with(base));
}
