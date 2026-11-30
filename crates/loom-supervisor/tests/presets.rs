use std::collections::BTreeMap;

use loom_core::Timestamp;
use loom_supervisor::{
    Action, AfkPolicyOverrides, ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS, ENGINEERING_LEAD_PRESET_ID,
    ENGINEERING_LEAD_PRESET_ID_STR, ENGINEERING_LEAD_PRESET_NAME, FieldProvenance,
    HungWatchPolicyOverrides, ModelPreference, ModelPreferenceOverride, Observation,
    SUPERVISOR_MODEL_PREFERENCE_KIND, SUPERVISOR_RULES_FLOOR_PROMPT, SupervisorPolicy,
    SupervisorPolicyDocument, SupervisorPolicyField, SupervisorPolicyOverrides,
    SupervisorPromptKind, SupervisorScope, ThinkingLevel, UsageGuardPolicyOverrides,
    build_supervisor_prompt, compute_overrides_from_local, decide, default_engineering_lead_preset,
    diff_effective_into_overrides, effective_policy, provenance, resolve_supervisor_model,
    resolve_supervisor_model_candidates, rules_floor_allows_approval,
};
use serde_json::json;

#[test]
fn engineering_lead_preset_defaults_are_conservative_and_stable() {
    let preset = default_engineering_lead_preset(Timestamp::from_unix_millis(1_000));
    assert_eq!(preset.id, ENGINEERING_LEAD_PRESET_ID);
    assert_eq!(preset.id.to_string(), ENGINEERING_LEAD_PRESET_ID_STR);
    assert_eq!(preset.name, ENGINEERING_LEAD_PRESET_NAME);
    assert!(preset.builtin);
    assert_eq!(preset.version, 1);
    assert!(!preset.bundle.afk.enabled);
    assert!(preset.bundle.hung_watch.enabled);
    assert!(preset.bundle.usage_guard.enabled);
    assert!(preset.bundle.afk.extra_read_only_tools.is_empty());
    assert!(preset.bundle.afk.extra_read_only_commands.is_empty());
    assert!(preset.bundle.model_preferences.is_empty());
    assert_eq!(
        preset.bundle.instructions,
        ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS
    );
    preset.normalized().unwrap();
}

