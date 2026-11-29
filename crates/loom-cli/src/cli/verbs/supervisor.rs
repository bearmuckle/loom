//! Supervisor CLI verbs: `supervisor policy get|set|allow-tool|deny-tool|allow-command|remove-command`,
//! `supervisor decisions`, and `supervisor resolve`.

use std::io::Write;

use loom_core::{RequestId, SupervisorProposalId, Timestamp};
use loom_protocol::{
    ClientRequest, QuestionStrategy, ServerResponse, SupervisorAction, SupervisorAllowlistCatalog,
    SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorOverview, SupervisorPolicy,
    SupervisorProposalRecord, SupervisorProposalStatus, SupervisorRequest, SupervisorResponse,
    SupervisorScope, format_preference_model_id,
};
use serde_json::{Value, json};

use crate::cli::args::{
    Invocation, SupervisorAllowlistOp, SupervisorPolicyAllowlistArgs, SupervisorPolicySetArgs,
    SupervisorPolicySetModelArgs, SupervisorPolicyUnsetModelArgs,
};
use crate::cli::client::Client;
use crate::cli::text::escape;

use super::{Caller, Failure, Outcome, emit, handshake};

/// `supervisor policy get`: read the stored (or dormant default) supervisor
/// policy and read-only allowlist catalog for a workspace or project scope.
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
    let (version, stored, policy, updated_at, catalog) = match response {
        ServerResponse::Supervisor(SupervisorResponse::Policy {
            version,
            stored,
            policy,
            updated_at,
            catalog,
            ..
        }) => (version, stored, policy, updated_at, catalog),
        _ => return Err(Failure::unexpected(request_id, "supervisor policy")),
    };
    if !invocation.globals.json {
        emit_policy(out, scope, version, stored, &policy)?;
        emit_catalog(out, &catalog)?;
    }
    Ok(Outcome::new(
        policy_json(scope, version, stored, &policy, updated_at, &catalog),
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
    if let Some(afk_enabled) = args.afk_enabled {
        policy.afk.enabled = afk_enabled;
    }
    if let Some(ro) = args.read_only_auto_approve {
        policy.afk.read_only_auto_approve = ro;
    }
    if let Some(strategy) = args.question_strategy {
        policy.afk.question_strategy = strategy;
    }
    if let Some(deny_after_secs) = args.deny_after_secs {
        policy.afk.deny_after_secs = deny_after_secs;
    }
    if let Some(message) = &args.carry_on_message {
        policy.afk.carry_on_message = message.clone();
    }
    if let Some(hung_enabled) = args.hung_watch_enabled {
        policy.hung_watch.enabled = hung_enabled;
    }
    if let Some(threshold_secs) = args.hung_threshold_secs {
        policy.hung_watch.threshold_secs = threshold_secs;
    }
    if let Some(usage_enabled) = args.usage_guard_enabled {
        policy.usage_guard.enabled = usage_enabled;
    }
    if let Some(warn_at_pct) = args.usage_warn_at_pct {
        policy.usage_guard.warn_at_pct = warn_at_pct;
    }

    let expected_version = args.expected_version.unwrap_or(current_version);
    let request_id = args.request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(
            request_id,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope: args.scope,
                expected_version,
                policy,
            }),
        )
        .await?;
    let (version, stored, policy, updated_at, catalog) = match response {
        ServerResponse::Supervisor(SupervisorResponse::Policy {
            version,
            stored,
            policy,
            updated_at,
            catalog,
            ..
        }) => (version, stored, policy, updated_at, catalog),
        _ => return Err(Failure::unexpected(request_id, "supervisor policy")),
    };
    if !invocation.globals.json {
        emit_policy(out, args.scope, version, stored, &policy)?;
    }
    Ok(Outcome::new(
        policy_json(args.scope, version, stored, &policy, updated_at, &catalog),
        args.request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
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

    let expected_version = match args.expected_version {
        Some(version) => version,
        None => match caller
            .call(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                scope: args.scope,
            }))
            .await?
        {
            (_, ServerResponse::Supervisor(SupervisorResponse::Policy { version, .. })) => version,
            (request_id, _) => return Err(Failure::unexpected(request_id, "supervisor policy")),
        },
    };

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

    let request_id = args.request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(request_id, ClientRequest::Supervisor(request))
        .await?;
    let (version, stored, policy, updated_at, catalog) = match response {
        ServerResponse::Supervisor(SupervisorResponse::Policy {
            version,
            stored,
            policy,
            updated_at,
            catalog,
            ..
        }) => (version, stored, policy, updated_at, catalog),
        _ => return Err(Failure::unexpected(request_id, "supervisor policy")),
    };
    if !invocation.globals.json {
        emit_policy(out, args.scope, version, stored, &policy)?;
    }
    Ok(Outcome::new(
        policy_json(args.scope, version, stored, &policy, updated_at, &catalog),
        args.request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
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

    let expected_version = match args.expected_version {
        Some(version) => version,
        None => match caller
            .call(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                scope: args.scope,
            }))
            .await?
        {
            (_, ServerResponse::Supervisor(SupervisorResponse::Policy { version, .. })) => version,
            (request_id, _) => return Err(Failure::unexpected(request_id, "supervisor policy")),
        },
    };

    let request_id = args.request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(
            request_id,
            ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
                scope: args.scope,
                expected_version,
                kind: args.kind.clone(),
                model: args.model.clone(),
                thinking: args.thinking,
                fallbacks: args.fallbacks.clone(),
            }),
        )
        .await?;
    let (version, stored, policy, updated_at, catalog) = match response {
        ServerResponse::Supervisor(SupervisorResponse::Policy {
            version,
            stored,
            policy,
            updated_at,
            catalog,
            ..
        }) => (version, stored, policy, updated_at, catalog),
        _ => return Err(Failure::unexpected(request_id, "supervisor policy")),
    };
    if !invocation.globals.json {
        emit_policy(out, args.scope, version, stored, &policy)?;
    }
    Ok(Outcome::new(
        policy_json(args.scope, version, stored, &policy, updated_at, &catalog),
        args.request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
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

    let expected_version = match args.expected_version {
        Some(version) => version,
        None => match caller
            .call(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                scope: args.scope,
            }))
            .await?
        {
            (_, ServerResponse::Supervisor(SupervisorResponse::Policy { version, .. })) => version,
            (request_id, _) => return Err(Failure::unexpected(request_id, "supervisor policy")),
        },
    };

    let request_id = args.request_id.unwrap_or_default();
    let (request_id, response) = caller
        .call_with_id(
            request_id,
            ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
                scope: args.scope,
                expected_version,
                kind: args.kind.clone(),
            }),
        )
        .await?;
    let (version, stored, policy, updated_at, catalog) = match response {
        ServerResponse::Supervisor(SupervisorResponse::Policy {
            version,
            stored,
            policy,
            updated_at,
            catalog,
            ..
        }) => (version, stored, policy, updated_at, catalog),
        _ => return Err(Failure::unexpected(request_id, "supervisor policy")),
    };
    if !invocation.globals.json {
        emit_policy(out, args.scope, version, stored, &policy)?;
    }
    Ok(Outcome::new(
        policy_json(args.scope, version, stored, &policy, updated_at, &catalog),
        args.request_id.or(caller.primary),
    )
    .with_replayed(caller.replayed()))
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

