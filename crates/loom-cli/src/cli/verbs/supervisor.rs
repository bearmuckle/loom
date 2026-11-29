//! Supervisor CLI verbs: `supervisor preset list|get|save|update|delete`,
//! `supervisor policy get|set|allow-tool|deny-tool|allow-command|remove-command|set-model|unset-model|apply-preset|detach-preset|set-override|clear-override`,
//! `supervisor decisions`, and `supervisor resolve`.

use std::{collections::BTreeSet, io::Write};

use loom_core::{LoomError, RequestId, SupervisorPresetId, SupervisorProposalId, Timestamp};
use loom_protocol::{
    ClientRequest, FieldProvenance, QuestionStrategy, ServerResponse, SupervisorAction,
    SupervisorAllowlistCatalog, SupervisorDecisionOutcome, SupervisorDecisionRecord,
    SupervisorOverview, SupervisorPolicy, SupervisorPolicyMeta, SupervisorPolicyOverrides,
    SupervisorPolicyProvenance, SupervisorPreset, SupervisorProposalRecord,
    SupervisorProposalStatus, SupervisorRequest, SupervisorResponse, SupervisorScope,
    format_preference_model_id,
};
use serde_json::{Value, json};

use crate::cli::args::{
    Invocation, SupervisorAllowlistOp, SupervisorPolicyAllowlistArgs,
    SupervisorPolicyApplyPresetArgs, SupervisorPolicyClearOverrideArgs,
    SupervisorPolicyDetachPresetArgs, SupervisorPolicyKnobFlags, SupervisorPolicySetArgs,
    SupervisorPolicySetModelArgs, SupervisorPolicySetOverrideArgs, SupervisorPolicyUnsetModelArgs,
    SupervisorPresetSaveArgs, SupervisorPresetUpdateArgs,
};
use crate::cli::client::Client;
use crate::cli::text::escape;

use super::{Caller, Failure, Outcome, emit, handshake};

/// `supervisor preset list`: list all global supervisor presets.
pub(super) async fn preset_list<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Supervisor(SupervisorRequest::ListPresets))
        .await?;
    let presets = match response {
        ServerResponse::Supervisor(SupervisorResponse::Presets { presets }) => presets,
        _ => return Err(Failure::unexpected(request_id, "supervisor presets")),
    };
    if !invocation.globals.json {
        if presets.is_empty() {
            emit(out, "presets none\n")?;
        } else {
            for preset in &presets {
                emit_preset_summary(out, preset)?;
            }
        }
    }
    Ok(Outcome::new(json!({ "presets": presets }), caller.primary))
}

/// `supervisor preset get`: fetch one global supervisor preset by ID or name.
pub(super) async fn preset_get<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    preset_ref: &str,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let preset_id = resolve_preset_ref(&mut caller, preset_ref).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Supervisor(SupervisorRequest::GetPreset {
            preset_id,
        }))
        .await?;
    let preset = match response {
        ServerResponse::Supervisor(SupervisorResponse::Preset { preset }) => *preset,
        _ => return Err(Failure::unexpected(request_id, "supervisor preset")),
    };
    if !invocation.globals.json {
        emit_preset_detail(out, &preset)?;
    }
    Ok(Outcome::new(json!({ "preset": preset }), caller.primary))
}

