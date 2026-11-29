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
