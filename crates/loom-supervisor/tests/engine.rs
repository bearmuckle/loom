use loom_core::{AgentSessionId, ProjectId, RunId, Timestamp, ToolCallId, WorkspaceId};
use loom_supervisor::{
    Action, AfkPolicy, CURRENT_POLICY_SCHEMA_VERSION, HungWatchPolicy, Observation,
    QuestionStrategy, SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorNoticeKind,
    SupervisorOverview, SupervisorPolicy, SupervisorProposalResolution, SupervisorProposalStatus,
    SupervisorScope, UsageGuardPolicy, decide, derive_decision_id, derive_proposal_id,
    derive_request_id, is_read_only_tool_call, project_proposals, rule_based_simplest_answer,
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
                            afk: AfkPolicy {
                                enabled: afk_enabled,
                                read_only_auto_approve: ro_auto,
                                question_strategy: strategy,
                                deny_after_secs: 10,
                                carry_on_message: "carry on".to_owned(),
                                extra_read_only_tools: Vec::new(),
                            },
                            hung_watch: HungWatchPolicy {
                                enabled: hung_enabled,
                                threshold_secs: 10,
                            },
                            usage_guard: UsageGuardPolicy {
                                enabled: usage_enabled,
                                warn_at_pct: 80,
                            },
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
                                    | Action::ProposeArchive { .. }
                                    | Action::ProposeModel { .. }
                                    | Action::ProposeReview { .. } => {
                                        panic!(
                                            "slice 1 decide() emitted unexpected action {action:?}"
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
        assert!(is_read_only_tool_call(tool, &json!({}), &[]));
    }
    assert!(is_read_only_tool_call(
        "custom_inspector",
        &json!({}),
        &extra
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
            is_read_only_tool_call("run_command", &json!({"command": cmd, "args": args}), &[],),
            "expected {cmd} {args} to be read-only"
        );
    }
    assert!(is_read_only_tool_call(
        "run_command",
        &json!({"command": "ls", "args": ["-la"], "cwd": "crates/loom-core", "timeout_ms": 5000}),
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
            !is_read_only_tool_call(tool, &args, &extra),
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
            !is_read_only_tool_call(forbidden, &json!({}), &extra_with_forbidden),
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
