//! Multi-user view state: conflict handling keeps the draft, observers cannot
//! send or act, and attributed entries reach the timeline.

use super::*;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, px, size};
use loom_core::{
    Author, CollaborationEntry, CollaborationEntryKind, ParticipantId, ParticipantIdentity,
    PresenceStatus, Recipient, RosterEntry, RunAttemptId, RunRevision, SessionRole,
};
use loom_protocol::{CollaborationResponse, RunActionOutcome};

fn run_snapshot(view: &LoomView, state: AgentRunState) -> AgentRunSnapshot {
    AgentRunSnapshot {
        id: RunId::new(),
        attempt_id: RunAttemptId::new(),
        control_revision: 1,
        session_id: view.active_session.id,
        task: "task".to_owned(),
        jev: None,
        model: ModelId::new("deterministic/demo"),
        state,
        started_at: Timestamp::now(),
        updated_at: Timestamp::now(),
        completed_at: None,
        summary: None,
        evidence: Vec::new(),
        approval_policy: None,
    }
}

fn person(name: &str) -> ParticipantIdentity {
    ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: name.to_owned(),
    }
}

/// Makes the test view a connection opened without an operator token, so the
/// identity it is given is subject to session roles.
fn mark_unsigned(view: &mut LoomView) {
    let node_id = view.default_backend_node_id.clone();
    view.unsigned_nodes.insert(node_id);
}

fn roster(person: &ParticipantIdentity, role: SessionRole) -> RosterEntry {
    RosterEntry {
        participant: person.clone(),
        role,
        presence: PresenceStatus::Online,
        connections: 1,
        last_active_at: None,
    }
}

#[gpui_kit::test]
fn conflict_keeps_the_draft_and_refreshes_the_revision(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let run = run_snapshot(&view, AgentRunState::Completed);
        view.active_run_id = Some(run.id);
        view.active_run = Some(run.clone());
        let expected = RunRevision {
            attempt_id: run.attempt_id,
            control_revision: 1,
            action_sequence: 1,
        };
        let current = RunRevision {
            action_sequence: 2,
            ..expected
        };
        view.timeline
            .push(TimelineItem::User("resume please".to_owned()));
        view.optimistic_messages.push("resume please".to_owned());
        view.finish_ordered_send(
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::RunAction(Box::new(
                    RunActionOutcome::Conflict {
                        expected,
                        current,
                        run: Box::new(run.clone()),
                    },
                ))),
            ),
            "resume please".to_owned(),
            cx,
        );
        assert_eq!(
            view.collaboration.restore_draft.as_deref(),
            Some("resume please")
        );
        assert!(view.collaboration.conflict.is_some());
        assert_eq!(view.collaboration.revision_for(&run), Some(current));
        assert!(view.optimistic_messages.is_empty());
        assert!(
            !view
                .timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(text) if text == "resume please")),
            "the refused message is withdrawn from the transcript"
        );
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("run-conflict-notice").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn observers_cannot_send_or_act(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let me = person("Nadia");
        view.collaboration.identity = Some(me.clone());
        mark_unsigned(&mut view);
        view.collaboration.replace_roster(
            view.active_session.id,
            vec![roster(&me, SessionRole::Observer)],
        );
        assert!(!view.send_composer_text("hello".to_owned(), cx));
        assert!(view.timeline.is_empty());
        assert!(!view.can_manage_sources());
        view.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx);
        assert!(view.dialogs.source.is_none());
        view.approve_pending_action(cx);
        assert!(!view.approval_request_in_flight);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn participants_search_only_for_sessions_they_own(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let me = person("Sam");
        view.collaboration.identity = Some(me.clone());
        mark_unsigned(&mut view);
        view.collaboration.replace_roster(
            view.active_session.id,
            vec![roster(&me, SessionRole::Owner)],
        );
        view.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx);
        assert_eq!(
            view.repository_search_session(),
            Some(Some(view.active_session.id))
        );
        view.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx);
        assert_eq!(view.repository_search_session(), None);
        view.collaboration.identity = None;
        assert_eq!(view.repository_search_session(), Some(None));
        view
    });
}

#[gpui_kit::test]
fn an_operator_token_keeps_repository_search_after_signing_in(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        // The token binds no person's role; a sign-in only adds attribution.
        view.collaboration.identity = Some(person("Sam"));
        view.collaboration.identity_loaded = true;
        assert!(view.node_uses_operator_token(&view.default_backend_node_id));
        assert!(view.session_permissions().can_act);
        assert!(view.session_permissions().can_manage);
        view.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx);
        assert_eq!(view.repository_search_session(), Some(None));
        view
    });
}

