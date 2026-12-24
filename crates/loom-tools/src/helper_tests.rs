use super::*;

#[test]
fn a_claude_code_permission_call_is_judged_by_the_tool_it_names() {
    let tools = ToolExecutor::new(std::env::temp_dir())
        .unwrap()
        .with_claude_code_permissions(true);
    let call = |tool: &str| ToolCall {
        id: loom_core::ToolCallId::new(),
        name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
        arguments: serde_json::json!({ "tool": tool, "input": {} }),
    };
    assert_eq!(tools.action_kind(&call("Bash")), Some(ActionKind::Command));
    assert_eq!(tools.action_kind(&call("Edit")), Some(ActionKind::Write));
    assert_eq!(
        tools.action_kind(&call("WebFetch")),
        Some(ActionKind::Network)
    );
    assert_eq!(tools.action_kind(&call("Grep")), Some(ActionKind::Read));
    let result = tools.execute(&call("Bash"));
    assert!(result.success && result.output == CLAUDE_CODE_PERMISSION_APPROVED);
    assert!(
        tools
            .definitions()
            .iter()
            .all(|definition| definition.name != CLAUDE_CODE_PERMISSION_TOOL),
        "no model is offered the permission call"
    );
}

#[test]
fn the_permission_call_only_exists_for_a_claude_code_run() {
    let call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
        arguments: serde_json::json!({ "tool": "Bash", "input": { "command": "echo ok" } }),
    };
    let elsewhere = ToolExecutor::new(std::env::temp_dir()).unwrap();
    assert_eq!(
        elsewhere.action_kind(&call),
        None,
        "not judged as a command"
    );
    let result = elsewhere.execute(&call);
    assert!(!result.success, "{} was approved", result.output);
    assert!(
        result
            .output
            .starts_with("unknown tool 'claude_code_permission'"),
        "{}",
        result.output
    );
    assert!(!result.output.contains(CLAUDE_CODE_PERMISSION_APPROVED));
}

#[test]
fn domain_normalization_and_filtering() {
    assert_eq!(
        normalize_domains(vec![
            " Example.COM ".to_owned(),
            "example.com".to_owned(),
            "a.b.".to_owned(),
        ])
        .unwrap(),
        vec!["example.com".to_owned(), "a.b".to_owned()]
    );
    assert!(normalize_domains(vec!["bad/domain".to_owned()]).is_err());
    assert!(normalize_domains(vec!["with space".to_owned()]).is_err());
    assert!(normalize_domains(vec!["".to_owned()]).is_err());
    assert!(domain_is_allowed(
        "https://sub.example.com/x",
        &["example.com".to_owned()]
    ));
    assert!(!domain_is_allowed(
        "https://evil.test",
        &["example.com".to_owned()]
    ));
    assert!(domain_is_allowed("not a url", &[]));
    assert!(!domain_is_allowed("not a url", &["example.com".to_owned()]));
}

#[test]
fn graphql_error_messages_are_flattened() {
    assert_eq!(
        github_graphql_errors(&serde_json::json!({
            "errors": [{"message": "boom"}, {"message": "bang"}]
        })),
        Some("boom; bang".to_owned())
    );
    // An error entry without a message still says something useful.
    assert_eq!(
        github_graphql_errors(&serde_json::json!({"errors": [{"path": ["x"]}]})),
        Some(r#"{"path":["x"]}"#.to_owned())
    );
    assert_eq!(
        github_graphql_errors(&serde_json::json!({"errors": []})),
        None
    );
    assert_eq!(
        github_graphql_errors(&serde_json::json!({"data": {}})),
        None
    );
    assert_eq!(github_graphql_errors(&serde_json::json!("nope")), None);
}

#[test]
fn github_requests_name_the_request_that_failed() {
    let unsupported = github_request(
        "PUT /repos/owner/name/pulls/9",
        "PUT",
        "http://127.0.0.1:1/repos/owner/name/pulls/9",
        "test-token",
        None,
    )
    .unwrap_err();
    assert!(
        unsupported.contains("unsupported GitHub API method PUT for PUT /repos/owner/name/pulls/9"),
        "{unsupported}"
    );

    // A closed port makes the transport itself fail; the message still
    // names the request instead of only the underlying error.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let unreachable = github_request(
        "GET /repos/owner/name/issues/1",
        "GET",
        &format!("http://{address}/repos/owner/name/issues/1"),
        "test-token",
        None,
    )
    .unwrap_err();
    assert!(
        unreachable.contains("GitHub request failed for GET /repos/owner/name/issues/1"),
        "{unreachable}"
    );
}