/// `supervisor preset save`: create a new global supervisor preset.
pub(super) async fn preset_save<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPresetSaveArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let mut bundle = match &args.policy_json {
        Some(raw_json) => SupervisorPolicy::from_json_str(raw_json)
            .map_err(|error| Failure::Usage(error.message))?,
        None => SupervisorPolicy::default(),
    };
    args.knobs.apply_to_policy(&mut bundle);

    let request_id = args.request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(
            request_id,
            ClientRequest::Supervisor(SupervisorRequest::SavePreset {
                preset_id: None,
                expected_version: 0,
                name: args.name.clone(),
                bundle: Box::new(bundle),
            }),
        )
        .await?;
    let preset = match response {
        ServerResponse::Supervisor(SupervisorResponse::Preset { preset }) => *preset,
        _ => return Err(Failure::unexpected(request_id, "supervisor preset")),
    };
    if !invocation.globals.json {
        emit_preset_summary(out, &preset)?;
    }
    Ok(Outcome::new(
        json!({ "preset": preset }),
        args.request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
}

/// `supervisor preset update`: edit an existing global supervisor preset.
pub(super) async fn preset_update<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPresetUpdateArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let preset_id = resolve_preset_ref(&mut caller, &args.preset).await?;
    let (get_req_id, get_response) = caller
        .call(ClientRequest::Supervisor(SupervisorRequest::GetPreset {
            preset_id,
        }))
        .await?;
    let current = match get_response {
        ServerResponse::Supervisor(SupervisorResponse::Preset { preset }) => *preset,
        _ => return Err(Failure::unexpected(get_req_id, "supervisor preset")),
    };
    let mut bundle = match &args.policy_json {
        Some(raw_json) => SupervisorPolicy::from_json_str(raw_json)
            .map_err(|error| Failure::Usage(error.message))?,
        None => current.bundle,
    };
    args.knobs.apply_to_policy(&mut bundle);

    let expected_version = args.expected_version.unwrap_or(current.version);
    let name = args.name.clone().unwrap_or(current.name);
    let request_id = args.request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(
            request_id,
            ClientRequest::Supervisor(SupervisorRequest::SavePreset {
                preset_id: Some(preset_id),
                expected_version,
                name,
                bundle: Box::new(bundle),
            }),
        )
        .await?;
    let preset = match response {
        ServerResponse::Supervisor(SupervisorResponse::Preset { preset }) => *preset,
        _ => return Err(Failure::unexpected(request_id, "supervisor preset")),
    };
    if !invocation.globals.json {
        emit_preset_summary(out, &preset)?;
    }
    Ok(Outcome::new(
        json!({ "preset": preset }),
        args.request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
}

/// `supervisor preset delete`: delete an unapplied custom global preset.
pub(super) async fn preset_delete<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    preset_ref: &str,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let preset_id = resolve_preset_ref(&mut caller, preset_ref).await?;
    let id_for_call = request_id.unwrap_or_default();
    let (req_id, response) = caller
        .call_with_id(
            id_for_call,
            ClientRequest::Supervisor(SupervisorRequest::DeletePreset { preset_id }),
        )
        .await?;
    let deleted_id = match response {
        ServerResponse::Supervisor(SupervisorResponse::PresetDeleted { preset_id }) => preset_id,
        _ => return Err(Failure::unexpected(req_id, "supervisor preset deleted")),
    };
    if !invocation.globals.json {
        emit(out, &format!("deleted preset {deleted_id}\n"))?;
    }
    Ok(Outcome::new(
        json!({ "preset_id": deleted_id }),
        request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
}

/// `supervisor policy get`: read the effective supervisor policy, preset link,
/// provenance, and read-only allowlist catalog for a workspace or project scope.
pub(super) async fn policy_get<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    scope: SupervisorScope,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
            scope,
        }))
        .await?;
    let (version, stored, policy, updated_at, catalog, meta) =
        extract_policy_response(request_id, response)?;
    if !invocation.globals.json {
        emit_policy(out, scope, version, stored, &policy, &meta)?;
        emit_catalog(out, &catalog)?;
    }
    Ok(Outcome::new(
        policy_json(scope, version, stored, &policy, updated_at, &catalog, &meta),
        caller.primary,
    ))
}

/// `supervisor policy set`: update the supervisor policy for a workspace or
/// project scope with optimistic concurrency.
pub(super) async fn policy_set<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicySetArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;

    let (current_version, mut policy) = match caller
        .call(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
            scope: args.scope,
        }))
        .await?
    {
        (
            _,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                version, policy, ..
            }),
        ) => (version, policy),
        (request_id, _) => return Err(Failure::unexpected(request_id, "supervisor policy")),
    };

    if let Some(raw_json) = &args.policy_json {
        policy = SupervisorPolicy::from_json_str(raw_json)
            .map_err(|error| Failure::Usage(error.message))?;
    }
    args.knobs.apply_to_policy(&mut policy);

    let expected_version = args.expected_version.unwrap_or(current_version);
    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::SetPolicy {
            scope: args.scope,
            expected_version,
            policy,
        },
        out,
    )
    .await
}