#[gpui_kit::test]
fn collaboration_events_reach_the_timeline_and_roster(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let sam = person("Sam Rivera");
        let author = Author::Participant {
            participant: sam.clone(),
            role: SessionRole::Participant,
        };
        let peer = CollaborationEntry {
            session_id: view.active_session.id,
            run_id: None,
            author: author.clone(),
            recipient: Recipient::People,
            kind: CollaborationEntryKind::PeerMessage {
                text: "I can take the reconnect test".to_owned(),
            },
            revision: None,
            created_at: Timestamp::now(),
        };
        view.consume_event(&ServerEvent::Collaboration {
            entry: peer.clone(),
        });
        // A re-delivered entry is not shown twice.
        view.consume_event(&ServerEvent::Collaboration { entry: peer });
        let direction = CollaborationEntry {
            session_id: view.active_session.id,
            run_id: None,
            author,
            recipient: Recipient::Agent,
            kind: CollaborationEntryKind::AgentDirection {
                text: "cover reconnects".to_owned(),
            },
            revision: None,
            created_at: Timestamp::now(),
        };
        view.consume_event(&ServerEvent::Collaboration { entry: direction });
        view.timeline
            .push(TimelineItem::User("cover reconnects".to_owned()));
        assert_eq!(
            view.timeline
                .iter()
                .filter(|item| matches!(item, TimelineItem::Collaboration(_)))
                .count(),
            1
        );
        view.consume_event(&ServerEvent::SessionRosterChanged {
            entries: vec![roster(&sam, SessionRole::Participant)],
        });
        assert_eq!(view.collaboration.roster.len(), 1);
        view.review.open = true;
        view.review.tab = InspectorTab::People;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn control_conflict_adopts_the_run_and_does_not_apply_the_action(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let run = run_snapshot(&view, AgentRunState::Paused);
        view.active_run_id = Some(run.id);
        view.active_run = Some(run.clone());
        view.approval_request_in_flight = true;
        let expected = RunRevision {
            attempt_id: run.attempt_id,
            control_revision: 1,
            action_sequence: 1,
        };
        let current = RunRevision {
            control_revision: 2,
            action_sequence: 2,
            ..expected
        };
        let moved = AgentRunSnapshot {
            control_revision: 2,
            state: AgentRunState::Cancelled,
            ..run.clone()
        };
        let action = loom_core::RunControlAction::Approve {
            tool_call_id: loom_core::ToolCallId::new(),
        };
        view.finish_ordered_control(
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::RunAction(Box::new(
                    RunActionOutcome::Conflict {
                        expected,
                        current,
                        run: Box::new(moved.clone()),
                    },
                ))),
            ),
            &run,
            action,
            cx,
        );
        assert!(!view.approval_request_in_flight);
        assert_eq!(view.active_run.as_ref(), Some(&moved));
        assert_eq!(view.run_state, Some(AgentRunState::Cancelled));
        assert_eq!(view.collaboration.revision_for(&moved), Some(current));
        assert!(view.collaboration.restore_draft.is_none());
        assert!(
            view.collaboration
                .conflict
                .as_ref()
                .is_some_and(|notice| notice.control.is_some())
        );
        assert!(
            !view
                .timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::Collaboration(_))),
            "a refused control leaves no history row"
        );
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("run-conflict-notice").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn accepted_control_records_the_attributed_entry(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run = run_snapshot(&view, AgentRunState::Executing);
        view.active_run_id = Some(run.id);
        view.active_run = Some(run.clone());
        let revision = RunRevision {
            attempt_id: run.attempt_id,
            control_revision: 2,
            action_sequence: 3,
        };
        let paused = AgentRunSnapshot {
            state: AgentRunState::Completed,
            control_revision: 2,
            ..run.clone()
        };
        let entry = CollaborationEntry {
            session_id: view.active_session.id,
            run_id: Some(run.id),
            author: Author::Operator,
            recipient: Recipient::Agent,
            kind: CollaborationEntryKind::RunControl {
                action: loom_core::RunControlAction::Pause,
            },
            revision: Some(revision),
            created_at: Timestamp::now(),
        };
        view.finish_ordered_control(
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::RunAction(Box::new(
                    RunActionOutcome::Accepted {
                        entry: Box::new(entry.clone()),
                        revision,
                        run: Box::new(paused.clone()),
                    },
                ))),
            ),
            &run,
            loom_core::RunControlAction::Pause,
            cx,
        );
        assert_eq!(view.run_state, Some(AgentRunState::Completed));
        assert!(view.collaboration.conflict.is_none());
        // The live event for the same entry does not add a second row.
        view.consume_event(&ServerEvent::Collaboration { entry });
        assert_eq!(
            view.timeline
                .iter()
                .filter(|item| matches!(item, TimelineItem::Collaboration(_)))
                .count(),
            1
        );
        view
    });
}

