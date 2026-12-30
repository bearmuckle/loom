//! Projects-pane navigation: overlay dismissal, touch targets, and project rows.

use super::{
    CoveringSurface, LoomView, SessionSourceChoice, SessionSourceDialog,
    SessionSourceDialogPurpose, SettingsSection, responsive_layout,
};
use crate::theme::BASE_FONT_SIZE;
use gpui_kit::component::Root;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AppContext, Entity, TestAppContext, WindowHandle, point, px, size};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// Opens a 1280x800 window over a configured view and returns both.
#[allow(clippy::type_complexity)]
fn open_view_window(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&mut LoomView),
) -> (WindowHandle<Root>, Entity<LoomView>) {
    let rendered = Rc::new(RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(1280.), px(800.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.active_session.name = "loom".to_owned();
            view.sessions = vec![view.active_session.clone()];
            let session_id = view.active_session.id;
            view.session_node_ids
                .insert(session_id, view.default_backend_node_id.clone());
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

/// Opens the phone-sized window the touch-target tests need, with the session
/// drawer open so the projects pane is on screen.
#[allow(clippy::type_complexity)]
fn open_drawer_window(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<LoomView>) {
    let rendered = Rc::new(RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(390.), px(844.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.active_session.name = "loom".to_owned();
            view.sessions = vec![view.active_session.clone()];
            let session_id = view.active_session.id;
            view.session_node_ids
                .insert(session_id, view.default_backend_node_id.clone());
            view.session_drawer_open = true;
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

fn source_dialog() -> SessionSourceDialog {
    SessionSourceDialog {
        purpose: SessionSourceDialogPurpose::StartSession,
        target_node_id: String::new(),
        choice: SessionSourceChoice::Empty,
        local_directory_available: true,
        filter_subscription: None,
        repositories: Vec::new(),
        selected_repository: None,
        repositories_loading: false,
        error: None,
    }
}

/// Navigating to the project already on screen must dismiss the new-project
/// pane: the pane covers the conversation, and re-selecting the open project
/// used to be a no-op that left the user to close the pane by hand.
#[gpui_kit::test]
fn selecting_the_open_project_dismisses_the_new_project_pane(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_view_window(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(source_dialog());
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("source-dialog-pane").visible());
        window.click(("project-row", 0usize), cx);
    })
    .unwrap();
    // The list delivers its confirm event as a pending effect, so the view acts
    // on the click on the way out of the frame.
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            view.read(cx).dialogs.source.is_none(),
            "selecting the open project must close the new-project pane"
        );
        assert!(window.try_find("source-dialog-pane").is_none());
    })
    .unwrap();
}

/// The same click must return from Settings and from the archived-sessions
/// surface, which both cover the conversation the same way.
#[gpui_kit::test]
fn selecting_the_open_project_dismisses_settings_and_the_archived_surface(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_view_window(cx, |view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("settings-content").visible());
        window.click(("project-row", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            !view.read(cx).settings_open(),
            "selecting the open project must close Settings"
        );
        assert!(window.try_find("settings-content").is_none());
    })
    .unwrap();
}

/// Reaching a project that is not on screen still works through the same pane:
/// the click switches sessions and dismisses the overlay on top.
#[gpui_kit::test]
fn selecting_another_project_still_switches_sessions(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let rendered = Rc::new(RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(1280.), px(800.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.active_session.name = "first".to_owned();
            let mut second = view.active_session.clone();
            second.id = loom_core::AgentSessionId::new();
            second.name = "second".to_owned();
            for session in [&view.active_session, &second] {
                view.session_node_ids
                    .insert(session.id, view.default_backend_node_id.clone());
            }
            view.sessions = vec![view.active_session.clone(), second];
            view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
            view
        });
        *rendered_for_window.borrow_mut() = Some(view.clone());
        gpui_kit::component::Root::new(view, window, cx)
    });
    let view = rendered.borrow().as_ref().unwrap().clone();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("project-row", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(view.read(cx).active_session.name, "second");
        assert!(!view.read(cx).settings_open());
    })
    .unwrap();
}

