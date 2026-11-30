//! Render, interaction, and accessibility tests for supervisor bot mode.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::Root;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext, Entity, Role, TestAppContext, WindowHandle, px, size};
use loom_core::{
    AgentSessionId, AgentSessionState, SupervisorDecisionId, SupervisorProposalId, Timestamp,
    WorkspaceId,
};
#[cfg(not(target_family = "wasm"))]
use loom_protocol::SupervisorPolicy;
use loom_protocol::{
    ClientRequest, ServerResponse, SupervisorAction, SupervisorDecisionOutcome,
    SupervisorDecisionRecord, SupervisorProposalRecord, SupervisorProposalStatus,
    SupervisorRequest, SupervisorResponse, SupervisorScope,
};

use super::*;

#[allow(clippy::type_complexity)]
fn open_bot_mode_window(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&mut LoomView),
) -> (WindowHandle<Root>, Entity<LoomView>) {
    let rendered = Rc::new(RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(1280.), px(900.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.active_session.name = "alpha-project".to_owned();
            let mut second = view.active_session.clone();
            second.id = AgentSessionId::new();
            second.name = "beta-project".to_owned();
            second.state = AgentSessionState::Completed;
            for session in [&view.active_session, &second] {
                view.session_node_ids
                    .insert(session.id, view.default_backend_node_id.clone());
            }
            view.sessions = vec![view.active_session.clone(), second];
            configure(&mut view);
            view
        });
        *rendered_for_window.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = rendered
        .borrow_mut()
        .take()
        .expect("the window built the view");
    (handle, view)
}

fn sample_proposal(
    workspace_id: WorkspaceId,
    session_id: AgentSessionId,
    reason: &str,
) -> (SupervisorDecisionRecord, SupervisorProposalRecord) {
    let decision_id = SupervisorDecisionId::new();
    let proposal_id = SupervisorProposalId::new();
    let scope = SupervisorScope::Workspace(workspace_id);
    let action = SupervisorAction::ProposeArchive {
        session_id,
        reason: reason.to_owned(),
    };
    let created_at = Timestamp::from_unix_millis(1_700_000_000_000);
    let decision = SupervisorDecisionRecord {
        id: decision_id,
        scope,
        workspace_id,
        project_id: None,
        session_id: Some(session_id),
        run_id: None,
        tool_call_id: None,
        policy_version: 1,
        action: action.clone(),
        outcome: SupervisorDecisionOutcome::Recorded,
        dedupe_key: None,
        created_at,
    };
    let proposal = SupervisorProposalRecord {
        id: proposal_id,
        decision_id,
        scope,
        workspace_id,
        session_id: Some(session_id),
        action,
        status: SupervisorProposalStatus::Pending,
        created_at,
        resolved_at: None,
        resolution_outcome: None,
    };
    (decision, proposal)
}