#[gpui_kit::test]
fn unsupported_ordered_control_falls_back_to_the_legacy_request(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run = run_snapshot(&view, AgentRunState::Executing);
        view.active_run_id = Some(run.id);
        view.active_run = Some(run.clone());
        view.collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        view.finish_ordered_control(
            ResponseEnvelope::failure(
                loom_core::RequestId::new(),
                loom_core::LoomError::new(ErrorCode::UnsupportedCapability, "old worker", false),
            ),
            &run,
            loom_core::RunControlAction::Interrupt,
            cx,
        );
        assert!(!view.collaboration.uses_ordered_path());
        assert!(view.collaboration.conflict.is_none());
        view
    });
}

#[gpui_kit::test]
fn history_rebuild_restores_peer_chat_once_after_a_reset(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let sam = person("Sam Rivera");
        let author = Author::Participant {
            participant: sam,
            role: SessionRole::Participant,
        };
        let peer = CollaborationEntry {
            session_id: view.active_session.id,
            run_id: None,
            author: author.clone(),
            recipient: Recipient::People,
            kind: CollaborationEntryKind::PeerMessage {
                text: "earlier chat".to_owned(),
            },
            revision: None,
            created_at: Timestamp::now(),
        };
        let direction = CollaborationEntry {
            recipient: Recipient::Agent,
            kind: CollaborationEntryKind::AgentDirection {
                text: "cover reconnects".to_owned(),
            },
            ..peer.clone()
        };
        let peer_rows = |view: &LoomView| {
            view.timeline
                .iter()
                .filter(|item| matches!(item, TimelineItem::Collaboration(_)))
                .count()
        };
        // A live event arrives before the history read lands.
        view.consume_event(&ServerEvent::Collaboration {
            entry: peer.clone(),
        });
        view.apply_collaboration_history([peer.clone(), direction.clone()]);
        assert_eq!(peer_rows(&view), 1);
        assert_eq!(
            view.collaboration.author_of("cover reconnects"),
            Some(&author)
        );

        // A reload clears the timeline; history puts the rows back once.
        view.reset_projection();
        assert_eq!(peer_rows(&view), 0);
        view.apply_collaboration_history([peer.clone(), direction]);
        view.consume_event(&ServerEvent::Collaboration { entry: peer });
        assert_eq!(peer_rows(&view), 1);
        assert_eq!(
            view.collaboration.author_of("cover reconnects"),
            Some(&author)
        );
        view
    });
}

fn access_request(
    view: &LoomView,
    who: &ParticipantIdentity,
    role: SessionRole,
) -> loom_protocol::SessionAccessRequest {
    loom_protocol::SessionAccessRequest {
        id: loom_protocol::AccessRequestId::new(),
        session_id: view.active_session.id,
        participant: who.clone(),
        requested_role: role,
        note: Some("please".to_owned()),
        created_at: Timestamp::now(),
    }
}

#[gpui_kit::test]
fn observer_request_shows_pending_then_the_outcome(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let me = person("Nadia");
        view.collaboration.identity = Some(me.clone());
        mark_unsigned(&mut view);
        view.collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        view.collaboration.replace_roster(
            view.active_session.id,
            vec![roster(&me, SessionRole::Observer)],
        );
        let request = access_request(&view, &me, SessionRole::Participant);
        view.consume_event(&ServerEvent::SessionAccessRequested {
            request: request.clone(),
        });
        assert_eq!(view.collaboration.access.own.as_ref(), Some(&request));
        view.review.open = true;
        view.review.tab = InspectorTab::People;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("access-request-pending").visible());
    })
    .unwrap();
    handle
        .update(cx, |view, _window, cx| {
            let request = view.collaboration.access.own.clone().unwrap();
            view.finish_access_decision(
                "deny request",
                view.active_session.id,
                ResponseEnvelope::success(
                    loom_core::RequestId::new(),
                    ServerResponse::Access(
                        loom_protocol::AccessResponse::SessionAccessRequestResolved {
                            request,
                            decision: loom_protocol::AccessRequestDecision::Denied {
                                reason: Some("not now".to_owned()),
                            },
                            grant: None,
                        },
                    ),
                ),
                cx,
            );
            assert!(view.collaboration.access.own.is_none());
        })
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("access-request-outcome").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn owner_sees_pending_requests_until_resolved(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let owner = person("Björn");
        let nadia = person("Nadia");
        view.collaboration.identity = Some(owner.clone());
        mark_unsigned(&mut view);
        view.collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        view.collaboration.replace_roster(
            view.active_session.id,
            vec![roster(&owner, SessionRole::Owner)],
        );
        let request = access_request(&view, &nadia, SessionRole::Owner);
        view.consume_event(&ServerEvent::SessionAccessRequested {
            request: request.clone(),
        });
        view.consume_event(&ServerEvent::SessionAccessRequested {
            request: request.clone(),
        });
        assert_eq!(view.collaboration.access.pending.len(), 1);
        // A failed decision is reported through the status banner.
        view.finish_access_decision(
            "approve request",
            view.active_session.id,
            ResponseEnvelope::failure(
                loom_core::RequestId::new(),
                loom_core::LoomError::invalid_state("already decided"),
            ),
            cx,
        );
        assert!(view.status_banner.is_some());
        view.review.open = true;
        view.review.tab = InspectorTab::People;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(("access-deny-reason", 0usize)).visible());
    })
    .unwrap();
    handle
        .update(cx, |view, _window, _cx| {
            let request = view.collaboration.access.pending[0].clone();
            view.consume_event(&ServerEvent::SessionAccessRequestResolved {
                request,
                decision: loom_protocol::AccessRequestDecision::Approved {
                    role: SessionRole::Participant,
                },
            });
            assert!(view.collaboration.access.pending.is_empty());
            assert!(view.collaboration.access.outcome.is_none());
        })
        .unwrap();
}