/// The pane's three icon actions are the only way to reach a new project, the
/// archived sessions, and settings, so their hit box is the control's square:
/// finger-sized on a phone, and never smaller than a comfortable target on a
/// layout that reports a desktop width. A tap near the edge of that square must
/// reach the action, which is what "the hitbox is off" describes.
#[gpui_kit::test]
fn pane_header_actions_are_tappable_squares_on_a_phone(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_drawer_window(cx);
    let actions = [
        ("new-session", "source-dialog-pane"),
        ("archived-sessions", "archived-sessions-dialog"),
        ("settings-button", "settings-content"),
    ];
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for (action, surface) in actions {
            if window.try_find("mobile-session-drawer").is_none() {
                window.click("open-session-drawer", cx);
                window.render_frame(cx);
            }
            let bounds = window.find(action).bounds();
            assert_eq!(
                bounds.size.width,
                px(44.),
                "{action} is not a finger-sized square: {bounds:?}"
            );
            assert_eq!(
                bounds.size.height,
                px(44.),
                "{action} is not a finger-sized square: {bounds:?}"
            );
            // The tapped point is inside the control's own box, so it must reach
            // the action instead of the row behind it.
            window.click_at(action, point(px(1.), px(1.)), cx);
            window.render_frame(cx);
            assert!(
                window.find(surface).visible(),
                "a tap in the corner of {action} must open {surface}"
            );
            view.update(cx, |view, cx| {
                view.dismiss_surfaces();
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find(surface).is_none());
        }
    })
    .unwrap();
}

/// On a wider layout the three actions keep a comfortable square instead of
/// collapsing to the text-row size, which is what a phone in landscape or a
/// tablet gets.
#[gpui_kit::test]
fn pane_header_actions_keep_a_touchable_square_on_a_desktop_layout(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, _) = open_view_window(cx, |_| {});
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for action in ["new-session", "archived-sessions", "settings-button"] {
            let bounds = window.find(action).bounds();
            assert_eq!(
                bounds.size.width, bounds.size.height,
                "{action} is not square: {bounds:?}"
            );
            assert!(
                bounds.size.width >= px(32.),
                "{action} is too small to tap on a wide layout: {bounds:?}"
            );
        }
    })
    .unwrap();
}

/// Both pane headers draw bare icon actions, so the conversation header's
/// actions must keep the projects pane's square. They called `small()` on a
/// desktop layout instead, which shrank them to the text-row size and left the
/// two headers visibly out of step.
#[gpui_kit::test]
fn conversation_header_actions_match_the_projects_pane_actions(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, _) = open_view_window(cx, |_| {});
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let pane_action = window.find("new-session").bounds();
        for action in ["session-sources", "toggle-review-sidebar"] {
            let bounds = window.find(action).bounds();
            assert_eq!(
                bounds.size.width, pane_action.size.width,
                "{action} is not the projects pane's width: {bounds:?} against {pane_action:?}"
            );
            assert_eq!(
                bounds.size.height, pane_action.size.height,
                "{action} is not the projects pane's height: {bounds:?} against {pane_action:?}"
            );
        }
    })
    .unwrap();
}

/// A project row is two lines: its name and the main source it was created
/// from, so the list says where each project lives without opening it.
#[gpui_kit::test]
fn project_rows_show_the_main_source_under_the_name(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_view_window(cx, |view| {
        let session_id = view.active_session.id;
        view.session_sources
            .insert(session_id, "bearmuckle/loom".to_owned());
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let name = window.find(("project-name", 0usize));
        let source = window.find(("project-detail", 0usize));
        assert_eq!(name.label(), Some("loom"));
        assert_eq!(source.label(), Some("bearmuckle/loom"));
        let row = window.find(("project-row", 0usize)).bounds();
        // The two lines stack, and both stay inside the row.
        assert!(
            name.bounds().bottom() <= source.bounds().top() + px(1.),
            "name {name:?} and source {source:?} are not stacked"
        );
        assert!(source.bounds().bottom() <= row.bottom() + px(1.));
        assert_eq!(view.read(cx).session_sources.len(), 1);
    })
    .unwrap();
}

