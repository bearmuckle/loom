use loom_core::{AgentSessionId, ProjectId, RunId, Timestamp, ToolCallId, WorkspaceId};
use loom_supervisor::{
    Action, AfkPolicy, CURRENT_POLICY_SCHEMA_VERSION, FORBIDDEN_BLANKET_READ_ONLY_TOOLS,
    FORBIDDEN_EXTRA_COMMANDS, HungWatchPolicy, MAX_EXTRA_READ_ONLY_COMMANDS,
    MAX_EXTRA_READ_ONLY_TOOLS, MAX_MODEL_PREFERENCE_FALLBACKS, MAX_MODEL_PREFERENCE_KINDS,
    ModelPreference, Observation, QuestionStrategy, SupervisorAllowlistCatalog,
    SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorNoticeKind, SupervisorOverview,
    SupervisorPolicy, SupervisorProposalResolution, SupervisorProposalStatus, SupervisorScope,
    ThinkingLevel, UsageGuardPolicy, decide, derive_decision_id, derive_proposal_id,
    derive_request_id, format_preference_model_id, is_forbidden_extra_command,
    is_read_only_tool_call, model_family, normalize_preference_model_id, project_proposals,
    rule_based_simplest_answer,
};
use serde_json::json;

fn ts(secs: u64) -> Timestamp {
    Timestamp::from_unix_millis(secs * 1_000)
}

#[test]
fn decide_table_covers_approvals_questions_hung_and_usage() {
    let session_id = AgentSessionId::new();
    let run_id = RunId::new();
    let tool_call_id = ToolCallId::new();

    let mut afk_on = SupervisorPolicy::default();
    afk_on.afk.enabled = true;
    afk_on.afk.deny_after_secs = 60;
    afk_on.afk.carry_on_message = "AFK: skip writes and continue".to_owned();
    afk_on.afk.question_strategy = QuestionStrategy::Simplest;

    let read_approval = Observation::PendingApproval {
        session_id,
        run_id,
        tool_call_id,
        tool_name: "read_file".to_owned(),
        arguments: json!({"path": "README.md"}),
        requested_at: ts(100),
    };
    let safe_cmd_approval = Observation::PendingApproval {
        session_id,
        run_id,
        tool_call_id,
        tool_name: "run_command".to_owned(),
        arguments: json!({"command": "git", "args": ["status"]}),
        requested_at: ts(100),
    };
    let write_approval = Observation::PendingApproval {
        session_id,
        run_id,
        tool_call_id,
        tool_name: "apply_patch".to_owned(),
        arguments: json!({"patch": "..."}),
        requested_at: ts(100),
    };
    let unsafe_cmd_approval = Observation::PendingApproval {
        session_id,
        run_id,
        tool_call_id,
        tool_name: "run_command".to_owned(),
        arguments: json!({"command": "rm", "args": ["-rf", "target"]}),
        requested_at: ts(100),
    };
    let question = Observation::PendingQuestion {
        session_id,
        run_id,
        prompt: "Which approach?\n1. Add a huge framework\n2. Keep the minimal helper".to_owned(),
        asked_at: ts(100),
    };
    let running_tool = Observation::RunningToolCall {
        session_id,
        run_id,
        tool_call_id,
        tool_name: "run_command".to_owned(),
        started_at: ts(100),
    };
    let usage_high = Observation::UsageSnapshot {
        provider_id: "openai".to_owned(),
        window_name: "five_hour".to_owned(),
        window_label: "5-hour".to_owned(),
        used_pct: 80,
        resets_at_unix_secs: Some(1_800_000_000),
    };
    let usage_low = Observation::UsageSnapshot {
        provider_id: "openai".to_owned(),
        window_name: "five_hour".to_owned(),
        window_label: "5-hour".to_owned(),
        used_pct: 79,
        resets_at_unix_secs: Some(1_800_000_000),
    };

    // 1. Read-only tool -> Approve immediately when AFK is on.
    assert!(matches!(
        decide(&afk_on, &read_approval, ts(100)).as_slice(),
        [Action::Approve {
            run_id: r,
            tool_call_id: t,
            ..
        }] if *r == run_id && *t == tool_call_id
    ));

    // 2. Allowlisted safe shell command -> Approve immediately when AFK is on.
    assert!(matches!(
        decide(&afk_on, &safe_cmd_approval, ts(100)).as_slice(),
        [Action::Approve {
            run_id: r,
            tool_call_id: t,
            ..
        }] if *r == run_id && *t == tool_call_id
    ));

    // 3. Write tool before deny_after -> empty; at/after deny_after -> Reject with carry-on text.
    assert!(decide(&afk_on, &write_approval, ts(159)).is_empty());
    assert_eq!(
        decide(&afk_on, &write_approval, ts(160)),
        vec![Action::Reject {
            run_id,
            tool_call_id,
            reason: "AFK: skip writes and continue".to_owned(),
        }]
    );

    // 4. Unsafe shell command fails closed (treated as write/non-read-only).
    assert!(decide(&afk_on, &unsafe_cmd_approval, ts(100)).is_empty());
    assert_eq!(
        decide(&afk_on, &unsafe_cmd_approval, ts(160)),
        vec![Action::Reject {
            run_id,
            tool_call_id,
            reason: "AFK: skip writes and continue".to_owned(),
        }]
    );

    // 5. Pending question with Simplest picks the minimal option via rules.
    let answer_actions = decide(&afk_on, &question, ts(101));
    assert_eq!(answer_actions.len(), 1);
    match &answer_actions[0] {
        Action::Answer {
            run_id: r, text, ..
        } => {
            assert_eq!(*r, run_id);
            assert!(text.contains("Keep the minimal helper"), "{text}");
        }
        other => panic!("expected Answer, got {other:?}"),
    }

    // 6. Pending question with Escalate emits nothing.
    let mut escalate_policy = afk_on.clone();
    escalate_policy.afk.question_strategy = QuestionStrategy::Escalate;
    assert!(decide(&escalate_policy, &question, ts(500)).is_empty());

    // 7. Hung watch: nothing before threshold, Notify at threshold.
    assert!(decide(&afk_on, &running_tool, ts(399)).is_empty());
    assert!(matches!(
        decide(&afk_on, &running_tool, ts(400)).as_slice(),
        [Action::Notify {
            kind: SupervisorNoticeKind::HungToolCall,
            dedupe_key,
            ..
        }] if dedupe_key == &format!("hung:{run_id}:{tool_call_id}")
    ));

    // 8. Usage guard: nothing below threshold, Notify at threshold.
    assert!(decide(&afk_on, &usage_low, ts(100)).is_empty());
    assert!(matches!(
        decide(&afk_on, &usage_high, ts(100)).as_slice(),
        [Action::Notify {
            kind: SupervisorNoticeKind::UsageWarning,
            dedupe_key,
            ..
        }] if dedupe_key == "usage:openai:five_hour:80:1800000000"
    ));

    // 9. Default policy has AFK off (0 actions on approvals/questions), hung & usage advisory on.
    let default_policy = SupervisorPolicy::default();
    assert!(!default_policy.afk.enabled);
    assert!(default_policy.hung_watch.enabled);
    assert!(default_policy.usage_guard.enabled);
    assert!(decide(&default_policy, &read_approval, ts(1000)).is_empty());
    assert!(decide(&default_policy, &write_approval, ts(1000)).is_empty());
    assert!(decide(&default_policy, &question, ts(1000)).is_empty());
}