fn run_control_view(
    cx: &mut Context<LoomView>,
    state: AgentRunState,
    role: SessionRole,
) -> LoomView {
    let mut view = LoomView::new_for_test(cx.focus_handle());
    view.sessions = vec![view.active_session.clone()];
    let me = person("Nadia");
    view.collaboration.identity = Some(me.clone());
    mark_unsigned(&mut view);
    view.collaboration.support = crate::collaboration::CollaborationSupport::Supported;
    view.collaboration
        .replace_roster(view.active_session.id, vec![roster(&me, role)]);
    let run = run_snapshot(&view, state);
    view.active_run_id = Some(run.id);
    view.active_run = Some(run);
    view.run_state = Some(state);
    view
}

#[gpui_kit::test]
fn run_control_buttons_follow_run_state_and_role(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // One window renders every case: each pair only changes the fields the
    // controls read, so a fresh window per case would spend the frame budget
    // on rebuilding the same view.
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        run_control_view(cx, AgentRunState::Executing, SessionRole::Participant)
    });
    let cases = [
        (
            AgentRunState::Executing,
            SessionRole::Participant,
            [true, false, false],
        ),
        (
            AgentRunState::Paused,
            SessionRole::Participant,
            [false, true, false],
        ),
        (
            AgentRunState::Failed,
            SessionRole::Owner,
            [false, false, true],
        ),
        (
            AgentRunState::Completed,
            SessionRole::Owner,
            [false, false, false],
        ),
        (
            AgentRunState::Executing,
            SessionRole::Observer,
            [false, false, false],
        ),
        (
            AgentRunState::Paused,
            SessionRole::Observer,
            [false, false, false],
        ),
        (
            AgentRunState::Failed,
            SessionRole::Observer,
            [false, false, false],
        ),
    ];
    for (state, role, expected) in cases {
        handle
            .update(cx, |view, _window, _cx| {
                let me = view
                    .collaboration
                    .identity
                    .clone()
                    .expect("the view is bound to the person it renders as");
                view.collaboration
                    .replace_roster(view.active_session.id, vec![roster(&me, role)]);
                let run = run_snapshot(view, state);
                view.active_run_id = Some(run.id);
                view.active_run = Some(run);
                view.run_state = Some(state);
            })
            .unwrap();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let shown =
                ["pause-run", "resume-run", "retry-run"].map(|id| window.try_find(id).is_some());
            assert_eq!(shown, expected, "{state:?} as {role:?}");
        })
        .unwrap();
        // A live run keeps polling past the test body.
        handle
            .update(cx, |view, _window, _cx| {
                view.active_run_id = None;
                view.active_run = None;
                view.run_state = None;
            })
            .unwrap();
    }
}

#[gpui_kit::test]
fn clicking_pause_dispatches_the_run_control(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = run_control_view(cx, AgentRunState::Executing, SessionRole::Participant);
        // The legacy path sends the pause directly; the in-memory worker does
        // not know the run and refuses it, which proves the click was routed.
        view.collaboration.support = crate::collaboration::CollaborationSupport::Legacy;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("pause-run", cx);
    })
    .unwrap();
    // The request is already sent; drop the live run so polling stops.
    handle
        .update(cx, |view, _window, _cx| {
            view.active_run_id = None;
            view.run_state = None;
        })
        .unwrap();
    cx.run_until_parked();
    handle
        .update(cx, |view, _window, _cx| {
            let heading = view
                .status_banner
                .as_ref()
                .and_then(|banner| banner.heading.clone())
                .unwrap_or_default();
            assert!(heading.starts_with("Pause"), "banner: {heading:?}");
        })
        .unwrap();
}