/// A project whose source is not known yet still reads as two lines: the second
/// line says when it was last active instead of disappearing and shifting the
/// list.
#[gpui_kit::test]
fn project_rows_without_a_known_source_keep_the_second_line(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, _) = open_view_window(cx, |_| {});
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let source = window.find(("project-detail", 0usize));
        assert!(source.visible());
        assert!(
            source
                .label()
                .is_some_and(|label| label.starts_with("updated ")),
            "unexpected second line: {:?}",
            source.label()
        );
    })
    .unwrap();
}

/// A delegated agent is not asked where it came from: it appears under its
/// project's own row, which carries the project's source. Standalone projects
/// are asked, and the number of lookups per refresh is bounded.
#[gpui_kit::test]
fn source_lookups_skip_delegated_agents_and_stay_bounded(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_view_window(cx, |_| {});
    cx.update_window(handle.into(), |_, _, cx| {
        view.update(cx, |view, _| {
            // A project whose snapshot lists the second session as its agent.
            let root_id = view.active_session.id;
            let child_id = loom_core::AgentSessionId::new();
            let mut child = view.active_session.clone();
            child.id = child_id;
            child.name = "agent".to_owned();
            view.sessions.push(child);
            let project_id = loom_core::ProjectId::from_uuid(*root_id.as_uuid());
            view.project_tree_snapshots = vec![loom_core::ProjectSnapshot {
                project_id,
                root_session_id: root_id,
                parent_project_id: None,
                agents: vec![
                    agent_record(root_id, project_id, None, 1),
                    agent_record(child_id, project_id, Some(root_id), 2),
                ],
                tasks: Vec::new(),
                worktrees: Vec::new(),
            }];
            // Only the project root is looked up; the agent inherits its
            // project's source. The window may already have run a frame, so the
            // per-refresh bookkeeping starts clean here.
            view.session_sources.clear();
            view.session_source_lookups.clear();
            assert_eq!(view.session_source_lookup_candidates(), vec![root_id]);

            // A project that already has a source, or has already been asked,
            // is not asked again.
            view.session_sources
                .insert(root_id, "bearmuckle/loom".to_owned());
            assert!(view.session_source_lookup_candidates().is_empty());
            view.session_sources.clear();
            view.session_source_lookups.insert(root_id, (None, None));
            assert!(view.session_source_lookup_candidates().is_empty());

            // Standalone projects are all looked up, up to the refresh bound.
            view.project_tree_snapshots.clear();
            view.session_source_lookups.clear();
            for _ in 0..8 {
                let mut session = view.active_session.clone();
                session.id = loom_core::AgentSessionId::new();
                view.sessions.push(session);
            }
            // Every standalone session fits in one read.
            assert_eq!(view.session_source_lookup_candidates().len(), 10);
        });
    })
    .unwrap();
}