#[test]
fn property_decide_never_returns_action_outside_enabled_behaviours() {
    let session_id = AgentSessionId::new();
    let run_id = RunId::new();
    let tool_call_id = ToolCallId::new();

    let observations = [
        Observation::PendingApproval {
            session_id,
            run_id,
            tool_call_id,
            tool_name: "read_file".to_owned(),
            arguments: json!({"path": "a.rs"}),
            requested_at: ts(0),
        },
        Observation::PendingApproval {
            session_id,
            run_id,
            tool_call_id,
            tool_name: "apply_patch".to_owned(),
            arguments: json!({}),
            requested_at: ts(0),
        },
        Observation::PendingApproval {
            session_id,
            run_id,
            tool_call_id,
            tool_name: "run_command".to_owned(),
            arguments: json!({"command": "ls", "args": []}),
            requested_at: ts(0),
        },
        Observation::PendingQuestion {
            session_id,
            run_id,
            prompt: "Proceed? (y/n)".to_owned(),
            asked_at: ts(0),
        },
        Observation::RunningToolCall {
            session_id,
            run_id,
            tool_call_id,
            tool_name: "run_command".to_owned(),
            started_at: ts(0),
        },
        Observation::UsageSnapshot {
            provider_id: "anthropic".to_owned(),
            window_name: "five_hour".to_owned(),
            window_label: "5-hour".to_owned(),
            used_pct: 95,
            resets_at_unix_secs: Some(1234),
        },
    ];

    for afk_enabled in [false, true] {
        for ro_auto in [false, true] {
            for strategy in [QuestionStrategy::Escalate, QuestionStrategy::Simplest] {
                for hung_enabled in [false, true] {
                    for usage_enabled in [false, true] {
                        let policy = SupervisorPolicy {
                            schema_version: CURRENT_POLICY_SCHEMA_VERSION,
                            instructions: String::new(),
                            afk: AfkPolicy {
                                enabled: afk_enabled,
                                read_only_auto_approve: ro_auto,
                                question_strategy: strategy,
                                deny_after_secs: 10,
                                carry_on_message: "carry on".to_owned(),
                                extra_read_only_tools: Vec::new(),
                                extra_read_only_commands: Vec::new(),
                            },
                            hung_watch: HungWatchPolicy {
                                enabled: hung_enabled,
                                threshold_secs: 10,
                            },
                            usage_guard: UsageGuardPolicy {
                                enabled: usage_enabled,
                                warn_at_pct: 80,
                            },
                            model_preferences: Default::default(),
                        };
                        for obs in &observations {
                            for action in decide(&policy, obs, ts(1000)) {
                                match action {
                                    Action::Approve { .. } => {
                                        assert!(afk_enabled && ro_auto);
                                    }
                                    Action::Reject { .. } => {
                                        assert!(afk_enabled);
                                    }
                                    Action::Answer { .. } => {
                                        assert!(
                                            afk_enabled && strategy == QuestionStrategy::Simplest
                                        );
                                    }
                                    Action::Notify {
                                        kind: SupervisorNoticeKind::HungToolCall,
                                        ..
                                    } => {
                                        assert!(hung_enabled);
                                    }
                                    Action::Notify {
                                        kind: SupervisorNoticeKind::UsageWarning,
                                        ..
                                    } => {
                                        assert!(usage_enabled);
                                    }
                                    Action::Direct { .. }
                                    | Action::ApplyModel { .. }
                                    | Action::ProposeArchive { .. }
                                    | Action::ProposeModel { .. }
                                    | Action::ProposeReview { .. } => {
                                        panic!(
                                            "decide() emitted unexpected action {action:?} when \
                                             model_preferences is empty"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn read_only_classifier_allows_only_allowlisted_tools_and_safe_commands() {
    let extra = vec!["custom_inspector".to_owned()];

    // Built-in read-only tools.
    for tool in [
        "read_file",
        "list_files",
        "search_text",
        "glob",
        "read_child_file",
        "review_project_child",
        "list_project_children",
        "wait_for_project_children",
        "list_project_message_recipients",
    ] {
        assert!(is_read_only_tool_call(tool, &json!({}), &[], &[]));
    }
    assert!(is_read_only_tool_call(
        "custom_inspector",
        &json!({}),
        &extra,
        &[],
    ));

    // Safe allowlisted shell commands, including scoped relative cwd and timeout_ms.
    for (cmd, args) in [
        ("ls", json!(["-la"])),
        ("cat", json!(["Cargo.toml"])),
        ("git", json!(["status"])),
        ("git", json!(["log", "-n", "5"])),
        ("git", json!(["diff", "Cargo.toml"])),
        ("rg", json!(["SupervisorPolicy", "crates"])),
    ] {
        assert!(
            is_read_only_tool_call(
                "run_command",
                &json!({"command": cmd, "args": args}),
                &[],
                &[],
            ),
            "expected {cmd} {args} to be read-only"
        );
    }
    assert!(is_read_only_tool_call(
        "run_command",
        &json!({"command": "ls", "args": ["-la"], "cwd": "crates/loom-core", "timeout_ms": 5000}),
        &[],
        &[],
    ));

    // Fail-closed cases: write tools, unknown tools, arbitrary commands, shell structure,
    // escaping cwd, invalid cwd/timeout_ms, unknown run_command keys, and claude_code_permission.
    for (tool, args) in [
        ("apply_patch", json!({"patch": ""})),
        ("unknown_tool", json!({})),
        ("claude_code_permission", json!({"tool": "Read"})),
        ("claude_code_permission", json!({"tool": "Bash"})),
        (
            "run_command",
            json!({"command": "sh", "args": ["-c", "ls"]}),
        ),
        (
            "run_command",
            json!({"command": "bash", "args": ["-c", "cat Cargo.toml"]}),
        ),
        (
            "run_command",
            json!({"command": "cat", "args": ["/etc/passwd"]}),
        ),
        (
            "run_command",
            json!({"command": "cat", "args": ["../secret"]}),
        ),
        (
            "run_command",
            json!({"command": "cat", "args": ["passwd"], "cwd": "/etc"}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "cwd": "../outside"}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "cwd": "sub/../../outside"}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "cwd": "C:\\Windows"}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "cwd": "\\\\server\\share"}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "cwd": 123}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "cwd": ""}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "timeout_ms": "5000"}),
        ),
        (
            "run_command",
            json!({"command": "ls", "args": [], "env": {"LD_PRELOAD": "/tmp/x.so"}}),
        ),
        ("run_command", json!({"command": "git", "args": ["push"]})),
        (
            "run_command",
            json!({"command": "git", "args": ["status", "; rm -rf /"]}),
        ),
        (
            "run_command",
            json!({"command": "echo", "args": ["harmless text"]}),
        ),
        ("run_command", json!({"command": "cargo", "args": ["test"]})),
        ("run_command", json!({"command": 123})),
        (
            "run_command",
            json!({"command": "ls", "args": "not-an-array"}),
        ),
    ] {
        assert!(
            !is_read_only_tool_call(tool, &args, &extra, &[]),
            "expected {tool} {args} to fail closed"
        );
    }

    // Mutating / destructive / permission-bridge tools cannot be allowlisted via extra_read_only_tools.
    for forbidden in [
        "claude_code_permission",
        "github_mark_pull_request_ready_for_review",
        "github_convert_pull_request_to_draft",
        "github_add_labels",
        "github_remove_labels",
        "delegate_project_task",
        "delegate_project_code_task",
        "control_project_child",
        "integrate_project_child",
    ] {
        let extra_with_forbidden = vec![forbidden.to_owned()];
        assert!(
            !is_read_only_tool_call(forbidden, &json!({}), &extra_with_forbidden, &[]),
            "expected forbidden tool {forbidden} to fail closed even if listed in extra_read_only_tools"
        );
        let mut bad_policy = SupervisorPolicy::default();
        bad_policy.afk.extra_read_only_tools = extra_with_forbidden;
        assert!(
            bad_policy.validate().is_err(),
            "expected policy validation to reject forbidden tool {forbidden}"
        );
    }

    // ask_user supports up to 6 options (1..=6 and A..=F).
    let six_opt_prompt =
        "Pick one:\n1. Rewrite\n2. Migrate\n3. Split\n4. Defer\n5. Keep minimal default\n6. Abort";
    let answer = rule_based_simplest_answer(six_opt_prompt);
    assert!(
        answer.contains("Keep minimal default"),
        "expected option 5 to match, got: {answer}"
    );
    let lettered_six =
        "Choose:\nA) Full rewrite\nB) Cache\nC) Batch\nD) Shard\nE) Proxy\nF) Simplest fallback";
    let lettered_answer = rule_based_simplest_answer(lettered_six);
    assert!(
        lettered_answer.contains("Simplest fallback"),
        "expected option F to match, got: {lettered_answer}"
    );
}

#[test]
fn policy_serde_round_trip_unknown_fields_and_version_migration() {
    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    policy.afk.deny_after_secs = 45;
    policy.afk.question_strategy = QuestionStrategy::Simplest;
    policy.afk.extra_read_only_tools = vec!["my_read_tool".to_owned()];
    policy.hung_watch.threshold_secs = 120;
    policy.usage_guard.warn_at_pct = 85;

    let encoded = serde_json::to_string(&policy).unwrap();
    let decoded = SupervisorPolicy::from_json_str(&encoded).unwrap();
    assert_eq!(decoded, policy);

    // Unknown fields are ignored safely for forward/backward compatibility.
    let with_unknown = json!({
        "schema_version": 1,
        "unknown_top_level": true,
        "afk": {
            "enabled": true,
            "future_flag": 42
        }
    });
    let parsed = SupervisorPolicy::from_json_value(with_unknown).unwrap();
    assert_eq!(parsed.schema_version, 1);
    assert!(parsed.afk.enabled);
    assert!(parsed.hung_watch.enabled);

    // v0 / unversioned payload migrates cleanly to v1.
    let unversioned = json!({
        "afk": { "enabled": true, "deny_after_secs": 30 }
    });
    let migrated = SupervisorPolicy::from_json_value(unversioned).unwrap();
    assert_eq!(migrated.schema_version, CURRENT_POLICY_SCHEMA_VERSION);
    assert!(migrated.afk.enabled);
    assert_eq!(migrated.afk.deny_after_secs, 30);

    // Future schema version is rejected.
    let future = json!({ "schema_version": 99 });
    assert!(SupervisorPolicy::from_json_value(future).is_err());

    // Blanket shell tool in extra_read_only_tools is rejected by validation.
    let mut bad = SupervisorPolicy::default();
    bad.afk.extra_read_only_tools = vec!["run_command".to_owned()];
    assert!(bad.validate().is_err());

    // Scope parse/display round-trip.
    let ws = SupervisorScope::Workspace(WorkspaceId::new());
    assert_eq!(ws.to_string().parse::<SupervisorScope>().unwrap(), ws);
    let proj = SupervisorScope::Project(ProjectId::new());
    assert_eq!(proj.to_string().parse::<SupervisorScope>().unwrap(), proj);
}

#[test]
fn request_ids_and_proposals_are_deterministic_and_project_overview() {
    let run_id = RunId::new();
    let tool_call_id = ToolCallId::new();
    let first = derive_request_id(1, run_id, Some(tool_call_id), "approve");
    let second = derive_request_id(1, run_id, Some(tool_call_id), "approve");
    let different_version = derive_request_id(2, run_id, Some(tool_call_id), "approve");
    let different_action = derive_request_id(1, run_id, Some(tool_call_id), "reject");

    assert_eq!(first, second);
    assert_ne!(first, different_version);
    assert_ne!(first, different_action);
    assert_eq!(first.as_uuid().get_version_num(), 4);
    assert_eq!(first.issued_at_unix_millis(), None);

    let workspace_id = WorkspaceId::new();
    let session_id = AgentSessionId::new();
    let scope = SupervisorScope::Workspace(workspace_id);
    let proposal_decision_id = derive_decision_id(scope, 1, "propose-archive:1");
    let decisions = vec![
        SupervisorDecisionRecord {
            id: derive_decision_id(scope, 1, "approve:1"),
            scope,
            workspace_id,
            project_id: None,
            session_id: Some(session_id),
            run_id: Some(run_id),
            tool_call_id: Some(tool_call_id),
            policy_version: 1,
            action: Action::Approve {
                run_id,
                tool_call_id,
                reason: "read-only".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Applied,
            dedupe_key: None,
            created_at: ts(10),
        },
        SupervisorDecisionRecord {
            id: proposal_decision_id,
            scope,
            workspace_id,
            project_id: None,
            session_id: Some(session_id),
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: Action::ProposeArchive {
                session_id,
                reason: "finished session".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Recorded,
            dedupe_key: None,
            created_at: ts(20),
        },
    ];

    let pending = project_proposals(&decisions, &[]);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].status, SupervisorProposalStatus::Pending);
    let overview = SupervisorOverview::from_records(&decisions, &pending);
    assert_eq!(overview.approved_count, 1);
    assert_eq!(overview.open_proposals_count, 1);

    let resolved = project_proposals(
        &decisions,
        &[SupervisorProposalResolution {
            proposal_id: derive_proposal_id(proposal_decision_id),
            accepted: true,
            resolved_at: ts(30),
            outcome: None,
        }],
    );
    assert_eq!(resolved[0].status, SupervisorProposalStatus::Accepted);
    assert_eq!(
        SupervisorOverview::from_records(&decisions, &resolved).open_proposals_count,
        0
    );

    // Rules-only answerer never returns empty text.
    assert!(!rule_based_simplest_answer("Should we refactor?").is_empty());
    assert!(!rule_based_simplest_answer("Continue? (y/n)").is_empty());
}

#[test]
fn extra_read_only_commands_classifier_and_validation_fail_closed() {
    let extra_tools = vec!["custom_inspector".to_owned()];
    let extra_commands = vec!["jq".to_owned()];

    // Built-in safe shell commands still pass; built-in mutating git subcommands still fail.
    for (cmd, args) in [
        ("ls", json!(["-la"])),
        ("cat", json!(["Cargo.toml"])),
        ("git", json!(["status"])),
    ] {
        assert!(
            is_read_only_tool_call(
                "run_command",
                &json!({"command": cmd, "args": args}),
                &extra_tools,
                &extra_commands,
            ),
            "expected built-in {cmd} {args} to stay read-only"
        );
    }
    for (cmd, args) in [
        ("git", json!(["push"])),
        ("git", json!(["commit", "-m", "nope"])),
    ] {
        assert!(
            !is_read_only_tool_call(
                "run_command",
                &json!({"command": cmd, "args": args}),
                &extra_tools,
                &extra_commands,
            ),
            "expected {cmd} {args} to fail closed"
        );
    }

    // Even if someone forces "git" into extra_read_only_commands in memory,
    // extras must never widen built-in programs.
    let poisoned_git = vec!["git".to_owned()];
    assert!(!is_read_only_tool_call(
        "run_command",
        &json!({"command": "git", "args": ["push"]}),
        &[],
        &poisoned_git,
    ));
    assert!(!is_read_only_tool_call(
        "run_command",
        &json!({"command": "git", "args": ["commit", "file.rs"]}),
        &[],
        &poisoned_git,
    ));

    // Adding `jq` allows safe operands and the tiny help/version flag set.
    for args in [
        json!([".", "file.json"]),
        json!([".items", "crates/loom-core/Cargo.toml"]),
        json!(["-h"]),
        json!(["--help"]),
        json!(["--version"]),
        json!(["-V"]),
    ] {
        assert!(
            is_read_only_tool_call(
                "run_command",
                &json!({"command": "jq", "args": args}),
                &[],
                &extra_commands,
            ),
            "expected jq {args} to be read-only via extra_read_only_commands"
        );
    }

    // Disallowed options, metacharacters, `..`, absolute paths, unknown keys,
    // path-qualified binaries, and non-allowlisted commands all fail closed.
    for payload in [
        json!({"command": "jq", "args": ["-c", ".", "file.json"]}),
        json!({"command": "jq", "args": ["--eval", ".", "file.json"]}),
        json!({"command": "jq", "args": ["-v"]}),
        json!({"command": "jq", "args": ["-e", ".", "file.json"]}),
        json!({"command": "jq", "args": ["-f", "script.jq", "file.json"]}),
        json!({"command": "jq", "args": ["--exec", "sh"]}),
        json!({"command": "jq", "args": ["-o", "out.json"]}),
        json!({"command": "jq", "args": ["--output", "out.json"]}),
        json!({"command": "jq", "args": [".", "../secret.json"]}),
        json!({"command": "jq", "args": ["..", "file.json"]}),
        json!({"command": "jq", "args": [".", "/etc/passwd"]}),
        json!({"command": "jq", "args": [".; rm -rf /", "file.json"]}),
        json!({"command": "jq", "args": ["$(whoami)", "file.json"]}),
        json!({"command": "jq", "args": [".", "file.json"], "cwd": "../outside"}),
        json!({"command": "jq", "args": [".", "file.json"], "env": {"A": "1"}}),
        json!({"command": "/bin/jq", "args": [".", "file.json"]}),
        json!({"command": "./jq", "args": [".", "file.json"]}),
        json!({"command": "yq", "args": [".", "file.yaml"]}),
    ] {
        assert!(
            !is_read_only_tool_call("run_command", &payload, &extra_tools, &extra_commands),
            "expected {payload} to fail closed"
        );
    }

    // Extra tools still cannot sneak `run_command` through even if forced in memory.
    let poisoned_tools = vec!["run_command".to_owned()];
    assert!(!is_read_only_tool_call(
        "run_command",
        &json!({"command": "yq", "args": [".", "file.yaml"]}),
        &poisoned_tools,
        &[],
    ));

    // Policy validation rejects forbidden commands, built-in commands (including
    // git with .exe/.cmd/.bat and version suffixes), paths, metacharacters,
    // empty strings, and >64 entries.
    for rejected in [
        "python",
        "python3",
        "bash",
        "sh",
        "rm",
        "curl",
        "find",
        "git",
        "GIT",
        "git.exe",
        "git.cmd",
        "git.bat",
        "GIT.CMD",
        "GIT.BAT",
        "git2",
        "git-2.40",
        "git-2.40.cmd",
        "bash.exe",
        "ls",
        "cat",
        "cat.cmd",
        "rg",
        "rg.bat",
        "/bin/jq",
        "./jq",
        "..",
        ".",
        "",
        "   ",
        "jq;sh",
        "jq | cat",
        "-jq",
        "jq\n",
    ] {
        let mut policy = SupervisorPolicy::default();
        policy.afk.extra_read_only_commands = vec![rejected.to_owned()];
        assert!(
            policy.validate().is_err(),
            "expected extra_read_only_commands to reject '{rejected}'"
        );
    }

    // Even if `git.cmd` or `git.bat` is forced into the extra allowlist in
    // memory, mutating subcommands like `git.cmd push` are never classified
    // read-only, while safe extras (`jq`) and built-ins (`rg`) keep working.
    let poisoned_git_wrappers = vec![
        "git.cmd".to_owned(),
        "git.bat".to_owned(),
        "git.exe".to_owned(),
        "git-2.40.cmd".to_owned(),
        "jq".to_owned(),
    ];
    for wrapper in ["git.cmd", "git.bat", "git.exe", "git-2.40.cmd"] {
        assert!(
            !is_read_only_tool_call(
                "run_command",
                &json!({"command": wrapper, "args": ["push"]}),
                &[],
                &poisoned_git_wrappers,
            ),
            "'{wrapper} push' must never be classified read-only"
        );
    }
    assert!(is_read_only_tool_call(
        "run_command",
        &json!({"command": "jq", "args": [".", "file.json"]}),
        &[],
        &poisoned_git_wrappers,
    ));
    assert!(is_read_only_tool_call(
        "run_command",
        &json!({"command": "rg", "args": ["needle", "crates"]}),
        &[],
        &[],
    ));

    // Too many entries (> 64) fail validation for both tools and commands.
    let mut too_many_cmds = SupervisorPolicy::default();
    too_many_cmds.afk.extra_read_only_commands = (0..=MAX_EXTRA_READ_ONLY_COMMANDS)
        .map(|i| format!("cmd{i}"))
        .collect();
    assert!(too_many_cmds.validate().is_err());

    let mut too_many_tools = SupervisorPolicy::default();
    too_many_tools.afk.extra_read_only_tools = (0..=MAX_EXTRA_READ_ONLY_TOOLS)
        .map(|i| format!("tool_{i}"))
        .collect();
    assert!(too_many_tools.validate().is_err());

    // Stored v1 policies without `extra_read_only_commands` keep loading cleanly.
    let legacy_v1 = json!({
        "schema_version": 1,
        "afk": {
            "enabled": true,
            "read_only_auto_approve": true,
            "question_strategy": "escalate",
            "deny_after_secs": 300,
            "carry_on_message": "Carry on",
            "extra_read_only_tools": ["my_tool"]
        }
    });
    let loaded = SupervisorPolicy::from_json_value(legacy_v1).unwrap();
    assert_eq!(loaded.schema_version, CURRENT_POLICY_SCHEMA_VERSION);
    assert_eq!(loaded.afk.extra_read_only_tools, vec!["my_tool".to_owned()]);
    assert!(loaded.afk.extra_read_only_commands.is_empty());

    // Normalize trims and deduplicates extra commands and tools.
    let mut policy = SupervisorPolicy::default();
    policy.afk.extra_read_only_commands = vec![" jq ".to_owned(), "jq".to_owned(), "yq".to_owned()];
    let normalized = policy.normalized().unwrap();
    assert_eq!(
        normalized.afk.extra_read_only_commands,
        vec!["jq".to_owned(), "yq".to_owned()]
    );

    // Policy merge helpers are idempotent on duplicate add / absent remove and preserve other fields.
    let mut merged = SupervisorPolicy::default();
    merged.afk.enabled = true;
    merged.afk.carry_on_message = "Custom carry on".to_owned();
    merged.allow_extra_read_only_tool(" my_tool ").unwrap();
    merged.allow_extra_read_only_tool("my_tool").unwrap();
    assert_eq!(merged.afk.extra_read_only_tools, vec!["my_tool".to_owned()]);
    merged.allow_extra_read_only_command(" jq ").unwrap();
    merged.allow_extra_read_only_command("jq").unwrap();
    assert_eq!(merged.afk.extra_read_only_commands, vec!["jq".to_owned()]);
    merged.remove_extra_read_only_tool("absent_tool").unwrap();
    merged.remove_extra_read_only_command("absent_cmd").unwrap();
    merged.remove_extra_read_only_tool("my_tool").unwrap();
    merged.remove_extra_read_only_command("jq").unwrap();
    assert!(merged.afk.extra_read_only_tools.is_empty());
    assert!(merged.afk.extra_read_only_commands.is_empty());
    assert!(merged.afk.enabled);
    assert_eq!(merged.afk.carry_on_message, "Custom carry on");

    // Catalog reflects the classifier constants directly.
    let catalog = SupervisorAllowlistCatalog::current();
    assert!(
        catalog
            .builtin_read_only_tools
            .contains(&"read_file".to_owned())
    );
    assert!(
        catalog
            .builtin_read_only_commands
            .contains(&"git".to_owned())
    );
    assert!(
        catalog
            .builtin_read_only_commands
            .contains(&"ls".to_owned())
    );
    assert_eq!(
        catalog.forbidden_tools.len(),
        FORBIDDEN_BLANKET_READ_ONLY_TOOLS.len()
    );
    assert_eq!(
        catalog.forbidden_commands.len(),
        FORBIDDEN_EXTRA_COMMANDS.len()
    );
}

#[test]
fn forbidden_extra_commands_reject_versioned_interpreters_windows_scripts_and_new_runners() {
    // Versioned interpreters, Windows script suffixes, and newly added runners/compilers.
    for forbidden in [
        "python3.12",
        "python3.12.1",
        "PYTHON3.12",
        "python3.12.exe",
        "python.bat",
        "python-3.12",
        "node20",
        "node-20",
        "node-20.cmd",
        "nodejs",
        "perl5.38",
        "ruby3.3",
        "php8.3",
        "lua5.4",
        "npm.cmd",
        "NPM.CMD",
        "npm.bat",
        "sqlite3.45",
        "uv",
        "pipx",
        "bunx",
        "tsx",
        "gcc",
        "gcc-14",
        "clang",
        "clang-18",
        "javac",
        "Rscript",
        "rscript",
        "Rscript.exe",
        "Rscript4.3",
        "julia",
        "julia1.11",
    ] {
        assert!(
            is_forbidden_extra_command(forbidden),
            "expected '{forbidden}' to be forbidden"
        );
        let mut policy = SupervisorPolicy::default();
        policy.afk.extra_read_only_commands = vec![forbidden.to_owned()];
        assert!(
            policy.validate().is_err(),
            "expected policy validation to reject forbidden command '{forbidden}'"
        );
        assert!(
            !is_read_only_tool_call(
                "run_command",
                &json!({"command": forbidden, "args": ["--version"]}),
                &[],
                &[forbidden.to_owned()],
            ),
            "expected classifier to fail closed on '{forbidden}'"
        );
    }

    // Safe non-matches and prefix-sharing names (must not over-forbid).
    for allowed_by_forbidden_check in ["jq", "rg", "gopass", "google", "sha256sum", "yq"] {
        assert!(
            !is_forbidden_extra_command(allowed_by_forbidden_check),
            "expected '{allowed_by_forbidden_check}' NOT to be matched as forbidden"
        );
    }

    // Non-builtin safe names like `jq` and `gopass` pass policy validation.
    let mut policy = SupervisorPolicy::default();
    policy.afk.extra_read_only_commands = vec!["jq".to_owned(), "gopass".to_owned()];
    assert!(policy.validate().is_ok());

    // Newly added runners appear in the live read-only catalog.
    let catalog = SupervisorAllowlistCatalog::current();
    for expected in [
        "uv", "pipx", "bunx", "tsx", "gcc", "clang", "javac", "Rscript", "julia",
    ] {
        assert!(
            catalog.forbidden_commands.iter().any(|c| c == expected),
            "expected '{expected}' in catalog.forbidden_commands"
        );
    }
}

#[test]
fn model_family_helper_table_covers_known_encoded_and_fallback_names() {
    let cases = [
        ("anthropic/claude-sonnet-4", "claude"),
        ("anthropic/claude-opus-4", "claude"),
        (r#"loom:model:v1:["anthropic","claude-sonnet-4"]"#, "claude"),
        (
            r#"loom:model:v1:["github-copilot","claude-3.5-sonnet"]"#,
            "claude",
        ),
        ("openrouter/anthropic/claude-3.5-sonnet", "claude"),
        (
            "bedrock/anthropic.claude-3-5-sonnet-20241022-v2:0",
            "claude",
        ),
        ("openai/gpt-4o", "gpt"),
        ("openai/gpt-5", "gpt"),
        (r#"loom:model:v1:["openai","gpt-5"]"#, "gpt"),
        ("openai/chatgpt-4o-latest", "gpt"),
        ("openai/o3-mini", "openai-o"),
        ("openai/o1", "openai-o"),
        ("google/gemini-2.5-pro", "gemini"),
        ("google/gemini-2.5-flash", "gemini"),
        (r#"loom:model:v1:["google","gemini-2.5-pro"]"#, "gemini"),
        ("deepseek/deepseek-chat", "deepseek"),
        ("deepseek/deepseek-reasoner", "deepseek"),
        ("meta/llama-3.3-70b", "llama"),
        ("ollama/llama3.2:latest", "llama"),
        ("mistral/mistral-large", "mistral"),
        ("mistral/codestral-latest", "mistral"),
        ("alibaba/qwen-2.5-coder", "qwen"),
        ("xai/grok-3", "grok"),
        ("deterministic/loom-demo-v1", "loom"),
        ("acme/widget-v2", "widget"),
        ("acme/", "acme"),
        ("", "unknown"),
        ("   ", "unknown"),
        ("loom:model:v1:not-valid-json", "loom"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            model_family(input),
            expected,
            "unexpected model_family for '{input}'"
        );
    }

    // Same-family checks used by the upcoming multi-model review slice.
    assert_eq!(
        model_family("anthropic/claude-sonnet-4"),
        model_family("anthropic/claude-opus-4")
    );
    assert_eq!(model_family("openai/gpt-4o"), model_family("openai/gpt-5"));
    assert_ne!(
        model_family("anthropic/claude-sonnet-4"),
        model_family("openai/gpt-5")
    );
    assert_ne!(
        model_family("google/gemini-2.5-pro"),
        model_family("deepseek/deepseek-chat")
    );
}

#[test]
fn model_preferences_policy_validation_normalization_merge_and_legacy_v1_load() {
    // 1. Model ID normalization accepts provider/model and canonical loom:model:v1: forms.
    let encoded = normalize_preference_model_id("anthropic/claude-sonnet-4").unwrap();
    assert_eq!(encoded, r#"loom:model:v1:["anthropic","claude-sonnet-4"]"#);
    assert_eq!(normalize_preference_model_id(&encoded).unwrap(), encoded);
    assert_eq!(
        format_preference_model_id(&encoded),
        "anthropic/claude-sonnet-4"
    );

    // Invalid model IDs (empty, current alias, bare model without provider, malformed v1).
    for bad in [
        "",
        "   ",
        "current",
        "CURRENT",
        "openai/current",
        "gpt-4o",
        "/gpt-4o",
        "openai/",
        "loom:model:v1:bad",
        r#"loom:model:v1:["","gpt-4o"]"#,
        r#"loom:model:v1:["openai",""]"#,
        "openai/gpt-4o\n",
    ] {
        assert!(
            normalize_preference_model_id(bad).is_err(),
            "expected model ID '{bad}' to be rejected"
        );
    }

    // ThinkingLevel parsing accepts off/low/medium/high/max and rejects unknown values.
    for (raw, expected) in [
        ("off", ThinkingLevel::Off),
        ("low", ThinkingLevel::Low),
        ("MEDIUM", ThinkingLevel::Medium),
        ("high", ThinkingLevel::High),
        ("max", ThinkingLevel::Max),
    ] {
        assert_eq!(raw.parse::<ThinkingLevel>().unwrap(), expected);
    }
    assert!("ultra".parse::<ThinkingLevel>().is_err());

    // 2. Server-side merge helpers preserve unrelated fields, normalize kinds/models,
    //    deduplicate fallbacks, replace existing kind, and are idempotent on unset.
    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    policy.afk.extra_read_only_commands = vec!["jq".to_owned()];

    policy
        .set_model_preference(
            " Review ",
            ModelPreference {
                model: "anthropic/claude-sonnet-4".to_owned(),
                thinking: Some(ThinkingLevel::High),
                fallbacks: vec![
                    "anthropic/claude-sonnet-4".to_owned(), // dup of primary -> dropped
                    "openai/gpt-5".to_owned(),
                    "openai/gpt-5".to_owned(), // dup -> dropped
                ],
            },
        )
        .unwrap();

    assert!(policy.afk.enabled);
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);
    let review = policy.model_preferences.get("review").unwrap();
    assert_eq!(
        review.model,
        r#"loom:model:v1:["anthropic","claude-sonnet-4"]"#
    );
    assert_eq!(review.thinking, Some(ThinkingLevel::High));
    assert_eq!(
        review.fallbacks,
        vec![r#"loom:model:v1:["openai","gpt-5"]"#]
    );

    // Replacing existing kind only updates that kind.
    policy
        .set_model_preference(
            "cheap",
            ModelPreference {
                model: "deepseek/deepseek-chat".to_owned(),
                thinking: Some(ThinkingLevel::Off),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    policy
        .set_model_preference(
            "review",
            ModelPreference {
                model: "google/gemini-2.5-pro".to_owned(),
                thinking: Some(ThinkingLevel::Medium),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(
        policy.model_preferences["review"].model,
        r#"loom:model:v1:["google","gemini-2.5-pro"]"#
    );
    assert_eq!(
        policy.model_preferences["cheap"].model,
        r#"loom:model:v1:["deepseek","deepseek-chat"]"#
    );

    // Unset absent kind is idempotent; unset existing kind removes only that kind.
    policy.unset_model_preference("nonexistent").unwrap();
    assert_eq!(policy.model_preferences.len(), 2);
    policy.unset_model_preference("Review").unwrap();
    assert!(!policy.model_preferences.contains_key("review"));
    assert!(policy.model_preferences.contains_key("cheap"));

    // Invalid kinds and exceeding caps are rejected.
    for bad_kind in ["", "-bad", "has space", &"k".repeat(33)] {
        assert!(
            policy
                .set_model_preference(
                    bad_kind,
                    ModelPreference {
                        model: "openai/gpt-5".to_owned(),
                        thinking: None,
                        fallbacks: Vec::new(),
                    },
                )
                .is_err(),
            "expected kind '{bad_kind}' to be rejected"
        );
    }

    // Cap at MAX_MODEL_PREFERENCE_KINDS (16).
    let mut capped = SupervisorPolicy::default();
    for idx in 0..MAX_MODEL_PREFERENCE_KINDS {
        capped
            .set_model_preference(
                &format!("kind{idx}"),
                ModelPreference {
                    model: "openai/gpt-5".to_owned(),
                    thinking: None,
                    fallbacks: Vec::new(),
                },
            )
            .unwrap();
    }
    assert!(
        capped
            .set_model_preference(
                "overflow",
                ModelPreference {
                    model: "openai/gpt-5".to_owned(),
                    thinking: None,
                    fallbacks: Vec::new(),
                },
            )
            .is_err()
    );
    // Replacing an existing kind when already at cap succeeds.
    capped
        .set_model_preference(
            "kind0",
            ModelPreference {
                model: "anthropic/claude-sonnet-4".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();

    // Too many fallbacks rejected.
    assert!(
        SupervisorPolicy::default()
            .set_model_preference(
                "plan",
                ModelPreference {
                    model: "openai/gpt-5".to_owned(),
                    thinking: None,
                    fallbacks: (0..=MAX_MODEL_PREFERENCE_FALLBACKS)
                        .map(|i| format!("openai/model-{i}"))
                        .collect(),
                },
            )
            .is_err()
    );

    // 3. Legacy v1 JSON without `model_preferences` loads cleanly with empty map.
    let legacy_v1 = json!({
        "schema_version": 1,
        "afk": { "enabled": false }
    });
    let loaded = SupervisorPolicy::from_json_value(legacy_v1).unwrap();
    assert_eq!(loaded.schema_version, CURRENT_POLICY_SCHEMA_VERSION);
    assert!(loaded.model_preferences.is_empty());
}

#[test]
fn engine_model_selection_applies_or_proposes_and_never_overrides_explicit() {
    let session_id = AgentSessionId::new();
    let claude = normalize_preference_model_id("anthropic/claude-sonnet-4").unwrap();
    let gpt = normalize_preference_model_id("openai/gpt-5").unwrap();
    let deepseek = normalize_preference_model_id("deepseek/deepseek-chat").unwrap();

    let mut policy = SupervisorPolicy::default();
    policy
        .set_model_preference(
            "review",
            ModelPreference {
                model: claude.clone(),
                thinking: Some(ThinkingLevel::High),
                fallbacks: vec![gpt.clone()],
            },
        )
        .unwrap();
    policy
        .set_model_preference(
            "default",
            ModelPreference {
                model: deepseek.clone(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();

    // 1. Explicit model named -> NEVER overridden.
    let explicit_obs = Observation::ModelSelection {
        session_id,
        run_id: None,
        kind: Some("review".to_owned()),
        explicit_model: true,
        current_model_id: None,
        available_models: vec![claude.clone(), gpt.clone()],
        can_apply_directly: true,
    };
    assert!(decide(&policy, &explicit_obs, ts(10)).is_empty());

    // 2. Preference hits & preferred model available & can_apply_directly -> ApplyModel.
    let apply_primary = Observation::ModelSelection {
        session_id,
        run_id: None,
        kind: Some("review".to_owned()),
        explicit_model: false,
        current_model_id: None,
        available_models: vec![claude.clone(), gpt.clone()],
        can_apply_directly: true,
    };
    match decide(&policy, &apply_primary, ts(10)).as_slice() {
        [
            Action::ApplyModel {
                session_id: sid,
                kind,
                model_id,
                thinking,
                reason,
            },
        ] => {
            assert_eq!(*sid, session_id);
            assert_eq!(kind, "review");
            assert_eq!(model_id, &claude);
            assert_eq!(*thinking, Some(ThinkingLevel::High));
            assert!(reason.contains("thinking: high"));
        }
        other => panic!("expected ApplyModel(claude), got {other:?}"),
    }

    // 3. Preferred unavailable, fallback available & can_apply_directly -> ApplyModel(fallback).
    let apply_fallback = Observation::ModelSelection {
        session_id,
        run_id: None,
        kind: Some("review".to_owned()),
        explicit_model: false,
        current_model_id: None,
        available_models: vec![gpt.clone()],
        can_apply_directly: true,
    };
    match decide(&policy, &apply_fallback, ts(10)).as_slice() {
        [
            Action::ApplyModel {
                kind,
                model_id,
                reason,
                ..
            },
        ] => {
            assert_eq!(kind, "review");
            assert_eq!(model_id, &gpt);
            assert!(reason.contains("fell back"));
        }
        other => panic!("expected ApplyModel(fallback gpt), got {other:?}"),
    }

    // 4. Preferred and all fallbacks unavailable -> ProposeModel instead of silent parent.
    let unavailable = Observation::ModelSelection {
        session_id,
        run_id: None,
        kind: Some("review".to_owned()),
        explicit_model: false,
        current_model_id: None,
        available_models: vec![deepseek.clone()],
        can_apply_directly: true,
    };
    match decide(&policy, &unavailable, ts(10)).as_slice() {
        [
            Action::ProposeModel {
                kind,
                model_id,
                reason,
                ..
            },
        ] => {
            assert_eq!(kind, "review");
            assert_eq!(model_id, &claude);
            assert!(reason.contains("unavailable"));
        }
        other => panic!("expected ProposeModel when unavailable, got {other:?}"),
    }

    // 5. Cannot apply directly (e.g. idle session with no run) -> ProposeModel using default.
    let propose_session = Observation::ModelSelection {
        session_id,
        run_id: None,
        kind: None,
        explicit_model: false,
        current_model_id: None,
        available_models: vec![deepseek.clone()],
        can_apply_directly: false,
    };
    match decide(&policy, &propose_session, ts(10)).as_slice() {
        [Action::ProposeModel { kind, model_id, .. }] => {
            assert_eq!(kind, "default");
            assert_eq!(model_id, &deepseek);
        }
        other => panic!("expected ProposeModel(default), got {other:?}"),
    }

    // 6. Current model already matches chosen preference -> no redundant action.
    let already_on_target = Observation::ModelSelection {
        session_id,
        run_id: None,
        kind: Some("review".to_owned()),
        explicit_model: false,
        current_model_id: Some(claude.clone()),
        available_models: vec![claude],
        can_apply_directly: true,
    };
    assert!(decide(&policy, &already_on_target, ts(10)).is_empty());

    // 7. Empty preferences -> no action.
    assert!(decide(&SupervisorPolicy::default(), &propose_session, ts(10)).is_empty());
}