#[gpui_kit::test]
fn each_pending_request_has_its_own_deny_reason(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let owner = person("Owner");
        view.collaboration.identity = Some(owner.clone());
        mark_unsigned(&mut view);
        view.collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        view.collaboration.replace_roster(
            view.active_session.id,
            vec![roster(&owner, SessionRole::Owner)],
        );
        for name in ["Nadia", "Omar"] {
            let request = access_request(&view, &person(name), SessionRole::Participant);
            view.consume_event(&ServerEvent::SessionAccessRequested { request });
        }
        view.review.open = true;
        view.review.tab = InspectorTab::People;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    let (first, second) = handle
        .update(cx, |view, window, cx| {
            let pending = view.collaboration.access.pending.clone();
            assert_eq!(view.access_deny_inputs.len(), 2);
            let first = pending[0].clone();
            let second = pending[1].clone();
            for (request, text) in [(&first, "spam"), (&second, "later")] {
                view.access_deny_inputs[&request.id]
                    .update(cx, |state, cx| state.set_value(text, window, cx));
            }
            (first, second)
        })
        .unwrap();
    handle
        .update(cx, |view, _window, cx| {
            let reason = |view: &LoomView, id, cx: &App| {
                view.access_deny_inputs[&id].read(cx).value().to_string()
            };
            assert_eq!(reason(view, first.id, cx), "spam");
            assert_eq!(reason(view, second.id, cx), "later");
            // Resolving the first clears only its row and drops its input.
            view.finish_access_decision(
                "deny request",
                view.active_session.id,
                ResponseEnvelope::success(
                    loom_core::RequestId::new(),
                    ServerResponse::Access(
                        loom_protocol::AccessResponse::SessionAccessRequestResolved {
                            request: first.clone(),
                            decision: loom_protocol::AccessRequestDecision::Denied {
                                reason: Some("spam".to_owned()),
                            },
                            grant: None,
                        },
                    ),
                ),
                cx,
            );
            assert_eq!(view.clear_access_deny_reason, Some(first.id));
        })
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(("access-deny-reason", 0usize)).visible());
        assert!(window.try_find(("access-deny-reason", 1usize)).is_none());
    })
    .unwrap();
    handle
        .update(cx, |view, _window, cx| {
            assert_eq!(view.access_deny_inputs.len(), 1);
            assert!(!view.access_deny_inputs.contains_key(&first.id));
            assert_eq!(
                view.access_deny_inputs[&second.id]
                    .read(cx)
                    .value()
                    .to_string(),
                "later"
            );
        })
        .unwrap();
}

#[gpui_kit::test]
fn an_at_token_offers_roster_people_while_typing(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let sam = person("sam");
        let me = person("nadia");
        view.collaboration.identity = Some(me.clone());
        mark_unsigned(&mut view);
        view.collaboration.replace_roster(
            view.active_session.id,
            vec![
                roster(&sam, SessionRole::Participant),
                roster(&me, SessionRole::Owner),
            ],
        );
        assert_eq!(
            view.people_completion_candidates(""),
            vec![("sam".to_owned(), "Participant · messages people".to_owned())],
            "the caller is not offered to themselves"
        );
        assert!(view.people_completion_candidates("zz").is_empty());

        // `@sa` completes to the person and not to a file path, so Enter
        // keeps a mention a mention.
        let input = cx.new(|cx| TextareaState::new(window, cx));
        input.update(cx, |state, cx| state.set_value("@sa", window, cx));
        view.composer_input = Some(input);
        view.refresh_composer_completion(cx);
        view.accept_composer_completion(window, cx);
        assert_eq!(
            view.composer_input
                .as_ref()
                .expect("composer input")
                .read(cx)
                .value()
                .as_ref(),
            "@sam "
        );
        view
    });
}