#[test]
fn search_url_normalization() {
    assert_eq!(
        normalize_search_url("https://example.com/x"),
        Some("https://example.com/x".to_owned())
    );
    assert!(normalize_search_url("//example.com/x").is_some());
    assert!(normalize_search_url("javascript:alert(1)").is_none());
    assert_eq!(
        normalize_search_url("https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com"),
        Some("https://example.com".to_owned())
    );
}

#[test]
fn truncation_helpers_preserve_boundaries() {
    assert_eq!(truncate_text("abc", 10), "abc");
    assert_eq!(truncate_text("abcdef", 3), "abc...");
    assert_eq!(floor_char_boundary("héllo", 2), 1);
    assert_eq!(ceil_char_boundary("héllo", 2), 3);
    assert_eq!(floor_char_boundary("abc", 100), 3);
    assert_eq!(ceil_char_boundary("abc", 100), 3);
    let middle = truncate_middle(&"x".repeat(1000), 100);
    assert!(middle.len() <= 100);
    assert!(middle.contains("bytes omitted"));
}

#[test]
fn limit_glob_and_repository_validation() {
    assert_eq!(parse_limit(None, 5, 10, "x").unwrap(), 5);
    assert_eq!(parse_limit(Some(3), 5, 10, "x").unwrap(), 3);
    assert!(parse_limit(Some(0), 5, 10, "x").is_err());
    assert!(parse_limit(Some(11), 5, 10, "x").is_err());
    assert!(compile_glob(Some("*.rs")).unwrap().is_some());
    assert!(compile_glob(Some("[")).is_err());
    assert!(compile_glob(None).unwrap().is_none());
    assert!(valid_github_repository("owner/name"));
    assert!(valid_github_repository("owner/na-me_1.2"));
    assert!(!valid_github_repository("owner"));
    assert!(!valid_github_repository("owner/"));
    assert!(!valid_github_repository("owner/name/extra"));
    assert!(!valid_github_repository("ow ner/name"));
    assert_eq!(entry_depth("a", "a"), 0);
    assert_eq!(entry_depth("a/b/c", "a"), 2);
}

#[test]
fn github_remote_repository_parsing() {
    assert_eq!(
        github_repository_from_remote("https://github.com/owner/name.git").as_deref(),
        Some("owner/name")
    );
    assert_eq!(
        github_repository_from_remote("https://github.com/owner/name/").as_deref(),
        Some("owner/name")
    );
    assert_eq!(
        github_repository_from_remote("git@github.com:owner/name.git").as_deref(),
        Some("owner/name")
    );
    assert_eq!(
        github_repository_from_remote("ssh://git@github.com/owner/name").as_deref(),
        Some("owner/name")
    );
    assert!(github_repository_from_remote("https://gitlab.com/owner/name.git").is_none());
    assert!(github_repository_from_remote("https://github.com/owner").is_none());
    assert!(github_repository_from_remote("git@example.com:owner/name.git").is_none());
}

#[test]
fn github_label_helpers_trim_and_encode() {
    assert_eq!(
        normalize_github_labels(&[" bug ".to_owned(), "area/ui".to_owned()]).unwrap(),
        vec!["bug".to_owned(), "area/ui".to_owned()]
    );
    assert!(normalize_github_labels(&[]).is_err());
    assert!(normalize_github_labels(&["   ".to_owned()]).is_err());
    assert_eq!(encode_github_path_segment("bug"), "bug");
    assert_eq!(encode_github_path_segment("needs triage"), "needs%20triage");
    assert_eq!(encode_github_path_segment("area/ui"), "area%2Fui");
    assert_eq!(encode_github_path_segment("café"), "caf%C3%A9");
}

