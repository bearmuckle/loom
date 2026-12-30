//! System notifications for finished agents and questions.

use gpui_kit::{Entity, SystemNotificationResponse, TestAppContext, px, size};
use loom_core::{AgentSessionState, EventSequence, ProjectAgentRecord, ProjectId, Timestamp};
use loom_protocol::{ServerEvent, ServerEventEnvelope};

use super::*;

/// A view with its open session and one other session, `Background`.
fn view_with_a_background_session(cx: &mut TestAppContext) -> (Entity<LoomView>, AgentSessionId) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        // The platform drops notifications from an app that has not said who
        // it is, which `main` does at startup.
        cx.set_app_identity(crate::NATIVE_APP_ID, "Loom");
    });
    let background = AgentSessionId::new();
    let rendered = std::rc::Rc::new(std::cell::RefCell::new(None));
    let rendered_for_window = rendered.clone();
    cx.open_window(size(px(1280.), px(800.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.active_session.name = "Open".to_owned();
            let mut other = view.active_session.clone();
            other.id = background;
            other.name = "Background".to_owned();
            view.sessions = vec![view.active_session.clone(), other];
            let node_id = view.default_backend_node_id.clone();
            for session_id in [view.active_session.id, background] {
                view.session_node_ids.insert(session_id, node_id.clone());
            }
            view.workspace_feed_live = true;
            view
        });
        *rendered_for_window.borrow_mut() = Some(view.clone());
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.run_until_parked();
    let view = rendered.borrow_mut().take().unwrap();
    (view, background)
}

fn moved(
    sequence: u64,
    session_id: AgentSessionId,
    state: AgentSessionState,
) -> ServerEventEnvelope {
    ServerEventEnvelope {
        sequence: EventSequence::new(sequence),
        session_id,
        event: ServerEvent::AgentSessionStateChanged {
            previous: AgentSessionState::Executing,
            current: state,
        },
    }
}

fn apply(cx: &mut TestAppContext, view: &Entity<LoomView>, events: Vec<ServerEventEnvelope>) {
    view.update(cx, |view, cx| {
        let node_id = view.default_backend_node_id.clone();
        view.apply_workspace_lifecycle_events(&node_id, events, cx);
    });
}

fn bodies(cx: &mut TestAppContext) -> Vec<(String, String)> {
    cx.shown_system_notifications()
        .iter()
        .map(|shown| (shown.title.to_string(), shown.body.to_string()))
        .collect()
}

#[gpui_kit::test]
fn a_finished_or_waiting_agent_is_announced_with_its_session_name(cx: &mut TestAppContext) {
    let (view, background) = view_with_a_background_session(cx);

    for (sequence, state) in [
        AgentSessionState::Completed,
        AgentSessionState::Failed,
        AgentSessionState::NeedsInput,
        AgentSessionState::AwaitingApproval,
        // Neither of these asks anything of the person.
        AgentSessionState::Paused,
        AgentSessionState::Cancelled,
    ]
    .into_iter()
    .enumerate()
    {
        apply(
            cx,
            &view,
            vec![moved(sequence as u64 + 1, background, state)],
        );
    }

    let expected = [
        "Agent finished",
        "Agent failed",
        "Agent has a question",
        "Agent is waiting for approval",
    ]
    .map(|body| ("Background".to_owned(), body.to_owned()));
    assert_eq!(bodies(cx), expected);
}

#[gpui_kit::test]
fn history_answered_questions_and_a_disabled_setting_stay_quiet(cx: &mut TestAppContext) {
    let (view, background) = view_with_a_background_session(cx);

    view.update(cx, |view, _| view.workspace_feed_live = false);
    apply(
        cx,
        &view,
        vec![moved(1, background, AgentSessionState::Completed)],
    );
    view.update(cx, |view, _| view.workspace_feed_live = true);

    // Asked and answered within one read.
    apply(
        cx,
        &view,
        vec![
            moved(2, background, AgentSessionState::NeedsInput),
            ServerEventEnvelope {
                sequence: EventSequence::new(3),
                session_id: background,
                event: ServerEvent::AgentSessionStateChanged {
                    previous: AgentSessionState::NeedsInput,
                    current: AgentSessionState::Executing,
                },
            },
        ],
    );

    view.update(cx, |view, cx| view.set_notifications(false, cx));
    apply(
        cx,
        &view,
        vec![moved(4, background, AgentSessionState::Completed)],
    );

    assert!(bodies(cx).is_empty(), "{:?}", bodies(cx));
}