#[gpui_kit::test]
fn a_remembered_identity_is_keyed_by_the_worker_not_by_its_instance_id(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let startup_node_id = view.default_backend_node_id.clone();
        // The startup connection in this test has no endpoint of its own, so
        // the identity is keyed by the local worker's state database.
        let mut startup = connection_placeholder(
            0,
            "ws://unused".to_owned(),
            WorkerConnectionState::Connected,
            None,
        );
        startup.is_local = true;
        startup.url = None;
        startup.status.node_id = startup_node_id.clone();
        // A connected worker is named by the address it was reached at.
        let mut remote = connection_placeholder(
            1,
            "ws://worker.example:8765".to_owned(),
            WorkerConnectionState::Connected,
            None,
        );
        remote.status.node_id = "first-instance".to_owned();
        view.workers.entries = vec![startup, remote];

        let startup_key = view.identity_key_for_node(&startup_node_id);
        assert_eq!(startup_key, crate::identity_store::worker_key(None));
        assert_ne!(
            startup_key, startup_node_id,
            "a node id names one worker process and cannot key a remembered person"
        );

        let remembered = view.identity_key_for_node("first-instance");
        assert_eq!(
            remembered,
            crate::identity_store::worker_key(Some("ws://worker.example:8765"))
        );
        // The same worker after a restart reports a new node id and keeps the
        // key the client remembered, which is what makes the person resumable.
        view.workers.entries[1].status.node_id = "second-instance".to_owned();
        assert_eq!(view.identity_key_for_node("second-instance"), remembered);
        // A node the view no longer holds keeps its own id, so it can never read
        // another worker's person.
        assert_eq!(view.identity_key_for_node("gone"), "gone");
        view
    });
}

#[gpui_kit::test]
fn the_active_sessions_worker_answers_who_the_client_is(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);

    // Two workers: the startup connection binds no person, while the second one
    // is signed in as Bob.
    let other = loom_server::InProcessBackend::new();
    let bob = person("bob");
    other
        .register_participants(std::slice::from_ref(&bob))
        .unwrap();
    let other_connection = ClientConnection::InProcess(Box::new(other.connect()));
    crate::connection::negotiate(&other_connection).unwrap();
    assert_eq!(
        crate::connection::resume_github_identity(&other_connection, bob.id).unwrap(),
        Some(bob.clone())
    );

    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let node_id = "other-node".to_owned();
        view.node_backends.insert(
            node_id.clone(),
            BackendWorker::spawn(other_connection.clone()),
        );
        let mut entry = connection_placeholder(
            1,
            "ws://other.example:8765".to_owned(),
            WorkerConnectionState::Connected,
            None,
        );
        entry.status.node_id = node_id.clone();
        entry.connection = Some(other_connection);
        view.workers.entries.push(entry);
        view.session_node_ids
            .insert(view.active_session.id, node_id);
        view.collaboration.identity_loaded = false;
        view.refresh_collaboration(cx);
        view
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(
            view.collaboration.identity.as_ref(),
            Some(&bob),
            "the identity must come from the worker the active session lives on"
        );
        assert!(view.collaboration.identity_loaded);
    });
}

#[gpui_kit::test]
fn stale_ordered_send_after_session_switch_does_not_leak_into_new_session(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let session_a = view.active_session.clone();
        let mut session_b = session_a.clone();
        session_b.id = AgentSessionId::new();
        session_b.name = "Session B".to_owned();
        view.sessions = vec![session_a.clone(), session_b.clone()];

        let run_a = run_snapshot(&view, AgentRunState::Executing);
        // Switch to Session B with its own active run and pending question.
        view.active_session = session_b.clone();
        let run_b = run_snapshot(&view, AgentRunState::NeedsInput);
        view.active_run_id = Some(run_b.id);
        view.active_run = Some(run_b.clone());
        view.pending_input = Some("Question for B".to_owned());

        let expected = RunRevision {
            attempt_id: run_a.attempt_id,
            control_revision: 1,
            action_sequence: 1,
        };
        let current = RunRevision {
            action_sequence: 2,
            ..expected
        };
        // A Conflict response for Session A lands while Session B is active.
        view.finish_ordered_send_for_session(
            session_a.id,
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::RunAction(Box::new(
                    RunActionOutcome::Conflict {
                        expected,
                        current,
                        run: Box::new(run_a.clone()),
                    },
                ))),
            ),
            "direction for A".to_owned(),
            cx,
        );

        assert!(
            view.collaboration.conflict.is_none(),
            "Session A's conflict must not show on Session B"
        );
        assert!(
            view.collaboration.restore_draft.is_none(),
            "Session A's draft must not restore into Session B's composer"
        );
        assert_eq!(view.active_run.as_ref(), Some(&run_b));
        assert_eq!(view.pending_input.as_deref(), Some("Question for B"));
        assert_eq!(
            view.session_composer_drafts
                .get(&session_a.id)
                .map(String::as_str),
            Some("direction for A")
        );

        // An Accepted response for Session A must also leave Session B untouched.
        let entry_a = CollaborationEntry {
            session_id: session_a.id,
            run_id: Some(run_a.id),
            author: Author::Operator,
            recipient: Recipient::Agent,
            kind: CollaborationEntryKind::AgentDirection {
                text: "accepted for A".to_owned(),
            },
            revision: Some(current),
            created_at: Timestamp::now(),
        };
        view.finish_ordered_send_for_session(
            session_a.id,
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::RunAction(Box::new(
                    RunActionOutcome::Accepted {
                        entry: Box::new(entry_a),
                        revision: current,
                        run: Box::new(run_a),
                    },
                ))),
            ),
            "accepted for A".to_owned(),
            cx,
        );
        assert_eq!(view.active_run.as_ref(), Some(&run_b));
        assert_eq!(view.pending_input.as_deref(), Some("Question for B"));
        view
    });
}