/// `supervisor policy allow-tool|deny-tool|allow-command|remove-command`:
/// perform a server-side allowlist merge against the stored policy without
/// replacing unrelated policy fields.
pub(super) async fn policy_allowlist<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicyAllowlistArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    let request = match args.op {
        SupervisorAllowlistOp::AllowTool => SupervisorRequest::AllowExtraTool {
            scope: args.scope,
            expected_version,
            tool: args.name.clone(),
        },
        SupervisorAllowlistOp::DenyTool => SupervisorRequest::RemoveExtraTool {
            scope: args.scope,
            expected_version,
            tool: args.name.clone(),
        },
        SupervisorAllowlistOp::AllowCommand => SupervisorRequest::AllowExtraCommand {
            scope: args.scope,
            expected_version,
            command: args.name.clone(),
        },
        SupervisorAllowlistOp::RemoveCommand => SupervisorRequest::RemoveExtraCommand {
            scope: args.scope,
            expected_version,
            command: args.name.clone(),
        },
    };

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        request,
        out,
    )
    .await
}

/// `supervisor policy set-model`: merge one per-kind model preference on the
/// server without replacing unrelated policy fields.
pub(super) async fn policy_set_model<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicySetModelArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::SetModelPreference {
            scope: args.scope,
            expected_version,
            kind: args.kind.clone(),
            model: args.model.clone(),
            thinking: args.thinking,
            fallbacks: args.fallbacks.clone(),
        },
        out,
    )
    .await
}

/// `supervisor policy unset-model`: remove one per-kind model preference on the
/// server (idempotent when absent).
pub(super) async fn policy_unset_model<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicyUnsetModelArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::UnsetModelPreference {
            scope: args.scope,
            expected_version,
            kind: args.kind.clone(),
        },
        out,
    )
    .await
}

/// `supervisor policy apply-preset`: live-link a global preset to a scope.
pub(super) async fn policy_apply_preset<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicyApplyPresetArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let preset_id = resolve_preset_ref(&mut caller, &args.preset).await?;
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::ApplyPreset {
            scope: args.scope,
            expected_version,
            preset_id,
        },
        out,
    )
    .await
}

/// `supervisor policy detach-preset`: materialize the current effective policy
/// locally and clear the preset live link.
pub(super) async fn policy_detach_preset<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicyDetachPresetArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::DetachPreset {
            scope: args.scope,
            expected_version,
        },
        out,
    )
    .await
}

/// `supervisor policy set-override`: set field-level overrides on a live-linked policy.
pub(super) async fn policy_set_override<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicySetOverrideArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let mut overrides = match &args.overrides_json {
        Some(raw) => serde_json::from_str::<SupervisorPolicyOverrides>(raw)
            .map_err(|error| Failure::Usage(format!("invalid --overrides-json: {error}")))?,
        None => SupervisorPolicyOverrides::default(),
    };
    args.knobs.apply_to_overrides(&mut overrides);
    if overrides.is_empty() {
        return Err(Failure::Usage(
            "supervisor policy set-override requires at least one override flag or --overrides-json"
                .to_owned(),
        ));
    }
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::SetOverride {
            scope: args.scope,
            expected_version,
            overrides: Box::new(overrides),
        },
        out,
    )
    .await
}

/// `supervisor policy clear-override`: clear one field override and restore the
/// linked preset's value.
pub(super) async fn policy_clear_override<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    args: &SupervisorPolicyClearOverrideArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let expected_version =
        resolve_expected_version(&mut caller, args.scope, args.expected_version).await?;

    call_policy_mutation(
        &mut caller,
        args.scope,
        args.request_id,
        invocation.globals.json,
        SupervisorRequest::ClearOverride {
            scope: args.scope,
            expected_version,
            field: args.field.clone(),
        },
        out,
    )
    .await
}