/// Delayed replies model browser transport overlap rather than the synchronous
/// in-memory backend. Repeated renders/refreshes must not enqueue another job.
#[gpui_kit::test]
fn source_discovery_is_single_flight_and_drains_all_rows(cx: &mut TestAppContext) {
    use loom_protocol::{
        ClientRequest, RepositoryRequest, RepositoryResponse, ResponseEnvelope, ServerResponse,
    };

    let (backend, jobs) = crate::backend_host::BackendWorker::deferred_for_test();
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.sessions.clear();
        for _ in 0..12 {
            let mut session = view.active_session.clone();
            session.id = loom_core::AgentSessionId::new();
            view.session_node_ids
                .insert(session.id, view.default_backend_node_id.clone());
            view.sessions.push(session);
        }
        let cached_id = view.sessions[10].id;
        view.session_sources.insert(cached_id, "cached".to_owned());
        let root_id = view.sessions[0].id;
        let child_id = view.sessions[11].id;
        let project_id = loom_core::ProjectId::from_uuid(*root_id.as_uuid());
        view.project_tree_snapshots = vec![loom_core::ProjectSnapshot {
            project_id,
            root_session_id: root_id,
            parent_project_id: None,
            agents: vec![agent_record(child_id, project_id, Some(root_id), 2)],
            tasks: Vec::new(),
            worktrees: Vec::new(),
        }];
        view.refresh_session_source_labels(cx);
        view
    });
    let ids = cx.update(|cx| {
        view.read(cx)
            .sessions
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>()
    });
    // One read names every row, answered once for all of them.
    let job = jobs.try_recv().expect("one read for every row");
    assert!(matches!(job.request.request,
        ClientRequest::Repository(RepositoryRequest::ListSessionSources { ref session_ids })
            if session_ids == &ids[..10].to_vec()));
    for _ in 0..20 {
        view.update(cx, |view, cx| view.refresh_session_source_labels(cx));
    }
    cx.run_until_parked();
    assert!(jobs.try_recv().is_err(), "source read overlapped");
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Repository(RepositoryResponse::SessionSources {
                sources: ids[..10]
                    .iter()
                    .enumerate()
                    .map(|(index, session_id)| loom_core::SessionSource {
                        session_id: *session_id,
                        source: (index != 9)
                            .then(|| format!("https://github.com/owner/source-{index}.git")),
                    })
                    .collect(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();
    for _ in 0..20 {
        view.update(cx, |view, cx| view.refresh_session_source_labels(cx));
    }
    cx.run_until_parked();
    assert!(
        jobs.try_recv().is_err(),
        "completed discovery must stay cached"
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(!view.session_source_request_in_flight);
        assert_eq!(view.session_source_lookups.len(), 10);
        assert_eq!(view.session_sources.len(), 10);
        for (index, id) in ids[..9].iter().enumerate() {
            // Shortened like every other way a row learns its source.
            assert_eq!(view.session_sources[id], format!("owner/source-{index}"));
        }
        assert!(!view.session_sources.contains_key(&ids[9]));
        assert_eq!(view.session_sources[&ids[10]], "cached");
        assert!(!view.session_source_lookups.contains_key(&ids[11]));
    });
}

#[gpui_kit::test]
fn source_discovery_advances_after_failed_or_unexpected_replies(cx: &mut TestAppContext) {
    use loom_protocol::{RepositoryResponse, ResponseEnvelope, ServerResponse};

    let (backend, jobs) = crate::backend_host::BackendWorker::deferred_for_test();
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.sessions.clear();
        for _ in 0..4 {
            let mut session = view.active_session.clone();
            session.id = loom_core::AgentSessionId::new();
            view.session_node_ids
                .insert(session.id, view.default_backend_node_id.clone());
            view.sessions.push(session);
        }
        view.refresh_session_source_labels(cx);
        view
    });
    // A refused read leaves its rows answered for, so the list does not retry
    // every render, and the next render asks for what is left.
    let job = jobs.try_recv().expect("one read for every row");
    assert!(jobs.try_recv().is_err());
    job.reply
        .send(ResponseEnvelope::failure(
            job.request.request_id,
            loom_core::LoomError::invalid_request("test failure"),
        ))
        .unwrap();
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert!(!view.session_source_request_in_flight);
        assert_eq!(view.session_source_lookups.len(), 4);
        view.refresh_session_source_labels(cx);
    });
    assert!(
        jobs.try_recv().is_err(),
        "answered rows are not asked again"
    );

    // An answer that names no source still records the rows as looked up.
    view.update(cx, |view, _| view.session_source_lookups.clear());
    view.update(cx, |view, cx| view.refresh_session_source_labels(cx));
    let job = jobs.try_recv().expect("the rows are asked again");
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Repository(RepositoryResponse::SessionSources {
                sources: Vec::new(),
            }),
        ))
        .unwrap();
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert!(!view.session_source_request_in_flight);
        assert_eq!(view.session_source_lookups.len(), 4);
        view.refresh_session_source_labels(cx);
    });
    assert!(jobs.try_recv().is_err());
}