#[gpui_kit::test]
fn stale_send_and_forced_directions_do_not_cross_sessions(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let session_a = view.active_session.clone();
        let mut session_b = session_a.clone();
        session_b.id = AgentSessionId::new();
        session_b.name = "Session B".to_owned();
        view.sessions = vec![session_a.clone(), session_b.clone()];

        let run_a = run_snapshot(&view, AgentRunState::Executing);
        view.forced_directions = Some((session_a.id, "forced for A".to_owned()));

        // Switch to Session B before Session A's interrupt settles.
        view.active_session = session_b.clone();
        let run_b = run_snapshot(&view, AgentRunState::Completed);
        view.active_run_id = Some(run_b.id);
        view.active_run = Some(run_b.clone());

        view.send_forced_directions(cx);
        assert!(
            view.timeline.is_empty(),
            "Session A's forced directions must not be sent into Session B"
        );
        assert_eq!(
            view.session_composer_drafts
                .get(&session_a.id)
                .map(String::as_str),
            Some("forced for A")
        );

        // A late StartSessionAgentRun / SendAgentMessage response for Session A
        // must not adopt run_a into Session B.
        view.finish_send_response_for_session(
            session_a.id,
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Run(loom_protocol::RunResponse::AgentRunStarted(run_a)),
            ),
            cx,
        );
        assert_eq!(view.active_run_id, Some(run_b.id));
        assert!(view.timeline.is_empty());
        view
    });
}

#[gpui_kit::test]
fn composer_drafts_and_restore_draft_stay_isolated_per_session(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let session_a = view.active_session.clone();
        let mut session_b = session_a.clone();
        session_b.id = AgentSessionId::new();
        session_b.name = "Session B".to_owned();
        let node_id = view.default_backend_node_id.clone();
        view.session_node_ids.insert(session_a.id, node_id.clone());
        view.session_node_ids.insert(session_b.id, node_id);
        view.sessions = vec![session_a, session_b];

        let input = cx.new(|cx| TextareaState::new(window, cx));
        input.update(cx, |state, cx| state.set_value("draft for A", window, cx));
        view.composer_input = Some(input);
        view.collaboration.restore_draft = Some("stale restore".to_owned());
        view
    });

    let (session_a, session_b) = handle
        .update(cx, |view, _window, cx| {
            let session_a = view.sessions[0].clone();
            let session_b = view.sessions[1].clone();
            view.select_session(session_b.clone(), cx);
            assert!(
                view.collaboration.restore_draft.is_none(),
                "switching sessions must clear any pending restore_draft"
            );
            assert_eq!(
                view.session_composer_drafts
                    .get(&session_a.id)
                    .map(String::as_str),
                Some("draft for A")
            );
            (session_a, session_b)
        })
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();

    handle
        .update(cx, |view, window, cx| {
            let value = view
                .composer_input
                .as_ref()
                .unwrap()
                .read(cx)
                .value()
                .to_string();
            assert_eq!(
                value, "",
                "Session B starts with an empty composer instead of Session A's draft"
            );
            view.composer_input
                .as_ref()
                .unwrap()
                .update(cx, |state, cx| state.set_value("draft for B", window, cx));
            view.select_session(session_a.clone(), cx);
        })
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();

    handle
        .update(cx, |view, _window, cx| {
            let value = view
                .composer_input
                .as_ref()
                .unwrap()
                .read(cx)
                .value()
                .to_string();
            assert_eq!(value, "draft for A");
            assert_eq!(
                view.session_composer_drafts
                    .get(&session_b.id)
                    .map(String::as_str),
                Some("draft for B")
            );
        })
        .unwrap();
}