/// `supervisor decisions`: list journaled supervisor decisions, open proposals,
/// and the return overview.
pub(super) async fn decisions<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    scope: Option<SupervisorScope>,
    since: Option<Timestamp>,
    limit: Option<u32>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Supervisor(
            SupervisorRequest::ListDecisions {
                scope,
                since,
                limit,
            },
        ))
        .await?;
    let (decisions, proposals) = match response {
        ServerResponse::Supervisor(SupervisorResponse::Decisions {
            decisions,
            proposals,
        }) => (decisions, proposals),
        _ => return Err(Failure::unexpected(request_id, "supervisor decisions")),
    };
    let overview = SupervisorOverview::from_records(&decisions, &proposals);
    if !invocation.globals.json {
        emit(
            out,
            &format!(
                "overview approved={} rejected={} answered={} hung={} usage={} conflicts={} open_proposals={}\n",
                overview.approved_count,
                overview.rejected_count,
                overview.answered_count,
                overview.hung_notices_count,
                overview.usage_warnings_count,
                overview.conflicts_count,
                overview.open_proposals_count,
            ),
        )?;
        for decision in &decisions {
            emit_decision(out, decision)?;
        }
        for proposal in &proposals {
            emit_proposal(out, proposal)?;
        }
    }
    Ok(Outcome::new(
        json!({
            "overview": overview,
            "decisions": decisions,
            "proposals": proposals,
        }),
        caller.primary,
    ))
}

/// `supervisor resolve`: accept or reject an open supervisor proposal.
pub(super) async fn resolve<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    proposal_id: SupervisorProposalId,
    accept: bool,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call_with_id(
            request_id.unwrap_or_default(),
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id,
                accept,
            }),
        )
        .await?;
    let proposal = match response {
        ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) => *proposal,
        _ => return Err(Failure::unexpected(request_id, "supervisor proposal")),
    };
    if !invocation.globals.json {
        emit_proposal(out, &proposal)?;
    }
    Ok(
        Outcome::new(json!({ "proposal": proposal }), caller.primary)
            .with_replayed(caller.replayed()),
    )
}

async fn resolve_preset_ref<C: Client>(
    caller: &mut Caller<'_, C>,
    preset_ref: &str,
) -> Result<SupervisorPresetId, Failure> {
    let trimmed = preset_ref.trim();
    if let Ok(id) = trimmed.parse::<SupervisorPresetId>() {
        return Ok(id);
    }
    let (req_id, response) = caller
        .call(ClientRequest::Supervisor(SupervisorRequest::ListPresets))
        .await?;
    let presets = match response {
        ServerResponse::Supervisor(SupervisorResponse::Presets { presets }) => presets,
        _ => return Err(Failure::unexpected(req_id, "supervisor presets")),
    };
    presets
        .into_iter()
        .find(|preset| preset.name.eq_ignore_ascii_case(trimmed))
        .map(|preset| preset.id)
        .ok_or_else(|| Failure::Server {
            request_id: req_id,
            error: LoomError::not_found("supervisor_preset", trimmed),
        })
}

async fn resolve_expected_version<C: Client>(
    caller: &mut Caller<'_, C>,
    scope: SupervisorScope,
    explicit: Option<u64>,
) -> Result<u64, Failure> {
    match explicit {
        Some(version) => Ok(version),
        None => match caller
            .call(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                scope,
            }))
            .await?
        {
            (_, ServerResponse::Supervisor(SupervisorResponse::Policy { version, .. })) => {
                Ok(version)
            }
            (request_id, _) => Err(Failure::unexpected(request_id, "supervisor policy")),
        },
    }
}