fn emit_policy(
    out: &mut dyn Write,
    scope: SupervisorScope,
    version: u64,
    stored: bool,
    policy: &SupervisorPolicy,
) -> Result<(), Failure> {
    let strategy = match policy.afk.question_strategy {
        QuestionStrategy::Simplest => "simplest",
        QuestionStrategy::Escalate => "escalate",
    };
    emit(out, &format!("scope {scope}\n"))?;
    emit(out, &format!("version {version}\n"))?;
    emit(out, &format!("stored {stored}\n"))?;
    emit(out, &format!("afk.enabled {}\n", policy.afk.enabled))?;
    emit(
        out,
        &format!(
            "afk.read_only_auto_approve {}\n",
            policy.afk.read_only_auto_approve
        ),
    )?;
    emit(out, &format!("afk.question_strategy {strategy}\n"))?;
    emit(
        out,
        &format!("afk.deny_after_secs {}\n", policy.afk.deny_after_secs),
    )?;
    emit(
        out,
        &format!(
            "afk.carry_on_message {}\n",
            escape(&policy.afk.carry_on_message)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.extra_read_only_tools {}\n",
            format_name_list(&policy.afk.extra_read_only_tools)
        ),
    )?;
    emit(
        out,
        &format!(
            "afk.extra_read_only_commands {}\n",
            format_name_list(&policy.afk.extra_read_only_commands)
        ),
    )?;
    emit(
        out,
        &format!("hung_watch.enabled {}\n", policy.hung_watch.enabled),
    )?;
    emit(
        out,
        &format!(
            "hung_watch.threshold_secs {}\n",
            policy.hung_watch.threshold_secs
        ),
    )?;
    emit(
        out,
        &format!("usage_guard.enabled {}\n", policy.usage_guard.enabled),
    )?;
    emit(
        out,
        &format!(
            "usage_guard.warn_at_pct {}\n",
            policy.usage_guard.warn_at_pct
        ),
    )?;
    if policy.model_preferences.is_empty() {
        emit(out, "model_preferences none\n")?;
    } else {
        for (kind, pref) in &policy.model_preferences {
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
            line.push('\n');
            emit(out, &line)?;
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
) -> Value {
    json!({
        "scope": scope.to_string(),
        "version": version,
        "stored": stored,
        "updated_at": updated_at.map(|ts| ts.as_unix_millis()),
        "policy": policy,
        "catalog": catalog,
    })
}