#[test]
fn github_check_helpers_handle_partial_entries() {
    // Slashes stay literal so a pushed feature branch is a usable revision.
    assert_eq!(encode_github_revision("loom/x y"), "loom/x%20y");
    assert_eq!(encode_github_revision("v1.2.3"), "v1.2.3");
    assert!(github_json_array(&serde_json::json!({}), "check_runs").is_empty());
    assert!(github_json_array(&serde_json::json!({"check_runs": 1}), "check_runs").is_empty());

    let partial = github_check_run_entry(&serde_json::json!({}));
    assert_eq!(partial["name"], "");
    assert_eq!(partial["status"], "");
    assert_eq!(partial["conclusion"], serde_json::Value::Null);
    assert_eq!(partial["url"], "");
    // An entry without a status cannot be assumed finished.
    assert_eq!(github_check_state(&[partial]), "pending");

    let timed_out = github_check_run_entry(&serde_json::json!({
        "name": "msrv",
        "status": "completed",
        "conclusion": "timed_out"
    }));
    assert_eq!(github_check_state(&[timed_out]), "failure");

    let failed_status = github_commit_status_entry(&serde_json::json!({
        "context": "ci/deploy",
        "state": "error"
    }));
    assert_eq!(failed_status["status"], "completed");
    assert_eq!(github_check_state(&[failed_status]), "failure");
    let unfinished_status = github_commit_status_entry(&serde_json::json!({}));
    assert_eq!(unfinished_status["status"], "in_progress");
    assert_eq!(unfinished_status["conclusion"], serde_json::Value::Null);
    assert_eq!(github_check_state(&[unfinished_status]), "pending");

    assert_eq!(github_check_state(&[]), "none");
    assert_eq!(
        github_check_state_message("none"),
        "No check run or commit status has reported for this revision yet."
    );
    assert!(github_check_state_message("pending").contains("still running"));
    assert!(github_check_state_message("failure").contains("did not pass"));
    assert!(github_check_state_message("success").contains("passed"));
}

/// Every `ToolKind` variant. The exhaustive match is a compile-time guard:
/// a variant that is added without being classified here fails to build, so
/// the classification test below cannot stop being exhaustive.
fn every_tool_kind() -> Vec<ToolKind> {
    let kinds = [
        ToolKind::ListFiles,
        ToolKind::ReadFile,
        ToolKind::SearchText,
        ToolKind::Glob,
        ToolKind::WebSearch,
        ToolKind::ProposePlan,
        ToolKind::AskUser,
        ToolKind::ClaimGoalReached,
        ToolKind::ApplyPatch,
        ToolKind::RunCommand,
        ToolKind::Decide,
        ToolKind::GitHubListPullRequests,
        ToolKind::GitHubGetPullRequest,
        ToolKind::GitHubGetBranchChecks,
        ToolKind::GitHubCreatePullRequest,
        ToolKind::GitHubPushBranch,
        ToolKind::GitHubListRemoteRefs,
        ToolKind::GitHubFetch,
        ToolKind::GitHubListIssues,
        ToolKind::GitHubListIssueTypes,
        ToolKind::GitHubGetIssue,
        ToolKind::GitHubGetComments,
        ToolKind::GitHubCreateIssue,
        ToolKind::GitHubUpdateIssue,
        ToolKind::GitHubComment,
        ToolKind::GitHubUpdatePullRequest,
        ToolKind::GitHubMarkPullRequestReadyForReview,
        ToolKind::GitHubConvertPullRequestToDraft,
        ToolKind::GitHubAddLabels,
        ToolKind::GitHubRemoveLabels,
    ];
    let mut classified = Vec::with_capacity(kinds.len());
    for kind in kinds {
        match kind {
            ToolKind::ListFiles
            | ToolKind::ReadFile
            | ToolKind::SearchText
            | ToolKind::Glob
            | ToolKind::WebSearch
            | ToolKind::ProposePlan
            | ToolKind::AskUser
            | ToolKind::ClaimGoalReached
            | ToolKind::ApplyPatch
            | ToolKind::RunCommand
            | ToolKind::Decide
            | ToolKind::GitHubListPullRequests
            | ToolKind::GitHubGetPullRequest
            | ToolKind::GitHubGetBranchChecks
            | ToolKind::GitHubCreatePullRequest
            | ToolKind::GitHubPushBranch
            | ToolKind::GitHubListRemoteRefs
            | ToolKind::GitHubFetch
            | ToolKind::GitHubListIssues
            | ToolKind::GitHubListIssueTypes
            | ToolKind::GitHubGetIssue
            | ToolKind::GitHubGetComments
            | ToolKind::GitHubCreateIssue
            | ToolKind::GitHubUpdateIssue
            | ToolKind::GitHubComment
            | ToolKind::GitHubUpdatePullRequest
            | ToolKind::GitHubMarkPullRequestReadyForReview
            | ToolKind::GitHubConvertPullRequestToDraft
            | ToolKind::GitHubAddLabels
            | ToolKind::GitHubRemoveLabels => classified.push(kind),
        }
    }
    classified
}

