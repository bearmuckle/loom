//! Switching between sessions keeps the one left behind and reopens it from
//! there.

use gpui_kit::{TestAppContext, px, size};

use super::session_load_tests::wait_for_session_state;
use super::*;

/// A session with one finished `deterministic/demo` run.
#[cfg(not(target_family = "wasm"))]
pub(super) fn finished_session(
    connection: &ClientConnection,
    workspace_id: WorkspaceId,
    name: &str,
) -> AgentSessionSnapshot {
    let session =
        crate::connection::create_session_in_workspace(connection, workspace_id, name).unwrap();
    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id: session.id,
            task: format!("finish a run in {name}"),
            model: ModelId::new("deterministic/demo"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    assert!(
        matches!(
            started.result,
            Ok(ServerResponse::Run(RunResponse::AgentRunStarted(_)))
        ),
        "{:?}",
        started.result
    );
    wait_for_session_state(connection, session.id, AgentSessionState::Completed);
    session
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn returning_to_a_session_restores_it_without_reloading(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let backend = crate::local_backend::OwnedBackend::new();
    let connection = ClientConnection::InProcess(Box::new(backend.connect()));
    let negotiation = crate::connection::negotiate(&connection).unwrap();
    let workspace = crate::connection::create_workspace(&connection, "Switch").unwrap();
    let first = finished_session(&connection, workspace.id, "first");
    let second = finished_session(&connection, workspace.id, "second");

    let view_connection = connection.clone();
    let opened = first.clone();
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
                workspace_root: PathBuf::new(),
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

    let (first_timeline, first_cursor, first_run) = view.update(cx, |view, _| {
        assert!(!view.conversation_opening, "the first open finished");
        // A choice the user made, which no load reproduces.
        view.session.plan_collapsed = true;
        (view.timeline.len(), view.after_sequence, view.active_run_id)
    });
    assert!(first_timeline > 0);
    assert!(first_cursor.is_some());

    // Leaving keeps the first session; the second opens from the worker.
    view.update(cx, |view, cx| {
        view.select_session(second.clone(), cx);
        assert_eq!(view.session_cache.len(), 1, "the first session is kept");
        assert!(
            !view.session.plan_collapsed,
            "an unkept session starts from its defaults"
        );
        assert_eq!(view.active_session.id, second.id);
        assert!(
            view.collaboration.identity_loaded,
            "the connection's identity survives a switch on the same worker"
        );
    });
    cx.run_until_parked();
    let second_timeline = view.update(cx, |view, _| {
        assert_eq!(view.active_session.id, second.id);
        assert_ne!(view.active_run_id, first_run);
        view.timeline.len()
    });
    assert!(second_timeline > 0);

    // Returning puts the first session back at once, at the cursor it was left
    // at, with nothing to rebuild.
    view.update(cx, |view, cx| {
        view.select_session(first.clone(), cx);
        assert!(!view.conversation_opening, "a kept session is not reopened");
        assert!(
            view.session.plan_collapsed,
            "the kept session keeps its view state"
        );
        assert_eq!(view.timeline.len(), first_timeline);
        assert_eq!(view.after_sequence, first_cursor);
        assert_eq!(view.active_run_id, first_run);
        assert_eq!(view.session_cache.len(), 1, "the second session is kept");
    });
    cx.run_until_parked();
    view.update(cx, |view, _| {
        assert_eq!(view.active_session.id, first.id);
        assert_eq!(view.timeline.len(), first_timeline);
        assert!(view.after_sequence >= first_cursor);
    });

    // A sign-out forgets what kept sessions showed.
    view.update(cx, |view, cx| {
        view.session_cache.clear();
        view.select_session(second.clone(), cx);
        assert!(
            !view.session.plan_collapsed,
            "a forgotten session is rebuilt from the worker"
        );
    });
    cx.run_until_parked();
}
