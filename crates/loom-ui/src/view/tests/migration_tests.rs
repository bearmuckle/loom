//! Moving a project to another worker from the client.

use super::*;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, px, size};

use crate::view::migration::MigrationPhase;

/// A persistent in-process worker with one workspace and one project in it.
struct Worker {
    connection: ClientConnection,
    workspace_id: WorkspaceId,
    dir: std::path::PathBuf,
}

fn worker(name: &str) -> Worker {
    let dir = std::env::temp_dir().join(format!("loom-ui-migration-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let backend = loom_server::InProcessBackend::new_persistent(dir.join("state.sqlite")).unwrap();
    let connection = ClientConnection::InProcess(Box::new(backend.connect()));
    crate::connection::negotiate(&connection).unwrap();
    let workspace_id = crate::connection::create_workspace(&connection, name)
        .unwrap()
        .id;
    Worker {
        connection,
        workspace_id,
        dir,
    }
}

fn node_entry(id: u64, node_id: &str, connection: &ClientConnection) -> WorkerNodeEntry {
    let mut entry = connection_placeholder(
        id,
        format!("ws://{node_id}.example:8765"),
        WorkerConnectionState::Connected,
        None,
    );
    entry.status.node_id = node_id.to_owned();
    entry.status.online = true;
    entry.connection = Some(connection.clone());
    entry
}

#[gpui_kit::test]
fn a_project_moves_to_another_worker_and_is_archived_on_the_first(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = worker("source");
    let target = worker("target");
    let project = crate::connection::create_session_in_workspace(
        &source.connection,
        source.workspace_id,
        "Checkout flow",
    )
    .unwrap();
    let project_id = project.id;

    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.default_backend_node_id = "source-node".to_owned();
        view.node_backends.insert(
            "source-node".to_owned(),
            BackendWorker::spawn(source.connection.clone()),
        );
        view.node_backends.insert(
            "target-node".to_owned(),
            BackendWorker::spawn(target.connection.clone()),
        );
        view.worker_nodes
            .push(node_entry(60, "source-node", &source.connection));
        view.worker_nodes
            .push(node_entry(61, "target-node", &target.connection));
        view.node_names
            .insert("source-node".to_owned(), "Source".to_owned());
        view.node_names
            .insert("target-node".to_owned(), "Target".to_owned());
        view.sessions = vec![project.clone()];
        view.session_node_ids
            .insert(project_id, "source-node".to_owned());
        view.begin_project_migration(project_id, cx);
        view
    });

    // The only other worker is chosen already, and the source is read.
    for _ in 0..200 {
        cx.run_until_parked();
        let ready = cx.update(|cx| {
            matches!(
                view.read(cx)
                    .migration_dialog
                    .as_ref()
                    .map(|d| &d.preflight),
                Some(crate::view::migration::MigrationPreflightState::Ready(_))
            )
        });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.update(|cx| {
        let dialog = view.read(cx).migration_dialog.clone().unwrap();
        assert_eq!(dialog.target_node_id.as_deref(), Some("target-node"));
        assert!(dialog.can_start(), "{dialog:?}");
    });

    view.update(cx, |view, cx| view.start_project_migration(cx));
    for _ in 0..400 {
        cx.run_until_parked();
        let finished = cx.update(|cx| {
            matches!(
                view.read(cx).migration_dialog.as_ref().map(|d| &d.phase),
                Some(MigrationPhase::Done(_) | MigrationPhase::Failed(_))
            )
        });
        if finished {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.update(|cx| {
        let dialog = view.read(cx).migration_dialog.clone().unwrap();
        let MigrationPhase::Done(outcome) = &dialog.phase else {
            panic!("the move did not finish: {:?}", dialog.phase);
        };
        assert_eq!(outcome.target_name, "Target");
        assert_eq!(outcome.source_not_archived, None);
    });

    // The target holds the project under the same id, and the source gave it up.
    let moved = match target
        .connection
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSession {
                session_id: project_id,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSession(session)) => session,
        response => panic!("unexpected session response: {response:?}"),
    };
    assert_eq!(moved.name, "Checkout flow");
    let on_source = match source
        .connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::ListWorkspaceSessions {
                workspace_id: source.workspace_id,
                include_archived: false,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessions { sessions }) => sessions,
        response => panic!("unexpected session list: {response:?}"),
    };
    assert!(
        on_source.iter().all(|session| session.id != project_id),
        "the source still lists the project"
    );
    let _ = (source.dir, target.dir);
}

#[gpui_kit::test]
fn the_dialog_says_so_when_there_is_no_other_worker(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let id = view.active_session.id;
        view.begin_project_migration(id, cx);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("project-migration-dialog").visible());
        assert!(window.find("project-migration-no-target").visible());
        assert!(window.find("start-project-migration").visible());
    })
    .unwrap();
}