async fn call_policy_mutation<C: Client>(
    caller: &mut Caller<'_, C>,
    scope: SupervisorScope,
    explicit_request_id: Option<RequestId>,
    json_mode: bool,
    request: SupervisorRequest,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let call_id = explicit_request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(call_id, ClientRequest::Supervisor(request))
        .await?;
    let (version, stored, policy, updated_at, catalog, meta) =
        extract_policy_response(request_id, response)?;
    if !json_mode {
        emit_policy(out, scope, version, stored, &policy, &meta)?;
    }
    Ok(Outcome::new(
        policy_json(scope, version, stored, &policy, updated_at, &catalog, &meta),
        explicit_request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
}

type ExtractedPolicy = (
    u64,
    bool,
    SupervisorPolicy,
    Option<Timestamp>,
    SupervisorAllowlistCatalog,
    SupervisorPolicyMeta,
);

fn extract_policy_response(
    request_id: RequestId,
    response: ServerResponse,
) -> Result<ExtractedPolicy, Failure> {
    match response {
        ServerResponse::Supervisor(SupervisorResponse::Policy {
            version,
            stored,
            policy,
            updated_at,
            catalog,
            meta,
            ..
        }) => Ok((version, stored, policy, updated_at, *catalog, *meta)),
        _ => Err(Failure::unexpected(request_id, "supervisor policy")),
    }
}

impl SupervisorPolicyKnobFlags {
    fn apply_to_policy(&self, policy: &mut SupervisorPolicy) {
        if let Some(instructions) = &self.instructions {
            policy.instructions = instructions.clone();
        }
        if let Some(afk_enabled) = self.afk_enabled {
            policy.afk.enabled = afk_enabled;
        }
        if let Some(ro) = self.read_only_auto_approve {
            policy.afk.read_only_auto_approve = ro;
        }
        if let Some(strategy) = self.question_strategy {
            policy.afk.question_strategy = strategy;
        }
        if let Some(deny_after_secs) = self.deny_after_secs {
            policy.afk.deny_after_secs = deny_after_secs;
        }
        if let Some(message) = &self.carry_on_message {
            policy.afk.carry_on_message = message.clone();
        }
        if let Some(hung_enabled) = self.hung_watch_enabled {
            policy.hung_watch.enabled = hung_enabled;
        }
        if let Some(threshold_secs) = self.hung_threshold_secs {
            policy.hung_watch.threshold_secs = threshold_secs;
        }
        if let Some(usage_enabled) = self.usage_guard_enabled {
            policy.usage_guard.enabled = usage_enabled;
        }
        if let Some(warn_at_pct) = self.usage_warn_at_pct {
            policy.usage_guard.warn_at_pct = warn_at_pct;
        }
    }

    fn apply_to_overrides(&self, overrides: &mut SupervisorPolicyOverrides) {
        if let Some(instructions) = &self.instructions {
            overrides.instructions = Some(instructions.clone());
        }
        if let Some(afk_enabled) = self.afk_enabled {
            overrides.afk.enabled = Some(afk_enabled);
        }
        if let Some(ro) = self.read_only_auto_approve {
            overrides.afk.read_only_auto_approve = Some(ro);
        }
        if let Some(strategy) = self.question_strategy {
            overrides.afk.question_strategy = Some(strategy);
        }
        if let Some(deny_after_secs) = self.deny_after_secs {
            overrides.afk.deny_after_secs = Some(deny_after_secs);
        }
        if let Some(message) = &self.carry_on_message {
            overrides.afk.carry_on_message = Some(message.clone());
        }
        if let Some(hung_enabled) = self.hung_watch_enabled {
            overrides.hung_watch.enabled = Some(hung_enabled);
        }
        if let Some(threshold_secs) = self.hung_threshold_secs {
            overrides.hung_watch.threshold_secs = Some(threshold_secs);
        }
        if let Some(usage_enabled) = self.usage_guard_enabled {
            overrides.usage_guard.enabled = Some(usage_enabled);
        }
        if let Some(warn_at_pct) = self.usage_warn_at_pct {
            overrides.usage_guard.warn_at_pct = Some(warn_at_pct);
        }
    }
}

fn format_name_list(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_owned()
    } else {
        names
            .iter()
            .map(|name| escape(name))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn provenance_suffix(linked: bool, prov: FieldProvenance) -> &'static str {
    if !linked {
        return "";
    }
    match prov {
        FieldProvenance::Preset => " [preset]",
        FieldProvenance::Override => " [override]",
        FieldProvenance::Local => "",
    }
}

fn emit_preset_summary(out: &mut dyn Write, preset: &SupervisorPreset) -> Result<(), Failure> {
    emit(
        out,
        &format!(
            "preset {} name={} builtin={} version={}\n",
            preset.id,
            escape(&preset.name),
            preset.builtin,
            preset.version,
        ),
    )
}

fn emit_preset_detail(out: &mut dyn Write, preset: &SupervisorPreset) -> Result<(), Failure> {
    emit_preset_summary(out, preset)?;
    emit(
        out,
        &format!("instructions {}\n", escape(&preset.bundle.instructions)),
    )?;
    emit_policy_knobs(out, &preset.bundle, false, None)
}

fn emit_policy(
    out: &mut dyn Write,
    scope: SupervisorScope,
    version: u64,
    stored: bool,
    policy: &SupervisorPolicy,
    meta: &SupervisorPolicyMeta,
) -> Result<(), Failure> {
    emit(out, &format!("scope {scope}\n"))?;
    emit(out, &format!("version {version}\n"))?;
    emit(out, &format!("stored {stored}\n"))?;
    let linked = meta.applied_preset_id.is_some();
    if let Some(preset_id) = meta.applied_preset_id {
        emit(
            out,
            &format!(
                "preset {preset_id} name={} version={}\n",
                escape(meta.applied_preset_name.as_deref().unwrap_or("")),
                meta.applied_preset_version.unwrap_or(0),
            ),
        )?;
    }
    if linked || !policy.instructions.is_empty() {
        emit(
            out,
            &format!(
                "instructions {}{}\n",
                escape(&policy.instructions),
                provenance_suffix(linked, meta.provenance.instructions),
            ),
        )?;
    }
    emit_policy_knobs(out, policy, linked, Some(&meta.provenance))
}

fn emit_policy_knobs(
    out: &mut dyn Write,
    policy: &SupervisorPolicy,
    linked: bool,
    provenance: Option<&SupervisorPolicyProvenance>,
) -> Result<(), Failure> {
    let strategy = match policy.afk.question_strategy {
        QuestionStrategy::Simplest => "simplest",
        QuestionStrategy::Escalate => "escalate",
    };
    let tag = |f: fn(&SupervisorPolicyProvenance) -> FieldProvenance| -> &'static str {
        match provenance {
            Some(p) => provenance_suffix(linked, f(p)),
            None => "",
        }
    };
    emit(
        out,
        &format!(
            "afk.enabled {}{}\n",
            policy.afk.enabled,
            tag(|p| p.afk.enabled)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.read_only_auto_approve {}{}\n",
            policy.afk.read_only_auto_approve,
            tag(|p| p.afk.read_only_auto_approve)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.question_strategy {strategy}{}\n",
            tag(|p| p.afk.question_strategy)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.deny_after_secs {}{}\n",
            policy.afk.deny_after_secs,
            tag(|p| p.afk.deny_after_secs)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.carry_on_message {}{}\n",
            escape(&policy.afk.carry_on_message),
            tag(|p| p.afk.carry_on_message)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.extra_read_only_tools {}{}\n",
            format_name_list(&policy.afk.extra_read_only_tools),
            tag(|p| p.afk.extra_read_only_tools)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.extra_read_only_commands {}{}\n",
            format_name_list(&policy.afk.extra_read_only_commands),
            tag(|p| p.afk.extra_read_only_commands)
        ),
    )?;
    emit(
        out,
        &format!(
            "hung_watch.enabled {}{}\n",
            policy.hung_watch.enabled,
            tag(|p| p.hung_watch.enabled)
        ),
    )?;
    emit(
        out,
        &format!(
            "hung_watch.threshold_secs {}{}\n",
            policy.hung_watch.threshold_secs,
            tag(|p| p.hung_watch.threshold_secs)
        ),
    )?;
    emit(
        out,
        &format!(
            "usage_guard.enabled {}{}\n",
            policy.usage_guard.enabled,
            tag(|p| p.usage_guard.enabled)
        ),
    )?;
    emit(
        out,
        &format!(
            "usage_guard.warn_at_pct {}{}\n",
            policy.usage_guard.warn_at_pct,
            tag(|p| p.usage_guard.warn_at_pct)
        ),
    )?;
    let mut kinds: BTreeSet<&str> = policy
        .model_preferences
        .keys()
        .map(String::as_str)
        .collect();
    if linked && let Some(p) = provenance {
        for (kind, prov) in &p.model_preferences {
            if *prov == FieldProvenance::Override && !policy.model_preferences.contains_key(kind) {
                kinds.insert(kind.as_str());
            }
        }
    }
    if kinds.is_empty() {
        emit(out, "model_preferences none\n")?;
    } else {
        for kind in kinds {
            if let Some(pref) = policy.model_preferences.get(kind) {
                let mut line = format!(
                    "model_preferences.{} model={}",
                    escape(kind),
                    escape(&format_preference_model_id(&pref.model))
                );
                if let Some(thinking) = pref.thinking {
                    line.push_str(&format!(" thinking={thinking}"));
                }
                if !pref.fallbacks.is_empty() {
                    let fallbacks = pref
                        .fallbacks
                        .iter()
                        .map(|item| escape(&format_preference_model_id(item)))
                        .collect::<Vec<_>>()
                        .join(",");
                    line.push_str(&format!(" fallbacks={fallbacks}"));
                }
                if let Some(p) = provenance
                    && let Some(kind_prov) = p.model_preferences.get(kind)
                {
                    line.push_str(provenance_suffix(linked, *kind_prov));
                }
                line.push('\n');
                emit(out, &line)?;
            } else {
                let line = format!(
                    "model_preferences.{} removed{}\n",
                    escape(kind),
                    provenance_suffix(linked, FieldProvenance::Override),
                );
                emit(out, &line)?;
            }
        }
    }
    Ok(())
}

fn emit_catalog(out: &mut dyn Write, catalog: &SupervisorAllowlistCatalog) -> Result<(), Failure> {
    emit(
        out,
        &format!(
            "catalog.builtin_read_only_tools {}\n",
            format_name_list(&catalog.builtin_read_only_tools)
        ),
    )?;
    emit(
        out,
        &format!(
            "catalog.builtin_read_only_commands {}\n",
            format_name_list(&catalog.builtin_read_only_commands)
        ),
    )?;
    emit(
        out,
        &format!(
            "catalog.forbidden_tools {}\n",
            format_name_list(&catalog.forbidden_tools)
        ),
    )?;
    emit(
        out,
        &format!(
            "catalog.forbidden_commands {}\n",
            format_name_list(&catalog.forbidden_commands)
        ),
    )?;
    Ok(())
}

fn emit_decision(out: &mut dyn Write, decision: &SupervisorDecisionRecord) -> Result<(), Failure> {
    let outcome = match decision.outcome {
        SupervisorDecisionOutcome::Applied => "applied",
        SupervisorDecisionOutcome::Conflict => "conflict",
        SupervisorDecisionOutcome::Recorded => "recorded",
    };
    let summary = action_summary(&decision.action);
    emit(
        out,
        &format!(
            "decision {} {} {} {} {}\n",
            decision.id,
            decision.scope,
            decision.action.tag(),
            outcome,
            escape(&summary),
        ),
    )
}

fn emit_proposal(out: &mut dyn Write, proposal: &SupervisorProposalRecord) -> Result<(), Failure> {
    let status = match proposal.status {
        SupervisorProposalStatus::Pending => "pending",
        SupervisorProposalStatus::Accepted => "accepted",
        SupervisorProposalStatus::Rejected => "rejected",
    };
    let summary = action_summary(&proposal.action);
    emit(
        out,
        &format!(
            "proposal {} {} {} {}\n",
            proposal.id,
            proposal.action.tag(),
            status,
            escape(&summary),
        ),
    )
}

fn action_summary(action: &SupervisorAction) -> String {
    match action {
        SupervisorAction::Approve { reason, .. }
        | SupervisorAction::Reject { reason, .. }
        | SupervisorAction::Answer { reason, .. }
        | SupervisorAction::Direct { reason, .. }
        | SupervisorAction::ApplyModel { reason, .. }
        | SupervisorAction::ProposeArchive { reason, .. }
        | SupervisorAction::ProposeModel { reason, .. }
        | SupervisorAction::ProposeReview { reason, .. } => reason.clone(),
        SupervisorAction::Notify { text, .. } => text.clone(),
    }
}

fn policy_json(
    scope: SupervisorScope,
    version: u64,
    stored: bool,
    policy: &SupervisorPolicy,
    updated_at: Option<Timestamp>,
    catalog: &SupervisorAllowlistCatalog,
    meta: &SupervisorPolicyMeta,
) -> Value {
    json!({
        "scope": scope.to_string(),
        "version": version,
        "stored": stored,
        "updated_at": updated_at.map(|ts| ts.as_unix_millis()),
        "policy": policy,
        "catalog": catalog,
        "applied_preset_id": meta.applied_preset_id,
        "applied_preset_name": meta.applied_preset_name,
        "applied_preset_version": meta.applied_preset_version,
        "overrides": meta.overrides,
        "provenance": meta.provenance,
    })
}