/// One agent record of a project snapshot.
fn agent_record(
    session_id: loom_core::AgentSessionId,
    project_id: loom_core::ProjectId,
    parent_session_id: Option<loom_core::AgentSessionId>,
    depth: u8,
) -> loom_core::ProjectAgentRecord {
    loom_core::ProjectAgentRecord {
        session_id,
        project_id,
        parent_session_id,
        depth,
        state: loom_core::AgentSessionState::Idle,
        task_summary: None,
        output_cursor: loom_core::EventSequence::default(),
        updated_at: loom_core::Timestamp::from_unix_millis(1),
    }
}

/// On a phone the projects pane is a drawer that covers the conversation, so an
/// action that opens a full-surface pane has to dismiss the drawer. Otherwise
/// the pane opens behind the drawer: the tap looks like it did nothing until a
/// later tap closes the drawer and reveals the pane that was opened first.
#[gpui_kit::test]
fn pane_actions_reveal_the_surface_they_open_on_a_phone(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = open_drawer_window(cx);
    let actions = [
        ("new-session", "source-dialog-pane"),
        ("archived-sessions", "archived-sessions-dialog"),
        ("settings-button", "settings-content"),
    ];
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for (action, surface) in actions {
            if window.try_find("mobile-session-drawer").is_none() {
                window.click("open-session-drawer", cx);
                window.render_frame(cx);
            }
            window.click(action, cx);
            window.render_frame(cx);
            assert!(
                window.try_find("mobile-session-drawer").is_none(),
                "tapping {action} must dismiss the drawer so {surface} is on screen"
            );
            assert!(window.find(surface).visible(), "{surface} must be shown");
            view.update(cx, |view, cx| {
                view.dismiss_surfaces();
                cx.notify();
            });
            window.render_frame(cx);
        }
    })
    .unwrap();
}

/// A width that leaves the phone layout must not leave two copies of the pane
/// actions on screen. The phone drawer and the fixed side panel carry the same
/// element ids, so while both are present a tap can resolve to the copy behind
/// the drawer and run the wrong action.
#[gpui_kit::test]
fn pane_actions_stay_targeted_after_the_width_leaves_the_phone_layout(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let rendered = Rc::new(RefCell::new(None));
    let rendered_for_window = rendered.clone();
    // A phone in landscape is wider than the phone breakpoint, so the fixed
    // side panel renders; the drawer state carried over from portrait.
    let handle = cx.open_window(size(px(844.), px(390.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.sessions = vec![view.active_session.clone()];
            view.session_drawer_open = true;
            view
        });
        *rendered_for_window.borrow_mut() = Some(view.clone());
        gpui_kit::component::Root::new(view, window, cx)
    });
    let view = rendered
        .borrow_mut()
        .take()
        .expect("the window built the view");
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("mobile-session-drawer").is_none(),
            "the phone drawer must not stay over the side panel"
        );
        window.click("settings-button", cx);
        window.render_frame(cx);
        assert!(view.read(cx).settings_open(), "settings must be the action");
        assert!(
            view.read(cx).dialogs.source.is_none(),
            "a tap on settings must not open the new-project pane"
        );
    })
    .unwrap();
}