#[gpui_kit::test]
fn toggling_bot_mode_shows_main_bot_view_and_toggling_back_restores_sessions(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_bot_mode_window(cx, |_| {});

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!view.read(cx).bot_mode);
        assert!(window.find("bot-mode-toggle").visible());
        assert_eq!(window.find("bot-mode-toggle").role(), Some(Role::Button));
        assert_eq!(window.find("bot-mode-toggle").label(), Some("Bot mode"));
        assert!(window.find("session-list").visible());
        assert!(window.find("composer-input-box").visible());
        assert!(window.try_find("bot-mode-view").is_none());

        window.click("bot-mode-toggle", cx);
        window.render_frame(cx);

        assert!(view.read(cx).bot_mode);
        assert!(view.read(cx).supervisor_surface_visible());
        assert!(window.find("bot-mode-view").visible());
        assert_eq!(
            window.find("bot-mode-view").label(),
            Some("Supervisor bot view")
        );
        assert!(window.find("bot-mode-away-overview").visible());
        assert!(window.find("bot-mode-proposals").visible());
        assert!(window.find("bot-mode-quick-settings").visible());
        assert!(window.find("bot-mode-decisions").visible());
        assert!(window.try_find("composer-input-box").is_none());
        assert!(window.try_find("session-list").is_none());

        // Toggle back via the same sidebar control to restore the session-centric layout.
        window.click("bot-mode-toggle", cx);
        window.render_frame(cx);

        assert!(!view.read(cx).bot_mode);
        assert!(window.try_find("bot-mode-view").is_none());
        assert!(window.find("composer-input-box").visible());
        assert!(window.find("session-list").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn away_overview_heading_and_content_render_when_away_window_is_set(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_bot_mode_window(cx, |view| {
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        let sid = view.active_session.id;
        let scope = SupervisorScope::Workspace(ws);
        let ts = Timestamp::from_unix_millis(1_700_000_000_000);
        let (proposal_decision, proposal) = sample_proposal(ws, sid, "Archive idle finished run");
        let approved = SupervisorDecisionRecord {
            id: SupervisorDecisionId::new(),
            scope,
            workspace_id: ws,
            project_id: None,
            session_id: Some(sid),
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: SupervisorAction::Approve {
                run_id: loom_core::RunId::new(),
                tool_call_id: loom_core::ToolCallId::new(),
                reason: "read-only git status".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Applied,
            dedupe_key: None,
            created_at: ts,
        };
        view.supervisor.apply_decisions_for(
            ws,
            Some(Timestamp::from_unix_millis(1_699_999_000_000)),
            vec![approved, proposal_decision],
            vec![proposal],
            ts,
        );
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        let away_card = window.find("bot-mode-away-overview");
        assert!(away_card.visible());
        assert_eq!(away_card.role(), Some(Role::Region));
        assert_eq!(away_card.label(), Some("While you were away"));

        let heading = window.find("bot-mode-away-heading");
        assert!(heading.visible());
        assert_eq!(heading.role(), Some(Role::Heading));
        assert_eq!(heading.label(), Some("While you were away"));

        let summary = window.find("bot-mode-away-summary");
        let summary_text = summary.value().expect("away summary exposes aria_value");
        assert!(
            summary_text.contains("Approved: 1") && summary_text.contains("Open proposals: 1"),
            "unexpected away summary: {summary_text}"
        );
        assert!(window.find("bot-mode-away-show-all").visible());

        // Also verify last_viewed_at alone (without overview_since) keeps the away heading.
        view.update(cx, |view, cx| {
            view.supervisor.overview_since = None;
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("bot-mode-away-heading").label(),
            Some("While you were away")
        );
        assert!(window.try_find("bot-mode-away-show-all").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn bot_mode_sidebar_puts_supervisor_first_and_folds_sessions_behind_disclosure(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_bot_mode_window(cx, |view| {
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        let sid = view.active_session.id;
        let (decision, proposal) = sample_proposal(ws, sid, "Archive completed branch");
        view.supervisor
            .apply_decisions(vec![decision], vec![proposal]);
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Raw session list is not rendered in bot mode; supervisor bot is the primary item.
        assert!(window.try_find("session-list").is_none());
        assert!(window.find("bot-sidebar").visible());
        assert!(window.find("bot-sidebar-supervisor").visible());
        assert_eq!(
            window.find("bot-sidebar-supervisor").label(),
            Some("Supervisor bot")
        );
        assert_eq!(
            window.find("bot-sidebar-open-proposals").value(),
            Some("1 open")
        );

        // Sessions start folded behind the disclosure.
        assert!(window.find("bot-sidebar-sessions-toggle").visible());
        assert!(window.try_find("bot-sidebar-sessions-list").is_none());

        // Expanding the disclosure reveals folded session rows.
        window.click("bot-sidebar-sessions-toggle", cx);
        window.render_frame(cx);
        assert!(view.read(cx).bot_mode_sessions_expanded);
        assert!(window.find("bot-sidebar-sessions-list").visible());
        assert!(window.find(("bot-sidebar-session-row", 0usize)).visible());
        assert!(window.find(("bot-sidebar-session-row", 1usize)).visible());

        // Drilling into a folded session restores session mode on that session.
        window.click(("bot-sidebar-session-row", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!view.read(cx).bot_mode);
        assert_eq!(view.read(cx).active_session.name, "beta-project");
        assert!(window.find("session-list").visible());
        assert!(window.find("composer-input-box").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn bot_mode_policy_quick_settings_are_visible_and_accessible(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, _view) = open_bot_mode_window(cx, |view| {
        view.bot_mode = true;
        view.supervisor.policy.afk.enabled = true;
        view.supervisor.policy.afk.deny_after_secs = 90;
        view.supervisor.policy.hung_watch.enabled = true;
        view.supervisor.policy.hung_watch.threshold_secs = 300;
        view.supervisor.policy.usage_guard.enabled = false;
        view.supervisor.policy.usage_guard.warn_at_pct = 85;
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        let quick_settings = window.find("bot-mode-quick-settings");
        assert!(quick_settings.visible());
        assert_eq!(quick_settings.role(), Some(Role::Region));
        assert_eq!(quick_settings.label(), Some("Policy quick settings"));

        for (id, expected_label, expected_checked) in [
            ("bot-mode-afk-toggle", "AFK mode", true),
            ("bot-mode-hung-watch-toggle", "Hung-command watch", true),
            ("bot-mode-usage-guard-toggle", "Usage guard", false),
        ] {
            let switch = window.find(id);
            assert!(switch.visible(), "{id} must be visible");
            assert_eq!(switch.role(), Some(Role::Switch), "{id} role");
            assert_eq!(switch.label(), Some(expected_label), "{id} label");
            assert_eq!(switch.checked(), Some(expected_checked), "{id} checked");
        }

        assert_eq!(
            window.find("bot-mode-deny-after-value").value(),
            Some("90s")
        );
        assert_eq!(
            window.find("bot-mode-hung-threshold-value").value(),
            Some("300s")
        );
        assert_eq!(
            window.find("bot-mode-usage-warn-value").value(),
            Some("85%")
        );
        assert!(window.find("bot-mode-policy-save").visible());
        assert!(window.find("bot-mode-quick-settings-full").visible());
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn bot_mode_open_proposals_wire_accept_reject_and_quick_settings_save(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let proposal_ids = Rc::new(RefCell::new((
        SupervisorProposalId::new(),
        SupervisorProposalId::new(),
    )));
    let proposal_ids_init = proposal_ids.clone();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        let sid = view.active_session.id;
        let (d1, p1) = sample_proposal(ws, sid, "Archive completed session A");
        let (d2, p2) = sample_proposal(ws, sid, "Archive completed session B");
        *proposal_ids_init.borrow_mut() = (p1.id, p2.id);
        view.supervisor.apply_decisions(vec![d1, d2], vec![p1, p2]);
    });
    let (first_proposal_id, second_proposal_id) = *proposal_ids.borrow();

    // Accept the first proposal and verify the ResolveProposal request is dispatched.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let row = window.find(("bot-mode-proposal-row", 0usize));
        assert!(row.visible());
        assert_eq!(row.role(), Some(Role::Group));
        assert!(window.find(("bot-mode-proposal-accept", 0usize)).visible());
        assert!(window.find(("bot-mode-proposal-reject", 0usize)).visible());

        window.click(("bot-mode-proposal-accept", 0usize), cx);
    })
    .unwrap();

    let accept_job = recv_supervisor_job(&requests);
    match &accept_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept,
        }) => {
            assert_eq!(*proposal_id, first_proposal_id);
            assert!(*accept);
        }
        other => panic!("expected ResolveProposal(accept=true), got {other:?}"),
    }
    let mut accepted = view.read_with(cx, |view, _| view.supervisor.proposals[0].clone());
    accepted.status = SupervisorProposalStatus::Accepted;
    accepted.resolved_at = Some(Timestamp::now());
    accept_job
        .reply
        .send(ResponseEnvelope::success(
            accept_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                proposal: Box::new(accepted),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Drain the live ListDecisions refresh triggered after resolving.
    let refresh_job = recv_supervisor_job(&requests);
    assert!(matches!(
        refresh_job.request.request,
        ClientRequest::Supervisor(SupervisorRequest::ListDecisions { .. })
    ));
    let remaining_decisions = view.read_with(cx, |view, _| view.supervisor.decisions.clone());
    let remaining_proposals = view.read_with(cx, |view, _| view.supervisor.proposals.clone());
    refresh_job
        .reply
        .send(ResponseEnvelope::success(
            refresh_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Decisions {
                decisions: remaining_decisions,
                proposals: remaining_proposals,
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Reject the remaining open proposal (now index 0).
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(view.read(cx).supervisor.open_proposals().len(), 1);
        window.click(("bot-mode-proposal-reject", 0usize), cx);
    })
    .unwrap();

    let reject_job = recv_supervisor_job(&requests);
    match &reject_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept,
        }) => {
            assert_eq!(*proposal_id, second_proposal_id);
            assert!(!*accept);
        }
        other => panic!("expected ResolveProposal(accept=false), got {other:?}"),
    }
    let mut rejected = view.read_with(cx, |view, _| view.supervisor.proposals[1].clone());
    rejected.status = SupervisorProposalStatus::Rejected;
    rejected.resolved_at = Some(Timestamp::now());
    reject_job
        .reply
        .send(ResponseEnvelope::success(
            reject_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                proposal: Box::new(rejected),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Toggle AFK mode and save policy directly from policy quick settings.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("bot-mode-afk-toggle", cx);
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.policy.afk.enabled);
        window.click("bot-mode-policy-save", cx);
    })
    .unwrap();

    // Drain any pending ListDecisions refresh before SetPolicy arrives.
    let mut saw_set_policy = false;
    for _ in 0..4 {
        let job = recv_supervisor_job(&requests);
        if let ClientRequest::Supervisor(SupervisorRequest::SetPolicy { policy, .. }) =
            &job.request.request
        {
            assert!(policy.afk.enabled);
            saw_set_policy = true;
            break;
        }
    }
    assert!(
        saw_set_policy,
        "expected SetPolicy request from quick settings Save"
    );
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn settings_and_bot_mode_allowlists_and_carry_on_message_are_visible_and_wired(
    cx: &mut TestAppContext,
) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_protocol::SupervisorAllowlistCatalog;

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            view.supervisor.policy.clone(),
            SupervisorAllowlistCatalog::current(),
        );
    });

    // 1. Bot-mode quick settings: Allowlists section, read-only catalogs, and carry-on message
    //    are visible and exposed to accessibility.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("bot-mode-carry-on-message-input").visible());

        // Scroll to the Allowlists section at the bottom of the bot-mode column.
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let allowlists = window.find("bot-mode-allowlists");
        assert!(allowlists.visible());
        assert_eq!(allowlists.role(), Some(Role::Region));
        assert_eq!(allowlists.label(), Some("Allowlists"));

        assert!(
            window
                .find("bot-mode-builtin-tools")
                .value()
                .is_some_and(|v| v.contains("read_file"))
        );
        assert!(
            window
                .find("bot-mode-builtin-commands")
                .value()
                .is_some_and(|v| v.contains("git") && v.contains("ls"))
        );
        assert!(
            window
                .find("bot-mode-forbidden-tools")
                .value()
                .is_some_and(|v| v.contains("run_command"))
        );
        assert!(
            window
                .find("bot-mode-forbidden-commands")
                .value()
                .is_some_and(|v| v.contains("bash") && v.contains("python"))
        );

        // Forbidden tool name shows a clear Role::Alert error and does not add it.
        let tool_input = view
            .read(cx)
            .bot_mode_policy_inputs
            .extra_tool
            .clone()
            .expect("bot-mode extra tool input");
        tool_input.update(cx, |state, cx| {
            state.set_value("run_command", window, cx);
        });
        window.click("bot-mode-extra-tool-add", cx);
        window.render_frame(cx);
        let err = window.find("bot-mode-allowlists-error");
        assert!(err.visible());
        assert_eq!(err.role(), Some(Role::Alert));
        assert!(
            err.label().is_some_and(
                |label| label.contains("run_command") && label.contains("never allowed")
            )
        );
        assert!(
            view.read(cx)
                .supervisor
                .policy
                .afk
                .extra_read_only_tools
                .is_empty()
        );

        // Forbidden command name (`bash`) and built-in (`git`) both show clear errors.
        let cmd_input = view
            .read(cx)
            .bot_mode_policy_inputs
            .extra_command
            .clone()
            .expect("bot-mode extra command input");
        cmd_input.update(cx, |state, cx| {
            state.set_value("bash", window, cx);
        });
        window.click("bot-mode-extra-command-add", cx);
        window.render_frame(cx);
        let err = window.find("bot-mode-allowlists-error");
        assert!(err.visible());
        assert!(err.label().is_some_and(|label| label.contains("bash")));
        assert!(
            view.read(cx)
                .supervisor
                .policy
                .afk
                .extra_read_only_commands
                .is_empty()
        );

        cmd_input.update(cx, |state, cx| {
            state.set_value("git", window, cx);
        });
        window.click("bot-mode-extra-command-add", cx);
        window.render_frame(cx);
        let err = window.find("bot-mode-allowlists-error");
        assert!(err.visible());
        assert!(err.label().is_some_and(|label| label.contains("git")));

        // Add a valid extra tool (`custom_inspector`) -> dispatches AllowExtraTool merge request.
        tool_input.update(cx, |state, cx| {
            state.set_value("custom_inspector", window, cx);
        });
        window.click("bot-mode-extra-tool-add", cx);
    })
    .unwrap();

    let add_tool_job = recv_supervisor_job(&requests);
    let scope = view.read_with(cx, |view, _| view.active_supervisor_scope());
    match &add_tool_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: req_scope,
            expected_version,
            tool,
        }) => {
            assert_eq!(*req_scope, scope);
            assert_eq!(*expected_version, 1);
            assert_eq!(tool, "custom_inspector");
        }
        other => panic!("expected AllowExtraTool, got {other:?}"),
    }
    let mut updated_policy = view.read_with(cx, |view, _| view.supervisor.policy.clone());
    updated_policy
        .afk
        .extra_read_only_tools
        .push("custom_inspector".to_owned());
    add_tool_job
        .reply
        .send(ResponseEnvelope::success(
            add_tool_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 2,
                stored: true,
                policy: updated_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Remove the extra tool and add a valid extra command (`jq`) from bot-mode quick settings.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("bot-mode-extra-tool-item-0").visible());
        window.click("bot-mode-extra-tool-remove-0", cx);
    })
    .unwrap();

    let remove_tool_job = recv_supervisor_job(&requests);
    match &remove_tool_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraTool {
            expected_version,
            tool,
            ..
        }) => {
            assert_eq!(*expected_version, 2);
            assert_eq!(tool, "custom_inspector");
        }
        other => panic!("expected RemoveExtraTool, got {other:?}"),
    }
    updated_policy.afk.extra_read_only_tools.clear();
    remove_tool_job
        .reply
        .send(ResponseEnvelope::success(
            remove_tool_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 3,
                stored: true,
                policy: updated_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Edit carry-on message in bot-mode quick settings and click Save policy.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(0.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        let carry_on = view
            .read(cx)
            .bot_mode_policy_inputs
            .carry_on_message
            .clone()
            .expect("bot-mode carry-on input");
        carry_on.update(cx, |state, cx| {
            state.set_value("Bot-mode custom carry on", window, cx);
        });
        window.click("bot-mode-policy-save", cx);
    })
    .unwrap();

    let bot_save_job = recv_supervisor_job(&requests);
    match &bot_save_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy { policy, .. }) => {
            assert_eq!(policy.afk.carry_on_message, "Bot-mode custom carry on");
        }
        other => panic!("expected SetPolicy from bot-mode save, got {other:?}"),
    }
    updated_policy.afk.carry_on_message = "Bot-mode custom carry on".to_owned();
    bot_save_job
        .reply
        .send(ResponseEnvelope::success(
            bot_save_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 4,
                stored: true,
                policy: updated_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // 2. Open Settings -> Supervisor and verify Allowlists, add/remove command, and carry-on
    //    message are visible and wired there too.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode = false;
            view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
            cx.notify();
        });
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.settings_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let allowlists = window
            .within("settings-dialog")
            .find("supervisor-allowlists");
        assert!(allowlists.visible());
        assert_eq!(allowlists.role(), Some(Role::Region));
        assert_eq!(allowlists.label(), Some("Allowlists"));
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-builtin-tools")
                .value()
                .is_some_and(|v| v.contains("read_file"))
        );
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-builtin-commands")
                .value()
                .is_some_and(|v| v.contains("git"))
        );
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-forbidden-tools")
                .value()
                .is_some_and(|v| v.contains("run_command"))
        );
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-forbidden-commands")
                .value()
                .is_some_and(|v| v.contains("rm"))
        );

        // Add valid extra safe-shell program `jq` from Settings -> Supervisor.
        let cmd_input = view
            .read(cx)
            .supervisor_settings_inputs
            .extra_command
            .clone()
            .expect("settings extra command input");
        cmd_input.update(cx, |state, cx| {
            state.set_value("jq", window, cx);
        });
        window
            .within("settings-dialog")
            .click("supervisor-extra-command-add", cx);
    })
    .unwrap();

    let add_cmd_job = recv_supervisor_job(&requests);
    match &add_cmd_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            expected_version,
            command,
            ..
        }) => {
            assert_eq!(*expected_version, 4);
            assert_eq!(command, "jq");
        }
        other => panic!("expected AllowExtraCommand, got {other:?}"),
    }
    updated_policy
        .afk
        .extra_read_only_commands
        .push("jq".to_owned());
    add_cmd_job
        .reply
        .send(ResponseEnvelope::success(
            add_cmd_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 5,
                stored: true,
                policy: updated_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Remove `jq` and edit carry-on message in Settings -> Supervisor.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-extra-command-item-0")
                .visible()
        );
        window
            .within("settings-dialog")
            .click("supervisor-extra-command-remove-0", cx);
    })
    .unwrap();

    let remove_cmd_job = recv_supervisor_job(&requests);
    match &remove_cmd_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraCommand {
            expected_version,
            command,
            ..
        }) => {
            assert_eq!(*expected_version, 5);
            assert_eq!(command, "jq");
        }
        other => panic!("expected RemoveExtraCommand, got {other:?}"),
    }
    updated_policy.afk.extra_read_only_commands.clear();
    remove_cmd_job
        .reply
        .send(ResponseEnvelope::success(
            remove_cmd_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 6,
                stored: true,
                policy: updated_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.settings_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-240.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-carry-on-message-input")
                .visible()
        );
        let carry_on = view
            .read(cx)
            .supervisor_settings_inputs
            .carry_on_message
            .clone()
            .expect("settings carry-on input");
        carry_on.update(cx, |state, cx| {
            state.set_value("Settings custom carry on", window, cx);
        });
        window
            .within("settings-dialog")
            .click("supervisor-policy-save", cx);
    })
    .unwrap();

    let settings_save_job = recv_supervisor_job(&requests);
    match &settings_save_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy { policy, .. }) => {
            assert_eq!(policy.afk.carry_on_message, "Settings custom carry on");
        }
        other => panic!("expected SetPolicy from settings save, got {other:?}"),
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn supervisor_policy_save_and_allowlist_merge_share_busy_guard(cx: &mut TestAppContext) {
    use crate::backend_host::BackendWorker;
    use loom_protocol::SupervisorAllowlistCatalog;

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        let mut policy = view.supervisor.policy.clone();
        policy.afk.extra_read_only_tools = vec!["custom_inspector".to_owned()];
        policy.afk.extra_read_only_commands = vec!["jq".to_owned()];
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            policy,
            SupervisorAllowlistCatalog::current(),
        );
    });

    // 1. While updating_allowlist is true: Save Policy and quick-settings controls
    //    are disabled in both BotMode and Settings, and save_supervisor_policy_from
    //    refuses to launch a concurrent SetPolicy request.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.supervisor.updating_allowlist = true;
            cx.notify();
        });
        window.render_frame(cx);

        assert_eq!(window.find("bot-mode-policy-save").disabled(), Some(true));
        assert_eq!(window.find("bot-mode-policy-reload").disabled(), Some(true));
        assert_eq!(window.find("bot-mode-afk-toggle").disabled(), Some(true));

        view.update(cx, |view, cx| {
            view.save_supervisor_policy_from(SupervisorSettingsSurface::BotMode, cx);
        });
        assert!(
            view.read(cx).supervisor.error.is_some(),
            "save while allowlist update is in flight must report an error"
        );
        assert!(
            !view.read(cx).supervisor.saving_policy,
            "save while allowlist update is in flight must not set saving_policy"
        );
        while let Ok(job) = requests.try_recv() {
            assert!(
                !matches!(job.request.request, ClientRequest::Supervisor(_)),
                "no concurrent Supervisor request may be sent while updating_allowlist is true: {:?}",
                job.request.request
            );
        }

        // 2. While saving_policy is true: allowlist add/remove buttons are disabled
        //    and all allowlist handlers refuse to launch concurrent merge requests.
        view.update(cx, |view, cx| {
            view.supervisor.updating_allowlist = false;
            view.supervisor.saving_policy = true;
            view.supervisor.error = None;
            view.supervisor.allowlist_error = None;
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        assert_eq!(window.find("bot-mode-extra-tool-add").disabled(), Some(true));
        assert_eq!(window.find("bot-mode-extra-command-add").disabled(), Some(true));
        assert_eq!(
            window.find("bot-mode-extra-tool-remove-0").disabled(),
            Some(true)
        );
        assert_eq!(
            window.find("bot-mode-extra-command-remove-0").disabled(),
            Some(true)
        );

        let tool_input = view
            .read(cx)
            .bot_mode_policy_inputs
            .extra_tool
            .clone()
            .expect("bot-mode extra tool input");
        tool_input.update(cx, |state, cx| {
            state.set_value("another_tool", window, cx);
        });
        view.update(cx, |view, cx| {
            view.add_supervisor_extra_tool(SupervisorSettingsSurface::BotMode, cx);
        });
        assert!(
            view.read(cx).supervisor.allowlist_error.is_some(),
            "add_supervisor_extra_tool while saving_policy must report an error"
        );
        assert!(
            !view.read(cx).supervisor.updating_allowlist,
            "add_supervisor_extra_tool while saving_policy must not set updating_allowlist"
        );
        view.update(cx, |view, cx| {
            view.supervisor.allowlist_error = None;
            view.remove_supervisor_extra_tool("custom_inspector".to_owned(), cx);
        });
        assert!(view.read(cx).supervisor.allowlist_error.is_some());
        view.update(cx, |view, cx| {
            view.supervisor.allowlist_error = None;
            view.add_supervisor_extra_command(SupervisorSettingsSurface::BotMode, cx);
        });
        assert!(view.read(cx).supervisor.allowlist_error.is_some());
        view.update(cx, |view, cx| {
            view.supervisor.allowlist_error = None;
            view.remove_supervisor_extra_command("jq".to_owned(), cx);
        });
        assert!(view.read(cx).supervisor.allowlist_error.is_some());
        while let Ok(job) = requests.try_recv() {
            assert!(
                !matches!(job.request.request, ClientRequest::Supervisor(_)),
                "no concurrent allowlist merge request may be sent while saving_policy is true: {:?}",
                job.request.request
            );
        }

        // 3. Same combined busy guard in Settings -> Supervisor.
        view.update(cx, |view, cx| {
            view.bot_mode = false;
            view.supervisor.saving_policy = false;
            view.supervisor.updating_allowlist = true;
            view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(
            window
                .within("settings-dialog")
                .find("supervisor-policy-save")
                .disabled(),
            Some(true)
        );
        assert_eq!(
            window
                .within("settings-dialog")
                .find("supervisor-afk-toggle")
                .disabled(),
            Some(true)
        );
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn settings_and_bot_mode_model_preferences_use_live_catalog_validate_and_merge(
    cx: &mut TestAppContext,
) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{
        ModelPreference, SupervisorAllowlistCatalog, ThinkingLevel, normalize_preference_model_id,
    };

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let claude = ModelId::for_provider(
        &ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );
    let gpt = ModelId::for_provider(&ProviderId::new("openai"), &ModelId::new("gpt-5"));
    let claude_init = claude.clone();
    let gpt_init = gpt.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.models = vec![claude_init.clone(), gpt_init.clone()];
        let node_id = view.default_backend_node_id.clone();
        view.node_model_provider_names.insert(
            node_id,
            std::collections::BTreeMap::from([
                (claude_init, "Anthropic".to_owned()),
                (gpt_init, "OpenAI".to_owned()),
            ]),
        );
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            view.supervisor.policy.clone(),
            SupervisorAllowlistCatalog::current(),
        );
    });

    // 1. Bot-mode Model preferences card is visible below the decision feed,
    //    populates the picker from the live catalog, and validates bad kind /
    //    missing model / unknown model client-side.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-760.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let section = window.find("bot-mode-model-prefs");
        assert!(section.visible());
        assert_eq!(section.role(), Some(Role::Region));
        assert_eq!(section.label(), Some("Model preferences"));
        assert!(window.find("bot-mode-model-pref-model-select").visible());
        assert!(window.find("bot-mode-model-pref-thinking").visible());

        // Catalog items were populated into the model picker.
        let model_items = view
            .read(cx)
            .bot_mode_policy_inputs
            .model_pref_model_items
            .clone();
        assert_eq!(model_items.len(), 2);
        assert!(
            model_items
                .iter()
                .any(|item| item.contains("claude-sonnet-4"))
        );
        assert!(model_items.iter().any(|item| item.contains("gpt-5")));

        // Invalid kind is rejected with Role::Alert.
        let kind_input = view
            .read(cx)
            .bot_mode_policy_inputs
            .model_pref_kind
            .clone()
            .expect("bot-mode model pref kind input");
        kind_input.update(cx, |state, cx| {
            state.set_value("-invalid", window, cx);
        });
        window.click("bot-mode-model-pref-add", cx);
        window.render_frame(cx);
        let err = window.find("bot-mode-model-prefs-error");
        assert!(err.visible());
        assert_eq!(err.role(), Some(Role::Alert));

        // Valid kind with unknown model not in live catalog is refused client-side.
        kind_input.update(cx, |state, cx| {
            state.set_value("review", window, cx);
        });
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_model = Some(ModelId::for_provider(
                &ProviderId::new("offline"),
                &ModelId::new("ghost-model"),
            ));
            cx.notify();
        });
        window.render_frame(cx);
        window.click("bot-mode-model-pref-add", cx);
        window.render_frame(cx);
        let err = window.find("bot-mode-model-prefs-error");
        assert!(err.visible());
        assert!(
            err.label()
                .is_some_and(|l| l.contains("live model catalog"))
        );

        // Select a live model + fallback + thinking level and click Save kind.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_model = Some(claude.clone());
            view.bot_mode_policy_inputs.model_pref_selected_fallback = Some(gpt.clone());
            view.bot_mode_policy_inputs.model_pref_thinking = Some(ThinkingLevel::High);
            cx.notify();
        });
        window.render_frame(cx);
        window.click("bot-mode-model-pref-add", cx);
    })
    .unwrap();

    let set_job = recv_supervisor_job(&requests);
    let scope = view.read_with(cx, |view, _| view.active_supervisor_scope());
    match &set_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: req_scope,
            expected_version,
            kind,
            model,
            thinking,
            fallbacks,
        }) => {
            assert_eq!(*req_scope, scope);
            assert_eq!(*expected_version, 1);
            assert_eq!(kind, "review");
            assert_eq!(model, claude.as_str());
            assert_eq!(*thinking, Some(ThinkingLevel::High));
            assert_eq!(fallbacks, &vec![gpt.as_str().to_owned()]);
        }
        other => panic!("expected SetModelPreference, got {other:?}"),
    }

    // Complete the server reply and verify the rendered row + remove action.
    let mut updated_policy = view.read_with(cx, |view, _| view.supervisor.policy.clone());
    updated_policy.model_preferences.insert(
        "review".to_owned(),
        ModelPreference {
            model: normalize_preference_model_id(claude.as_str()).unwrap(),
            thinking: Some(ThinkingLevel::High),
            fallbacks: vec![normalize_preference_model_id(gpt.as_str()).unwrap()],
        },
    );
    set_job
        .reply
        .send(ResponseEnvelope::success(
            set_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 2,
                stored: true,
                policy: updated_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // 2. Open Settings -> Supervisor, verify Model preferences section is visible
    //    with the saved mapping, and remove it via UnsetModelPreference.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode = false;
            view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
            cx.notify();
        });
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.settings_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-650.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let settings_section = window
            .within("settings-dialog")
            .find("supervisor-model-prefs");
        assert!(settings_section.visible());
        assert_eq!(settings_section.role(), Some(Role::Region));
        assert_eq!(settings_section.label(), Some("Model preferences"));
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-model-pref-item-0")
                .visible()
        );
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-model-pref-model-select")
                .visible()
        );

        // Busy guard: updating_model_preferences disables Save Policy.
        view.update(cx, |view, cx| {
            view.supervisor.updating_model_preferences = true;
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(
            window
                .within("settings-dialog")
                .find("supervisor-policy-save")
                .disabled(),
            Some(true)
        );
        view.update(cx, |view, cx| {
            view.supervisor.updating_model_preferences = false;
            cx.notify();
        });
        window.render_frame(cx);

        window
            .within("settings-dialog")
            .click("supervisor-model-pref-remove-0", cx);
    })
    .unwrap();

    let unset_job = recv_supervisor_job(&requests);
    match &unset_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
            expected_version,
            kind,
            ..
        }) => {
            assert_eq!(*expected_version, 2);
            assert_eq!(kind, "review");
        }
        other => panic!("expected UnsetModelPreference, got {other:?}"),
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn allowlist_and_model_pref_merges_preserve_unsaved_general_policy_edits(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{
        ModelPreference, SupervisorAllowlistCatalog, SupervisorPolicy,
        normalize_preference_model_id,
    };

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let claude = ModelId::for_provider(
        &ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );
    let claude_init = claude.clone();
    let saved_server_policy = SupervisorPolicy::default();
    let saved_init = saved_server_policy.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.models = vec![claude_init.clone()];
        let node_id = view.default_backend_node_id.clone();
        view.node_model_provider_names.insert(
            node_id,
            std::collections::BTreeMap::from([(claude_init, "Anthropic".to_owned())]),
        );
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            saved_init,
            SupervisorAllowlistCatalog::current(),
        );
    });
    let scope = view.read_with(cx, |view, _| view.active_supervisor_scope());

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Make unsaved general-policy edits WITHOUT clicking Save:
        // toggle AFK enabled and hung_watch enabled, and edit carry-on input text.
        view.update(cx, |view, cx| {
            view.supervisor.policy.afk.enabled = true;
            view.supervisor.policy.hung_watch.enabled = false;
            view.supervisor.policy.afk.deny_after_secs = 123;
            cx.notify();
        });
        let carry_on_input = view
            .read_with(cx, |view, _| {
                view.bot_mode_policy_inputs.carry_on_message.clone()
            })
            .expect("carry-on input");
        carry_on_input.update(cx, |state, cx| {
            state.set_value("Unsaved custom carry-on text", window, cx);
        });
        let tool_input = view
            .read_with(cx, |view, _| view.bot_mode_policy_inputs.extra_tool.clone())
            .expect("extra tool input");
        tool_input.update(cx, |state, cx| {
            state.set_value("custom_inspect", window, cx);
        });
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-1200.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("bot-mode-extra-tool-add", cx);
    })
    .unwrap();

    // Server replies to AllowExtraTool with the old saved general fields + new allowlist entry.
    let tool_job = recv_supervisor_job(&requests);
    let mut server_after_tool = saved_server_policy.clone();
    server_after_tool
        .afk
        .extra_read_only_tools
        .push("custom_inspect".to_owned());
    tool_job
        .reply
        .send(ResponseEnvelope::success(
            tool_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 2,
                stored: true,
                policy: server_after_tool.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // Render again so sync_supervisor_policy_inputs runs; unsaved general edits
    // AND unsaved carry-on text must still be intact, while extra_read_only_tools
    // and version updated!
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.supervisor.version, 2);
            assert_eq!(
                view.supervisor.policy.afk.extra_read_only_tools,
                vec!["custom_inspect".to_owned()]
            );
            assert!(
                view.supervisor.policy.afk.enabled,
                "unsaved AFK toggle must survive allowlist merge"
            );
            assert!(
                !view.supervisor.policy.hung_watch.enabled,
                "unsaved hung_watch toggle must survive allowlist merge"
            );
            assert_eq!(view.supervisor.policy.afk.deny_after_secs, 123);
            let carry_on_val = view
                .bot_mode_policy_inputs
                .carry_on_message
                .as_ref()
                .unwrap()
                .read(cx)
                .value()
                .to_string();
            assert_eq!(
                carry_on_val, "Unsaved custom carry-on text",
                "unsaved carry-on input must survive allowlist merge"
            );
        });

        // Now also perform a model-preference merge and verify unsaved edits STILL survive.
        let kind_input = view
            .read_with(cx, |view, _| {
                view.bot_mode_policy_inputs.model_pref_kind.clone()
            })
            .expect("kind input");
        kind_input.update(cx, |state, cx| {
            state.set_value("plan", window, cx);
        });
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_model = Some(claude.clone());
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-760.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("bot-mode-model-pref-add", cx);
    })
    .unwrap();

    let pref_job = recv_supervisor_job(&requests);
    let mut server_after_pref = server_after_tool.clone();
    server_after_pref.model_preferences.insert(
        "plan".to_owned(),
        ModelPreference {
            model: normalize_preference_model_id(claude.as_str()).unwrap(),
            thinking: None,
            fallbacks: Vec::new(),
        },
    );
    pref_job
        .reply
        .send(ResponseEnvelope::success(
            pref_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 3,
                stored: true,
                policy: server_after_pref,
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.supervisor.version, 3);
            assert!(
                view.supervisor
                    .policy
                    .model_preferences
                    .contains_key("plan")
            );
            assert!(
                view.supervisor.policy.afk.enabled,
                "unsaved AFK toggle must survive model-pref merge"
            );
            assert!(
                !view.supervisor.policy.hung_watch.enabled,
                "unsaved hung_watch toggle must survive model-pref merge"
            );
            let carry_on_val = view
                .bot_mode_policy_inputs
                .carry_on_message
                .as_ref()
                .unwrap()
                .read(cx)
                .value()
                .to_string();
            assert_eq!(
                carry_on_val, "Unsaved custom carry-on text",
                "unsaved carry-on input must survive model-pref merge"
            );
        });
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn model_preferences_ui_supports_up_to_eight_fallbacks_and_rejects_ninth(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{SupervisorAllowlistCatalog, SupervisorPolicy};

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();

    // 10 distinct live catalog models: 1 preferred + 8 fallbacks + 1 extra (9th).
    let live_models: Vec<ModelId> = (0..10)
        .map(|i| {
            ModelId::for_provider(
                &ProviderId::new("openai"),
                &ModelId::new(format!("model-{i}")),
            )
        })
        .collect();
    let preferred = live_models[0].clone();
    let unknown_model = ModelId::for_provider(&ProviderId::new("offline"), &ModelId::new("ghost"));
    let models_init = live_models.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.models = models_init.clone();
        let node_id = view.default_backend_node_id.clone();
        view.node_model_provider_names.insert(
            node_id,
            models_init
                .into_iter()
                .map(|m| (m, "OpenAI".to_owned()))
                .collect(),
        );
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
        );
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-760.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let kind_input = view
            .read_with(cx, |view, _| {
                view.bot_mode_policy_inputs.model_pref_kind.clone()
            })
            .expect("kind input");
        kind_input.update(cx, |state, cx| {
            state.set_value("review", window, cx);
        });
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_model = Some(preferred.clone());
            cx.notify();
        });
        window.render_frame(cx);

        // Unknown fallback is rejected cleanly.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_fallback = Some(unknown_model.clone());
            view.add_supervisor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                .is_some_and(|e| e.contains("live model catalog"))
        );

        // Duplicate of preferred model is rejected cleanly.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_fallback = Some(preferred.clone());
            view.add_supervisor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                .is_some_and(|e| e.contains("duplicates the preferred model"))
        );

        // Add 8 distinct fallbacks via the Add fallback button.
        for fb in &live_models[1..=8] {
            view.update(cx, |view, cx| {
                view.bot_mode_policy_inputs.model_pref_selected_fallback = Some(fb.clone());
                cx.notify();
            });
            window.render_frame(cx);
            window.click("bot-mode-model-pref-fallback-add", cx);
            window.render_frame(cx);
        }

        // All 8 staged fallbacks render with stable IDs and no error.
        assert_eq!(
            view.read_with(cx, |view, _| {
                view.bot_mode_policy_inputs.model_pref_fallbacks.len()
            }),
            8
        );
        assert!(window.find("bot-mode-model-pref-fallback-list").visible());
        for idx in 0..8 {
            assert!(
                window
                    .find(format!("bot-mode-model-pref-fallback-item-{idx}"))
                    .visible(),
                "expected fallback item {idx} visible"
            );
            assert!(
                window
                    .find(format!("bot-mode-model-pref-fallback-remove-{idx}"))
                    .visible(),
                "expected fallback remove {idx} visible"
            );
        }

        // Duplicate of an already-staged fallback is rejected.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_fallback = Some(live_models[1].clone());
            view.add_supervisor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                .is_some_and(|e| e.contains("already in the fallback list"))
        );

        // Adding a 9th distinct fallback is rejected with a clear cap error
        // (both via add_supervisor_model_pref_fallback and via Save kind).
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_fallback = Some(live_models[9].clone());
            view.add_supervisor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                .is_some_and(|e| e.contains("at most 8 fallback"))
        );
        assert_eq!(
            view.read_with(cx, |view, _| {
                view.bot_mode_policy_inputs.model_pref_fallbacks.len()
            }),
            8
        );
        // Save kind while a 9th is also staged in the picker rejects cleanly.
        window.click("bot-mode-model-pref-add", cx);
        window.render_frame(cx);
        assert!(
            view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                .is_some_and(|e| e.contains("at most 8 fallback"))
        );

        // Clear the 9th picker selection, remove fallback #0, and save the 7 remaining.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.model_pref_selected_fallback = None;
            cx.notify();
        });
        window.render_frame(cx);
        window.click("bot-mode-model-pref-fallback-remove-0", cx);
        window.render_frame(cx);
        assert_eq!(
            view.read_with(cx, |view, _| {
                view.bot_mode_policy_inputs.model_pref_fallbacks.len()
            }),
            7
        );
        window.click("bot-mode-model-pref-add", cx);
    })
    .unwrap();

    let set_job = recv_supervisor_job(&requests);
    match &set_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            kind,
            model,
            fallbacks,
            ..
        }) => {
            assert_eq!(kind, "review");
            assert_eq!(model, preferred.as_str());
            let expected: Vec<String> = live_models[2..=8]
                .iter()
                .map(|m| m.as_str().to_owned())
                .collect();
            assert_eq!(fallbacks, &expected);
        }
        other => panic!("expected SetModelPreference, got {other:?}"),
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn composer_adopts_intended_model_omits_on_match_and_sends_explicit_on_override(
    cx: &mut TestAppContext,
) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_core::{RunAttemptId, RunId};
    use loom_model::{AgentRunSnapshot, AgentRunState, ModelId, ProviderId};
    use loom_protocol::{RunRequest, RunResponse, ServerEvent, ThinkingLevel};

    fn recv_start_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected StartSessionAgentRun request");
            if matches!(
                job.request.request,
                ClientRequest::Run(RunRequest::StartSessionAgentRun { .. })
            ) {
                return job;
            }
        }
        panic!("did not receive a StartSessionAgentRun request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let claude = ModelId::for_provider(
        &ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );
    let gpt = ModelId::for_provider(&ProviderId::new("openai"), &ModelId::new("gpt-5"));
    let claude_init = claude.clone();
    let gpt_init = gpt.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.demo_workspace = false;
        view.backend = backend.clone();
        view.node_backends.clear();
        let node_id = view.default_backend_node_id.clone();
        view.node_backends.insert(node_id.clone(), backend);
        view.session_node_ids
            .insert(view.active_session.id, node_id.clone());
        let catalog = vec![claude_init.clone(), gpt_init.clone()];
        view.models = catalog.clone();
        view.model = claude_init.clone();
        view.node_model_catalogs.insert(node_id.clone(), catalog);
        view.model_catalog_node_id = Some(node_id.clone());
        view.node_model_provider_names.insert(
            node_id,
            std::collections::BTreeMap::from([
                (claude_init, "Anthropic".to_owned()),
                (gpt_init, "OpenAI".to_owned()),
            ]),
        );
        view.active_run_id = None;
        view.active_run = None;
    });

    let session_id = view.read_with(cx, |view, _| view.active_session.id);

    // 1. Receiving AgentSessionIntendedModelChanged adopts `gpt` into the composer picker.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.consume_event(&ServerEvent::AgentSessionIntendedModelChanged {
                session_id,
                model: Some(gpt.as_str().to_owned()),
                thinking: Some(ThinkingLevel::High),
            });
            cx.notify();
        });
        window.render_frame(cx);

        view.read_with(cx, |view, _| {
            assert_eq!(view.model, gpt);
            assert_eq!(view.composer_thinking, Some(ThinkingLevel::High));
            assert_eq!(
                view.active_session.intended_model.as_deref(),
                Some(gpt.as_str())
            );
            assert_eq!(
                view.active_session.intended_thinking,
                Some(ThinkingLevel::High)
            );
        });

        // Sending from the composer while the picker still matches intended_model omits
        // model and thinking so the server consumes (and clears) the stored proposal.
        view.update(cx, |view, cx| {
            view.send_composer_text("Run with intended".to_owned(), cx);
        });
    })
    .unwrap();

    let start_intended = recv_start_job(&requests);
    match &start_intended.request.request {
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: req_session,
            model,
            thinking,
            ..
        }) => {
            assert_eq!(*req_session, session_id);
            assert_eq!(*model, None);
            assert_eq!(*thinking, None);
        }
        other => panic!("expected StartSessionAgentRun, got {other:?}"),
    }

    // Complete the run start and verify the UI clears its cached intended_model/thinking.
    let now = Timestamp::now();
    start_intended
        .reply
        .send(ResponseEnvelope::success(
            start_intended.request.request_id,
            ServerResponse::Run(RunResponse::AgentRunStarted(AgentRunSnapshot {
                id: RunId::new(),
                session_id,
                attempt_id: RunAttemptId::new(),
                control_revision: 0,
                state: AgentRunState::Executing,
                task: "Run with intended".to_owned(),
                jev: None,
                model: gpt.clone(),
                thinking: Some(ThinkingLevel::High),
                started_at: now,
                updated_at: now,
                completed_at: None,
                summary: None,
                evidence: Vec::new(),
                approval_policy: None,
            })),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.active_session.intended_model, None);
            assert_eq!(view.active_session.intended_thinking, None);
            assert_eq!(view.model, gpt);
        });

        // 2. Return to idle, receive another intended model (`gpt`, thinking: Medium),
        //    then change the composer model picker to `claude`: starting must send
        //    explicit `Some(claude)` along with the composer thinking picker's value.
        view.update(cx, |view, cx| {
            view.active_run_id = None;
            view.active_run = None;
            view.run_state = None;
            view.consume_event(&ServerEvent::AgentSessionIntendedModelChanged {
                session_id,
                model: Some(gpt.as_str().to_owned()),
                thinking: Some(ThinkingLevel::Medium),
            });
            assert_eq!(view.model, gpt);
            assert_eq!(view.composer_thinking, Some(ThinkingLevel::Medium));
            view.select_model(claude.clone(), cx);
            assert_eq!(view.model, claude);
            view.send_composer_text("Override with claude".to_owned(), cx);
        });
    })
    .unwrap();

    let start_explicit = recv_start_job(&requests);
    match &start_explicit.request.request {
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: req_session,
            model,
            thinking,
            ..
        }) => {
            assert_eq!(*req_session, session_id);
            assert_eq!(model.as_ref(), Some(&claude));
            assert_eq!(*thinking, Some(ThinkingLevel::Medium));
        }
        other => panic!("expected StartSessionAgentRun, got {other:?}"),
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn model_pref_preferred_select_flags_duplicate_fallback_immediately_on_both_surfaces(
    cx: &mut TestAppContext,
) {
    use crate::backend_host::BackendWorker;
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{SupervisorAllowlistCatalog, SupervisorPolicy};

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let claude = ModelId::for_provider(
        &ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );
    let gpt = ModelId::for_provider(&ProviderId::new("openai"), &ModelId::new("gpt-5"));
    let claude_init = claude.clone();
    let gpt_init = gpt.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.models = vec![claude_init.clone(), gpt_init.clone()];
        let node_id = view.default_backend_node_id.clone();
        view.node_model_provider_names.insert(
            node_id,
            std::collections::BTreeMap::from([
                (claude_init, "Anthropic".to_owned()),
                (gpt_init, "OpenAI".to_owned()),
            ]),
        );
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
        );
    });

    for surface in [
        SupervisorSettingsSurface::BotMode,
        SupervisorSettingsSurface::Settings,
    ] {
        let claude = claude.clone();
        let gpt = gpt.clone();
        let (kind_input, preferred_select, gpt_label, claude_label) = cx
            .update_window(handle.into(), |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.supervisor.model_pref_error = None;
                    match surface {
                        SupervisorSettingsSurface::BotMode => {
                            view.bot_mode = true;
                            view.close_covering_surface();
                        }
                        SupervisorSettingsSurface::Settings => {
                            view.bot_mode = false;
                            view.show_surface(CoveringSurface::Settings(
                                SettingsSection::Supervisor,
                            ));
                        }
                    }
                    cx.notify();
                });
                window.render_frame(cx);
                view.update(cx, |view, cx| match surface {
                    SupervisorSettingsSurface::BotMode => {
                        view.bot_mode_scroll_handle
                            .set_offset(gpui_kit::point(px(0.), px(-760.)));
                        cx.notify();
                    }
                    SupervisorSettingsSurface::Settings => {
                        view.settings_scroll_handle
                            .set_offset(gpui_kit::point(px(0.), px(-650.)));
                        cx.notify();
                    }
                });
                window.render_frame(cx);
                window.render_frame(cx);

                let (kind_input, preferred_select, gpt_label, claude_label) =
                    view.read_with(cx, |view, _| {
                        let inputs = view.supervisor_inputs(surface);
                        let gpt_label = inputs
                            .model_pref_model_choices
                            .iter()
                            .find_map(|(label, id)| (*id == gpt).then(|| label.clone()))
                            .expect("gpt choice label");
                        let claude_label = inputs
                            .model_pref_model_choices
                            .iter()
                            .find_map(|(label, id)| (*id == claude).then(|| label.clone()))
                            .expect("claude choice label");
                        (
                            inputs.model_pref_kind.clone().expect("kind input"),
                            inputs
                                .model_pref_model_select
                                .clone()
                                .expect("preferred model select"),
                            gpt_label,
                            claude_label,
                        )
                    });

                // Stage `gpt` as a fallback while preferred is `claude`.
                kind_input.update(cx, |state, cx| {
                    state.set_value("review", window, cx);
                });
                view.update(cx, |view, cx| {
                    let inputs = view.supervisor_inputs_mut(surface);
                    inputs.model_pref_selected_model = Some(claude.clone());
                    inputs.model_pref_fallbacks.clear();
                    inputs.model_pref_selected_fallback = Some(gpt.clone());
                    view.add_supervisor_model_pref_fallback(surface, cx);
                });
                window.render_frame(cx);
                assert_eq!(
                    view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone()),
                    None
                );
                (kind_input, preferred_select, gpt_label, claude_label)
            })
            .unwrap();
        let _ = kind_input;

        // Change preferred-model dropdown to `gpt` (matching staged fallback) WITHOUT clicking Save.
        preferred_select.update(cx, |_, cx| {
            cx.emit(SelectEvent::Confirm(Some(gpt_label.clone())));
        });
        cx.run_until_parked();

        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                    .is_some_and(|e| e.contains("duplicates the preferred model")),
                "expected immediate duplicate-preferred error on select for {surface:?}"
            );

            // Clicking Save anyway must still reject fail-closed without sending a request.
            view.update(cx, |view, cx| {
                view.save_supervisor_model_preference(surface, cx);
            });
            window.render_frame(cx);
            assert!(
                view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                    .is_some_and(|e| e.contains("duplicates the preferred model"))
            );
        })
        .unwrap();

        // Changing preferred back to `claude` clears the error.
        preferred_select.update(cx, |_, cx| {
            cx.emit(SelectEvent::Confirm(Some(claude_label)));
        });
        cx.run_until_parked();

        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone()),
                None
            );

            // Also flag when preferred matches the pending (unstaged) fallback picker selection.
            view.update(cx, |view, cx| {
                let inputs = view.supervisor_inputs_mut(surface);
                inputs.model_pref_fallbacks.clear();
                inputs.model_pref_selected_fallback = Some(gpt.clone());
                cx.notify();
            });
        })
        .unwrap();

        preferred_select.update(cx, |_, cx| {
            cx.emit(SelectEvent::Confirm(Some(gpt_label)));
        });
        cx.run_until_parked();

        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                view.read_with(cx, |view, _| view.supervisor.model_pref_error.clone())
                    .is_some_and(|e| e.contains("duplicates the preferred model")),
                "expected immediate duplicate-preferred error against pending fallback for {surface:?}"
            );
        })
        .unwrap();
    }

    // Drain any background non-SetModelPreference requests and verify NO SetModelPreference was sent.
    while let Ok(job) = requests.try_recv() {
        assert!(
            !matches!(
                job.request.request,
                ClientRequest::Supervisor(SupervisorRequest::SetModelPreference { .. })
            ),
            "duplicate preferred/fallback must never submit SetModelPreference"
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn composer_thinking_picker_cycles_adopts_and_overrides_intended_model(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{RunRequest, ServerEvent, ThinkingLevel};

    fn recv_start_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected StartSessionAgentRun request");
            if matches!(
                job.request.request,
                ClientRequest::Run(RunRequest::StartSessionAgentRun { .. })
            ) {
                return job;
            }
        }
        panic!("did not receive a StartSessionAgentRun request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let claude = ModelId::for_provider(
        &ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );
    let gpt = ModelId::for_provider(&ProviderId::new("openai"), &ModelId::new("gpt-5"));
    let claude_init = claude.clone();
    let gpt_init = gpt.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.demo_workspace = false;
        view.backend = backend.clone();
        view.node_backends.clear();
        let node_id = view.default_backend_node_id.clone();
        view.node_backends.insert(node_id.clone(), backend);
        view.session_node_ids
            .insert(view.active_session.id, node_id.clone());
        let catalog = vec![claude_init.clone(), gpt_init.clone()];
        view.models = catalog.clone();
        view.model = claude_init.clone();
        view.node_model_catalogs.insert(node_id.clone(), catalog);
        view.model_catalog_node_id = Some(node_id.clone());
        view.node_model_provider_names.insert(
            node_id,
            std::collections::BTreeMap::from([
                (claude_init, "Anthropic".to_owned()),
                (gpt_init, "OpenAI".to_owned()),
            ]),
        );
        view.active_run_id = None;
        view.active_run = None;
    });

    let session_id = view.read_with(cx, |view, _| view.active_session.id);

    // (a) Picker is visible in the composer and cycles through all levels back to None,
    // without starting a run.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("composer-thinking").visible());
        assert_eq!(view.read_with(cx, |view, _| view.composer_thinking), None);

        let expected_cycle = [
            Some(ThinkingLevel::Off),
            Some(ThinkingLevel::Low),
            Some(ThinkingLevel::Medium),
            Some(ThinkingLevel::High),
            Some(ThinkingLevel::Max),
            None,
        ];
        for expected in expected_cycle {
            window.click("composer-thinking", cx);
            window.render_frame(cx);
            assert_eq!(
                view.read_with(cx, |view, _| view.composer_thinking),
                expected
            );
        }
    })
    .unwrap();

    // Cycling the picker must never start a run.
    while let Ok(job) = requests.try_recv() {
        assert!(
            !matches!(
                job.request.request,
                ClientRequest::Run(RunRequest::StartSessionAgentRun { .. })
            ),
            "cycling composer thinking must not start a run"
        );
    }

    // (b) Intended-model adopt fills both model and thinking pickers, and (c) sending
    // while both match omits model and thinking.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.consume_event(&ServerEvent::AgentSessionIntendedModelChanged {
                session_id,
                model: Some(gpt.as_str().to_owned()),
                thinking: Some(ThinkingLevel::High),
            });
            cx.notify();
        });
        window.render_frame(cx);

        view.read_with(cx, |view, _| {
            assert_eq!(view.model, gpt);
            assert_eq!(view.composer_thinking, Some(ThinkingLevel::High));
            assert!(view.should_use_session_intended_model());
        });

        view.update(cx, |view, cx| {
            view.send_composer_text("Match both".to_owned(), cx);
        });
    })
    .unwrap();

    let matched = recv_start_job(&requests);
    match &matched.request.request {
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            model, thinking, ..
        }) => {
            assert_eq!(*model, None);
            assert_eq!(*thinking, None);
        }
        other => panic!("expected StartSessionAgentRun, got {other:?}"),
    }

    // (d) Changing ONLY the thinking picker (keeping model == intended_model) causes
    // explicit model + thinking to be sent so explicit wins.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.sending_message = false;
            view.set_composer_thinking(Some(ThinkingLevel::Low), cx);
        });
        window.render_frame(cx);

        view.read_with(cx, |view, _| {
            assert_eq!(view.model, gpt);
            assert_eq!(view.composer_thinking, Some(ThinkingLevel::Low));
            assert!(!view.should_use_session_intended_model());
        });

        view.update(cx, |view, cx| {
            view.send_composer_text("Override thinking only".to_owned(), cx);
        });
    })
    .unwrap();

    let override_thinking = recv_start_job(&requests);
    match &override_thinking.request.request {
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            model, thinking, ..
        }) => {
            assert_eq!(model.as_ref(), Some(&gpt));
            assert_eq!(*thinking, Some(ThinkingLevel::Low));
        }
        other => panic!("expected StartSessionAgentRun, got {other:?}"),
    }

    // Absent intended_thinking matches composer_thinking == None (still omits both).
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.sending_message = false;
            view.consume_event(&ServerEvent::AgentSessionIntendedModelChanged {
                session_id,
                model: Some(gpt.as_str().to_owned()),
                thinking: None,
            });
            assert_eq!(view.composer_thinking, None);
            assert!(view.should_use_session_intended_model());
            view.send_composer_text("Match absent thinking".to_owned(), cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    let matched_none = recv_start_job(&requests);
    match &matched_none.request.request {
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            model, thinking, ..
        }) => {
            assert_eq!(*model, None);
            assert_eq!(*thinking, None);
        }
        other => panic!("expected StartSessionAgentRun, got {other:?}"),
    }

    // Also verify idle snapshot activation adopts intended_thinking into composer_thinking.
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, _| {
            let mut snapshot = view.active_session.clone();
            snapshot.id = AgentSessionId::new();
            snapshot.intended_model = Some(gpt.as_str().to_owned());
            snapshot.intended_thinking = Some(ThinkingLevel::Max);
            view.activate_session(snapshot);
            assert_eq!(view.model, gpt);
            assert_eq!(view.composer_thinking, Some(ThinkingLevel::Max));
        });
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn proposal_resolved_eagerly_adopts_propose_model_for_active_session_only(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_core::{RunAttemptId, RunId};
    use loom_model::{AgentRunSnapshot, AgentRunState, ModelId, ProviderId};
    use loom_protocol::{SupervisorProposalResolutionOutcome, ThinkingLevel};

    fn recv_resolve_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected ResolveProposal request");
            if matches!(
                job.request.request,
                ClientRequest::Supervisor(SupervisorRequest::ResolveProposal { .. })
            ) {
                return job;
            }
        }
        panic!("did not receive a ResolveProposal request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let claude = ModelId::for_provider(
        &ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );
    let gpt = ModelId::for_provider(&ProviderId::new("openai"), &ModelId::new("gpt-5"));
    let claude_init = claude.clone();
    let gpt_init = gpt.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.demo_workspace = false;
        view.backend = backend.clone();
        view.node_backends.clear();
        let node_id = view.default_backend_node_id.clone();
        view.node_backends.insert(node_id.clone(), backend);
        view.session_node_ids
            .insert(view.active_session.id, node_id.clone());
        let catalog = vec![claude_init.clone(), gpt_init.clone()];
        view.models = catalog.clone();
        view.model = claude_init.clone();
        view.node_model_catalogs.insert(node_id.clone(), catalog);
        view.model_catalog_node_id = Some(node_id.clone());
        view.node_model_provider_names.insert(
            node_id,
            std::collections::BTreeMap::from([
                (claude_init, "Anthropic".to_owned()),
                (gpt_init, "OpenAI".to_owned()),
            ]),
        );
        view.active_run_id = None;
        view.active_run = None;
    });

    let (workspace_id, active_session_id, other_session_id) = view.read_with(cx, |view, _| {
        (
            view.active_session.workspace_id,
            view.active_session.id,
            view.sessions[1].id,
        )
    });

    let make_proposal =
        |target_session: AgentSessionId,
         model: &ModelId,
         thinking: Option<ThinkingLevel>,
         status: SupervisorProposalStatus,
         outcome: Option<SupervisorProposalResolutionOutcome>| {
            let now = Timestamp::now();
            SupervisorProposalRecord {
                id: SupervisorProposalId::new(),
                decision_id: SupervisorDecisionId::new(),
                scope: SupervisorScope::Workspace(workspace_id),
                workspace_id,
                session_id: Some(target_session),
                action: SupervisorAction::ProposeModel {
                    session_id: target_session,
                    kind: "default".to_owned(),
                    model_id: model.as_str().to_owned(),
                    thinking,
                    reason: "Apply default model preference".to_owned(),
                },
                status,
                created_at: now,
                resolved_at: (status != SupervisorProposalStatus::Pending).then_some(now),
                resolution_outcome: outcome,
            }
        };

    // 1. Accepting an idle-session ProposeModel (RecordedNoActiveRun) immediately adopts
    //    both model and thinking into the active composer without any injected
    //    AgentSessionIntendedModelChanged event.
    let idle_proposal = make_proposal(
        active_session_id,
        &gpt,
        Some(ThinkingLevel::High),
        SupervisorProposalStatus::Accepted,
        Some(SupervisorProposalResolutionOutcome::RecordedNoActiveRun {
            model_id: gpt.as_str().to_owned(),
            detail: "Stored next-run model.".to_owned(),
        }),
    );
    let idle_proposal_id = idle_proposal.id;
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, cx| {
            view.resolve_supervisor_proposal(idle_proposal_id, true, cx);
        });
    })
    .unwrap();
    let job = recv_resolve_job(&requests);
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                proposal: Box::new(idle_proposal),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.model, gpt);
        assert_eq!(view.composer_thinking, Some(ThinkingLevel::High));
        assert_eq!(
            view.active_session.intended_model.as_deref(),
            Some(gpt.as_str())
        );
        assert_eq!(
            view.active_session.intended_thinking,
            Some(ThinkingLevel::High)
        );
    });

    // 2. Rejecting a ProposeModel must NOT change the active composer.
    let rejected_proposal = make_proposal(
        active_session_id,
        &claude,
        Some(ThinkingLevel::Low),
        SupervisorProposalStatus::Rejected,
        Some(SupervisorProposalResolutionOutcome::Rejected),
    );
    let rejected_id = rejected_proposal.id;
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, cx| {
            view.resolve_supervisor_proposal(rejected_id, false, cx);
        });
    })
    .unwrap();
    let job = recv_resolve_job(&requests);
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                proposal: Box::new(rejected_proposal),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.model, gpt);
        assert_eq!(view.composer_thinking, Some(ThinkingLevel::High));
    });

    // 3. Accepting a ProposeModel for a DIFFERENT session must NOT change the active composer.
    let other_session_proposal = make_proposal(
        other_session_id,
        &claude,
        Some(ThinkingLevel::Low),
        SupervisorProposalStatus::Accepted,
        Some(SupervisorProposalResolutionOutcome::RecordedNoActiveRun {
            model_id: claude.as_str().to_owned(),
            detail: "Stored for other session.".to_owned(),
        }),
    );
    let other_id = other_session_proposal.id;
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, cx| {
            view.resolve_supervisor_proposal(other_id, true, cx);
        });
    })
    .unwrap();
    let job = recv_resolve_job(&requests);
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                proposal: Box::new(other_session_proposal),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.model, gpt);
        assert_eq!(view.composer_thinking, Some(ThinkingLevel::High));
        assert_eq!(view.session_models.get(&other_session_id), Some(&claude));
        assert_eq!(
            view.session_thinking.get(&other_session_id),
            Some(&Some(ThinkingLevel::Low))
        );
    });

    // 4. Accepting a ProposeModel with Applied outcome on an active run immediately
    //    updates the active composer model, composer thinking, and active run snapshot.
    let active_run_id = RunId::new();
    let now = Timestamp::now();
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, _| {
            view.active_run_id = Some(active_run_id);
            view.active_run = Some(AgentRunSnapshot {
                id: active_run_id,
                session_id: active_session_id,
                attempt_id: RunAttemptId::new(),
                control_revision: 0,
                state: AgentRunState::Executing,
                task: "active run".to_owned(),
                jev: None,
                model: gpt.clone(),
                thinking: Some(ThinkingLevel::High),
                started_at: now,
                updated_at: now,
                completed_at: None,
                summary: None,
                evidence: Vec::new(),
                approval_policy: None,
            });
        });
    })
    .unwrap();

    let applied_proposal = make_proposal(
        active_session_id,
        &claude,
        Some(ThinkingLevel::Max),
        SupervisorProposalStatus::Accepted,
        Some(SupervisorProposalResolutionOutcome::Applied {
            run_id: Some(active_run_id),
            model_id: Some(claude.as_str().to_owned()),
            detail: "Switched active run.".to_owned(),
        }),
    );
    let applied_id = applied_proposal.id;
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, cx| {
            view.resolve_supervisor_proposal(applied_id, true, cx);
        });
    })
    .unwrap();
    let job = recv_resolve_job(&requests);
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                proposal: Box::new(applied_proposal),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.model, claude);
        assert_eq!(view.composer_thinking, Some(ThinkingLevel::Max));
        let run = view.active_run.as_ref().expect("active run remains");
        assert_eq!(run.model, claude);
        assert_eq!(run.thinking, Some(ThinkingLevel::Max));
    });
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn preset_library_lists_builtin_without_delete_and_editor_saves_preset(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_protocol::{
        ENGINEERING_LEAD_PRESET_ID, SupervisorAllowlistCatalog, default_engineering_lead_preset,
    };

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let builtin = default_engineering_lead_preset(Timestamp::now());
    let builtin_for_setup = builtin.clone();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
        );
        view.supervisor.apply_presets(vec![builtin_for_setup]);
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let presets_region = window.find("bot-mode-presets");
        assert!(presets_region.visible());
        assert_eq!(presets_region.role(), Some(Role::Region));
        let builtin_row = window.find("bot-mode-preset-row-0");
        assert!(builtin_row.visible());
        assert_eq!(builtin_row.label(), Some("Engineering lead"));
        assert!(
            window.try_find("bot-mode-preset-delete-0").is_none(),
            "built-in preset must not expose a delete control"
        );

        window.click("bot-mode-preset-edit-0", cx);
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(window.find("bot-mode-preset-editor").visible());

        let (name_input, instr_input) = view.read_with(cx, |view, _| {
            (
                view.bot_mode_policy_inputs
                    .preset_name
                    .clone()
                    .expect("preset name input"),
                view.bot_mode_policy_inputs
                    .preset_instructions
                    .clone()
                    .expect("preset instructions textarea"),
            )
        });
        name_input.update(cx, |state, cx| {
            state.set_value("Principal lead", window, cx);
        });
        instr_input.update(cx, |state, cx| {
            state.set_value("Edited UI instructions", window, cx);
        });
        window.click("bot-mode-preset-editor-afk", cx);
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.click("bot-mode-preset-editor-save", cx);
    })
    .unwrap();

    let save_job = recv_supervisor_job(&requests);
    let mut updated_preset = builtin;
    match &save_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::SavePreset {
            preset_id,
            expected_version,
            name,
            bundle,
        }) => {
            assert_eq!(*preset_id, Some(ENGINEERING_LEAD_PRESET_ID));
            assert_eq!(*expected_version, 1);
            assert_eq!(name, "Principal lead");
            assert_eq!(bundle.instructions, "Edited UI instructions");
            assert!(bundle.afk.enabled);
            updated_preset.name = name.clone();
            updated_preset.version = 2;
            updated_preset.bundle = (**bundle).clone();
        }
        other => panic!("expected SavePreset, got {other:?}"),
    }
    save_job
        .reply
        .send(ResponseEnvelope::success(
            save_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Preset {
                preset: Box::new(updated_preset),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.preset_editor.is_none());
        assert_eq!(
            window.find("bot-mode-preset-row-0").label(),
            Some("Principal lead")
        );
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn apply_preset_shows_provenance_override_reset_and_detach_on_both_surfaces(
    cx: &mut TestAppContext,
) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_protocol::{
        ENGINEERING_LEAD_PRESET_ID, FieldProvenance, SupervisorAllowlistCatalog,
        SupervisorPolicyField, SupervisorPolicyMeta, SupervisorPolicyOverrides,
        SupervisorPolicyProvenance, default_engineering_lead_preset,
    };

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let builtin = default_engineering_lead_preset(Timestamp::now());
    let builtin_for_setup = builtin.clone();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
        );
        view.supervisor.apply_presets(vec![builtin_for_setup]);
    });
    let scope = view.read_with(cx, |view, _| view.active_supervisor_scope());

    // 1. Apply preset from BotMode.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("bot-mode-preset-apply-0", cx);
    })
    .unwrap();

    let apply_job = recv_supervisor_job(&requests);
    assert!(matches!(
        &apply_job.request.request,
        ClientRequest::Supervisor(SupervisorRequest::ApplyPreset {
            preset_id,
            expected_version: 1,
            ..
        }) if *preset_id == ENGINEERING_LEAD_PRESET_ID
    ));

    let mut applied_policy = builtin.bundle.clone();
    applied_policy.afk.deny_after_secs = 22;
    let mut linked_meta = SupervisorPolicyMeta {
        applied_preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
        applied_preset_name: Some("Engineering lead".to_owned()),
        applied_preset_version: Some(1),
        overrides: SupervisorPolicyOverrides::default(),
        provenance: SupervisorPolicyProvenance {
            instructions: FieldProvenance::Preset,
            afk: loom_protocol::AfkPolicyProvenance {
                enabled: FieldProvenance::Preset,
                read_only_auto_approve: FieldProvenance::Preset,
                question_strategy: FieldProvenance::Preset,
                deny_after_secs: FieldProvenance::Override,
                carry_on_message: FieldProvenance::Preset,
                extra_read_only_tools: FieldProvenance::Preset,
                extra_read_only_commands: FieldProvenance::Preset,
            },
            hung_watch: loom_protocol::HungWatchPolicyProvenance {
                enabled: FieldProvenance::Preset,
                threshold_secs: FieldProvenance::Preset,
            },
            usage_guard: loom_protocol::UsageGuardPolicyProvenance {
                enabled: FieldProvenance::Preset,
                warn_at_pct: FieldProvenance::Preset,
            },
            model_preferences: Default::default(),
        },
    };
    linked_meta.overrides.afk.deny_after_secs = Some(22);

    apply_job
        .reply
        .send(ResponseEnvelope::success(
            apply_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 2,
                stored: true,
                policy: applied_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::new(linked_meta.clone()),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // 2. Verify BotMode provenance badges and click Reset on deny_after_secs.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(0.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        assert!(window.find("bot-mode-applied-preset-pill").visible());
        assert!(window.find("bot-mode-preset-detach").visible());
        assert_eq!(
            window.find("bot-mode-provenance-afk-enabled").label(),
            Some("Preset")
        );
        assert_eq!(
            window.find("bot-mode-provenance-deny-after").label(),
            Some("Override")
        );
        assert!(window.find("bot-mode-reset-deny-after").visible());

        window.click("bot-mode-reset-deny-after", cx);
    })
    .unwrap();

    let reset_job = recv_supervisor_job(&requests);
    assert!(matches!(
        &reset_job.request.request,
        ClientRequest::Supervisor(SupervisorRequest::ClearOverride {
            field: SupervisorPolicyField::AfkDenyAfterSecs,
            expected_version: 2,
            ..
        })
    ));
    applied_policy.afk.deny_after_secs = 300;
    linked_meta.provenance.afk.deny_after_secs = FieldProvenance::Preset;
    linked_meta.provenance.instructions = FieldProvenance::Override;
    linked_meta.overrides.afk.deny_after_secs = None;
    linked_meta.overrides.instructions = Some("Local instructions".to_owned());
    applied_policy.instructions = "Local instructions".to_owned();
    reset_job
        .reply
        .send(ResponseEnvelope::success(
            reset_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 3,
                stored: true,
                policy: applied_policy.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::new(linked_meta.clone()),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // 3. Open Settings -> Supervisor and verify provenance badges, Reset, and Detach there too.
    cx.update_window(handle.into(), |_, window, cx| {
        assert!(window.try_find("bot-mode-reset-deny-after").is_none());

        view.update(cx, |view, cx| {
            view.bot_mode = false;
            view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-applied-preset-pill")
                .visible()
        );
        assert_eq!(
            window
                .within("settings-dialog")
                .find("supervisor-provenance-afk-enabled")
                .label(),
            Some("Preset")
        );

        view.update(cx, |view, cx| {
            view.settings_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert_eq!(
            window
                .within("settings-dialog")
                .find("supervisor-provenance-instructions")
                .label(),
            Some("Override")
        );
        assert!(
            window
                .within("settings-dialog")
                .find("supervisor-reset-instructions")
                .visible()
        );

        view.update(cx, |view, cx| {
            view.settings_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(0.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        window
            .within("settings-dialog")
            .click("supervisor-preset-detach", cx);
    })
    .unwrap();

    let detach_job = recv_supervisor_job(&requests);
    assert!(matches!(
        &detach_job.request.request,
        ClientRequest::Supervisor(SupervisorRequest::DetachPreset {
            expected_version: 3,
            ..
        })
    ));
    detach_job
        .reply
        .send(ResponseEnvelope::success(
            detach_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 4,
                stored: true,
                policy: applied_policy,
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::default(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .within("settings-dialog")
                .try_find("supervisor-applied-preset-pill")
                .is_none()
        );
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn live_workspace_event_refreshes_open_preset_and_effective_policy(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_protocol::{
        ENGINEERING_LEAD_PRESET_ID, SupervisorAllowlistCatalog, SupervisorPolicyMeta,
        WorkspaceEvent,
    };

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = false;
        view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy_with_meta(
            SupervisorScope::Workspace(ws),
            2,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
            SupervisorPolicyMeta {
                applied_preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
                applied_preset_name: Some("Engineering lead".to_owned()),
                applied_preset_version: Some(1),
                ..Default::default()
            },
        );
    });

    while requests.try_recv().is_ok() {}

    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, cx| {
            assert!(view.supervisor_surface_visible());
            assert!(view.handle_supervisor_workspace_event(
                &WorkspaceEvent::SupervisorPresetChanged {
                    preset_id: ENGINEERING_LEAD_PRESET_ID,
                    version: 2,
                    deleted: false,
                },
                cx,
            ));
        });
    })
    .unwrap();

    let mut saw_list_presets = false;
    let mut saw_get_policy = false;
    for _ in 0..8 {
        let Ok(Job { request, .. }) = requests.recv_timeout(std::time::Duration::from_millis(200))
        else {
            break;
        };
        match request.request {
            ClientRequest::Supervisor(SupervisorRequest::ListPresets) => {
                saw_list_presets = true;
            }
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy { .. }) => {
                saw_get_policy = true;
            }
            _ => {}
        }
    }
    assert!(saw_list_presets);
    assert!(saw_get_policy);
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn bot_mode_composer_sends_chat_and_renders_model_and_fallback_replies(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_protocol::SupervisorAllowlistCatalog;

    fn recv_chat_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(
                job.request.request,
                ClientRequest::Supervisor(SupervisorRequest::Chat { .. })
            ) {
                return job;
            }
        }
        panic!("did not receive a SupervisorRequest::Chat");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy(
            SupervisorScope::Workspace(ws),
            1,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
        );
    });
    let scope = view.read_with(cx, |view, _| view.active_supervisor_scope());

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        assert!(window.find("bot-mode-composer").visible());
        let chat_input = view
            .read(cx)
            .bot_mode_policy_inputs
            .bot_chat_input
            .clone()
            .expect("bot chat input");
        chat_input.update(cx, |state, cx| {
            state.set_value("What is the blocker?", window, cx);
        });
        window.click("bot-mode-composer-send", cx);
    })
    .unwrap();

    let first_chat = recv_chat_job(&requests);
    match &first_chat.request.request {
        ClientRequest::Supervisor(SupervisorRequest::Chat { message, .. }) => {
            assert_eq!(message, "What is the blocker?");
        }
        other => panic!("expected Chat, got {other:?}"),
    }
    first_chat
        .reply
        .send(ResponseEnvelope::success(
            first_chat.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ChatReply {
                scope,
                reply: "Tests are passing.".to_owned(),
                model_id: Some("scripted/supervisor".to_owned()),
                used_fallback: false,
                fallback_reason: None,
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        let reply0 = window.find("bot-mode-composer-reply-0");
        assert!(reply0.visible());
        assert!(
            reply0
                .label()
                .is_some_and(|text| text.contains("Tests are passing."))
        );

        let chat_input = view
            .read(cx)
            .bot_mode_policy_inputs
            .bot_chat_input
            .clone()
            .expect("bot chat input");
        chat_input.update(cx, |state, cx| {
            state.set_value("Fallback test?", window, cx);
        });
        window.click("bot-mode-composer-send", cx);
    })
    .unwrap();

    let second_chat = recv_chat_job(&requests);
    second_chat
        .reply
        .send(ResponseEnvelope::success(
            second_chat.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::ChatReply {
                scope,
                reply: "Rules-only status: AFK=false.".to_owned(),
                model_id: None,
                used_fallback: true,
                fallback_reason: Some("no live models".to_owned()),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        let reply1 = window.find("bot-mode-composer-reply-1");
        assert!(reply1.visible());
        assert!(
            reply1
                .label()
                .is_some_and(|text| text.contains("Rules-only status: AFK=false."))
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn presets_and_composer_do_not_overflow_phone_or_desktop_viewports(cx: &mut TestAppContext) {
    use loom_protocol::{
        ENGINEERING_LEAD_PRESET_ID, FieldProvenance, SupervisorAllowlistCatalog,
        SupervisorPolicyMeta, default_engineering_lead_preset,
    };

    cx.update(gpui_kit::init);
    for (width, height) in [(px(1280.), px(900.)), (px(390.), px(844.))] {
        let rendered = Rc::new(RefCell::new(None));
        let rendered_for_window = rendered.clone();
        let builtin = default_engineering_lead_preset(Timestamp::now());
        let handle = cx.open_window(size(width, height), move |window, cx| {
            let view = cx.new(|cx| {
                let mut view = LoomView::new_for_test(cx.focus_handle());
                view.bot_mode = true;
                let ws = view.active_session.workspace_id;
                let mut meta = SupervisorPolicyMeta {
                    applied_preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
                    applied_preset_name: Some("Engineering lead".to_owned()),
                    applied_preset_version: Some(1),
                    ..Default::default()
                };
                meta.provenance.instructions = FieldProvenance::Override;
                view.supervisor.apply_policy_with_meta(
                    SupervisorScope::Workspace(ws),
                    2,
                    true,
                    builtin.bundle.clone(),
                    SupervisorAllowlistCatalog::current(),
                    meta,
                );
                view.supervisor.apply_presets(vec![builtin.clone()]);
                view.supervisor.preset_editor = Some(crate::state::SupervisorPresetEditorDraft {
                    preset_id: Some(builtin.id),
                    expected_version: builtin.version,
                    builtin: true,
                    name: builtin.name,
                    bundle: builtin.bundle,
                });
                view.supervisor
                    .chat_messages
                    .push(crate::state::SupervisorChatEntry {
                        user: "Status?".to_owned(),
                        reply: "Everything looks clean and bounded.".to_owned(),
                        model_id: None,
                        used_fallback: true,
                        fallback_reason: Some("test".to_owned()),
                    });
                view
            });
            *rendered_for_window.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = rendered.borrow_mut().take().unwrap();

        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |view, cx| {
                view.bot_mode_scroll_handle.scroll_to_bottom();
                cx.notify();
            });
            window.render_frame(cx);
            window.render_frame(cx);
            let viewport = window.viewport_size();
            for id in [
                "bot-mode-presets",
                "bot-mode-preset-editor",
                "bot-mode-composer",
                "bot-mode-composer-input",
                "bot-mode-composer-send",
            ] {
                let el = window.find(id);
                assert!(
                    el.visible(),
                    "{id} should be visible at {width:?}x{height:?}"
                );
                assert!(
                    el.bounds().left() >= px(0.),
                    "{id} left clipped at {width:?}: {:?}",
                    el.bounds()
                );
                assert!(
                    el.bounds().right() <= viewport.width,
                    "{id} overflowed right edge at {width:?}: {:?} > {:?}",
                    el.bounds(),
                    viewport.width
                );
            }
        })
        .unwrap();
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn removed_preset_model_preference_stays_visible_with_reset_in_bot_mode_and_settings(
    cx: &mut TestAppContext,
) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_protocol::{
        ModelPreference, ModelPreferenceOverride, SupervisorAllowlistCatalog,
        SupervisorPolicyField, SupervisorPolicyMeta, SupervisorPolicyOverrides, SupervisorPreset,
        effective_policy, provenance,
    };

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let mut bundle = SupervisorPolicy::default();
    bundle
        .set_model_preference(
            "build",
            ModelPreference {
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    bundle
        .set_model_preference(
            "review",
            ModelPreference {
                model: "anthropic/claude-sonnet-4".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    let now = Timestamp::now();
    let preset = SupervisorPreset {
        id: loom_core::SupervisorPresetId::new(),
        name: "ModelPreset".to_owned(),
        builtin: false,
        version: 1,
        bundle: bundle.clone(),
        created_at: now,
        updated_at: now,
    };
    let mut overrides = SupervisorPolicyOverrides::default();
    overrides
        .model_preferences
        .insert("build".to_owned(), ModelPreferenceOverride::Remove);
    let effective_removed = effective_policy(&bundle, &overrides).unwrap();
    let prov_removed = provenance(true, &effective_removed, &overrides);
    let meta_removed = SupervisorPolicyMeta {
        applied_preset_id: Some(preset.id),
        applied_preset_name: Some(preset.name.clone()),
        applied_preset_version: Some(preset.version),
        overrides: overrides.clone(),
        provenance: prov_removed,
    };

    let preset_for_setup = preset.clone();
    let effective_for_setup = effective_removed.clone();
    let meta_for_setup = meta_removed.clone();
    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_presets(vec![preset_for_setup]);
        view.supervisor.apply_policy_with_meta(
            SupervisorScope::Workspace(ws),
            2,
            true,
            effective_for_setup,
            SupervisorAllowlistCatalog::current(),
            meta_for_setup,
        );
    });
    let scope = view.read_with(cx, |view, _| view.active_supervisor_scope());

    // 1. BotMode shows removed preset kind ("build") with Override badge + Reset,
    //    active preset kind ("review") with Preset badge, and section-header Reset.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-760.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let list = window.find("bot-mode-model-prefs-list");
        assert!(
            list.value()
                .is_some_and(|v| v.contains("build=(removed)") && v.contains("review=")),
            "unexpected model-prefs-list value: {:?}",
            list.value()
        );
        let removed_row = window.find("bot-mode-model-pref-item-0");
        assert!(removed_row.visible());
        assert!(
            removed_row
                .label()
                .is_some_and(|l| l.contains("build") && l.contains("Removed")),
            "unexpected removed row label: {:?}",
            removed_row.label()
        );
        assert!(window.try_find("bot-mode-model-pref-remove-0").is_none());
        assert_eq!(
            window.find("bot-mode-provenance-model-pref-0").label(),
            Some("Override")
        );
        assert!(window.find("bot-mode-reset-model-pref-0").visible());
        assert_eq!(
            window.find("bot-mode-provenance-model-pref-1").label(),
            Some("Preset")
        );
        assert_eq!(
            window.find("bot-mode-provenance-model-prefs").label(),
            Some("Override")
        );
        assert!(window.find("bot-mode-reset-model-prefs").visible());

        // Click per-row Reset to restore the removed preset kind.
        window.click("bot-mode-reset-model-pref-0", cx);
    })
    .unwrap();

    let row_reset_job = recv_supervisor_job(&requests);
    assert!(matches!(
        &row_reset_job.request.request,
        ClientRequest::Supervisor(SupervisorRequest::ClearOverride {
            field: SupervisorPolicyField::ModelPreference(Some(kind)),
            expected_version: 2,
            ..
        }) if kind == "build"
    ));
    // Reply keeping the removed state (simulating another removed kind) so we can verify
    // Settings -> Supervisor surface and section-header Reset too.
    row_reset_job
        .reply
        .send(ResponseEnvelope::success(
            row_reset_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 3,
                stored: true,
                policy: effective_removed.clone(),
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::new(meta_removed.clone()),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // 2. Settings -> Supervisor shows the same removed row + Override badge + section-header Reset.
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.bot_mode = false;
            view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
            cx.notify();
        });
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.settings_scroll_handle
                .set_offset(gpui_kit::point(px(0.), px(-650.)));
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let mut settings = window.within("settings-dialog");
        assert!(settings.find("supervisor-model-pref-item-0").visible());
        assert!(
            settings
                .try_find("supervisor-model-pref-remove-0")
                .is_none()
        );
        assert_eq!(
            settings.find("supervisor-provenance-model-pref-0").label(),
            Some("Override")
        );
        assert!(settings.find("supervisor-reset-model-pref-0").visible());
        assert_eq!(
            settings.find("supervisor-provenance-model-prefs").label(),
            Some("Override")
        );
        assert!(settings.find("supervisor-reset-model-prefs").visible());

        // Click section-header Reset (SupervisorPolicyField::ModelPreference(None)).
        settings.click("supervisor-reset-model-prefs", cx);
    })
    .unwrap();

    let section_reset_job = recv_supervisor_job(&requests);
    assert!(matches!(
        &section_reset_job.request.request,
        ClientRequest::Supervisor(SupervisorRequest::ClearOverride {
            field: SupervisorPolicyField::ModelPreference(None),
            expected_version: 3,
            ..
        })
    ));

    let restored_overrides = SupervisorPolicyOverrides::default();
    let restored_policy = effective_policy(&bundle, &restored_overrides).unwrap();
    let restored_meta = SupervisorPolicyMeta {
        applied_preset_id: Some(preset.id),
        applied_preset_name: Some(preset.name),
        applied_preset_version: Some(preset.version),
        overrides: restored_overrides.clone(),
        provenance: provenance(true, &restored_policy, &restored_overrides),
    };
    section_reset_job
        .reply
        .send(ResponseEnvelope::success(
            section_reset_job.request.request_id,
            ServerResponse::Supervisor(SupervisorResponse::Policy {
                scope,
                version: 4,
                stored: true,
                policy: restored_policy,
                updated_at: Some(Timestamp::now()),
                catalog: Box::new(SupervisorAllowlistCatalog::current()),
                meta: Box::new(restored_meta),
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-provenance-model-prefs").label(),
            Some("Preset")
        );
        assert!(settings.try_find("supervisor-reset-model-prefs").is_none());
        assert_eq!(
            settings.find("supervisor-provenance-model-pref-0").label(),
            Some("Preset")
        );
        assert!(settings.try_find("supervisor-reset-model-pref-0").is_none());
        assert!(settings.find("supervisor-model-pref-remove-0").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn settings_supervisor_strategy_label_reflects_rules_only_vs_model_path(cx: &mut TestAppContext) {
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{
        ModelPreference, QuestionStrategy, SUPERVISOR_MODEL_PREFERENCE_KIND,
        SupervisorAllowlistCatalog, SupervisorPolicy, SupervisorPolicyMeta,
    };

    cx.update(gpui_kit::init);
    let rendered = Rc::new(RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(1280.), px(900.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            let ws = view.active_session.workspace_id;
            // Only the deterministic demo provider is registered -> no live model path.
            view.models = vec![ModelId::for_provider(
                &ProviderId::new("deterministic"),
                &ModelId::new("demo"),
            )];
            let mut policy = SupervisorPolicy::default();
            policy.afk.question_strategy = QuestionStrategy::Simplest;
            view.supervisor.apply_policy_with_meta(
                SupervisorScope::Workspace(ws),
                1,
                true,
                policy,
                SupervisorAllowlistCatalog::current(),
                SupervisorPolicyMeta::default(),
            );
            view.show_surface(CoveringSurface::Settings(SettingsSection::Supervisor));
            view
        });
        *rendered_for_window.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = rendered.borrow_mut().take().unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-question-strategy").label(),
            Some("Simplest (rules-only)")
        );

        // 1) Non-empty effective instructions -> model path with rules floor.
        view.update(cx, |view, cx| {
            view.supervisor.policy.instructions = "Keep changes minimal.".to_owned();
            cx.notify();
        });
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-question-strategy").label(),
            Some("Simplest (model, rules floor)")
        );

        // 2) Clear instructions, set supervisor model preference -> still model path.
        view.update(cx, |view, cx| {
            view.supervisor.policy.instructions.clear();
            view.supervisor
                .policy
                .set_model_preference(
                    SUPERVISOR_MODEL_PREFERENCE_KIND,
                    ModelPreference {
                        model: "openai/gpt-4o".to_owned(),
                        thinking: None,
                        fallbacks: Vec::new(),
                    },
                )
                .unwrap();
            cx.notify();
        });
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-question-strategy").label(),
            Some("Simplest (model, rules floor)")
        );

        // 3) Replace with default preference -> still model path.
        view.update(cx, |view, cx| {
            view.supervisor.policy.model_preferences.clear();
            view.supervisor
                .policy
                .set_model_preference(
                    "default",
                    ModelPreference {
                        model: "openai/gpt-4o".to_owned(),
                        thinking: None,
                        fallbacks: Vec::new(),
                    },
                )
                .unwrap();
            cx.notify();
        });
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-question-strategy").label(),
            Some("Simplest (model, rules floor)")
        );

        // 4) Clear preferences, add a live model to catalog -> still model path.
        view.update(cx, |view, cx| {
            view.supervisor.policy.model_preferences.clear();
            view.models.push(ModelId::for_provider(
                &ProviderId::new("openai"),
                &ModelId::new("gpt-4o"),
            ));
            cx.notify();
        });
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-question-strategy").label(),
            Some("Simplest (model, rules floor)")
        );

        // 5) Escalate remains "Escalate".
        view.update(cx, |view, cx| {
            view.supervisor.policy.afk.question_strategy = QuestionStrategy::Escalate;
            cx.notify();
        });
        window.render_frame(cx);
        let settings = window.within("settings-dialog");
        assert_eq!(
            settings.find("supervisor-question-strategy").label(),
            Some("Escalate")
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn preset_editor_supports_model_fallbacks_and_clears_inputs_after_add(cx: &mut TestAppContext) {
    use crate::backend_host::{BackendWorker, Job};
    use loom_model::{ModelId, ProviderId};
    use loom_protocol::{
        SUPERVISOR_MODEL_PREFERENCE_KIND, SupervisorAllowlistCatalog, SupervisorPolicy,
        SupervisorPolicyMeta, ThinkingLevel, format_preference_model_id,
    };

    fn recv_supervisor_job(requests: &std::sync::mpsc::Receiver<Job>) -> Job {
        for _ in 0..16 {
            let job = requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("expected supervisor request");
            if matches!(job.request.request, ClientRequest::Supervisor(_)) {
                return job;
            }
        }
        panic!("did not receive a Supervisor request");
    }

    cx.update(gpui_kit::init);
    let (backend, requests) = BackendWorker::deferred_for_test();
    let live_models: Vec<ModelId> = (0..10)
        .map(|i| {
            ModelId::for_provider(
                &ProviderId::new("openai"),
                &ModelId::new(format!("model-{i}")),
            )
        })
        .collect();
    let preferred = live_models[0].clone();
    let unknown_model =
        ModelId::for_provider(&ProviderId::new("unknown"), &ModelId::new("model-x"));
    let live_for_view = live_models.clone();

    let (handle, view) = open_bot_mode_window(cx, move |view| {
        view.backend = backend.clone();
        view.node_backends.clear();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.bot_mode = true;
        view.models = live_for_view;
        let ws = view.active_session.workspace_id;
        view.supervisor.apply_policy_with_meta(
            SupervisorScope::Workspace(ws),
            1,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
            SupervisorPolicyMeta::default(),
        );
    });

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |view, cx| {
            view.open_new_preset_editor(cx);
        });
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            view.bot_mode_scroll_handle.scroll_to_bottom();
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let (name_input, tool_input, cmd_input, kind_input, model_input) =
            view.read_with(cx, |view, _| {
                (
                    view.bot_mode_policy_inputs
                        .preset_name
                        .clone()
                        .expect("preset name"),
                    view.bot_mode_policy_inputs
                        .preset_extra_tool
                        .clone()
                        .expect("preset extra tool"),
                    view.bot_mode_policy_inputs
                        .preset_extra_command
                        .clone()
                        .expect("preset extra command"),
                    view.bot_mode_policy_inputs
                        .preset_model_kind
                        .clone()
                        .expect("preset model kind"),
                    view.bot_mode_policy_inputs
                        .preset_model_id
                        .clone()
                        .expect("preset model id"),
                )
            });

        name_input.update(cx, |state, cx| {
            state.set_value("Fallback preset", window, cx);
        });

        // 1) Invalid tool fails without clearing; valid tool adds and clears input.
        tool_input.update(cx, |state, cx| {
            state.set_value("run_command", window, cx);
        });
        view.update(cx, |view, cx| {
            view.add_preset_editor_extra_tool(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.preset_error.is_some());
        assert_eq!(tool_input.read(cx).value(), "run_command");

        tool_input.update(cx, |state, cx| {
            state.set_value("custom_reader", window, cx);
        });
        view.update(cx, |view, cx| {
            view.add_preset_editor_extra_tool(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.preset_error.is_none());
        assert_eq!(tool_input.read(cx).value(), "");
        assert_eq!(
            view.read(cx)
                .supervisor
                .preset_editor
                .as_ref()
                .unwrap()
                .bundle
                .afk
                .extra_read_only_tools,
            vec!["custom_reader".to_owned()]
        );

        // 2) Invalid command fails without clearing; valid command adds and clears input.
        cmd_input.update(cx, |state, cx| {
            state.set_value("rm", window, cx);
        });
        view.update(cx, |view, cx| {
            view.add_preset_editor_extra_command(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.preset_error.is_some());
        assert_eq!(cmd_input.read(cx).value(), "rm");

        cmd_input.update(cx, |state, cx| {
            state.set_value("jq", window, cx);
        });
        view.update(cx, |view, cx| {
            view.add_preset_editor_extra_command(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.preset_error.is_none());
        assert_eq!(cmd_input.read(cx).value(), "");
        assert_eq!(
            view.read(cx)
                .supervisor
                .preset_editor
                .as_ref()
                .unwrap()
                .bundle
                .afk
                .extra_read_only_commands,
            vec!["jq".to_owned()]
        );

        // 3) Model preference fallbacks: validation, staging, removing, and clearing on add.
        kind_input.update(cx, |state, cx| {
            state.set_value(SUPERVISOR_MODEL_PREFERENCE_KIND, window, cx);
        });
        model_input.update(cx, |state, cx| {
            state.set_value("openai/model-0", window, cx);
        });
        view.update(cx, |view, cx| {
            view.cycle_preset_editor_model_thinking(SupervisorSettingsSurface::BotMode, cx);
        });
        assert_eq!(
            view.read(cx).bot_mode_policy_inputs.preset_model_thinking,
            Some(ThinkingLevel::Off)
        );

        // Unknown fallback rejected.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.preset_model_selected_fallback =
                Some(unknown_model.clone());
            view.add_preset_editor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read(cx)
                .supervisor
                .preset_error
                .as_deref()
                .is_some_and(|err| err.contains("live model catalog"))
        );

        // Duplicate of preferred model rejected.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.preset_model_selected_fallback = Some(preferred.clone());
            view.add_preset_editor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read(cx)
                .supervisor
                .preset_error
                .as_deref()
                .is_some_and(|err| err.contains("duplicates the preferred model"))
        );

        // Stage 8 distinct fallbacks; each successful add clears the fallback picker selection.
        for fb in &live_models[1..=8] {
            view.update(cx, |view, cx| {
                view.bot_mode_policy_inputs.preset_model_selected_fallback = Some(fb.clone());
                view.add_preset_editor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
            });
            window.render_frame(cx);
            assert!(
                view.read(cx)
                    .bot_mode_policy_inputs
                    .preset_model_selected_fallback
                    .is_none(),
                "fallback selection must clear after successful add"
            );
        }
        assert_eq!(
            view.read(cx)
                .bot_mode_policy_inputs
                .preset_model_fallbacks
                .len(),
            8
        );

        // Duplicate of already-staged fallback rejected.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.preset_model_selected_fallback =
                Some(live_models[1].clone());
            view.add_preset_editor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read(cx)
                .supervisor
                .preset_error
                .as_deref()
                .is_some_and(|err| err.contains("already in the fallback list"))
        );

        // 9th distinct fallback rejected by cap (both on add-fallback and on +Model).
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.preset_model_selected_fallback =
                Some(live_models[9].clone());
            view.add_preset_editor_model_pref_fallback(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(
            view.read(cx)
                .supervisor
                .preset_error
                .as_deref()
                .is_some_and(|err| err.contains("at most 8 fallback"))
        );

        // Clear 9th selection, remove fallback #0, then add model preference.
        view.update(cx, |view, cx| {
            view.bot_mode_policy_inputs.preset_model_selected_fallback = None;
            view.remove_preset_editor_model_pref_fallback(
                SupervisorSettingsSurface::BotMode,
                0,
                cx,
            );
            view.add_preset_editor_model_pref(SupervisorSettingsSurface::BotMode, cx);
        });
        window.render_frame(cx);
        assert!(view.read(cx).supervisor.preset_error.is_none());

        // All model-pref inputs & pickers cleared after successful +Model add.
        assert_eq!(kind_input.read(cx).value(), "");
        assert_eq!(model_input.read(cx).value(), "");
        assert_eq!(
            view.read(cx).bot_mode_policy_inputs.preset_model_thinking,
            None
        );
        assert!(
            view.read(cx)
                .bot_mode_policy_inputs
                .preset_model_fallbacks
                .is_empty()
        );
        assert!(
            view.read(cx)
                .bot_mode_policy_inputs
                .preset_model_selected_fallback
                .is_none()
        );

        // Save preset and verify SavePreset carries the fallbacks.
        view.update(cx, |view, cx| {
            view.save_preset_editor(SupervisorSettingsSurface::BotMode, cx);
        });
    })
    .unwrap();

    let save_job = recv_supervisor_job(&requests);
    match &save_job.request.request {
        ClientRequest::Supervisor(SupervisorRequest::SavePreset { name, bundle, .. }) => {
            assert_eq!(name, "Fallback preset");
            assert_eq!(
                bundle.afk.extra_read_only_tools,
                vec!["custom_reader".to_owned()]
            );
            assert_eq!(bundle.afk.extra_read_only_commands, vec!["jq".to_owned()]);
            let pref = bundle
                .model_preferences
                .get(SUPERVISOR_MODEL_PREFERENCE_KIND)
                .expect("supervisor model preference must be saved");
            assert_eq!(format_preference_model_id(&pref.model), "openai/model-0");
            assert_eq!(pref.thinking, Some(ThinkingLevel::Off));
            let saved_fallbacks: Vec<String> = pref
                .fallbacks
                .iter()
                .map(|fb| format_preference_model_id(fb))
                .collect();
            assert_eq!(
                saved_fallbacks,
                (2..=8)
                    .map(|i| format!("openai/model-{i}"))
                    .collect::<Vec<_>>()
            );
        }
        other => panic!("expected SavePreset, got {other:?}"),
    }
}