#[gpui_kit::test]
fn the_session_on_screen_is_announced_only_when_the_window_is_not_looked_at(
    cx: &mut TestAppContext,
) {
    let (view, _) = view_with_a_background_session(cx);
    let open = view.update(cx, |view, _| {
        view.window_active = true;
        view.active_session.id
    });

    apply(
        cx,
        &view,
        vec![moved(1, open, AgentSessionState::NeedsInput)],
    );
    assert!(bodies(cx).is_empty());

    view.update(cx, |view, _| view.window_active = false);
    apply(
        cx,
        &view,
        vec![moved(2, open, AgentSessionState::Completed)],
    );
    assert_eq!(bodies(cx).len(), 1);

    // Hidden counts as not looking, whatever the focus says.
    view.update(cx, |view, cx| {
        view.window_active = true;
        view.set_page_hidden(true, cx);
    });
    apply(cx, &view, vec![moved(3, open, AgentSessionState::Failed)]);
    assert_eq!(bodies(cx).len(), 2);
}

#[gpui_kit::test]
fn a_delegated_agent_is_announced_only_when_it_needs_the_person(cx: &mut TestAppContext) {
    let (view, child) = view_with_a_background_session(cx);
    view.update(cx, |view, _| {
        let root = view.active_session.id;
        let project_id = ProjectId::from_uuid(*root.as_uuid());
        view.project_tree_snapshots = vec![loom_core::ProjectSnapshot {
            project_id,
            root_session_id: root,
            parent_project_id: None,
            agents: vec![ProjectAgentRecord {
                session_id: child,
                project_id,
                parent_session_id: Some(root),
                depth: 2,
                state: AgentSessionState::Executing,
                task_summary: None,
                output_cursor: EventSequence::default(),
                updated_at: Timestamp::from_unix_millis(1),
            }],
            tasks: Vec::new(),
            worktrees: Vec::new(),
        }];
    });

    apply(
        cx,
        &view,
        vec![moved(1, child, AgentSessionState::Completed)],
    );
    assert!(bodies(cx).is_empty());
    apply(
        cx,
        &view,
        vec![moved(2, child, AgentSessionState::NeedsInput)],
    );
    assert_eq!(bodies(cx).len(), 1);
}

#[gpui_kit::test]
fn clicking_a_notification_opens_its_session(cx: &mut TestAppContext) {
    let (view, background) = view_with_a_background_session(cx);
    view.update(cx, |view, _| assert_ne!(view.active_session.id, background));
    apply(
        cx,
        &view,
        vec![moved(1, background, AgentSessionState::Completed)],
    );
    let tag = cx.shown_system_notifications()[0].tag.clone();

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag,
        action_id: None,
    });
    cx.run_until_parked();

    view.update(cx, |view, _| assert_eq!(view.active_session.id, background));
}

/// Against a real worker: a run that finishes in another session reaches the
/// desktop through the workspace feed, and what happened before the client
/// connected does not.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn a_run_finishing_on_the_worker_is_announced(cx: &mut TestAppContext) {
    use super::session_switch_tests::finished_session;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_app_identity(crate::NATIVE_APP_ID, "Loom");
    });
    let backend = crate::local_backend::OwnedBackend::new();
    let connection = ClientConnection::InProcess(Box::new(backend.connect()));
    let negotiation = crate::connection::negotiate(&connection).unwrap();
    let workspace = crate::connection::create_workspace(&connection, "Notify").unwrap();
    let open = finished_session(&connection, workspace.id, "open");

    let view_connection = connection.clone();
    let opened = open.clone();
    let protocol_version = negotiation.protocol_version;
    let handle = cx.open_window(size(px(1280.), px(800.)), move |_, cx| {
        let options = UiOptions {
            project: None,
            task: String::new(),
            model: ModelId::new("deterministic/demo"),
            remote: None,
            token: None,
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        let mut view = LoomView::initialize_from_connection(
            &options,
            view_connection,
            cx.focus_handle(),
            crate::view::lifecycle::init::ConnectionInitOptions {
                workspace_root: std::path::PathBuf::new(),
                demo_workspace: false,
                remote_cleanup_guard: None,
                discover_models: false,
                server_protocol_version: Some(protocol_version),
                backend_endpoint: None,
                local_worker: true,
            },
        )
        .unwrap();
        view.owned_backend = Some(backend);
        view.workers.entries.clear();
        view.select_session(opened, cx);
        view
    });
    cx.run_until_parked();
    let view = cx
        .update_window(handle.into(), |_, window, _| {
            window.root::<LoomView>().unwrap().unwrap()
        })
        .unwrap();
    view.update(cx, |view, cx| view.poll_workspace_feed_once(cx));
    cx.run_until_parked();
    assert!(
        cx.shown_system_notifications().is_empty(),
        "history is not announced"
    );

    let later = finished_session(&connection, workspace.id, "later");
    view.update(cx, |view, cx| view.poll_workspace_feed_once(cx));
    cx.run_until_parked();

    let shown = cx.shown_system_notifications();
    assert!(
        shown.iter().any(|notification| {
            notification.tag.ends_with(&later.id.to_string())
                && notification.body == "Agent finished"
        }),
        "{shown:?}"
    );
}