#[test]
fn the_pane_project_name_ignores_the_larger_default_base() {
    let desktop = responsive_layout(px(1280.));
    let phone = responsive_layout(px(390.));
    // The default 100% renders what the previous 105% rendered: a compact base
    // of 14 grown by 5%.
    assert!(
        (BASE_FONT_SIZE - 14.7).abs() < 0.001,
        "default base changed: {BASE_FONT_SIZE}"
    );
    // The project name stays at 0.8125rem of the base of 14 that predates that
    // change, so the larger default does not enlarge it.
    let project_name_px = desktop.project_row_font_size().0 * BASE_FONT_SIZE;
    assert!(
        (project_name_px - 11.375).abs() < 0.001,
        "project name size changed: {project_name_px}"
    );
    // Everything else keeps the larger default.
    assert!(desktop.nav_row_font_size().0 * BASE_FONT_SIZE > project_name_px);
    // The phone row is already pinned in pixels, so it needs no adjustment.
    assert_eq!(phone.project_row_font_size().0, phone.nav_row_font_size().0);
    assert!(phone.project_row_font_size().0 > desktop.project_row_font_size().0);
}

/// Every icon-only action in the projects header and session header must expose
/// both an AccessKit label and a tooltip description, and Archive must be
/// spatially and visually separated from New in both headers.
#[gpui_kit::test]
fn header_toolbar_actions_have_accessible_names_and_separate_archive_from_new(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let (handle, _) = open_view_window(cx, |_| {});
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        for (id, expected) in [
            ("new-session", "New project"),
            ("archived-sessions", "Archived sessions"),
            ("settings-button", "Settings"),
            ("new-sub-project", "New sub project"),
            ("session-sources", "Session sources"),
            ("archive-project", "Archive project"),
            ("toggle-review-sidebar", "Toggle side panel"),
        ] {
            let button = window.find(id);
            assert!(button.visible(), "{id} should be visible");
            assert_eq!(
                button.label(),
                Some(expected),
                "{id} must expose its AccessKit label"
            );
            assert_eq!(
                window.find_by_label(expected).bounds(),
                button.bounds(),
                "{id} must be queryable by its AccessKit name {expected:?}"
            );
            assert_eq!(
                button.description(),
                Some(expected),
                "{id} must expose its tooltip description"
            );
            let bounds = button.bounds();
            assert_eq!(bounds.size.width, bounds.size.height, "{id} stays square");
            assert!(
                bounds.size.width >= px(32.),
                "{id} keeps a usable hit target: {bounds:?}"
            );
        }

        // Project header: New sits beside the Projects heading while Archived
        // sessions and Settings sit on the trailing edge.
        let new_project = window.find("new-session").bounds();
        let archived = window.find("archived-sessions").bounds();
        let settings = window.find("settings-button").bounds();
        assert!(
            archived.left() - new_project.right() > px(16.),
            "New project ({new_project:?}) must be spatially separated from Archived sessions ({archived:?})"
        );
        assert!(archived.right() <= settings.left());

        // Session header: New sub project and Session sources precede a
        // separator, followed by Archive project, another separator, and the
        // side-panel toggle.
        let new_sub = window.find("new-sub-project").bounds();
        let sources = window.find("session-sources").bounds();
        let archive_sep = window.find("session-header-archive-separator").bounds();
        let archive_project = window.find("archive-project").bounds();
        let panel_sep = window.find("session-header-panel-separator").bounds();
        let toggle_panel = window.find("toggle-review-sidebar").bounds();
        assert!(new_sub.right() <= sources.left());
        assert!(sources.right() <= archive_sep.left());
        assert!(archive_sep.right() <= archive_project.left());
        assert!(archive_project.right() <= panel_sep.left());
        assert!(panel_sep.right() <= toggle_panel.left());
        assert!(
            archive_project.left() - new_sub.right() >= sources.size.width,
            "Archive project ({archive_project:?}) must not sit next to New sub project ({new_sub:?})"
        );
        assert!(toggle_panel.right() <= window.viewport_size().width);
    })
    .unwrap();
}