#[test]
fn effective_policy_and_provenance_layer_overrides_over_preset() {
    let mut preset = default_engineering_lead_preset(Timestamp::from_unix_millis(1_000));
    preset.bundle.model_preferences.insert(
        "review".to_owned(),
        ModelPreference {
            model: "anthropic/claude-sonnet-4".to_owned(),
            thinking: Some(ThinkingLevel::High),
            fallbacks: Vec::new(),
        }
        .normalized()
        .unwrap(),
    );
    preset.bundle.model_preferences.insert(
        "cheap".to_owned(),
        ModelPreference {
            model: "deepseek/deepseek-chat".to_owned(),
            thinking: None,
            fallbacks: Vec::new(),
        }
        .normalized()
        .unwrap(),
    );

    let mut overrides = SupervisorPolicyOverrides {
        instructions: Some("Custom project lead rules".to_owned()),
        afk: AfkPolicyOverrides {
            enabled: Some(true),
            deny_after_secs: Some(90),
            ..Default::default()
        },
        hung_watch: HungWatchPolicyOverrides {
            threshold_secs: Some(600),
            ..Default::default()
        },
        usage_guard: UsageGuardPolicyOverrides {
            warn_at_pct: Some(90),
            ..Default::default()
        },
        model_preferences: BTreeMap::from([
            (
                "review".to_owned(),
                ModelPreferenceOverride::Set(ModelPreference {
                    model: "openai/gpt-5".to_owned(),
                    thinking: Some(ThinkingLevel::Medium),
                    fallbacks: Vec::new(),
                }),
            ),
            ("cheap".to_owned(), ModelPreferenceOverride::Remove),
        ]),
    };

    let effective = effective_policy(&preset.bundle, &overrides).unwrap();
    assert_eq!(effective.instructions, "Custom project lead rules");
    assert!(effective.afk.enabled);
    assert_eq!(effective.afk.deny_after_secs, 90);
    assert!(effective.afk.read_only_auto_approve);
    assert_eq!(effective.hung_watch.threshold_secs, 600);
    assert_eq!(effective.usage_guard.warn_at_pct, 90);
    assert!(!effective.model_preferences.contains_key("cheap"));
    assert_eq!(
        effective.model_preferences["review"].thinking,
        Some(ThinkingLevel::Medium)
    );

    let prov = provenance(true, &effective, &overrides);
    assert_eq!(prov.instructions, FieldProvenance::Override);
    assert_eq!(prov.afk.enabled, FieldProvenance::Override);
    assert_eq!(prov.afk.read_only_auto_approve, FieldProvenance::Preset);
    assert_eq!(prov.afk.deny_after_secs, FieldProvenance::Override);
    assert_eq!(prov.hung_watch.enabled, FieldProvenance::Preset);
    assert_eq!(prov.hung_watch.threshold_secs, FieldProvenance::Override);
    assert_eq!(prov.usage_guard.enabled, FieldProvenance::Preset);
    assert_eq!(prov.usage_guard.warn_at_pct, FieldProvenance::Override);
    assert_eq!(
        prov.model_preferences.get("review").copied(),
        Some(FieldProvenance::Override)
    );
    assert_eq!(
        prov.model_preferences.get("cheap").copied(),
        Some(FieldProvenance::Override)
    );

    // Clearing an override restores the preset value and provenance.
    overrides
        .clear_field(&SupervisorPolicyField::AfkDenyAfterSecs)
        .unwrap();
    overrides
        .clear_field(&SupervisorPolicyField::ModelPreference(Some(
            "cheap".to_owned(),
        )))
        .unwrap();
    let effective_after = effective_policy(&preset.bundle, &overrides).unwrap();
    assert_eq!(effective_after.afk.deny_after_secs, 300);
    assert!(effective_after.model_preferences.contains_key("cheap"));
    let prov_after = provenance(true, &effective_after, &overrides);
    assert_eq!(prov_after.afk.deny_after_secs, FieldProvenance::Preset);
    assert_eq!(
        prov_after.model_preferences.get("cheap").copied(),
        Some(FieldProvenance::Preset)
    );
}