/// Every tool must be classified and must agree with the policy that decides
/// on it, so the approval expectation cannot drift away from `action_kind`.
/// The comparison uses a policy that prompts for every non-read kind,
/// because `requires_approval` means "may prompt", not "is refused by the
/// shipped presets".
#[test]
fn every_tool_kind_is_classified_and_agrees_with_the_policy_that_gates_it() {
    let policy = ApprovalPolicy {
        read: loom_core::PolicyDecision::Allow,
        write: loom_core::PolicyDecision::RequireApproval,
        command: loom_core::PolicyDecision::RequireApproval,
        network: loom_core::PolicyDecision::RequireApproval,
        destructive: loom_core::PolicyDecision::RequireApproval,
    };
    for kind in every_tool_kind() {
        // An unclassified variant would also be unreachable by name.
        assert_eq!(
            ToolKind::from_name(kind.name()),
            Some(kind),
            "{} is not reachable by its own name",
            kind.name()
        );
        let decision = policy.decision(kind.action_kind());
        assert_eq!(
            kind.requires_approval(),
            decision != loom_core::PolicyDecision::Allow,
            "{} is {:?}, requires_approval={}, default policy decides {decision:?}",
            kind.name(),
            kind.action_kind(),
            kind.requires_approval()
        );
    }
    // The tools that are allowed to run without a prompt must stay exactly
    // the read-only and control tools: no tool may become unapproved that
    // was approved before, or the other way round.
    let unapproved = every_tool_kind()
        .into_iter()
        .filter(|kind| !kind.requires_approval())
        .map(ToolKind::name)
        .collect::<Vec<_>>();
    let expected_unapproved = [
        "list_files",
        "read_file",
        "search_text",
        "glob",
        "propose_plan",
        "ask_user",
        "claim_goal_reached",
        "decide",
    ];
    assert_eq!(unapproved, expected_unapproved.to_vec());
}

/// Names of the tools that are classified as destructive. Kept as one list
/// so the assertions below and the policy expectations cannot drift.
const DESTRUCTIVE_TOOLS: [&str; 2] = ["github_push_branch", "github_remove_labels"];

/// The destructive classification marks these two tools as audited,
/// hard-to-reverse actions for the user to decide about, so it must stay
/// exactly these two tools and the shipped presets must allow them.
/// `RequireApproval` is how a user asks for a prompt per instance, and
/// `run_command` is deliberately not destructive: it stays `Command`.
#[test]
fn destructive_tools_are_the_users_decision_and_run_command_is_not_destructive() {
    let destructive = every_tool_kind()
        .into_iter()
        .filter(|kind| kind.action_kind() == ActionKind::Destructive)
        .map(ToolKind::name)
        .collect::<Vec<_>>();
    assert_eq!(destructive, DESTRUCTIVE_TOOLS.to_vec());
    for name in DESTRUCTIVE_TOOLS {
        let kind = ToolKind::from_name(name).expect("destructive tool is classified");
        assert!(kind.requires_approval(), "{name} may prompt for approval");
        assert_eq!(
            ApprovalPolicy::default().decision(kind.action_kind()),
            loom_core::PolicyDecision::Allow,
            "{name} is allowed by the default policy"
        );
        assert_eq!(
            ApprovalPolicy::auto_approve().decision(kind.action_kind()),
            loom_core::PolicyDecision::Allow,
            "{name} is allowed in automatic mode"
        );
        let gated = ApprovalPolicy {
            destructive: loom_core::PolicyDecision::RequireApproval,
            ..Default::default()
        };
        assert_eq!(
            gated.decision(kind.action_kind()),
            loom_core::PolicyDecision::RequireApproval,
            "{name} prompts when the user gates destructive actions"
        );
    }

    let run_command = ToolKind::RunCommand;
    assert_eq!(run_command.action_kind(), ActionKind::Command);
    assert_eq!(
        ApprovalPolicy::default().decision(run_command.action_kind()),
        loom_core::PolicyDecision::RequireApproval
    );
    assert_eq!(
        ApprovalPolicy::auto_approve().decision(run_command.action_kind()),
        loom_core::PolicyDecision::Allow,
        "commands must stay runnable in automatic mode"
    );
}

#[test]
fn read_file_rejects_files_exceeding_size_limit() {
    let root = std::env::temp_dir().join(format!(
        "loom-tools-large-{}",
        loom_core::AgentSessionId::new()
    ));
    fs::create_dir_all(&root).unwrap();
    let file = fs::File::create(root.join("huge.bin")).unwrap();
    file.set_len(17 * 1024 * 1024).unwrap();
    drop(file);

    let executor = ToolExecutor::new(&root).unwrap();
    let result = executor.execute(&ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "read_file".to_owned(),
        arguments: serde_json::json!({ "path": "huge.bin" }),
    });
    assert!(!result.success);
    assert!(
        result.output.contains("exceeding the 16 MiB read limit"),
        "unexpected output: {}",
        result.output
    );
    fs::remove_dir_all(root).unwrap();
}