/// On a phone viewport the session header keeps Projects, the project-actions
/// overflow menu, and the side-panel toggle inside the viewport at finger-sized
/// hit targets while leaving ample room for the session title.
#[gpui_kit::test]
fn session_header_actions_fit_at_phone_width_with_archive_separated(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.active_session.name = "A long project name that truncates cleanly".to_owned();
            view.sessions = vec![view.active_session.clone()];
            let session_id = view.active_session.id;
            view.session_node_ids
                .insert(session_id, view.default_backend_node_id.clone());
            view
        });
        Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.viewport_size();
        let mut previous_right = px(0.);
        for id in [
            "open-session-drawer",
            "session-more-actions",
            "toggle-review-sidebar",
        ] {
            let button = window.find(id);
            assert!(button.visible(), "{id} must be visible on phone");
            let bounds = button.bounds();
            assert_eq!(bounds.size.width, px(44.), "{id} phone width: {bounds:?}");
            assert_eq!(bounds.size.height, px(44.), "{id} phone height: {bounds:?}");
            assert!(
                bounds.right() <= viewport.width,
                "{id} overflowed phone viewport: {bounds:?}"
            );
            assert!(bounds.left() >= previous_right);
            previous_right = bounds.right();
        }
        // Individual desktop-only header buttons stay tucked into the overflow menu.
        assert!(window.try_find("new-sub-project").is_none());
        assert!(window.try_find("session-sources").is_none());
        assert!(window.try_find("archive-project").is_none());
        let drawer = window.find("open-session-drawer").bounds();
        let more = window.find("session-more-actions").bounds();
        assert!(
            more.left() - drawer.right() >= px(180.),
            "phone header should leave readable width for the title: drawer={drawer:?}, more={more:?}"
        );
    })
    .unwrap();
}

/// Hovering each icon-only toolbar action shows its managed tooltip after the
/// hover delay and hides it once the pointer leaves.
#[gpui_kit::test]
fn header_toolbar_buttons_show_tooltips_on_hover(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (handle, _) = open_view_window(cx, |_| {});
    for id in [
        "new-session",
        "archived-sessions",
        "settings-button",
        "new-sub-project",
        "session-sources",
        "archive-project",
        "toggle-review-sidebar",
    ] {
        let quads_immediately_after_hover = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.hover(id, cx);
                window.painted_quads().len()
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        let quads_with_tooltip = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.painted_quads().len()
            })
            .unwrap();
        assert!(
            quads_with_tooltip > quads_immediately_after_hover,
            "hovering {id} should paint a tooltip after the show delay ({quads_with_tooltip} <= {quads_immediately_after_hover})"
        );
        // Move the pointer off the toolbar and wait out the grace period so the
        // next button starts from a clean hover-delay cycle.
        cx.update_window(handle.into(), |_, window, cx| {
            window.hover("window-titlebar", cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn the_sidebar_offers_a_restart_once_a_client_update_is_installed(cx: &mut TestAppContext) {
    use crate::view::client_update::UpdateNotice;

    cx.update(gpui_kit::init);
    let (handle, view) = open_view_window(cx, |_| {});
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("client-update-restart").is_none(),
            "no notice without an update"
        );
    })
    .unwrap();

    view.update(cx, |view, cx| {
        view.client_update = Some(UpdateNotice::Ready {
            tag: "v9.0.0".to_owned(),
            relaunch: std::path::PathBuf::from("/nonexistent/loom-ui"),
        });
        cx.notify();
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let button = window.find("client-update-restart");
        assert!(button.visible());
        assert_eq!(button.label(), Some("Restart to update to v9.0.0"));
    })
    .unwrap();

    // A relaunch that cannot start keeps this client running with the notice.
    view.update(cx, |view, cx| {
        view.restart_into_update(cx);
        assert!(view.client_update.is_some());
    });

    view.update(cx, |view, cx| {
        view.client_update = Some(UpdateNotice::Available {
            tag: "v9.0.0".to_owned(),
        });
        cx.notify();
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("client-update-restart").is_none());
    })
    .unwrap();
}