#[gpui_kit::test]
fn rapid_back_to_back_sends_serialize_without_revision_conflict(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run = run_snapshot(&view, AgentRunState::Executing);
        let run_id = run.id;
        let session_id = view.active_session.id;
        view.adopt_active_run(run.clone());
        view.collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        view.collaboration.observe_revision(
            run_id,
            RunRevision {
                attempt_id: run.attempt_id,
                control_revision: run.control_revision,
                action_sequence: 1,
            },
        );

        assert!(view.send_composer_text("first direction".to_owned(), cx));
        assert!(view.session.sending_message);
        assert_eq!(view.queued_for_active_session().len(), 1);

        // Sending a second direction while the first ordered request is still
        // in flight queues it locally instead of colliding on revision 1.
        assert!(view.send_composer_text("second direction".to_owned(), cx));
        assert_eq!(view.session.pending_sends.len(), 1);
        let texts = view
            .queued_for_active_session()
            .into_iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(texts, vec!["first direction", "second direction"]);
        assert!(view.collaboration.conflict.is_none());

        // Once the first request lands with revision 2, the buffered second
        // direction dispatches automatically without duplicating its queued row.
        let next_revision = RunRevision {
            attempt_id: run.attempt_id,
            control_revision: run.control_revision,
            action_sequence: 2,
        };
        let entry = CollaborationEntry {
            session_id,
            run_id: Some(run_id),
            author: Author::Operator,
            recipient: Recipient::Agent,
            kind: CollaborationEntryKind::AgentDirection {
                text: "first direction".to_owned(),
            },
            revision: Some(next_revision),
            created_at: Timestamp::now(),
        };
        view.finish_ordered_send_for_session(
            session_id,
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::RunAction(Box::new(
                    RunActionOutcome::Accepted {
                        entry: Box::new(entry),
                        revision: next_revision,
                        run: Box::new(run),
                    },
                ))),
            ),
            "first direction".to_owned(),
            cx,
        );
        assert!(view.session.pending_sends.is_empty());
        assert!(view.session.sending_message);
        let texts = view
            .queued_for_active_session()
            .into_iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(texts, vec!["first direction", "second direction"]);
        view
    });
}

#[gpui_kit::test]
fn transcript_rebuild_settles_delivered_queued_directions_without_false_positive_on_duplicates(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let session_id = view.active_session.id;
        // Turn 1 already contains "continue".
        view.timeline
            .push(TimelineItem::User("continue".to_owned()));
        view.session.transcript_messages.insert(
            0,
            (
                0,
                loom_model::ModelMessage::new(loom_model::MessageRole::User, "continue"),
            ),
        );
        view.session.transcript_loaded_ordinals.insert(0);

        // User queues another "continue" and a distinct "check tests".
        view.push_queued_direction(session_id, "continue".to_owned());
        view.push_queued_direction(session_id, "check tests".to_owned());

        // "check tests" is delivered and appears in the loaded transcript,
        // while the second "continue" has not been delivered yet.
        view.session.transcript_messages.insert(
            1,
            (
                1,
                loom_model::ModelMessage::new(loom_model::MessageRole::User, "check tests"),
            ),
        );
        view.session.transcript_loaded_ordinals.insert(1);
        view.rebuild_transcript_from_loaded_messages();

        let remaining = view
            .queued_for_active_session()
            .into_iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(remaining, vec!["continue"]);

        // Once the second "continue" also arrives in the transcript, it settles.
        view.session.transcript_messages.insert(
            2,
            (
                2,
                loom_model::ModelMessage::new(loom_model::MessageRole::User, "continue"),
            ),
        );
        view.session.transcript_loaded_ordinals.insert(2);
        view.rebuild_transcript_from_loaded_messages();
        assert!(view.queued_for_active_session().is_empty());
        view
    });
}

#[gpui_kit::test]
fn cancel_queued_directions_restores_only_server_discarded_count(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let session_id = view.active_session.id;
        let run = run_snapshot(&view, AgentRunState::Executing);
        let run_id = run.id;
        view.adopt_active_run(run);

        // Case 1: server reports `count: 0` (agent already read the queued
        // direction before Cancel arrived). Strip clears, composer stays empty.
        view.push_queued_direction(session_id, "already delivered".to_owned());
        view.finish_cancel_queued_directions(
            session_id,
            Vec::new(),
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::QueuedDirectionsDiscarded {
                    run_id,
                    count: 0,
                }),
            ),
            cx,
        );
        assert!(view.queued_for_active_session().is_empty());
        assert_eq!(view.collaboration.restore_draft, None);

        // Case 2: client had 2 server-queued items plus 1 locally-unsent item;
        // server discarded only the newest 1 (the oldest was already read).
        // Restore must contain only the discarded tail + locally-unsent item.
        view.push_queued_direction(session_id, "first already read".to_owned());
        view.push_queued_direction(session_id, "second discarded".to_owned());
        view.finish_cancel_queued_directions(
            session_id,
            vec!["third unsent".to_owned()],
            ResponseEnvelope::success(
                loom_core::RequestId::new(),
                ServerResponse::Collaboration(CollaborationResponse::QueuedDirectionsDiscarded {
                    run_id,
                    count: 1,
                }),
            ),
            cx,
        );
        assert!(view.queued_for_active_session().is_empty());
        assert_eq!(
            view.collaboration.restore_draft.as_deref(),
            Some("second discarded\n\nthird unsent")
        );
        view
    });
}