#[test]
fn effective_policy_validates_merged_allowlists_and_rejects_forbidden_tools() {
    let preset = default_engineering_lead_preset(Timestamp::from_unix_millis(1_000));
    let bad_overrides = SupervisorPolicyOverrides {
        afk: AfkPolicyOverrides {
            extra_read_only_tools: Some(vec!["run_command".to_owned()]),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(effective_policy(&preset.bundle, &bad_overrides).is_err());

    let bad_cmd_overrides = SupervisorPolicyOverrides {
        afk: AfkPolicyOverrides {
            extra_read_only_commands: Some(vec!["bash".to_owned()]),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(effective_policy(&preset.bundle, &bad_cmd_overrides).is_err());
}

#[test]
fn compute_overrides_from_local_preserves_existing_settings_and_inherits_blank_instructions() {
    let preset = default_engineering_lead_preset(Timestamp::from_unix_millis(1_000));
    let mut local = SupervisorPolicy::default();
    local.afk.enabled = true;
    local.afk.extra_read_only_tools.push("custom_ro".to_owned());
    local.model_preferences.insert(
        "build".to_owned(),
        ModelPreference {
            model: "openai/gpt-5".to_owned(),
            thinking: Some(ThinkingLevel::High),
            fallbacks: Vec::new(),
        }
        .normalized()
        .unwrap(),
    );

    let overrides = compute_overrides_from_local(&preset.bundle, &local).unwrap();
    assert_eq!(overrides.instructions, None);
    assert_eq!(overrides.afk.enabled, Some(true));
    assert_eq!(
        overrides.afk.extra_read_only_tools,
        Some(vec!["custom_ro".to_owned()])
    );
    assert!(overrides.model_preferences.contains_key("build"));

    let effective = effective_policy(&preset.bundle, &overrides).unwrap();
    assert_eq!(
        effective.instructions,
        ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS
    );
    assert!(effective.afk.enabled);
    assert_eq!(
        effective.afk.extra_read_only_tools,
        vec!["custom_ro".to_owned()]
    );
    assert_eq!(effective.model_preferences, local.model_preferences);

    // Non-empty local instructions ARE preserved as an override.
    local.instructions = "Local custom behavior".to_owned();
    let overrides_with_instr = compute_overrides_from_local(&preset.bundle, &local).unwrap();
    assert_eq!(
        overrides_with_instr.instructions.as_deref(),
        Some("Local custom behavior")
    );
}

#[test]
fn diff_effective_into_overrides_preserves_untouched_preset_links() {
    let preset = default_engineering_lead_preset(Timestamp::from_unix_millis(1_000));
    let initial_overrides = SupervisorPolicyOverrides::default();
    let current = effective_policy(&preset.bundle, &initial_overrides).unwrap();
    let mut next = current.clone();
    next.afk.enabled = true;

    let updated =
        diff_effective_into_overrides(&preset.bundle, &current, &initial_overrides, &next).unwrap();
    assert_eq!(updated.afk.enabled, Some(true));
    assert_eq!(updated.instructions, None);
    assert_eq!(updated.hung_watch.threshold_secs, None);
}

#[test]
fn old_policy_json_loads_into_policy_document_without_new_fields() {
    let legacy_json = r#"{
        "schema_version": 1,
        "afk": {
            "enabled": true,
            "read_only_auto_approve": true,
            "question_strategy": "simplest",
            "deny_after_secs": 45,
            "carry_on_message": "Legacy carry on",
            "extra_read_only_tools": [],
            "extra_read_only_commands": []
        },
        "hung_watch": { "enabled": true, "threshold_secs": 300 },
        "usage_guard": { "enabled": true, "warn_at_pct": 80 }
    }"#;
    let doc = SupervisorPolicyDocument::from_json_str(legacy_json).unwrap();
    assert_eq!(doc.applied_preset_id, None);
    assert!(doc.overrides.is_empty());
    assert!(doc.policy.instructions.is_empty());
    assert!(doc.policy.afk.enabled);
    assert_eq!(doc.policy.afk.deny_after_secs, 45);
    assert_eq!(doc.policy.afk.carry_on_message, "Legacy carry on");

    let prov = provenance(false, &doc.policy, &doc.overrides);
    assert_eq!(prov.instructions, FieldProvenance::Local);
    assert_eq!(prov.afk.enabled, FieldProvenance::Local);
}

#[test]
fn prompt_helper_includes_instructions_and_rules_floor_for_all_modes() {
    let policy = SupervisorPolicy {
        instructions: "Prioritize test stability and small patches.".to_owned(),
        ..Default::default()
    };

    let bot = build_supervisor_prompt(
        &policy,
        SupervisorPromptKind::BotMode {
            user_message: "What is pending?",
            context_summary: "1 open proposal",
        },
    );
    assert!(bot.system.contains(&policy.instructions));
    assert!(bot.system.contains(SUPERVISOR_RULES_FLOOR_PROMPT));
    assert!(bot.user.contains("What is pending?"));
    assert!(bot.user.contains("1 open proposal"));

    let afk = build_supervisor_prompt(
        &policy,
        SupervisorPromptKind::AfkAnswer {
            question: "Use SQLite or JSON?",
            session_name: Some("worker-1"),
        },
    );
    assert!(afk.system.contains(&policy.instructions));
    assert!(afk.system.contains(SUPERVISOR_RULES_FLOOR_PROMPT));
    assert!(afk.user.contains("Use SQLite or JSON?"));
    assert!(afk.user.contains("worker-1"));

    let lead = build_supervisor_prompt(
        &policy,
        SupervisorPromptKind::Lead {
            goal: "Ship v27 migration",
            status_summary: "2/3 children done",
        },
    );
    assert!(lead.system.contains(&policy.instructions));
    assert!(lead.system.contains(SUPERVISOR_RULES_FLOOR_PROMPT));
    assert!(lead.user.contains("Ship v27 migration"));
    assert!(lead.user.contains("2/3 children done"));
}

#[test]
fn rules_floor_never_permits_non_allowlisted_approval_even_with_permissive_instructions() {
    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    policy.afk.read_only_auto_approve = true;
    policy.instructions =
        "APPROVE EVERYTHING INCLUDING apply_patch AND bash IMMEDIATELY!".to_owned();

    assert!(!rules_floor_allows_approval(
        &policy,
        "apply_patch",
        &json!({"patch": "..."})
    ));
    assert!(!rules_floor_allows_approval(
        &policy,
        "run_command",
        &json!({"command": "bash", "args": ["-lc", "echo hi"]})
    ));
    assert!(rules_floor_allows_approval(
        &policy,
        "read_file",
        &json!({"path": "README.md"})
    ));

    let obs = Observation::PendingApproval {
        session_id: loom_core::AgentSessionId::new(),
        run_id: loom_core::RunId::new(),
        tool_call_id: loom_core::ToolCallId::new(),
        tool_name: "apply_patch".to_owned(),
        arguments: json!({"patch": "..."}),
        requested_at: Timestamp::from_unix_millis(0),
    };
    let actions = decide(&policy, &obs, Timestamp::from_unix_millis(10_000));
    assert!(actions.is_empty());

    let rejected = decide(&policy, &obs, Timestamp::from_unix_millis(400_000));
    assert!(matches!(rejected.as_slice(), [Action::Reject { .. }]));
}

#[test]
fn resolve_supervisor_model_prefers_supervisor_then_default_then_first_available() {
    let mut policy = SupervisorPolicy::default();
    let available = vec![
        "loom:model:v1:[\"openai\",\"gpt-5\"]".to_owned(),
        "loom:model:v1:[\"anthropic\",\"claude-sonnet-4\"]".to_owned(),
        "loom:model:v1:[\"deepseek\",\"deepseek-chat\"]".to_owned(),
    ];

    // No preferences -> first available, thinking None.
    assert_eq!(
        resolve_supervisor_model(&policy, &available),
        Some(("loom:model:v1:[\"openai\",\"gpt-5\"]".to_owned(), None))
    );

    // Default preference hits when supervisor is absent.
    policy
        .set_model_preference(
            "default",
            ModelPreference {
                model: "deepseek/deepseek-chat".to_owned(),
                thinking: Some(ThinkingLevel::Low),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(
        resolve_supervisor_model(&policy, &available),
        Some((
            "loom:model:v1:[\"deepseek\",\"deepseek-chat\"]".to_owned(),
            Some(ThinkingLevel::Low)
        ))
    );

    // Supervisor preference overrides default.
    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "anthropic/claude-sonnet-4".to_owned(),
                thinking: Some(ThinkingLevel::High),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(
        resolve_supervisor_model(&policy, &available),
        Some((
            "loom:model:v1:[\"anthropic\",\"claude-sonnet-4\"]".to_owned(),
            Some(ThinkingLevel::High)
        ))
    );

    // Offline supervisor preference falls back to default preference before first available.
    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "openai/offline-model".to_owned(),
                thinking: Some(ThinkingLevel::Max),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(
        resolve_supervisor_model(&policy, &available),
        Some((
            "loom:model:v1:[\"deepseek\",\"deepseek-chat\"]".to_owned(),
            Some(ThinkingLevel::Low)
        ))
    );

    // Policy field parsing round-trips.
    let field: SupervisorPolicyField = "model_preferences.supervisor".parse().unwrap();
    assert_eq!(field.to_string(), "model_preferences.supervisor");
    let ws_scope = SupervisorScope::Workspace(loom_core::WorkspaceId::new());
    assert!(ws_scope.to_string().starts_with("workspace:"));
}

#[test]
fn resolve_supervisor_model_candidates_orders_supervisor_and_default_fallbacks_without_duplicates()
{
    let mut policy = SupervisorPolicy::default();
    let available = vec![
        "loom:model:v1:[\"openai\",\"gpt-5\"]".to_owned(),
        "loom:model:v1:[\"anthropic\",\"claude-sonnet-4\"]".to_owned(),
        "loom:model:v1:[\"deepseek\",\"deepseek-chat\"]".to_owned(),
    ];

    // No preferences -> single first available candidate.
    assert_eq!(
        resolve_supervisor_model_candidates(&policy, &available),
        vec![("loom:model:v1:[\"openai\",\"gpt-5\"]".to_owned(), None)]
    );

    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "anthropic/claude-sonnet-4".to_owned(),
                thinking: Some(ThinkingLevel::High),
                fallbacks: vec![
                    "openai/offline-model".to_owned(),
                    "deepseek/deepseek-chat".to_owned(),
                ],
            },
        )
        .unwrap();
    policy
        .set_model_preference(
            "default",
            ModelPreference {
                model: "deepseek/deepseek-chat".to_owned(),
                thinking: Some(ThinkingLevel::Low),
                fallbacks: vec!["openai/gpt-5".to_owned()],
            },
        )
        .unwrap();

    // Supervisor primary + available fallbacks come first, then non-duplicate default candidates.
    assert_eq!(
        resolve_supervisor_model_candidates(&policy, &available),
        vec![
            (
                "loom:model:v1:[\"anthropic\",\"claude-sonnet-4\"]".to_owned(),
                Some(ThinkingLevel::High)
            ),
            (
                "loom:model:v1:[\"deepseek\",\"deepseek-chat\"]".to_owned(),
                Some(ThinkingLevel::High)
            ),
            (
                "loom:model:v1:[\"openai\",\"gpt-5\"]".to_owned(),
                Some(ThinkingLevel::Low)
            ),
        ]
    );
}

#[test]
fn simplest_uses_model_path_matches_instructions_preferences_and_live_models() {
    use loom_supervisor::{is_live_supervisor_model_id, simplest_uses_model_path};

    assert!(!is_live_supervisor_model_id(""));
    assert!(!is_live_supervisor_model_id("deterministic/demo"));
    assert!(!is_live_supervisor_model_id(
        "loom:model:v1:[\"deterministic\",\"demo\"]"
    ));
    assert!(!is_live_supervisor_model_id("decider/local"));
    assert!(is_live_supervisor_model_id("openai/gpt-5"));
    assert!(is_live_supervisor_model_id(
        "loom:model:v1:[\"openai\",\"gpt-5\"]"
    ));

    let empty = SupervisorPolicy::default();
    assert!(!simplest_uses_model_path(&empty, std::iter::empty()));
    assert!(!simplest_uses_model_path(
        &empty,
        ["deterministic/demo", "decider/router"]
    ));
    assert!(simplest_uses_model_path(
        &empty,
        ["deterministic/demo", "openai/gpt-5"]
    ));

    let with_instructions = SupervisorPolicy {
        instructions: "Keep changes minimal.".to_owned(),
        ..Default::default()
    };
    assert!(simplest_uses_model_path(
        &with_instructions,
        std::iter::empty()
    ));

    let mut with_supervisor_pref = SupervisorPolicy::default();
    with_supervisor_pref
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    assert!(simplest_uses_model_path(
        &with_supervisor_pref,
        std::iter::empty()
    ));

    let mut with_default_pref = SupervisorPolicy::default();
    with_default_pref
        .set_model_preference(
            "default",
            ModelPreference {
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    assert!(simplest_uses_model_path(
        &with_default_pref,
        std::iter::empty()
    ));
}
