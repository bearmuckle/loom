//! Render tests for the root view and its shortcut handling.
//!
//! The parent `tests` module documents why a test here must not end with an
//! active run; the escape test below shows the workaround for an interruptible
//! one.

use super::{
    CoveringSurface, LoomView, SETTINGS_SECTIONS, SessionSourceChoice, SessionSourceDialog,
    SessionSourceDialogPurpose, SettingsSection, WorkerConnectionState, WorkerNodeEntry,
    select_settings_page,
};
use crate::state::GitHubLoginState;
use crate::state::InspectorTab;
use crate::state::OutputDetail;
use crate::state::RenameDialogState;
use crate::state::ThemeChoice;
use crate::state::TimelineItem;
use crate::state::{
    AssistantPart, AssistantTurn, EvidenceText, SystemNote, SystemTone, ToolPart, ToolPartStatus,
};
use gpui_kit::test::{TestAppContextExt, TestWindowExt};
use gpui_kit::{AppContext, TestAppContext, px, size};
use loom_core::CapabilitySet;
use loom_core::UsageSnapshot;
use loom_core::{ActivityId, AgentSessionId, ErrorCode, RunId, Timestamp, ToolCallId};
use loom_model::ProviderUsageSummary;
use loom_model::{
    ModelCapabilities, ModelDescriptor, ModelId, ProviderHealth, ProviderKind, ProviderSummary,
    ToolCall,
};
use loom_protocol::ToolResult;
use loom_protocol::{
    AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus, ClientRequest,
    ClonedRepository, ContextBudget, ContextInspection, EventsResponse, FileActivityOperation,
    FilesystemRequest, FilesystemResponse, GitDiff, GitFileStatus, GitFileStatusKind,
    GitHubRepository, GitRepositoryStatus, ProviderRequest, RequestEnvelope, RunRequest,
    RunResponse, ServerResponse, SessionFilesystemChange, SessionFilesystemFile, SessionRepository,
    SessionRequest, SessionResponse, WorkerNodeResources, WorkerNodeStatus, WorkspaceChangeKind,
    WorkspaceRequest,
};
use std::collections::BTreeSet;
use std::time::Duration;

/// Shared by the other view test modules, so each area can render a scenario
/// without re-deriving the harness.
pub(super) fn render_scenario(cx: &mut TestAppContext, configure: impl FnOnce(&mut LoomView)) {
    render_scenario_at(cx, size(px(1280.), px(800.)), configure);
}

/// Renders a scenario whose configuration also needs the view's own context,
/// for example to build the diff surface before rendering it.
pub(super) fn render_scenario_with_context(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&mut LoomView, &mut gpui_kit::Context<LoomView>),
) {
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            configure(&mut view, cx);
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

pub(super) fn render_scenario_at(
    cx: &mut TestAppContext,
    window_size: gpui_kit::Size<gpui_kit::Pixels>,
    configure: impl FnOnce(&mut LoomView),
) {
    let handle = cx.open_window(window_size, |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            configure(&mut view);
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

pub(super) fn nested_project_view(focus_handle: gpui_kit::FocusHandle) -> LoomView {
    use loom_core::{
        AgentSessionSnapshot, AgentSessionState, DelegatedTaskRecord, DelegatedTaskStatus,
        ProjectAgentPermissions, ProjectAgentRecord, ProjectSnapshot, ProjectWorktreeRecord,
        ProjectWorktreeStatus, RepositoryId, TaskId, WorkspaceId,
    };

    let workspace_id = WorkspaceId::new();
    let root_id = AgentSessionId::new();
    let manager_id = AgentSessionId::new();
    let worker_id = AgentSessionId::new();
    let project_id = loom_core::ProjectId::from_uuid(*root_id.as_uuid());
    let timestamp = Timestamp::from_unix_millis(1);
    let sessions = [
        (root_id, "Project", AgentSessionState::Idle),
        (manager_id, "Manager", AgentSessionState::Executing),
        (worker_id, "Worker", AgentSessionState::Completed),
    ];
    let agents = sessions
        .iter()
        .enumerate()
        .map(|(index, (session_id, _, state))| ProjectAgentRecord {
            session_id: *session_id,
            project_id,
            parent_session_id: match index {
                0 => None,
                1 => Some(root_id),
                _ => Some(manager_id),
            },
            depth: index as u8 + 1,
            state: *state,
            task_summary: None,
            output_cursor: Default::default(),
            updated_at: timestamp,
        })
        .collect();
    let manager_task_id = TaskId::new();
    let worker_task_id = TaskId::new();
    let manager_task = DelegatedTaskRecord {
        task_id: manager_task_id,
        project_id,
        requester_session_id: root_id,
        target_session_id: manager_id,
        child_name: "Manager".to_owned(),
        intent: "Coordinate the delegated work".to_owned(),
        model_id: "deterministic/demo".to_owned(),
        context_references: Vec::new(),
        dependencies: Vec::new(),
        code_change: false,
        permissions: ProjectAgentPermissions {
            delegation: true,
            branch_messaging: true,
            child_control: true,
            inspection: true,
            worktree_creation: true,
            review: true,
            integration: true,
        },
        status: DelegatedTaskStatus::Running,
        created_at: timestamp,
        updated_at: timestamp,
    };
    let worker_task = DelegatedTaskRecord {
        task_id: worker_task_id,
        project_id,
        requester_session_id: manager_id,
        target_session_id: worker_id,
        child_name: "Worker".to_owned(),
        intent: "Implement the requested code change".to_owned(),
        model_id: "deterministic/demo".to_owned(),
        context_references: Vec::new(),
        dependencies: Vec::new(),
        code_change: true,
        permissions: ProjectAgentPermissions::default(),
        status: DelegatedTaskStatus::Completed,
        created_at: timestamp,
        updated_at: timestamp,
    };
    let worker_worktree = ProjectWorktreeRecord {
        project_id,
        task_id: worker_task_id,
        parent_session_id: manager_id,
        child_session_id: worker_id,
        parent_repository_id: RepositoryId::new(),
        child_repository_id: RepositoryId::new(),
        relative_path: "worktrees/worker".to_owned(),
        worktree_name: "worker".to_owned(),
        branch_name: "agent/worker".to_owned(),
        base_revision: "parent-base".to_owned(),
        base_refresh: None,
        result_revision: Some("child-result".to_owned()),
        integrated_revision: None,
        landed_by: None,
        landed_evidence: None,
        scope: None,
        scope_override: None,
        rebase: None,
        integration: None,
        status: ProjectWorktreeStatus::Ready,
        conflict_paths: Vec::new(),
        error: None,
        cleanup_disposition: None,
        created_at: timestamp,
        updated_at: timestamp,
    };
    let session_snapshots = sessions
        .iter()
        .map(|(id, name, state)| AgentSessionSnapshot {
            id: *id,
            workspace_id,
            name: (*name).to_owned(),
            goal: None,
            state: *state,
            created_at: timestamp,
            updated_at: timestamp,
            title_source: loom_core::SessionTitleSource::Auto,
            backend: None,
        })
        .collect::<Vec<_>>();
    let mut view = LoomView::new_for_test(focus_handle);
    view.workspace_id = workspace_id;
    view.active_session = session_snapshots[0].clone();
    for session in &session_snapshots {
        view.session_node_ids
            .insert(session.id, view.default_backend_node_id.clone());
    }
    view.sessions = session_snapshots;
    view.project_snapshot = Some(ProjectSnapshot {
        project_id,
        root_session_id: root_id,
        parent_project_id: None,
        agents,
        tasks: vec![manager_task, worker_task],
        worktrees: vec![worker_worktree],
    });
    view
}

#[gpui_kit::test]
fn startup_rejects_credential_bearing_remote_urls_and_applies_the_plaintext_guard(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let options = |remote: &str, token: Option<&str>| super::UiOptions {
            project: None,
            task: "startup validation".to_owned(),
            model: ModelId::new("deterministic/demo"),
            remote: Some(remote.to_owned()),
            token: token.map(str::to_owned),
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        let error = match LoomView::try_new(
            &options("ws://user:secret@worker.example", Some("token")),
            cx.focus_handle(),
        ) {
            Err(error) => error,
            Ok(_) => panic!("credential-bearing URL was accepted"),
        };
        assert!(error.message.contains("must not contain credentials"));

        // A URL without a token is an unsigned connection, so the token is no
        // longer a startup requirement; the plaintext guard still decides.
        let error =
            match LoomView::try_new(&options("ws://worker.example", None), cx.focus_handle()) {
                Err(error) => error,
                Ok(_) => panic!("a plaintext remote without the opt-in was accepted"),
            };
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains("allow-insecure-remote"), "{error}");

        let error = match LoomView::try_new(
            &options("not a WebSocket URL", Some("token")),
            cx.focus_handle(),
        ) {
            Err(error) => error,
            Ok(_) => panic!("invalid remote URL was accepted"),
        };
        assert_eq!(error.code, ErrorCode::InvalidRequest);

        let invalid_workspace =
            std::env::temp_dir().join(format!("loom-ui-missing-{}", uuid::Uuid::new_v4()));
        let local_options = super::UiOptions {
            project: Some(invalid_workspace),
            task: "startup validation".to_owned(),
            model: ModelId::new("deterministic/demo"),
            remote: None,
            token: None,
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        let error = match LoomView::try_new(&local_options, cx.focus_handle()) {
            Err(error) => error,
            Ok(_) => panic!("missing workspace directory was accepted"),
        };
        assert_eq!(error.code, ErrorCode::WorkspaceAccessDenied);
        LoomView::new_for_test(cx.focus_handle())
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn connection_bootstrap_creates_and_attaches_a_local_workspace_session(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let options = super::UiOptions {
            project: None,
            task: "bootstrap test".to_owned(),
            model: ModelId::new("deterministic/demo"),
            remote: None,
            token: None,
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        let workspace_root =
            std::env::temp_dir().join(format!("loom-ui-bootstrap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&workspace_root).unwrap();
        let local_backend = crate::local_backend::OwnedBackend::new();
        let connection = super::ClientConnection::InProcess(Box::new(local_backend.connect()));
        let connection_after_teardown = connection.clone();
        let negotiation = crate::connection::negotiate(&connection).unwrap();
        let mut view = LoomView::initialize_from_connection(
            &options,
            connection,
            cx.focus_handle(),
            crate::view::lifecycle::init::ConnectionInitOptions {
                workspace_root: workspace_root.clone(),
                demo_workspace: false,
                remote_cleanup_guard: None,
                discover_models: false,
                server_protocol_version: Some(negotiation.protocol_version),
                backend_endpoint: None,
                local_worker: true,
            },
        )
        .unwrap();
        view.owned_backend = Some(local_backend);
        assert_eq!(view.workspaces.len(), 1);
        assert_eq!(view.sessions.len(), 1);
        assert!(view.models.contains(&ModelId::for_provider(
            &loom_model::ProviderId::new("deterministic"),
            &ModelId::new("deterministic/demo"),
        )));
        assert_eq!(view.session_directories.len(), 1);
        // Avoid starting the live worker's delayed status poll in this synchronous UI test.
        view.workers.entries.clear();
        let _ = std::fs::remove_dir_all(workspace_root);
        view.shutdown_owned_backend();
        assert!(
            connection_after_teardown
                .request(RequestEnvelope::new(ClientRequest::Workspace(
                    WorkspaceRequest::ListWorkspaces
                )))
                .result
                .is_err()
        );
        view
    });
}

#[gpui_kit::test]
fn session_list_renders_owner_and_resource_summary(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.active_session.name = "Test session".to_owned();
        view.sessions = vec![view.active_session.clone()];
        view.session_node_ids
            .insert(view.active_session.id, "test-node".to_owned());
        view.node_names
            .insert("test-node".to_owned(), "Local worker".to_owned());
        view.workers.entries.push(WorkerNodeEntry {
            id: 0,
            status: WorkerNodeStatus {
                node_id: "test-node".to_owned(),
                name: "Local worker".to_owned(),
                online: true,
                capabilities: CapabilitySet::default(),
                resources: WorkerNodeResources {
                    cpu_count: 4,
                    cpu_usage_percent: Some(45),
                    memory_usage_percent: Some(61),
                    memory_total_bytes: Some(8 * 1024 * 1024 * 1024),
                    memory_available_bytes: Some(3 * 1024 * 1024 * 1024),
                    disk_total_bytes: Some(64 * 1024 * 1024 * 1024),
                    disk_available_bytes: Some(32 * 1024 * 1024 * 1024),
                },
            },
            is_local: true,
            remote_startup: false,
            url: None,
            connection: None,
            connection_state: WorkerConnectionState::Connected,
            connection_detail: None,
            severe_load_streak: 0,
        });
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(("project-row", 0usize)).visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn archiving_a_project_removes_descendant_sessions(cx: &mut TestAppContext) {
    // Build the view without opening a window so the project poll (which
    // would run while a live project is rendered) never starts.
    let view = cx.new(|cx| {
        let mut view = nested_project_view(cx.focus_handle());
        let root_id = view.project_snapshot.as_ref().unwrap().root_session_id;
        assert_eq!(view.sessions.len(), 3);
        let removed_active = view.forget_archived_session(root_id);
        assert!(removed_active, "the active root session should be removed");
        assert!(
            view.sessions.is_empty(),
            "archived descendants must leave the session list"
        );
        assert!(view.project_snapshot.is_none());
        view
    });
    let _ = view;
}

#[gpui_kit::test]
fn archiving_a_child_removes_only_that_session(cx: &mut TestAppContext) {
    let view = cx.new(|cx| {
        let mut view = nested_project_view(cx.focus_handle());
        let child_id = view
            .project_snapshot
            .as_ref()
            .unwrap()
            .agents
            .iter()
            .find(|agent| agent.depth == 3)
            .expect("nested project has a depth-three agent")
            .session_id;
        let removed_active = view.forget_archived_session(child_id);
        assert!(
            !removed_active,
            "the active session is the root, not the child"
        );
        assert_eq!(view.sessions.len(), 2);
        let project = view.project_snapshot.as_ref().unwrap();
        assert!(
            project
                .agents
                .iter()
                .all(|agent| agent.session_id != child_id)
        );
        assert!(
            project
                .tasks
                .iter()
                .all(|task| task.target_session_id != child_id)
        );
        assert!(
            project
                .worktrees
                .iter()
                .all(|worktree| worktree.child_session_id != child_id)
        );
        view
    });
    let _ = view;
}

#[gpui_kit::test]
fn project_session_popup_menu_dispatches_child_control_review_and_integration(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let (control_window, control_view) = open_nested_project_menu(cx, 1);
    cx.update_window(control_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("popup-menu").visible());
        let mut menu = window.within("popup-menu");
        // A sub agent's menu opens its transcript first, then its manager-scoped
        // controls; it carries no manual rename or archive.
        assert_eq!(menu.find(0usize).label(), Some("Open transcript"));
        assert_eq!(menu.find(1usize).label(), Some("Pause child"));
        assert_eq!(menu.find(2usize).label(), Some("Interrupt child"));
        assert_eq!(
            menu.find(3usize).label(),
            Some("Cancel child and descendants")
        );
        menu.click(1usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(control_window, |_, _, cx| {
        assert!(
            control_view
                .read(cx)
                .status_banner
                .as_ref()
                .is_some_and(|note| {
                    note.tone == SystemTone::Error
                        && note
                            .heading
                            .as_deref()
                            .is_some_and(|heading| heading.starts_with("control project child"))
                })
        );
    })
    .unwrap();

    let (review_window, review_view) = open_nested_project_menu(cx, 2);
    cx.update_window(review_window, |_, window, cx| {
        window.render_frame(cx);
        let mut menu = window.within("popup-menu");
        // A completed child now offers its abandonment first, because that is
        // the only control action left for a finished task.
        assert_eq!(menu.find(0usize).label(), Some("Open transcript"));
        assert_eq!(menu.find(1usize).label(), Some("Abandon completed result"));
        assert_eq!(menu.find(2usize).label(), Some("Review child changes"));
        assert_eq!(menu.find(3usize).label(), Some("Integrate child changes"));
        assert_eq!(menu.find(4usize).label(), Some("Keep child checkout"));
        assert_eq!(
            menu.find(5usize).label(),
            Some("Remove clean child checkout")
        );
        menu.click(2usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(review_window, |_, _, cx| {
        assert!(
            review_view
                .read(cx)
                .status_banner
                .as_ref()
                .is_some_and(|note| {
                    note.tone == SystemTone::Error
                        && note
                            .heading
                            .as_deref()
                            .is_some_and(|heading| heading.starts_with("review project child"))
                })
        );
    })
    .unwrap();

    let (integration_window, integration_view) = open_nested_project_menu(cx, 2);
    cx.update_window(integration_window, |_, window, cx| {
        window.render_frame(cx);
        // Index 3 is "Integrate child changes": the transcript action and the
        // abandonment action a completed child offers shift later items.
        window.within("popup-menu").click(3usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(integration_window, |_, _, cx| {
        assert!(
            integration_view
                .read(cx)
                .status_banner
                .as_ref()
                .is_some_and(|note| {
                    note.tone == SystemTone::Error
                        && note.heading.as_deref().is_some_and(|heading| {
                            heading.starts_with("check child review before integration")
                        })
                })
        );
    })
    .unwrap();

    drop(control_view);
    drop(review_view);
    drop(integration_view);
    cx.quit();
    cx.run_until_parked();
}

fn open_nested_project_menu(
    cx: &mut TestAppContext,
    session_index: usize,
) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<LoomView>) {
    let rendered_view = std::rc::Rc::new(std::cell::RefCell::new(None));
    let rendered_view_for_window = rendered_view.clone();
    let handle = cx.open_window(size(px(1280.), px(800.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = nested_project_view(cx.focus_handle());
            view.workspace_feed_poll_scheduled = true;
            view
        });
        let session = view.read(cx).sessions[session_index].clone();
        let project = view.read(cx).project_snapshot.clone();
        let menu_view = view.clone();
        let menu = gpui_kit::component::menu::PopupMenu::build(window, cx, move |menu, _, _| {
            LoomView::build_project_session_context_menu(menu, session, project, menu_view)
        });
        *rendered_view_for_window.borrow_mut() = Some(view);
        gpui_kit::component::Root::new(menu, window, cx)
    });
    let view = rendered_view.borrow_mut().take().unwrap();
    (handle.into(), view)
}

#[gpui_kit::test]
fn run_projection_maps_messages_plan_and_completion_evidence(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.sessions = vec![view.active_session.clone()];
        view.apply_run_projection(loom_protocol::AgentRunSnapshotProjection {
            older_activities_before: None,
            run: loom_protocol::AgentRunSnapshot {
                id: RunId::new(),
                attempt_id: loom_core::RunAttemptId::new(),
                control_revision: 0,
                session_id: view.active_session.id,
                task: "inspect the repository".to_owned(),
                jev: None,
                model: ModelId::new("deterministic/demo"),
                state: loom_protocol::AgentRunState::Completed,
                started_at: Timestamp::from_unix_millis(1),
                updated_at: Timestamp::from_unix_millis(2),
                completed_at: Some(Timestamp::from_unix_millis(2)),
                summary: Some("Reviewed the project".to_owned()),
                evidence: vec![loom_core::EvidenceLink {
                    label: "readme".to_owned(),
                    uri: "file:///README.md".to_owned(),
                }],
                approval_policy: None,
            },
            plan: vec![loom_protocol::AgentPlanStep {
                id: "step-1".to_owned(),
                description: "Read the project files".to_owned(),
            }],
            plan_progress: loom_protocol::AgentPlanProgress {
                completed: vec![0],
                active: None,
            },
            messages: vec![
                loom_model::ModelMessage::new(loom_model::MessageRole::System, "system"),
                loom_model::ModelMessage::new(loom_model::MessageRole::User, "inspect"),
                loom_model::ModelMessage::new(loom_model::MessageRole::Assistant, "first"),
                loom_model::ModelMessage::new(loom_model::MessageRole::Assistant, "second"),
                loom_model::ModelMessage::new(loom_model::MessageRole::Assistant, ""),
                loom_model::ModelMessage::new(loom_model::MessageRole::Tool, "tool output"),
            ],
            pending_approval: None,
            pending_input: None,
            usage: Default::default(),
            activities: Vec::new(),
            message_timeline_ordinals: vec![0, 1, 2, 3, 4, 5],
        });
        let plan = view.plan.as_ref().expect("plan restored from projection");
        assert_eq!(plan.total(), 1);
        assert_eq!(plan.done_count(), 1);
    });
}

#[gpui_kit::test]
fn run_projection_keeps_existing_timeline_and_suppresses_redundant_summary(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn::text(
            "existing transcript",
        ))];
        view.apply_run_projection(loom_protocol::AgentRunSnapshotProjection {
            older_activities_before: None,
            run: loom_protocol::AgentRunSnapshot {
                id: RunId::new(),
                attempt_id: loom_core::RunAttemptId::new(),
                control_revision: 0,
                session_id: view.active_session.id,
                task: "task".to_owned(),
                jev: None,
                model: ModelId::new("deterministic/demo"),
                state: loom_protocol::AgentRunState::Completed,
                started_at: Timestamp::from_unix_millis(1),
                updated_at: Timestamp::from_unix_millis(2),
                completed_at: Some(Timestamp::from_unix_millis(2)),
                summary: Some("Completed task: task".to_owned()),
                evidence: Vec::new(),
                approval_policy: None,
            },
            plan: vec![
                loom_protocol::AgentPlanStep {
                    id: "step-1".to_owned(),
                    description: "Keep the timeline".to_owned(),
                },
                loom_protocol::AgentPlanStep {
                    id: "step-2".to_owned(),
                    description: "Restore progress".to_owned(),
                },
            ],
            plan_progress: loom_protocol::AgentPlanProgress {
                completed: vec![0],
                active: Some(1),
            },
            messages: vec![loom_model::ModelMessage::new(
                loom_model::MessageRole::User,
                "do not duplicate",
            )],
            pending_approval: None,
            pending_input: None,
            usage: Default::default(),
            activities: Vec::new(),
            message_timeline_ordinals: vec![0],
        });
        // The plan is seeded from the projection even though the timeline
        // already held a transcript, so reopening a run keeps its plan.
        assert_eq!(view.timeline.len(), 1);
        let plan = view.plan.as_ref().expect("plan restored with progress");
        assert_eq!(plan.total(), 2);
        assert_eq!(plan.done_count(), 1);
        assert_eq!(plan.active_step(), Some("Restore progress"));
    });
}

#[gpui_kit::test]
fn session_activation_resets_projection_and_resolves_backend_ownership(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let session_id = loom_core::AgentSessionId::new();
        let model = ModelId::new("deterministic/next");
        view.session_models.insert(session_id, model.clone());
        view.session_auto_approve_actions.insert(session_id, false);
        view.timeline
            .push(TimelineItem::System(SystemNote::status("old status")));
        view.pending_input = Some("old prompt".to_owned());
        view.active_run_id = Some(RunId::new());
        view.review.selected_path = Some("old.rs".to_owned());
        view.session_node_ids
            .insert(session_id, view.default_backend_node_id.clone());

        view.activate_session(loom_core::AgentSessionSnapshot {
            id: session_id,
            workspace_id: view.workspace_id,
            name: "Next session".to_owned(),
            goal: None,
            state: loom_core::AgentSessionState::Idle,
            created_at: Timestamp::from_unix_millis(1),
            updated_at: Timestamp::from_unix_millis(1),
            title_source: loom_core::SessionTitleSource::Auto,
            backend: None,
        });

        assert_eq!(view.model, model);
        assert!(!view.auto_approve_actions);
        assert!(view.timeline.is_empty());
        assert!(view.pending_input.is_none());
        assert!(view.active_run_id.is_none());
        assert!(view.review.selected_path.is_none());
        assert!(
            view.backend_for_request(&loom_protocol::ClientRequest::Session(
                SessionRequest::GetAgentSessionSnapshot { activity_detail: loom_protocol::ActivityDetail::Full, session_id }
            ))
            .is_ok()
        );
        assert!(
            view.backend_for_request(&loom_protocol::ClientRequest::Provider(
                ProviderRequest::ListProviders
            ))
            .is_ok()
        );

        view.review.show_diff(
            GitDiff {
                path: Some("src/lib.rs".to_owned()),
                staged: false,
                patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-removed\n+added\n context\n".to_owned(),
                binary: false,
                truncated: false,
                hunks: Vec::new(),
            },
            cx,
        );
        assert!(view.review.diff_view.is_some());
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn settings_about_and_providers_panes_render(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Agents))
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::About));
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Providers));
    });
}

#[gpui_kit::test]
fn settings_about_pane_renders_every_backend_mode_and_a_phone_layout(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let open_about = |view: &mut LoomView| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::About));
    };
    // Local in-process backend.
    render_scenario(cx, open_about);
    // Deterministic demo backend.
    render_scenario(cx, |view| {
        open_about(view);
        view.demo_workspace = true;
        view.server_protocol_version = Some(loom_protocol::CURRENT_PROTOCOL_VERSION);
    });
    // Native `--remote` backend, with a matching server protocol.
    render_scenario(cx, |view| {
        open_about(view);
        view.backend_endpoint = Some("wss://worker.example:8443/ws".to_owned());
        view.server_protocol_version = Some(loom_protocol::CURRENT_PROTOCOL_VERSION);
    });
    // Browser client, with a server protocol that differs from the client's so
    // the warning tone path is exercised.
    render_scenario(cx, |view| {
        open_about(view);
        view.browser_client = true;
        view.backend_endpoint = Some("wss://worker.example:8443/ws?token=hidden".to_owned());
        view.server_protocol_version = Some(loom_core::ProtocolVersion::new(11, 0));
    });
    // Phone layout stacks every control below its label.
    render_scenario_at(cx, size(px(460.), px(820.)), open_about);
}

#[gpui_kit::test]
fn settings_about_pane_exposes_stable_test_ids(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.show_surface(CoveringSurface::Settings(SettingsSection::About));
            view.backend_endpoint = Some("wss://worker.example:8443/ws?token=hidden".to_owned());
            view.server_protocol_version = Some(loom_core::ProtocolVersion::new(11, 1));
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for id in [
            "about-subtitle",
            "about-version",
            "about-platform",
            "about-protocol",
            "about-link-docs",
            "about-link-source",
            "about-link-releases",
            "about-link-security",
        ] {
            assert!(
                window.within("settings-dialog").find(id).visible(),
                "expected {id} to be visible in the About pane"
            );
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn settings_dialog_close_control_handles_a_real_click(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-button", cx);
        window.render_frame(cx);
        assert!(
            window
                .within("settings-dialog")
                .find("close-settings")
                .visible()
        );
        window
            .within("settings-dialog")
            .click("cpu-pulse-threshold-decrease", cx);
        window
            .within("settings-dialog")
            .click("cpu-pulse-threshold-increase", cx);
        window
            .within("settings-dialog")
            .click("project-agent-concurrency-decrease", cx);
        window
            .within("settings-dialog")
            .click("project-agent-concurrency-increase", cx);
        window
            .within("settings-dialog")
            .click("run-admission-timeout-decrease", cx);
        window
            .within("settings-dialog")
            .click("run-admission-timeout-increase", cx);
        window
            .within("settings-dialog")
            .click("session-auto-approve-toggle", cx);
        window.within("settings-dialog").click("close-settings", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-dialog").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn session_source_dialog_choices_and_close_button_work(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.show_surface(CoveringSurface::NewProject);
            view.dialogs.source = Some(SessionSourceDialog {
                purpose: SessionSourceDialogPurpose::StartSession,
                target_node_id: String::new(),
                choice: SessionSourceChoice::Empty,
                local_directory_available: true,
                filter_subscription: None,
                repositories: Vec::new(),
                selected_repository: None,
                repositories_loading: false,
                error: None,
            });
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(window.find("source-local-directory").visible());
        window.click("source-local-directory", cx);
        window.click("source-github", cx);
        window.click("close-source-dialog", cx);
        window.render_frame(cx);
        assert!(window.try_find("source-local-directory").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn local_worker_current_directory_prefills_the_source_dialog(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.local_current_directory = Some(std::path::PathBuf::from("/tmp/current-project"));

            // Adding to a session opens on the local folder and prefills it.
            view.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx);
            assert_eq!(
                view.source_discovery.pending_source_path.as_deref(),
                Some("/tmp/current-project")
            );

            // Choosing the local folder after another choice prefills again.
            view.source_discovery.pending_source_path = None;
            view.choose_source(SessionSourceChoice::GitHub, cx);
            view.choose_source(SessionSourceChoice::LocalDirectory, cx);
            assert_eq!(
                view.source_discovery.pending_source_path.as_deref(),
                Some("/tmp/current-project")
            );

            // The explicit action replaces any pending path, and is a no-op
            // when there is no native current directory.
            view.source_discovery.pending_source_path = Some("/somewhere/else".to_owned());
            view.use_current_source_directory(cx);
            assert_eq!(
                view.source_discovery.pending_source_path.as_deref(),
                Some("/tmp/current-project")
            );
            view.local_current_directory = None;
            view.source_discovery.pending_source_path = None;
            view.use_current_source_directory(cx);
            assert!(view.source_discovery.pending_source_path.is_none());

            // Restore the dialog for a real render and click.
            view.local_current_directory = Some(std::path::PathBuf::from("/tmp/current-project"));
            view.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx);
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(window.find("use-current-session-directory").visible());
        window.click("use-current-session-directory", cx);
        window.render_frame(cx);
        // Confirming without a typed path uses the prefilled current folder.
        window.click("confirm-session-source", cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn phone_source_dialog_stacks_choices_and_keeps_actions_visible(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(520.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.show_surface(CoveringSurface::NewProject);
            view.dialogs.source = Some(SessionSourceDialog {
                purpose: SessionSourceDialogPurpose::StartSession,
                target_node_id: String::new(),
                choice: SessionSourceChoice::GitHub,
                local_directory_available: true,
                filter_subscription: None,
                repositories: (0..40)
                    .map(|index| GitHubRepository {
                        full_name: format!("owner/repository-{index}"),
                        description: Some("example repository".to_owned()),
                        clone_url: format!("https://github.com/owner/repository-{index}.git"),
                        private: false,
                        default_branch: "main".to_owned(),
                    })
                    .collect(),
                selected_repository: None,
                repositories_loading: false,
                error: None,
            });
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let viewport = window.viewport_size();
        let empty = window.find("source-empty");
        let local = window.find("source-local-directory");
        let github = window.find("source-github");
        assert!(empty.visible() && local.visible() && github.visible());
        // The three source choices stack vertically on a phone-width window
        // instead of overflowing the dialog's right edge.
        assert!(empty.bounds().bottom() <= local.bounds().top());
        assert!(local.bounds().bottom() <= github.bounds().top());
        for id in [
            "source-empty",
            "source-local-directory",
            "source-github",
            "cancel-session-source",
            "confirm-session-source",
        ] {
            let bounds = window.find(id).bounds();
            assert!(
                bounds.right() <= viewport.width,
                "{id} ran off the right edge: {bounds:?}"
            );
        }
        // On a phone the dialog renders as a full-height pane rather than a
        // fixed-width modal that clips its contents.
        assert!(window.find("source-dialog-pane").visible());
        assert!(window.find("close-source-dialog").visible());
        assert!(window.find("source-dialog-content").visible());
        let pane = window.find("source-dialog-pane").bounds();
        assert_eq!(pane.size.width, viewport.width);
        // The pane fills the central area below the window title bar.
        assert_eq!(pane.size.height, viewport.height - px(26.));
        // The actions stay pinned and reachable even though the repository
        // list inside the scrollable body is longer than the window.
        assert!(window.find("cancel-session-source").visible());
        assert!(window.find("confirm-session-source").visible());
        // Phone keeps the full-width, 44px-tall stacked actions.
        assert_eq!(
            window.find("cancel-session-source").bounds().size.height,
            px(44.)
        );
        assert_eq!(
            window.find("confirm-session-source").bounds().size.height,
            px(44.)
        );
        // The pane sits above the window chrome, so its controls receive
        // clicks rather than the content behind them.
        window.click("cancel-session-source", cx);
        window.render_frame(cx);
        assert!(window.try_find("source-dialog-pane").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn github_source_body_stacks_vertically(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.show_surface(CoveringSurface::NewProject);
            view.dialogs.source = Some(SessionSourceDialog {
                purpose: SessionSourceDialogPurpose::StartSession,
                target_node_id: String::new(),
                choice: SessionSourceChoice::GitHub,
                local_directory_available: false,
                filter_subscription: None,
                repositories: Vec::new(),
                selected_repository: None,
                repositories_loading: false,
                error: None,
            });
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        // The search field sits on its own row below the choices and spans the
        // form, rather than being squeezed into a row with the headings.
        let choices = window.find("source-github").bounds();
        let filter = window.find("github-repository-filter").bounds();
        assert!(filter.top() >= choices.bottom());
        assert!(filter.size.width >= px(400.), "{filter:?}");
    })
    .unwrap();
}

#[gpui_kit::test]
fn desktop_source_dialog_renders_as_a_pane(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx);
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        // Desktop uses the same full-height pane as phone instead of a modal.
        assert!(window.find("source-dialog-pane").visible());
        assert!(window.find("close-source-dialog").visible());
        assert!(window.find("confirm-session-source").visible());
        assert!(window.find("source-dialog-pane").bounds().right() <= window.viewport_size().width);
    })
    .unwrap();
}

#[gpui_kit::test]
fn desktop_source_dialog_actions_align_with_the_centered_form(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx);
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let pane = window.find("source-dialog-pane").bounds();
        let form = window.find("source-dialog-form").bounds();
        let actions = window.find("source-dialog-actions").bounds();
        let cancel = window.find("cancel-session-source").bounds();
        let confirm = window.find("confirm-session-source").bounds();

        // The action row shares the form's centered max-width container, so on
        // a wide window it stays under the form instead of spanning the pane.
        assert_eq!(
            actions.left(),
            form.left(),
            "actions {actions:?} vs form {form:?}"
        );
        assert_eq!(
            actions.right(),
            form.right(),
            "actions {actions:?} vs form {form:?}"
        );
        assert!(form.size.width <= px(640.));
        assert!(form.left() > px(200.), "form not centered: {form:?}");
        // The form is centered within the pane.
        assert_eq!(form.center().x, pane.center().x);

        // The buttons are right-aligned inside that container, leaving a wide
        // margin to the pane edge rather than sitting in the corner.
        assert!(confirm.right() <= form.right() + px(1.));
        assert!(confirm.right() >= form.right() - px(1.));
        assert!(confirm.left() >= form.left() - px(1.));
        assert!(cancel.right() <= confirm.left());
        assert!(
            pane.right() - confirm.right() >= px(150.),
            "confirm pinned to the pane edge: {confirm:?} pane {pane:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn session_source_and_review_actions_cover_empty_invalid_and_missing_states(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());

            view.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx);
            view.choose_source(SessionSourceChoice::LocalDirectory, cx);
            view.confirm_source_dialog(cx);
            assert!(view.dialogs.source.is_some());
            assert!(view.status_banner.is_some());

            view.choose_source(SessionSourceChoice::GitHub, cx);
            view.choose_source(SessionSourceChoice::Empty, cx);
            view.confirm_source_dialog(cx);
            assert!(view.dialogs.source.is_none());

            view.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx);
            view.choose_source(SessionSourceChoice::GitHub, cx);
            view.confirm_source_dialog(cx);
            assert!(view.dialogs.source.is_some());

            view.review.open = false;
            view.toggle_review_pane(cx);
            assert!(view.review.open);
            // Diff and hunk actions without a diff surface leave the pane alone.
            view.open_review_diff("missing.txt".to_owned(), false, cx);
            assert!(view.review.selected_path.is_none());
            assert!(view.review.diff_view.is_none());
            view.jump_review_hunk(true, cx);
            view.jump_review_hunk(false, cx);
            view.review.show_diff(
                GitDiff {
                    path: Some("src/lib.rs".to_owned()),
                    staged: false,
                    patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,0 @@\n-old\n@@ -20,0 +20,1 @@\n+new\n".to_owned(),
                    binary: false,
                    truncated: false,
                    hunks: Vec::new(),
                },
                cx,
            );
            assert!(view.review.diff_view.is_some());
            view.jump_review_hunk(true, cx);
            view.jump_review_hunk(false, cx);
            view.open_review_file("missing.txt".to_owned(), cx);
            assert!(view.review.diff_view.is_none());
            assert_eq!(view.review.selected_path.as_deref(), Some("missing.txt"));
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn settings_provider_views_and_theme_actions_update_the_view_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.review.open = true;
        view.show_github_login(GitHubLoginState::Starting);
        view.open_providers_from_menu(cx);
        assert!(view.settings_open());
        assert_eq!(view.settings_section(), Some(SettingsSection::Providers));
        assert!(!view.review.open);
        assert!(view.github.login.is_none());
        assert_eq!(view.providers_node_id.as_deref(), Some("test-node"));

        view.observe_system_appearance(window, cx);
        view.observe_system_appearance(window, cx);
        view.select_theme(ThemeChoice::Light, window, cx);
        assert_eq!(view.theme_choice, ThemeChoice::Light);
        view.select_theme(ThemeChoice::Dark, window, cx);
        assert_eq!(view.theme_choice, ThemeChoice::Dark);
        view.select_theme(ThemeChoice::System, window, cx);
        assert_eq!(view.theme_choice, ThemeChoice::System);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// The working indicator is the Loom mark rather than a generic spinner: it
/// paints while work is in flight, keeps the 14px box the spinner used so the
/// status line does not change height, and disappears once nothing is running.
#[gpui_kit::test]
fn run_status_paints_the_loom_mark_only_while_work_is_in_flight(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.run_state = Some(loom_protocol::AgentRunState::Executing);
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        let mark = window.find("loom-mark").bounds();
        assert_eq!(mark.size.width, px(14.));
        assert_eq!(mark.size.height, px(14.));

        // A finished run keeps the status line but shows no mark.
        view.update(cx, |view, _| {
            view.run_state = Some(loom_protocol::AgentRunState::Completed)
        });
        window.render_frame(cx);
        assert!(window.try_find("loom-mark").is_none());
    })
    .unwrap();
}

/// Sending a message has no run state to report yet, so the mark carries the
/// waiting state on its own there.
#[gpui_kit::test]
fn run_status_paints_the_loom_mark_while_sending(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.session.sending_message = true;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("loom-mark").bounds().size.width, px(14.));
    })
    .unwrap();
}

#[gpui_kit::test]
fn parked_runs_keep_polling_until_terminal(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    cx.update_window(handle.into(), |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, _| {
            view.active_run_id = Some(RunId::new());
            view.run_state = Some(loom_protocol::AgentRunState::Executing);
            assert!(view.run_should_poll());
            view.run_state = Some(loom_protocol::AgentRunState::Paused);
            assert!(view.run_should_poll());
            view.run_state = Some(loom_protocol::AgentRunState::Completed);
            assert!(!view.run_should_poll());
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn repeated_tool_calls_collapse_into_a_group(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let parts = ["a.rs", "b.rs", "c.rs", "d.rs"]
            .iter()
            .map(|path| {
                AssistantPart::Tool(Box::new(ToolPart {
                    id: ToolCallId::new(),
                    name: "read_file".to_owned(),
                    title: format!("Read {path}"),
                    status: ToolPartStatus::Completed,
                    detail: Some((*path).to_owned()),
                    output: None,
                    elapsed_ms: Some(1),
                    approval_pending: false,
                    policy: None,
                }))
            })
            .collect();
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts,
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        window.render_frame(cx);
        // The run of calls starts behind the collapsed usage summary.
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("tool-group-header", 0u64)).is_none());
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-group-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 0u64)).is_none());
        window.click(("tool-group-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tool_usage.get(&0), Some(&true));
            assert_eq!(view.session.expanded_tool_groups.get(&0), Some(&true));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_decide_call_is_badged_as_jev_and_shows_its_answer_when_expanded(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        // High discloses the activity without a click, so the row the badge sits
        // on is rendered by the frame under test.
        view.output_detail = OutputDetail::High;
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                id: ToolCallId::new(),
                name: "decide".to_owned(),
                title: "Ask Jev \"Pick the risk level the state supports.\"".to_owned(),
                status: ToolPartStatus::Completed,
                detail: Some(
                    "State: the diff touches two test files\n\
                     Pick the risk level the state supports.: low | high"
                        .to_owned(),
                ),
                output: Some("risk: low (0.91)\nJev jev-1.13 · 12 in / 3 out".to_owned()),
                elapsed_ms: Some(3),
                approval_pending: false,
                policy: None,
            }))],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // The row says Jev, so a decide call is distinguishable from ordinary
        // tool work.
        assert!(window.try_find(("jev-badge", 0u64)).is_some());
        let row = window.find(("tool-header", 0u64));
        let label = row.label().unwrap_or_default().to_owned();
        assert!(label.contains("Ask Jev"), "row was {label:?}");
        // The expanded block shows the answer Jev gave, with what it cost.
        assert!(window.try_find(("copy-tool-output", 0u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_jev_badge_stays_visible_in_a_narrow_pane_with_a_long_title(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(360.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.output_detail = OutputDetail::High;
        let long = "a very long decision question ".repeat(12);
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                id: ToolCallId::new(),
                name: "decide".to_owned(),
                title: format!("Ask Jev \"{long}\""),
                status: ToolPartStatus::Completed,
                detail: None,
                output: Some(format!(
                    "risk: low (0.91)\nJev {} · 12 in / 3 out",
                    "jev-model-with-an-unusually-long-version-name-".repeat(4)
                )),
                elapsed_ms: Some(3),
                approval_pending: false,
                policy: None,
            }))],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let badge = window.find(("jev-badge", 0u64));
        // The badge is a child of the tool button, and a screen reader announces
        // the button's name, so the button's accessibility node must name Jev.
        // `label()` reads the AccessKit node the element writes.
        let header = window.find(("tool-header", 0u64));
        let name = header.label().unwrap_or_default();
        assert!(
            name.contains("Ask Jev") && name.ends_with("(Jev decision model)"),
            "{name:?}"
        );
        // `flex_shrink_0` keeps the badge at its natural width, so a long
        // title cannot squeeze it away or push it off the pane.
        let bounds = badge.bounds();
        assert!(bounds.size.width > px(0.), "{bounds:?}");
        assert!(bounds.right() <= window.viewport_size().width, "{bounds:?}");
    })
    .unwrap();
}

#[gpui_kit::test]
fn an_ordinary_tool_row_carries_no_jev_badge(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.output_detail = OutputDetail::High;
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                id: ToolCallId::new(),
                name: "read_file".to_owned(),
                title: "Read src/lib.rs".to_owned(),
                status: ToolPartStatus::Completed,
                detail: Some("src/lib.rs".to_owned()),
                output: None,
                elapsed_ms: Some(2),
                approval_pending: false,
                policy: None,
            }))],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        assert!(window.try_find(("jev-badge", 0u64)).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn tool_usage_summary_lines_collapse_by_default(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let tool = |name: &str, title: &str| {
        AssistantPart::Tool(Box::new(ToolPart {
            id: ToolCallId::new(),
            name: name.to_owned(),
            title: title.to_owned(),
            status: ToolPartStatus::Completed,
            detail: Some(title.to_owned()),
            output: None,
            elapsed_ms: Some(4),
            approval_pending: false,
            policy: None,
        }))
    };
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![
                tool("read_file", "a.rs"),
                tool("read_file", "b.rs"),
                tool("run_command", "cargo test"),
            ],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // Collapsed by default: only the single summary line is visible.
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 0u64)).is_none());
        assert!(window.try_find(("tool-header", 1u64)).is_none());
        let summary = window.find(("tool-usage-header", 0u64));
        let label = summary.label().unwrap_or_default().to_owned();
        assert!(label.contains("Read ×2"), "summary was {label:?}");
        assert!(label.contains("Run ×1"), "summary was {label:?}");

        // Expanding reveals the existing per-tool presentation.
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 1u64)).is_some());
        assert!(window.try_find(("tool-header", 2u64)).is_some());
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tool_usage.get(&0), Some(&true));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_running_tool_usage_stays_collapsed_until_expanded(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        // A running call is enough to exercise the collapsed summary; an active
        // run state is deliberately omitted because rendering it would schedule
        // a poll that never parks the test harness.
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                id: ToolCallId::new(),
                name: "run_command".to_owned(),
                title: "Run cargo test".to_owned(),
                status: ToolPartStatus::Running,
                detail: Some("cargo test".to_owned()),
                output: Some("running tests".to_owned()),
                elapsed_ms: None,
                approval_pending: false,
                policy: None,
            }))],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // A running call must not pop the summary open and shut as it settles.
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 0u64)).is_none());
        // The live status still reads from the collapsed line.
        let summary = window.find(("tool-usage-header", 0u64));
        let label = summary.label().unwrap_or_default().to_owned();
        assert!(label.contains("running"), "summary was {label:?}");

        // Clicking opens it, and it stays open.
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tool_usage.get(&0), Some(&true));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_running_tool_group_stays_collapsed_until_expanded(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let parts = (0..3)
            .map(|offset| {
                AssistantPart::Tool(Box::new(ToolPart {
                    id: ToolCallId::new(),
                    name: "read_file".to_owned(),
                    title: format!("Read {offset}.rs"),
                    status: ToolPartStatus::Running,
                    detail: Some(format!("{offset}.rs")),
                    output: None,
                    elapsed_ms: None,
                    approval_pending: false,
                    policy: None,
                }))
            })
            .collect();
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts,
            streaming: false,
        })];
        // Reveal the group row behind the usage summary.
        view.session.expanded_tool_usage.insert(0, true);
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        assert!(window.try_find(("tool-group-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 0u64)).is_none());
        window.click(("tool-group-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tool_groups.get(&0), Some(&true));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn an_approval_gated_tool_usage_opens_for_the_decision(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let call = loom_model::ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::Value::Null,
    };
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.pending_approval = Some(call.clone());
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                id: call.id,
                name: "run_command".to_owned(),
                title: "Run cargo test".to_owned(),
                status: ToolPartStatus::AwaitingApproval,
                detail: Some("cargo test".to_owned()),
                output: None,
                elapsed_ms: None,
                approval_pending: true,
                policy: None,
            }))],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // The decision control must be reachable without an extra click.
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        assert!(window.try_find(("approve-tool", 0u64)).is_some());
        assert!(window.try_find(("reject-tool", 0u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn recovered_failures_do_not_condemn_the_tool_summary(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let tool = |name: &str, status: ToolPartStatus| {
        AssistantPart::Tool(Box::new(ToolPart {
            id: ToolCallId::new(),
            name: name.to_owned(),
            title: name.to_owned(),
            status,
            detail: None,
            output: None,
            elapsed_ms: Some(1),
            approval_pending: false,
            policy: None,
        }))
    };
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![
                tool("read_file", ToolPartStatus::Completed),
                tool("read_file", ToolPartStatus::Failed),
                tool("read_file", ToolPartStatus::Completed),
                tool("run_command", ToolPartStatus::Completed),
            ],
            streaming: false,
        })];
        // Expand the usage summary so the same-kind group row also renders.
        view.session.expanded_tool_usage.insert(0, true);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let summary = window.find(("tool-usage-header", 0u64));
        let label = summary.label().unwrap_or_default().to_owned();
        assert!(label.contains("done"), "summary was {label:?}");
        assert!(label.contains("1 failed"), "summary was {label:?}");

        let group = window.find(("tool-group-header", 0u64));
        let label = group.label().unwrap_or_default().to_owned();
        assert!(label.contains("Read 3 files"), "group was {label:?}");
        assert!(label.contains("done"), "group was {label:?}");
        assert!(label.contains("1 failed"), "group was {label:?}");
    })
    .unwrap();
}

#[gpui_kit::test]
fn reasoning_and_tool_cycles_gather_into_one_agent_entry(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let tool = |name: &str, title: &str| {
        AssistantPart::Tool(Box::new(ToolPart {
            id: ToolCallId::new(),
            name: name.to_owned(),
            title: title.to_owned(),
            status: ToolPartStatus::Completed,
            detail: Some(title.to_owned()),
            output: None,
            elapsed_ms: Some(3),
            approval_pending: false,
            policy: None,
        }))
    };
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.show_reasoning = true;
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![
                AssistantPart::Reasoning("first thought".to_owned()),
                tool("read_file", "a.rs"),
                AssistantPart::Reasoning("second thought".to_owned()),
                tool("run_command", "cargo test"),
            ],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // The reasonings gather into one disclosure at the top of the entry.
        assert!(window.try_find(("reasoning-header", 0u64)).is_some());
        assert!(window.try_find(("reasoning-header", 2u64)).is_none());
        // Both cycles share a single tool run rather than one line each.
        assert!(window.try_find(("tool-usage-header", 1u64)).is_some());
        assert!(window.try_find(("tool-usage-header", 3u64)).is_none());
        assert!(window.try_find(("tool-header", 1u64)).is_none());
        let summary = window.find(("tool-usage-header", 1u64));
        let label = summary.label().unwrap_or_default().to_owned();
        assert!(label.contains("Read ×1"), "summary was {label:?}");
        assert!(label.contains("Run ×1"), "summary was {label:?}");

        // The gathered reasoning is one disclosure that expands in place.
        window.click(("reasoning-header", 0u64), cx);
        window.render_frame(cx);
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_reasoning.get(&0), Some(&true));
        });

        window.click(("tool-usage-header", 1u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 1u64)).is_some());
        assert!(window.try_find(("tool-header", 3u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn tool_groups_render_pending_active_and_failed_statuses(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.timeline = [
            ToolPartStatus::Queued,
            ToolPartStatus::Running,
            ToolPartStatus::Failed,
            ToolPartStatus::Cancelled,
        ]
        .into_iter()
        .map(|status| {
            let parts = (0..3)
                .map(|offset| {
                    AssistantPart::Tool(Box::new(ToolPart {
                        id: ToolCallId::new(),
                        name: "run_command".to_owned(),
                        title: format!("Run command {offset}"),
                        status,
                        detail: None,
                        output: None,
                        elapsed_ms: None,
                        approval_pending: false,
                        policy: None,
                    }))
                })
                .collect();
            TimelineItem::Assistant(AssistantTurn {
                parts,
                streaming: false,
            })
        })
        .collect();
    });
}

#[gpui_kit::test]
fn command_palette_and_composer_completion_render(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        view.update(cx, |view, cx| view.toggle_command_palette(cx));
        window.render_frame(cx);
        assert!(window.try_find("command-palette").is_some());
        view.update(cx, |view, cx| view.close_command_palette(cx));
        window.render_frame(cx);
        assert!(window.try_find("command-palette").is_none());

        view.update(cx, |view, cx| {
            if let Some(input) = view.composer_input.clone() {
                input.update(cx, |state, cx| state.set_value("/re", window, cx));
            }
            view.session.composer_completion = Some(super::ComposerCompletion {
                kind: super::CompletionKind::Command,
                query: "/re".to_owned(),
                selected: 0,
            });
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("composer-completions").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn primary_shift_p_opens_the_command_palette(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    let window: gpui_kit::AnyWindowHandle = handle.into();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    // Platform key events report the shifted character for `key`, so the
    // binding must match `P` as well as `p`.
    let shortcut = || gpui_kit::Keystroke {
        modifiers: gpui_kit::Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        },
        key: "P".to_owned(),
        key_char: None,
    };
    cx.dispatch_keystroke(window, shortcut());
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(view.read(cx).command_palette_open);
        window.render_frame(cx);
        assert!(window.try_find("command-palette").is_some());
    })
    .unwrap();
    // Pressing it again while the palette's own input is focused must
    // close the palette, not get swallowed by that input.
    cx.dispatch_keystroke(window, shortcut());
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).command_palette_open);
        // Tear down the palette input, dropping focus, before pressing again.
        window.render_frame(cx);
    })
    .unwrap();
    cx.dispatch_keystroke(window, shortcut());
    cx.update_window(window, |view, _window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(view.read(cx).command_palette_open);
    })
    .unwrap();
}

/// The advertised "Stop run" keystroke, which also dismisses open surfaces.
fn escape_shortcut() -> gpui_kit::Keystroke {
    gpui_kit::Keystroke {
        modifiers: gpui_kit::Modifiers::default(),
        key: "escape".to_owned(),
        key_char: None,
    }
}

/// A shortcut advertised with the platform's primary modifier: `B` for the
/// review panel and `,` for settings.
fn primary_shortcut(key: &str) -> gpui_kit::Keystroke {
    gpui_kit::Keystroke {
        modifiers: gpui_kit::Modifiers {
            control: true,
            ..Default::default()
        },
        key: key.to_owned(),
        key_char: None,
    }
}

/// The native full-screen toggle, which takes no modifier of its own.
fn full_screen_shortcut() -> gpui_kit::Keystroke {
    gpui_kit::Keystroke {
        modifiers: gpui_kit::Modifiers::default(),
        key: "f11".to_owned(),
        key_char: None,
    }
}

#[gpui_kit::test]
fn escape_dismisses_each_open_surface(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    let window: gpui_kit::AnyWindowHandle = handle.into();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();

    // The command palette is the innermost surface.
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, cx| view.toggle_command_palette(cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.dispatch_keystroke(window, escape_shortcut());
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).command_palette_open);
    })
    .unwrap();

    // The source dialog closes without starting a session.
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, cx| view.run_command("repo", None, cx));
        window.render_frame(cx);
        assert!(view.read(cx).dialogs.source.is_some());
    })
    .unwrap();
    cx.dispatch_keystroke(window, escape_shortcut());
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(view.read(cx).dialogs.source.is_none());
        window.render_frame(cx);
        assert!(window.try_find("source-dialog-pane").is_none());
    })
    .unwrap();

    // Settings close, and the dialog is gone with them.
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, cx| view.run_command("settings", None, cx));
        window.render_frame(cx);
        assert!(
            window
                .within("settings-dialog")
                .find("close-settings")
                .visible()
        );
    })
    .unwrap();
    cx.dispatch_keystroke(window, escape_shortcut());
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).settings_open());
        window.render_frame(cx);
        assert!(window.try_find("close-settings").is_none());
    })
    .unwrap();

    // The phone drawer and the review pane are panes rather than dialogs.
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, cx| {
            view.session_drawer_open = true;
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.dispatch_keystroke(window, escape_shortcut());
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).session_drawer_open);
    })
    .unwrap();

    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, cx| {
            view.review.open = true;
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.dispatch_keystroke(window, escape_shortcut());
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).review.open);
    })
    .unwrap();
}

#[gpui_kit::test]
fn escape_interrupts_an_active_run_only_when_no_surface_is_open(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    let window: gpui_kit::AnyWindowHandle = handle.into();
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        view.update(cx, |view, cx| {
            // With nothing open and no run, escape belongs to the rest of the
            // app, so it is not consumed.
            assert!(!view.dismiss_open_surface(cx));
            assert!(!view.run_can_interrupt());
            assert!(!view.handle_escape(cx));

            // A run that already finished cannot be interrupted either.
            view.active_run_id = Some(RunId::new());
            view.run_state = Some(loom_protocol::AgentRunState::Completed);
            assert!(!view.run_can_interrupt());
            assert!(!view.handle_escape(cx));

            // An open pane is dismissed first, and the run stays interruptible,
            // so the escape after it is the one that stops the run.
            view.run_state = Some(loom_protocol::AgentRunState::Executing);
            view.review.open = true;
            assert!(view.dismiss_open_surface(cx));
            assert!(!view.review.open);
            assert!(view.run_can_interrupt());
            assert!(!view.dismiss_open_surface(cx));
            assert!(view.handle_escape(cx));

            // Leave no run behind: the test app keeps polling an interruptible
            // run, which outlives the test body.
            view.active_run_id = None;
            view.run_state = None;
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn advertised_primary_shortcuts_dispatch_their_commands(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    let window: gpui_kit::AnyWindowHandle = handle.into();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();

    // `B` toggles the review panel, as its command label promises.
    cx.dispatch_keystroke(window, primary_shortcut("B"));
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(view.read(cx).review.open);
    })
    .unwrap();
    cx.dispatch_keystroke(window, primary_shortcut("b"));
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).review.open);
    })
    .unwrap();

    // `,` opens settings, which escape closes again.
    cx.dispatch_keystroke(window, primary_shortcut(","));
    cx.update_window(window, |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(view.read(cx).settings_open());
        window.render_frame(cx);
        assert!(window.try_find("close-settings").is_some());
    })
    .unwrap();
    cx.dispatch_keystroke(window, escape_shortcut());
    cx.update_window(window, |view, _, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        assert!(!view.read(cx).settings_open());
    })
    .unwrap();
}

/// F11 makes the window full screen on its own, without a modifier, and the
/// view stops drawing the client-side window title while it is.
#[gpui_kit::test]
fn f11_toggles_window_full_screen_and_hides_the_title_bar(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    let window: gpui_kit::AnyWindowHandle = handle.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!window.is_fullscreen());
        assert!(window.find("window-titlebar").visible());
    })
    .unwrap();

    cx.dispatch_keystroke(window, full_screen_shortcut());
    cx.update_window(window, |_, window, cx| {
        assert!(window.is_fullscreen());
        window.render_frame(cx);
        assert!(
            window.try_find("window-titlebar").is_none(),
            "a full-screen window has no title, so the strip must be gone"
        );
    })
    .unwrap();

    cx.dispatch_keystroke(window, full_screen_shortcut());
    cx.update_window(window, |_, window, cx| {
        assert!(!window.is_fullscreen());
        window.render_frame(cx);
        assert!(window.find("window-titlebar").visible());
    })
    .unwrap();
}

/// A drag that starts on the title bar's empty height, above or below the
/// label, still moves the window, so the drag area spans the whole bar.
#[gpui_kit::test]
fn the_title_bar_drag_area_fills_the_bar(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        LoomView::new_for_test(cx.focus_handle())
    });
    let window: gpui_kit::AnyWindowHandle = handle.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let bar = window.find("window-titlebar").bounds();
        let drag = window.find("window-titlebar-drag").bounds();
        // The bar's bounds include its bottom border, which the drag area sits
        // inside, so allow that one pixel of slack.
        assert!(
            drag.size.height >= bar.size.height - px(1.),
            "the drag area is {drag:?}, shorter than the {bar:?} bar it fills"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn github_login_failures_update_account_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.providers_node_id = Some("missing-node".to_owned());
        view.github.login_kind = crate::state::GitHubLoginKind::Repository;
        view.start_github_login_flow(cx);
        assert!(matches!(
            view.github.login,
            Some(GitHubLoginState::Error(_))
        ));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn github_repository_login_finishes_by_configuring_repository_access(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        view.github.login_kind = crate::state::GitHubLoginKind::Repository;
        let configured = view
            .connection
            .request(RequestEnvelope::new(ClientRequest::Provider(
                ProviderRequest::ConfigureGitHubRepository {
                    access_token: "gho_repo_token".to_owned(),
                },
            )));
        assert!(configured.result.is_ok(), "{:?}", configured.result);
        let node_id = view.default_backend_node_id.clone();
        view.handle_github_repository_configured(node_id, cx);
        view
    });
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        let view = window.root::<LoomView>().unwrap().unwrap();
        view.update(cx, |view, cx| {
            assert!(view.github.repository_connected);
            assert!(matches!(view.github.login, Some(GitHubLoginState::Success)));
            view.refresh_github_repository_access(view.default_backend_node_id.clone(), cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn worker_connection_rejects_empty_credentialed_and_duplicate_inputs(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.connect_worker_node(cx);
        assert!(view.workers.entries.is_empty());
        assert!(
            view.worker_connect_error
                .as_deref()
                .unwrap()
                .contains("Enter the worker URL")
        );

        view.node_input_initial = "wss://user:secret@worker.example/ws".to_owned();
        view.node_token_initial = "token".to_owned();
        view.connect_worker_node(cx);
        assert!(view.workers.entries.is_empty());
        assert!(
            view.worker_connect_error
                .as_deref()
                .unwrap()
                .contains("Do not include credentials")
        );

        view.node_input_initial = "ws://127.0.0.1:1/ws leaked-token".to_owned();
        view.node_token_initial.clear();
        view.connect_worker_node(cx);
        assert!(view.workers.entries.is_empty());
        assert!(
            view.worker_connect_error
                .as_deref()
                .unwrap()
                .contains("its own field")
        );

        // A URL without a token is a valid unsigned connection, so the attempt
        // starts instead of being refused for the missing token.
        view.node_input_initial = "ws://127.0.0.1:1/ws".to_owned();
        view.connect_worker_node(cx);
        assert!(view.worker_connect_error.is_none());
        assert_eq!(view.workers.entries.len(), 1);
        assert_eq!(
            view.workers.entries[0].connection_state,
            WorkerConnectionState::Connecting
        );

        // A duplicate attempt while already connecting surfaces an inline error.
        view.connect_worker_node(cx);
        assert_eq!(view.workers.entries.len(), 1);
        assert!(
            view.worker_connect_error
                .as_deref()
                .unwrap()
                .contains("already in progress")
        );
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
async fn worker_connection_failure_after_valid_input_is_reported(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.node_input_initial = "ws://127.0.0.1:1/ws".to_owned();
        view.node_token_initial = "test-token".to_owned();
        view.connect_worker_node(cx);
        assert_eq!(view.workers.entries.len(), 1);
        view
    });
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            let view = view.read(cx);
            view.workers.entries.iter().any(|node| {
                node.url.as_deref() == Some("ws://127.0.0.1:1/ws")
                    && node.connection_state == WorkerConnectionState::Failed
                    && node.connection.is_none()
            })
        })
    })
    .await;
}

#[gpui_kit::test]
fn reconnect_rejects_saved_url_credentials_and_worker_can_be_removed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.workers.entries.push(super::connection_placeholder(
            9,
            "wss://user:secret@worker.example/ws".to_owned(),
            WorkerConnectionState::Failed,
            None,
        ));
        view.reconnect_configured_worker_nodes(cx);
        assert_eq!(
            view.workers.entries[0].connection_state,
            WorkerConnectionState::Failed
        );
        assert!(
            view.workers.entries[0]
                .connection_detail
                .as_deref()
                .unwrap()
                .contains("credentials")
        );
        view.remove_worker_node(9, cx);
        assert!(view.workers.entries.is_empty());
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn tool_blocks_toggle_and_show_inline_approvals(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let run_id = RunId::new();
    let call = ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({"command": "cargo", "args": ["test"]}),
    };
    let record = AgentActivityRecord {
        id: ActivityId::new(),
        run_id,
        timeline_ordinal: 0,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::Command,
        status: AgentActivityStatus::Completed,
        started_at: Timestamp::from_unix_millis(1),
        completed_at: None,
        elapsed_ms: Some(10),
        data: AgentActivityData::Command {
            call: call.clone(),
            command: "cargo".to_owned(),
            args: vec!["test".to_owned()],
            cwd: Some("repo".to_owned()),
            result: Some(ToolResult::success(&call, "test result: ok".to_owned())),
        },
    };
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.active_run_id = Some(run_id);
        view.consume_agent_event(&loom_protocol::AgentEvent::ActivityRecorded {
            run_id,
            activity: record.clone(),
        });
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        window.click(("tool-header", 0u64), cx);
        window.render_frame(cx);
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tools.get(&call.id), Some(&true));
            // Late activity updates keep the block in place and reveal approval.
            view.consume_agent_event(&loom_protocol::AgentEvent::ActivityRecorded {
                run_id,
                activity: AgentActivityRecord {
                    status: AgentActivityStatus::AwaitingApproval,
                    ..record.clone()
                },
            });
            view.pending_approval = Some(call.clone());
        });
        window.render_frame(cx);
        assert!(window.try_find(("approve-tool", 0u64)).is_some());
        assert!(window.try_find(("reject-tool", 0u64)).is_some());
        window.click(("approve-tool", 0u64), cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn action_only_tools_hide_their_result_body(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let read_id = ToolCallId::new();
    let command_id = ToolCallId::new();
    let failed_command_id = ToolCallId::new();
    let search_id = ToolCallId::new();
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![
                AssistantPart::Tool(Box::new(ToolPart {
                    id: read_id,
                    name: "read_file".to_owned(),
                    title: "Read src/lib.rs".to_owned(),
                    status: ToolPartStatus::Completed,
                    detail: Some("src/lib.rs".to_owned()),
                    output: Some("fn main() {}".to_owned()),
                    elapsed_ms: Some(4),
                    approval_pending: false,
                    policy: None,
                })),
                AssistantPart::Tool(Box::new(ToolPart {
                    id: command_id,
                    name: "run_command".to_owned(),
                    title: "Run tests".to_owned(),
                    status: ToolPartStatus::Completed,
                    detail: Some("cargo test".to_owned()),
                    output: Some("test result: ok".to_owned()),
                    elapsed_ms: Some(8),
                    approval_pending: false,
                    policy: None,
                })),
                AssistantPart::Tool(Box::new(ToolPart {
                    id: failed_command_id,
                    name: "run_command".to_owned(),
                    title: "Run tests".to_owned(),
                    status: ToolPartStatus::Failed,
                    detail: Some("cargo test".to_owned()),
                    output: Some("test result: FAILED".to_owned()),
                    elapsed_ms: Some(9),
                    approval_pending: false,
                    policy: None,
                })),
                AssistantPart::Tool(Box::new(ToolPart {
                    id: search_id,
                    name: "web_search".to_owned(),
                    title: "Web search \"needle\"".to_owned(),
                    status: ToolPartStatus::Completed,
                    detail: None,
                    output: Some(r#"{"results":[]}"#.to_owned()),
                    elapsed_ms: Some(3),
                    approval_pending: false,
                    policy: None,
                })),
            ],
            streaming: false,
        })];
        view.session.expanded_tools.insert(read_id, true);
        view.session.expanded_tools.insert(command_id, true);
        view.session.expanded_tools.insert(failed_command_id, true);
        view.session.expanded_tools.insert(search_id, true);
        // Reveal the tool blocks behind the usage summary.
        view.session.expanded_tool_usage.insert(0, true);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(("copy-tool-output", 0u64)).is_none(),
            "a successful read shows a pointer, not its contents"
        );
        assert!(
            window.try_find(("copy-tool-output", 1u64)).is_none(),
            "a successful command shows its command, not its stdout"
        );
        assert!(
            window.try_find(("copy-tool-output", 2u64)).is_none(),
            "a failed command keeps its error but not a copyable body"
        );
        assert!(
            window.try_find(("copy-tool-output", 3u64)).is_some(),
            "a web result exists nowhere else and stays visible"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn bodyless_tools_have_no_disclosure_and_failures_start_collapsed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let read_id = ToolCallId::new();
    let failed_read_id = ToolCallId::new();
    let search_id = ToolCallId::new();
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![
                // A successful read with no range has nothing to reveal.
                AssistantPart::Tool(Box::new(ToolPart {
                    id: read_id,
                    name: "read_file".to_owned(),
                    title: "Read src/lib.rs".to_owned(),
                    status: ToolPartStatus::Completed,
                    detail: None,
                    output: Some("fn main() {}".to_owned()),
                    elapsed_ms: Some(4),
                    approval_pending: false,
                    policy: None,
                })),
                // A failed read is the same: the file's contents are the
                // workspace's, so only the reason note under the row reports
                // the failure.
                AssistantPart::Tool(Box::new(ToolPart {
                    id: failed_read_id,
                    name: "read_file".to_owned(),
                    title: "Read missing.rs".to_owned(),
                    status: ToolPartStatus::Failed,
                    detail: None,
                    output: Some("No such file or directory".to_owned()),
                    elapsed_ms: Some(2),
                    approval_pending: false,
                    policy: None,
                })),
                // A successful result that exists nowhere else is shown, but
                // starts collapsed.
                AssistantPart::Tool(Box::new(ToolPart {
                    id: search_id,
                    name: "web_search".to_owned(),
                    title: "Web search \"needle\"".to_owned(),
                    status: ToolPartStatus::Completed,
                    detail: None,
                    output: Some(r#"{"results":[]}"#.to_owned()),
                    elapsed_ms: Some(3),
                    approval_pending: false,
                    policy: None,
                })),
            ],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        window.click(("tool-header", 0u64), cx);
        window.click(("tool-header", 1u64), cx);
        window.render_frame(cx);
        view.update(cx, |view, _| {
            assert!(
                !view.session.expanded_tools.contains_key(&read_id),
                "a tool with nothing to reveal has no disclosure to toggle"
            );
            assert!(
                !view.session.expanded_tools.contains_key(&failed_read_id),
                "a failed read has no workspace-independent body to reveal"
            );
            assert!(
                !view.session.expanded_tools.contains_key(&search_id),
                "a settled result starts collapsed"
            );
        });
        assert!(window.try_find(("copy-tool-output", 2u64)).is_none());

        // A result with a body can be opened and closed again.
        window.click(("tool-header", 2u64), cx);
        window.render_frame(cx);
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tools.get(&search_id), Some(&true))
        });
        assert!(window.try_find(("copy-tool-output", 2u64)).is_some());
        window.click(("tool-header", 2u64), cx);
        window.render_frame(cx);
        view.update(cx, |view, _| {
            assert_eq!(view.session.expanded_tools.get(&search_id), Some(&false))
        });
        assert!(window.try_find(("copy-tool-output", 2u64)).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn context_events_update_usage_and_only_record_compaction(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let mut inspection = loom_protocol::ContextInspection {
            items: Vec::new(),
            total_tokens: 200,
            included_tokens: 200,
            omitted_tokens: 0,
            budget: loom_protocol::ContextBudget::new(Some(1_000), None, 100).unwrap(),
            compacted: false,
            summary: None,
        };
        let run_id = RunId::new();
        view.consume_agent_event(&loom_protocol::AgentEvent::ContextInspected {
            run_id,
            inspection: inspection.clone(),
        });
        assert!(view.timeline.is_empty());
        assert_eq!(
            view.session
                .context_inspection
                .as_ref()
                .unwrap()
                .included_tokens,
            200
        );
        inspection.compacted = true;
        inspection.omitted_tokens = 120;
        inspection.included_tokens = 80;
        view.consume_agent_event(&loom_protocol::AgentEvent::ContextInspected {
            run_id,
            inspection: inspection.clone(),
        });
        assert!(view.status_banner.is_none());
        let count = view.timeline.len();
        inspection.compacted = false;
        view.consume_agent_event(&loom_protocol::AgentEvent::ContextInspected {
            run_id,
            inspection,
        });
        assert_eq!(view.timeline.len(), count);
        assert_eq!(
            view.session
                .context_inspection
                .as_ref()
                .unwrap()
                .included_tokens,
            80
        );
        view.reset_projection();
        assert!(view.session.context_inspection.is_none());
    });
}

#[gpui_kit::test]
fn completing_a_run_stops_the_streaming_cursor(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run_id = RunId::new();
        view.active_run_id = Some(run_id);
        view.consume_agent_event(&loom_protocol::AgentEvent::AssistantMessageDelta {
            run_id,
            message_id: 1,
            text: "working".to_owned(),
        });
        let streaming = |view: &LoomView| {
            view.timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::Assistant(turn) if turn.streaming))
        };
        assert!(streaming(&view));
        view.consume_agent_event(&loom_protocol::AgentEvent::RunStateChanged {
            run_id,
            state: loom_protocol::AgentRunState::Completed,
        });
        assert!(!streaming(&view));
    });
}

#[gpui_kit::test]
fn a_failed_run_status_row_names_its_reason(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.run_state = Some(loom_protocol::AgentRunState::Failed);
        view.active_run = Some(loom_protocol::AgentRunSnapshot {
            id: RunId::new(),
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 0,
            session_id: view.active_session.id,
            task: "explain the failure".to_owned(),
            jev: None,
            model: ModelId::new("deterministic/demo"),
            state: loom_protocol::AgentRunState::Failed,
            started_at: Timestamp::from_unix_millis(1),
            updated_at: Timestamp::from_unix_millis(2),
            completed_at: Some(Timestamp::from_unix_millis(2)),
            summary: Some(format!(
                "{}the provider refused the request",
                loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX
            )),
            evidence: Vec::new(),
            approval_policy: None,
        });
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        assert!(window.try_find("run-failure-reason").is_some());

        // The reason belongs to a failed run only, so another run state keeps
        // the row to its label.
        view.update(cx, |view, cx| {
            view.run_state = Some(loom_protocol::AgentRunState::Completed);
            let run = view.active_run.as_mut().expect("the run stays active");
            run.state = loom_protocol::AgentRunState::Completed;
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("run-failure-reason").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn agent_event_projection_handles_the_run_lifecycle_and_tool_fallback(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            let run_id = RunId::new();
            let call = ToolCall {
                id: ToolCallId::new(),
                name: "write_file".to_owned(),
                arguments: serde_json::json!({"path": "src/main.rs"}),
            };
            let approval_interaction_id = loom_core::InteractionId::new();
            let input_interaction_id = loom_core::InteractionId::new();
            let snapshot = loom_protocol::AgentRunSnapshot {
                id: run_id,
                attempt_id: loom_core::RunAttemptId::new(),
                control_revision: 0,
                session_id: view.active_session.id,
                task: "update the app".to_owned(),
                jev: None,
                model: ModelId::new("deterministic/demo"),
                state: loom_protocol::AgentRunState::Executing,
                started_at: Timestamp::from_unix_millis(1),
                updated_at: Timestamp::from_unix_millis(2),
                completed_at: None,
                summary: None,
                evidence: Vec::new(),
                approval_policy: None,
            };
            let inspection = loom_protocol::ContextInspection {
                items: Vec::new(),
                total_tokens: 0,
                included_tokens: 0,
                omitted_tokens: 0,
                budget: loom_protocol::ContextBudget {
                    context_window: None,
                    requested_input_tokens: None,
                    reserved_output_tokens: 0,
                    effective_input_tokens: None,
                },
                compacted: false,
                summary: None,
            };
            for event in [
                loom_protocol::AgentEvent::RunStarted {
                    snapshot: snapshot.clone(),
                },
                loom_protocol::AgentEvent::PlanProposed {
                    run_id,
                    plan: loom_protocol::AgentPlan {
                        steps: vec![loom_protocol::AgentPlanStep {
                            id: "edit".to_owned(),
                            description: "Edit the app".to_owned(),
                        }],
                        title: Some("Edit the app".to_owned()),
                    },
                },
                loom_protocol::AgentEvent::StepStarted {
                    run_id,
                    step_id: loom_core::StepId::new(),
                    index: 0,
                },
                loom_protocol::AgentEvent::StepCompleted {
                    run_id,
                    step_id: loom_core::StepId::new(),
                    index: 0,
                },
                loom_protocol::AgentEvent::ContextInspected { run_id, inspection },
                loom_protocol::AgentEvent::UserMessage {
                    run_id,
                    attempt_id: snapshot.attempt_id,
                    control_revision: 1,
                    interaction_id: Some(input_interaction_id),
                    text: "new request".to_owned(),
                },
                loom_protocol::AgentEvent::AssistantMessageDelta {
                    run_id,
                    message_id: 1,
                    text: "The change ".to_owned(),
                },
                loom_protocol::AgentEvent::AssistantMessageDelta {
                    run_id,
                    message_id: 1,
                    text: "is ready.".to_owned(),
                },
                loom_protocol::AgentEvent::ToolCallRequested {
                    run_id,
                    call: call.clone(),
                },
                loom_protocol::AgentEvent::ToolApprovalRequired {
                    run_id,
                    attempt_id: snapshot.attempt_id,
                    control_revision: 2,
                    interaction_id: approval_interaction_id,
                    call: call.clone(),
                },
                loom_protocol::AgentEvent::ToolPolicyEvaluated {
                    run_id,
                    call: call.clone(),
                    evaluation: loom_core::PolicyEvaluation {
                        action: loom_core::ActionKind::Write,
                        decision: loom_core::PolicyDecision::RequireApproval,
                        reason: "user approval is required".to_owned(),
                    },
                },
                loom_protocol::AgentEvent::ToolCallStarted {
                    run_id,
                    call: call.clone(),
                },
                loom_protocol::AgentEvent::ToolOutputChunk {
                    run_id,
                    tool_call_id: call.id,
                    chunk: "file updated".to_owned(),
                },
                loom_protocol::AgentEvent::ToolCallCompleted {
                    run_id,
                    result: ToolResult::success(&call, "done".to_owned()),
                },
                loom_protocol::AgentEvent::ToolApprovalDecided {
                    run_id,
                    attempt_id: snapshot.attempt_id,
                    control_revision: 3,
                    interaction_id: approval_interaction_id,
                    tool_call_id: call.id,
                    decision: loom_protocol::ApprovalDecision::Approved,
                },
                loom_protocol::AgentEvent::NeedsInput {
                    run_id,
                    attempt_id: snapshot.attempt_id,
                    control_revision: 4,
                    interaction_id: input_interaction_id,
                    prompt: "Which branch?".to_owned(),
                },
                loom_protocol::AgentEvent::RunUsage {
                    run_id,
                    usage: Default::default(),
                },
                loom_protocol::AgentEvent::RunUsageUpdated {
                    run_id,
                    usage: Default::default(),
                },
                loom_protocol::AgentEvent::RunLimitReached {
                    run_id,
                    status: loom_core::LimitStatus::new(
                        loom_core::SessionLimits::default(),
                        loom_core::UsageSnapshot::default(),
                    ),
                },
                loom_protocol::AgentEvent::RecoveryRequired {
                    run_id,
                    reason: "resume the session".to_owned(),
                },
                loom_protocol::AgentEvent::RunStateChanged {
                    run_id,
                    state: loom_protocol::AgentRunState::Paused,
                },
                loom_protocol::AgentEvent::ProviderError {
                    run_id,
                    error: loom_core::LoomError::new(ErrorCode::Internal, "provider failed", true),
                },
                loom_protocol::AgentEvent::ContextError {
                    run_id,
                    error: loom_core::LoomError::new(ErrorCode::Internal, "context failed", false),
                },
                loom_protocol::AgentEvent::RunCompleted {
                    snapshot: loom_protocol::AgentRunSnapshot {
                        state: loom_protocol::AgentRunState::Completed,
                        summary: Some("Finished the app update".to_owned()),
                        ..snapshot
                    },
                },
            ] {
                view.consume_agent_event(&event);
            }
            assert_eq!(
                view.run_state,
                Some(loom_protocol::AgentRunState::Completed)
            );
            assert!(view.pending_approval.is_none());
            assert!(view.pending_input.is_none());
            assert!(view.timeline.iter().any(|item| matches!(
                item,
                TimelineItem::Assistant(turn) if turn.parts.iter().any(|part| matches!(part, AssistantPart::Text(text) if text == "Finished the app update"))
            )));

            view.consume_agent_event(&loom_protocol::AgentEvent::ToolCallRequested {
                run_id,
                call: call.clone(),
            });
            view.consume_agent_event(&loom_protocol::AgentEvent::ToolCallStarted { run_id, call });
            view.consume_agent_event(&loom_protocol::AgentEvent::ToolOutputChunk {
                run_id,
                tool_call_id: ToolCallId::new(),
                chunk: "suppressed fallback".to_owned(),
            });
            view.consume_agent_event(&loom_protocol::AgentEvent::ToolCallCompleted {
                run_id,
                result: ToolResult::success(
                    &ToolCall {
                        id: ToolCallId::new(),
                        name: "read_file".to_owned(),
                        arguments: serde_json::Value::Null,
                    },
                    "done".to_owned(),
                ),
            });
            view
        });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn startup_session_load_restores_snapshot_and_source_lists(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        view.refresh_models();
        assert!(!view.default_models.is_empty());
        let workspace =
            crate::connection::create_workspace(&view.connection, "Loaded workspace").unwrap();
        let session = crate::connection::create_session_in_workspace(
            &view.connection,
            workspace.id,
            "Loaded session",
        )
        .unwrap();
        let started = view
            .connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                RunRequest::StartSessionAgentRun {
                    session_id: session.id,
                    task: "startup transcript page".to_owned(),
                    model: ModelId::new("deterministic/demo"),
                    system_instructions: None,
                    repository_instructions: None,
                },
            )));
        let run_id = match started.result.unwrap() {
            ServerResponse::Run(RunResponse::AgentRunStarted(run)) => run.id,
            response => panic!("unexpected run start response: {response:?}"),
        };
        view.workspace_id = workspace.id;
        view.workspaces.push(workspace);
        view.refresh_sessions().unwrap();
        assert_eq!(view.sessions.len(), 1);
        view.load_session(session.clone());
        assert_eq!(view.active_session.id, session.id);
        assert_eq!(view.active_session.name, "Loaded session");
        assert!(view.after_sequence.is_some());
        assert!(view.session.event_stream_epoch.is_some());
        assert_eq!(view.active_run_id, Some(run_id));
        assert_eq!(view.session.transcript_before_ordinal, Some(0));
        assert!(view.timeline.iter().any(
            |item| matches!(item, TimelineItem::User(task) if task == "startup transcript page")
        ));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn async_session_load_falls_back_to_run_projection_and_ignores_stale_responses(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            let session_id = view.active_session.id;
            let run = loom_protocol::AgentRunSnapshot {
                id: RunId::new(),
                attempt_id: loom_core::RunAttemptId::new(),
                control_revision: 0,
                session_id,
                task: "recover the transcript".to_owned(),
                jev: None,
                model: ModelId::new("deterministic/demo"),
                state: loom_protocol::AgentRunState::Completed,
                started_at: Timestamp::from_unix_millis(1),
                updated_at: Timestamp::from_unix_millis(2),
                completed_at: Some(Timestamp::from_unix_millis(2)),
                summary: Some("Recovered run".to_owned()),
                evidence: Vec::new(),
                approval_policy: None,
            };
            let projection = loom_protocol::AgentRunSnapshotProjection {
older_activities_before: None,
                run: run.clone(),
                plan: vec![
                    loom_protocol::AgentPlanStep {
                        id: "step-1".to_owned(),
                        description: "Recover the transcript".to_owned(),
                    },
                    loom_protocol::AgentPlanStep {
                        id: "step-2".to_owned(),
                        description: "Resume the run".to_owned(),
                    },
                ],
                plan_progress: loom_protocol::AgentPlanProgress {
                    completed: vec![0],
                    active: Some(1),
                },
                messages: vec![loom_model::ModelMessage::new(
                    loom_model::MessageRole::User,
                    "recover the transcript",
                )],
                pending_approval: None,
                pending_input: None,
                usage: Default::default(),
                activities: Vec::new(),
                message_timeline_ordinals: vec![0],
            };
            let snapshot = loom_protocol::AgentSessionSnapshotProjection {
                session: view.active_session.clone(),
                active_run: Some(projection),
                latest_sequence: loom_core::EventSequence::new(7),
                approval_policy: Default::default(),
                auto_approve_actions: false,
            };
            view.finish_async_session_load(
                session_id,
                Some(loom_core::EventSequence::new(7)),
                loom_protocol::ResponseEnvelope::success(
                    loom_core::RequestId::new(),
                    loom_protocol::ServerResponse::Session(SessionResponse::AgentSessionSnapshot(
                        Box::new(snapshot),
                    )),
                ),
                loom_protocol::ResponseEnvelope::success(
                    loom_core::RequestId::new(),
                    loom_protocol::ServerResponse::Events(EventsResponse::SessionEvents{
                        events: Vec::new(),
                        stream_epoch: None,
                        next_after_sequence: None,
                    }),
                ),
                cx,
            );
            assert_eq!(view.active_run_id, Some(run.id));
            assert!(!view.auto_approve_actions);
            assert!(view.timeline.iter().any(|item| matches!(
                item,
                TimelineItem::Assistant(turn) if turn.parts.iter().any(|part| matches!(part, AssistantPart::Text(text) if text == "Recovered run"))
            )));
            // Reopening the session restores the plan's progress, not just its steps.
            let plan = view.plan.as_ref().expect("plan restored on reopen");
            assert_eq!(plan.total(), 2);
            assert_eq!(plan.done_count(), 1);
            assert_eq!(plan.active_step(), Some("Resume the run"));

            let old_timeline_len = view.timeline.len();
            view.finish_async_session_load(
                AgentSessionId::new(),
                None,
                loom_protocol::ResponseEnvelope::failure(
                    loom_core::RequestId::new(),
                    loom_core::LoomError::new(ErrorCode::Internal, "stale", false),
                ),
                loom_protocol::ResponseEnvelope::failure(
                    loom_core::RequestId::new(),
                    loom_core::LoomError::new(ErrorCode::Internal, "stale", false),
                ),
                cx,
            );
            assert_eq!(view.timeline.len(), old_timeline_len);
            view
        });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn composer_commands_and_failed_run_responses_are_projected(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view.submit_composer(cx);
        view.run_slash_command("/help", cx);
        view.run_slash_command("/unknown", cx);
        view.run_slash_command("/repo", cx);
        assert!(view.dialogs.source.is_some());
        view.close_source_dialog(cx);
        view.run_slash_command("/review", cx);
        assert!(view.review.open);
        view.approve_pending_action(cx);
        view.reject_pending_action(cx);

        view.model = ModelId::new("worker/uncached-model");
        view.model_catalog_node_id = None;
        view.send_message("uncached model task".to_owned(), cx);
        assert!(view.status_banner.as_ref().is_some_and(|note| {
            note.tone == SystemTone::Error
                && note
                    .heading
                    .as_deref()
                    .is_some_and(|heading| heading.starts_with("start run"))
                && note.text.contains("has not been refreshed")
        }));

        view.model = ModelId::new("deterministic/demo");
        view.send_message("try a task".to_owned(), cx);
        assert!(!view.session.sending_message);
        assert!(
            !view
                .timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(_)))
        );
        view.session.sending_message = true;
        view.finish_send_response(
            loom_protocol::ResponseEnvelope::failure(
                loom_core::RequestId::new(),
                loom_core::LoomError::new(ErrorCode::ProviderUnavailable, "offline", true),
            ),
            cx,
        );
        assert!(!view.session.sending_message);
        view.approval_request_in_flight = true;
        view.finish_approval_response(
            loom_protocol::ResponseEnvelope::failure(
                loom_core::RequestId::new(),
                loom_core::LoomError::new(ErrorCode::InvalidState, "approval expired", false),
            ),
            cx,
        );
        assert!(!view.approval_request_in_flight);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn server_event_projection_updates_session_and_ignores_service_streams(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        let snapshot = view.active_session.clone();
        let session_id = snapshot.id;
        view.consume_event(&loom_protocol::ServerEvent::AgentSessionCreated {
            snapshot: snapshot.clone(),
        });
        view.consume_event(&loom_protocol::ServerEvent::AgentSessionForked {
            source_session_id: session_id,
            snapshot: snapshot.clone(),
        });
        view.consume_event(&loom_protocol::ServerEvent::AgentSessionStateChanged {
            previous: loom_core::AgentSessionState::Idle,
            current: loom_core::AgentSessionState::Executing,
        });
        view.consume_event(&loom_protocol::ServerEvent::AgentSessionRenamed {
            session_id,
            name: "Renamed from event".to_owned(),
            source: loom_core::SessionTitleSource::Auto,
        });
        view.consume_event(&loom_protocol::ServerEvent::AgentSessionArchived { session_id });
        view.consume_event(&loom_protocol::ServerEvent::SessionFilesystemChanged {
            change: SessionFilesystemChange {
                sequence: loom_core::EventSequence::new(1),
                session_id,
                path: "README.md".to_owned(),
                kind: WorkspaceChangeKind::Modified,
                revision: None,
            },
        });
        view.consume_event(&loom_protocol::ServerEvent::Terminal {
            event: loom_protocol::TerminalEventRecord {
                sequence: loom_core::EventSequence::new(1),
                terminal_id: loom_core::TerminalId::new(),
                event: loom_protocol::TerminalEvent::StateChanged {
                    status: loom_protocol::TerminalStatus::Exited,
                },
            },
        });
        view.consume_event(&loom_protocol::ServerEvent::Task {
            event: loom_protocol::TaskEventRecord {
                sequence: loom_core::EventSequence::new(1),
                task_id: loom_core::TaskId::new(),
                event: loom_protocol::TaskEvent::StateChanged {
                    status: loom_protocol::TaskStatus::Completed,
                },
            },
        });
        view.consume_event(&loom_protocol::ServerEvent::ProviderHealthChanged {
            provider_id: loom_model::ProviderId::new("test-provider"),
            health: ProviderHealth::default(),
        });
        // Accepted project messages are orchestration traffic and carry no
        // user-facing projection, so consuming one must not disturb state.
        let timeline_before = view.timeline.len();
        view.consume_event(&loom_protocol::ServerEvent::ProjectAgentMessageAccepted {
            message: loom_core::AgentMessageRecord {
                message_id: loom_core::AgentMessageId::new(),
                project_id: loom_core::ProjectId::new(),
                task_id: None,
                sender_session_id: session_id,
                target_session_id: view.active_session.id,
                kind: loom_core::AgentMessageKind::Result,
                project_sequence: 1,
                accepted_at: loom_core::Timestamp::from_unix_millis(1),
                body: "child result".to_owned(),
            },
        });
        assert_eq!(view.timeline.len(), timeline_before);
        assert_eq!(view.session_state, loom_core::AgentSessionState::Archived);
        assert!(view.status_banner.is_some());
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn settings_and_provider_dialogs_render_configured_entries(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
        view.browser_startup_error = Some("Workspace setup failed".to_owned());
        view.workers.entries.push(WorkerNodeEntry {
            id: 1,
            status: WorkerNodeStatus {
                node_id: "remote-worker".to_owned(),
                name: "Remote worker".to_owned(),
                online: false,
                capabilities: CapabilitySet::default(),
                resources: WorkerNodeResources {
                    cpu_count: 0,
                    cpu_usage_percent: None,
                    memory_usage_percent: None,
                    memory_total_bytes: None,
                    memory_available_bytes: None,
                    disk_total_bytes: None,
                    disk_available_bytes: None,
                },
            },
            is_local: false,
            remote_startup: false,
            url: Some("wss://example.test/ws".to_owned()),
            connection: None,
            connection_state: WorkerConnectionState::Failed,
            connection_detail: Some("Connection timed out".to_owned()),
            severe_load_streak: 0,
        });
        for (id, state, online) in [
            (2, WorkerConnectionState::Disconnected, false),
            (3, WorkerConnectionState::Connecting, false),
            (4, WorkerConnectionState::Connected, true),
            (5, WorkerConnectionState::Connected, false),
        ] {
            view.workers.entries.push(WorkerNodeEntry {
                id,
                status: WorkerNodeStatus {
                    node_id: format!("worker-{id}"),
                    name: format!("Worker {id}"),
                    online,
                    capabilities: CapabilitySet::default(),
                    resources: WorkerNodeResources {
                        cpu_count: 2,
                        cpu_usage_percent: Some(50),
                        memory_usage_percent: Some(75),
                        memory_total_bytes: Some(8 * 1024 * 1024),
                        memory_available_bytes: Some(2 * 1024 * 1024),
                        disk_total_bytes: None,
                        disk_available_bytes: None,
                    },
                },
                is_local: false,
                remote_startup: false,
                url: Some(format!("wss://worker-{id}.example.test/ws")),
                connection: None,
                connection_state: state,
                connection_detail: None,
                severe_load_streak: 0,
            });
        }
    });

    render_scenario(cx, |view| {
        let local_provider_id = loom_model::ProviderId::new("company-gateway");
        let github_provider_id = loom_model::ProviderId::new("github-copilot");
        view.show_surface(CoveringSurface::Settings(SettingsSection::Providers));
        view.github.connected = true;
        view.providers = vec![
            ProviderSummary {
                id: local_provider_id.clone(),
                kind: ProviderKind::OpenAiCompatible,
                display_name: "Company gateway".to_owned(),
                models: vec![ModelDescriptor {
                    id: ModelId::new("gateway/model"),
                    provider: local_provider_id,
                    display_name: "Gateway model".to_owned(),
                    context_window: Some(32_000),
                    max_input_tokens: None,
                    max_output_tokens: None,
                    capabilities: ModelCapabilities::default(),
                }],
                credential_id: Some("gateway-key".to_owned()),
                api_key_configurable: true,
                health: ProviderHealth::default(),
                usage_limits: None,
            },
            ProviderSummary {
                id: github_provider_id,
                kind: ProviderKind::GitHubCopilot,
                display_name: "GitHub Copilot".to_owned(),
                models: Vec::new(),
                credential_id: None,
                api_key_configurable: false,
                health: ProviderHealth::default(),
                usage_limits: None,
            },
            ProviderSummary {
                id: loom_model::ProviderId::new("empty-ollama"),
                kind: ProviderKind::Ollama,
                display_name: "Ollama".to_owned(),
                models: Vec::new(),
                credential_id: None,
                api_key_configurable: false,
                health: ProviderHealth::default(),
                usage_limits: None,
            },
        ];
    });
}

/// GitHub Copilot carries no API key, but its model catalog is discovered and
/// the worker drops it on a restart. Without a refresh action the only way to
/// restore a non-default model is to reconnect the worker, so its card offers
/// the same action an API-key provider has.
#[gpui_kit::test]
fn provider_cards_refresh_the_catalog_of_every_configured_provider(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.show_surface(CoveringSurface::Settings(SettingsSection::Providers));
        view.providers = vec![
            ProviderSummary {
                id: loom_model::ProviderId::new("github-copilot"),
                kind: ProviderKind::GitHubCopilot,
                display_name: "GitHub Copilot".to_owned(),
                models: vec![ModelDescriptor {
                    id: ModelId::new("gpt-6-luna"),
                    provider: loom_model::ProviderId::new("github-copilot"),
                    display_name: "gpt-6-luna".to_owned(),
                    context_window: Some(128_000),
                    max_input_tokens: None,
                    max_output_tokens: None,
                    capabilities: ModelCapabilities::default(),
                }],
                credential_id: Some("github-copilot".to_owned()),
                api_key_configurable: false,
                health: ProviderHealth::default(),
                usage_limits: None,
            },
            ProviderSummary {
                id: loom_model::ProviderId::new("company-gateway"),
                kind: ProviderKind::OpenAiCompatible,
                display_name: "Company gateway".to_owned(),
                models: Vec::new(),
                credential_id: Some("gateway-key".to_owned()),
                api_key_configurable: true,
                health: ProviderHealth::default(),
                usage_limits: None,
            },
        ];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find("refresh-provider-models-github-copilot")
                .visible(),
            "a configured Copilot provider needs a catalog refresh action"
        );
        assert!(
            window
                .find("refresh-provider-models-company-gateway")
                .visible()
        );
        // Copilot still carries no API key, so it must not offer key controls.
        assert!(
            window
                .try_find("configure-api-key-github-copilot")
                .is_none()
        );
        assert!(window.find("configure-api-key-company-gateway").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn github_login_states_and_phone_session_drawer_render(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for state in [
        GitHubLoginState::Starting,
        GitHubLoginState::Awaiting {
            verification_uri: "https://github.com/login/device".to_owned(),
            user_code: "ABCD-EFGH".to_owned(),
            expires_in: 600,
        },
        GitHubLoginState::Success,
        GitHubLoginState::Error("Unable to connect".to_owned()),
    ] {
        render_scenario(cx, |view| view.show_github_login(state));
    }
    render_scenario_at(cx, size(px(390.), px(844.)), |view| {
        view.session_drawer_open = true;
        view.sessions = vec![view.active_session.clone()];
    });
}

#[gpui_kit::test]
fn phone_drawer_and_review_sidebar_controls_toggle_panels(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("open-session-drawer", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let drawer = window.find("mobile-session-drawer");
        assert!(drawer.visible());
        let drawer_width = drawer.bounds().size.width;
        assert_eq!(
            drawer_width,
            window.bounds().size.width,
            "phone drawer should fill the screen"
        );
        let row = window
            .within("mobile-session-drawer")
            .find(("project-row", 0usize));
        assert!(row.visible());
        assert!(
            row.bounds().size.height >= px(44.),
            "project row is below the touch target: {:?}",
            row.bounds()
        );
    })
    .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.session_drawer_open = false;
                cx.notify();
            });
        window.render_frame(cx);
        assert!(window.try_find("mobile-session-drawer").is_none());
        window.click("toggle-review-sidebar", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("back-inspector").visible());
        assert!(
            window.try_find("close-inspector").is_none(),
            "phone inspector uses Back on the left without a redundant Close button"
        );
        window.click("back-inspector", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("back-inspector").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn phone_session_drawer_close_button_dismisses_the_drawer(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.session_drawer_open = true;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("mobile-session-drawer").visible());
        assert!(window.find("close-session-drawer").visible());
        window.click("close-session-drawer", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("mobile-session-drawer").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn phone_composer_and_settings_render_at_mobile_width(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("send-message").visible());
        assert!(window.find("open-command-palette").visible());
        // The send action shares the pickers' row instead of wrapping onto a
        // second, mostly empty row.
        let send = window.find("send-message").bounds();
        let palette = window.find("open-command-palette").bounds();
        assert!(
            send.top() < palette.bottom() && palette.top() < send.bottom(),
            "send button should sit on the composer action row: {send:?} vs {palette:?}"
        );
        assert!(send.right() <= window.viewport_size().width);
        // Phone composer controls use finger-sized targets.
        assert_eq!(send.size.height, px(44.));
        assert_eq!(palette.size.height, px(44.));
        // The agent is the default route, so a plain draft shows no recipient
        // chip; a people draft announces that it is not sent to the agent.
        assert!(window.try_find("composer-recipient-hint").is_none());
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                if let Some(input) = view.composer_input.clone() {
                    input.update(cx, |state, cx| {
                        state.set_value("@people standup in five", window, cx)
                    });
                }
                cx.notify();
            });
        window.render_frame(cx);
        assert!(window.try_find("composer-recipient-hint").is_some());
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
                cx.notify();
            });
        window.render_frame(cx);
    })
    .unwrap();
    let view = cx
        .update_window(handle.into(), |_, window, _| {
            window.root::<LoomView>().unwrap().unwrap()
        })
        .unwrap();
    for (index, (section, _)) in SETTINGS_SECTIONS.into_iter().enumerate() {
        cx.update(|cx| select_settings_page(&view, index, cx));
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(view.read(cx).settings_section(), Some(section));
            // The page keeps the width beside the narrow phone page list.
            let viewport = window.viewport_size();
            let content = window.within("settings-dialog").find("settings-content");
            assert!(content.visible());
            assert!(content.bounds().right() <= viewport.width);
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn phone_header_keeps_actions_visible_with_a_long_session_name(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.active_session.name =
            "A very long project and session name that must not push the header actions away"
                .to_owned();
        view.sessions = vec![view.active_session.clone()];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let viewport = window.viewport_size();
        for id in [
            "open-session-drawer",
            "session-more-actions",
            "toggle-review-sidebar",
        ] {
            let action = window.find(id);
            assert!(
                action.visible(),
                "{id} should stay visible on a phone header"
            );
            assert!(
                action.bounds().right() <= viewport.width,
                "{id} ran off the right edge: {:?}",
                action.bounds()
            );
        }
        // Decluttering the phone header leaves substantial horizontal room for
        // the session title between the Projects menu button and trailing actions.
        let drawer_btn = window.find("open-session-drawer").bounds();
        let more_btn = window.find("session-more-actions").bounds();
        assert!(
            more_btn.left() - drawer_btn.right() >= px(180.),
            "phone header should leave readable width for the title: drawer={drawer_btn:?}, more={more_btn:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn phone_composer_reserves_space_for_the_on_screen_keyboard(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view
    });
    let window_handle = handle.into();
    // The layout viewport stays 844px tall while the keyboard shrinks the
    // visual viewport to 544px, matching the browser's default resize policy.
    cx.simulate_window_visual_viewport_change(
        window_handle,
        gpui_kit::Bounds::new(gpui_kit::point(px(0.), px(0.)), size(px(390.), px(544.))),
    );
    cx.update_window(window_handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let visible = window.fully_visible_bounds();
        let composer = window.find("composer-input-box").bounds();
        assert!(
            composer.bottom() <= visible.bottom(),
            "composer is hidden behind the keyboard: {composer:?} vs {visible:?}"
        );
        let send = window.find("send-message").bounds();
        assert!(
            send.bottom() <= visible.bottom(),
            "send action is hidden behind the keyboard: {send:?} vs {visible:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn phone_tap_on_composer_field_padding_focuses_the_composer(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;

    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // The view focuses the composer as soon as it creates it, so focus has
        // to move away first for the tap to be the cause of the refocus.
        view.update(cx, |view, cx| {
            if let Some(filter) = view.session_filter_input.clone() {
                filter.update(cx, |state, cx| state.focus(window, cx));
            }
        });
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            let input = view.composer_input.clone().expect("composer input");
            assert!(!input.read(cx).focus_handle(cx).is_focused(window));
        });
        // (4, 4) is inside the `composer-field` wrapper's `p_3` padding but
        // outside the `Textarea` bounds, so only the wrapper handler can
        // route focus back into the composer.
        window.click_at("composer-field", gpui_kit::point(px(4.), px(4.)), cx);
        window.render_frame(cx);
        view.update(cx, |view, cx| {
            let input = view.composer_input.clone().expect("composer input");
            assert!(
                input.read(cx).focus_handle(cx).is_focused(window),
                "a tap on the composer field's padding should focus the field"
            );
        });
        window.input("hi", cx);
        view.update(cx, |view, cx| {
            let input = view.composer_input.clone().expect("composer input");
            assert_eq!(input.read(cx).value().to_string(), "hi");
        });
    })
    .unwrap();
}

#[gpui_kit::test]
async fn session_creation_uses_worker_model_catalog_and_selects_the_created_session(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        let workspace =
            crate::connection::create_workspace(&view.connection, "Session creation").unwrap();
        view.workspace_id = workspace.id;
        view.workspaces.push(workspace);
        view
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.create_session_on_node_with_source(
                    view.default_backend_node_id.clone(),
                    "Created session".to_owned(),
                    None,
                    cx,
                );
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).sessions.len() == 1)
    })
    .await;
}

#[gpui_kit::test]
async fn asynchronous_model_refresh_updates_the_active_worker_catalog(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.refresh_models_for_node_async(view.default_backend_node_id.clone(), cx);
                view.refresh_models_for_node_async("missing-node".to_owned(), cx);
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            let view = view.read(cx);
            view.model_catalog_node_id.as_deref() == Some("test-node")
                && !view.models.is_empty()
                && view.model_refreshes_in_flight.is_empty()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn on_demand_model_refresh_is_throttled_by_staleness(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.refresh_models_on_demand(cx);
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            let view = view.read(cx);
            !view.models.is_empty()
                && view.model_refreshes_in_flight.is_empty()
                && view.model_catalog_refreshed_at.contains_key("test-node")
        })
    })
    .await;

    // Opening the model selection again inside the staleness window must
    // reuse the cached catalog instead of starting another discovery.
    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.refresh_models_on_demand(cx);
                assert!(view.model_refreshes_in_flight.is_empty());
            });
    })
    .unwrap();
}

#[gpui_kit::test]
async fn session_creation_attaches_a_local_source_before_selecting_it(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = std::env::temp_dir().join(format!("loom-ui-source-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("README.md"), "local source").unwrap();
    let source_path = source.to_string_lossy().to_string();
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        let workspace =
            crate::connection::create_workspace(&view.connection, "Local source").unwrap();
        view.workspace_id = workspace.id;
        view.workspaces.push(workspace);
        view
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.create_session_on_node_with_source(
                    view.default_backend_node_id.clone(),
                    "Source session".to_owned(),
                    Some(super::SessionCreationSource::LocalDirectory(
                        source_path.clone(),
                    )),
                    cx,
                );
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).sessions.len() == 1)
    })
    .await;

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.refresh_review(cx);
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            let view = view.read(cx);
            view.review.repositories_loaded && view.session_directories.len() == 1
        })
    })
    .await;

    cx.update_window(handle.into(), |_, window, cx| {
        let view = window.root::<LoomView>().unwrap().unwrap();
        view.update(cx, |view, cx| {
            let path = format!("{}/README.md", view.session_directories[0].path);
            view.open_review_file(path, cx);
        });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            view.read(cx)
                .review
                .selected_file
                .as_ref()
                .is_some_and(|file| file.content == "local source")
        })
    })
    .await;

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.add_source_to_active_session(
                    super::SessionCreationSource::LocalDirectory(source_path.clone()),
                    cx,
                );
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).session_directories.len() == 2)
    })
    .await;

    cx.update_window(handle.into(), |_, window, cx| {
        let view = window.root::<LoomView>().unwrap().unwrap();
        view.update(cx, |view, cx| {
            assert!(
                view.session_directories[0]
                    .source
                    .contains("loom-ui-source-")
            );
            view.detach_session_directory(view.session_directories[0].path.clone(), cx);
        });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).session_directories.len() == 1)
    })
    .await;
    cx.update_window(handle.into(), |_, window, cx| {
        let view = window.root::<LoomView>().unwrap().unwrap();
        view.update(cx, |view, cx| {
            view.detach_session_directory(view.session_directories[0].path.clone(), cx);
        });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).session_directories.is_empty())
    })
    .await;
    std::fs::remove_dir_all(source).unwrap();
}

#[gpui_kit::test]
async fn repository_review_loads_git_status_diff_and_detaches_the_repository(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let source = std::env::temp_dir().join(format!("loom-ui-repo-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("README.md"), "before\n").unwrap();
    for arguments in [
        vec!["init", "-q"],
        vec!["config", "user.email", "loom@example.test"],
        vec!["config", "user.name", "Loom Test"],
        vec!["add", "README.md"],
        vec!["commit", "-qm", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(arguments)
                .current_dir(&source)
                .status()
                .unwrap()
                .success()
        );
    }

    let source_path = source.to_string_lossy().to_string();
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        let workspace =
            crate::connection::create_workspace(&view.connection, "Repository review").unwrap();
        let session = crate::connection::create_session_in_workspace(
            &view.connection,
            workspace.id,
            "Review session",
        )
        .unwrap();
        let repository = crate::connection::attach_session_repository(
            &view.connection,
            session.id,
            &source_path,
            "repo",
        )
        .unwrap();
        let edit = view
            .connection
            .request(RequestEnvelope::new(ClientRequest::Filesystem(
                FilesystemRequest::ApplySessionFilesystemEdit {
                    session_id: session.id,
                    edit: loom_protocol::WorkspaceEdit {
                        path: "repo/README.md".to_owned(),
                        old_text: "before".to_owned(),
                        new_text: "after".to_owned(),
                        expected_revision: None,
                    },
                },
            )));
        assert!(matches!(
            edit.result,
            Ok(ServerResponse::Filesystem(
                FilesystemResponse::WorkspaceEditApplied(_)
            ))
        ));
        view.workspace_id = workspace.id;
        view.workspaces.push(workspace);
        view.active_session = session.clone();
        view.sessions.push(session.clone());
        view.session_node_ids
            .insert(session.id, view.default_backend_node_id.clone());
        view.session_repositories.push(repository.clone());
        view.selected_repository_id = Some(repository.id);
        view
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                let repository_id = view.selected_repository_id.unwrap();
                view.select_session_repository(repository_id, cx);
                view.open_review_diff("README.md".to_owned(), false, cx);
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            let view = view.read(cx);
            view.review.vcs.is_some()
                && view
                    .review
                    .selected_diff
                    .as_ref()
                    .is_some_and(|diff| !diff.hunks.is_empty())
        })
    })
    .await;
    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.jump_review_hunk(true, cx);
                view.jump_review_hunk(false, cx);
                view.detach_session_repository(view.selected_repository_id.unwrap(), cx);
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).session_repositories.is_empty())
    })
    .await;
    std::fs::remove_dir_all(source).unwrap();
}

#[gpui_kit::test]
async fn confirming_an_existing_clone_creates_a_session_from_it(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = std::env::temp_dir().join(format!("loom-ui-cache-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("README.md"), "cached\n").unwrap();
    for arguments in [
        vec!["init", "-q"],
        vec!["config", "user.email", "loom@example.test"],
        vec!["config", "user.name", "Loom Test"],
        vec!["add", "README.md"],
        vec!["commit", "-qm", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(arguments)
                .current_dir(&source)
                .status()
                .unwrap()
                .success()
        );
    }
    let source_path = source.to_string_lossy().to_string();
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        crate::connection::negotiate(&view.connection).unwrap();
        let workspace =
            crate::connection::create_workspace(&view.connection, "Cached clone").unwrap();
        view.workspace_id = workspace.id;
        view.workspaces.push(workspace);
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<LoomView>()
            .unwrap()
            .unwrap()
            .update(cx, |view, cx| {
                view.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx);
                view.choose_source(SessionSourceChoice::GitHub, cx);
                // Offer a repository that is already cloned on the node and
                // confirm it, exercising the reuse path (no GitHub search).
                view.source_discovery.cloned_repositories = vec![ClonedRepository {
                    full_name: "owner/cached".to_owned(),
                    clone_url: source_path.clone(),
                    branch: Some("main".to_owned()),
                    last_used_at: Timestamp::from_unix_millis(1),
                }];
                if let Some(dialog) = &mut view.dialogs.source {
                    dialog.selected_repository = Some("owner/cached".to_owned());
                }
                // A short filter is handled locally and never reaches the worker.
                view.on_repository_search_changed(cx);
                view.confirm_source_dialog(cx);
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(10), |window, cx| {
        window
            .root::<LoomView>()
            .flatten()
            .is_some_and(|view| view.read(cx).sessions.len() == 1)
    })
    .await;
    std::fs::remove_dir_all(&source).unwrap();
}

#[gpui_kit::test]
async fn github_source_selection_reports_unconfigured_provider_and_requires_a_repository(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            crate::connection::negotiate(&view.connection).unwrap();
            view.session_node_ids
                .insert(view.active_session.id, view.default_backend_node_id.clone());
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<gpui_kit::component::Root>()
            .unwrap()
            .unwrap()
            .update(cx, |root, cx| {
                root.view()
                    .clone()
                    .downcast::<LoomView>()
                    .unwrap()
                    .update(cx, |view, cx| {
                        view.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx);
                        view.choose_source(SessionSourceChoice::GitHub, cx);
                        // Searching GitHub with no credentials configured must
                        // surface the provider error in the dialog.
                        view.search_github_repositories("loom".to_owned(), cx);
                    });
            });
    })
    .unwrap();
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window
            .root::<gpui_kit::component::Root>()
            .flatten()
            .is_some_and(|root| {
                root.read(cx)
                    .view()
                    .clone()
                    .downcast::<LoomView>()
                    .ok()
                    .is_some_and(|view| {
                        view.read(cx).dialogs.source.as_ref().is_some_and(|dialog| {
                            !dialog.repositories_loading && dialog.error.is_some()
                        })
                    })
            })
    })
    .await;
    cx.update_window(handle.into(), |_, window, cx| {
        window
            .root::<gpui_kit::component::Root>()
            .unwrap()
            .unwrap()
            .update(cx, |root, cx| {
                root.view()
                    .clone()
                    .downcast::<LoomView>()
                    .unwrap()
                    .update(cx, |view, cx| {
                        view.confirm_source_dialog(cx);
                        assert!(view.dialogs.source.is_some());
                        assert!(
                            view.status_banner
                                .as_ref()
                                .is_some_and(|note| note.text == "Choose a GitHub repository")
                        );
                    });
            });
    })
    .unwrap();
}

#[gpui_kit::test]
fn rename_and_source_dialogs_render(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::Rename);
        view.dialogs.rename = Some(RenameDialogState {
            session: view.active_session.clone(),
            input: "Renamed session".to_owned(),
            is_project: true,
        });
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::StartSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::Empty,
            local_directory_available: true,
            filter_subscription: None,
            repositories: Vec::new(),
            selected_repository: None,
            repositories_loading: false,
            error: None,
        });
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::AddToSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::LocalDirectory,
            local_directory_available: true,
            filter_subscription: None,
            repositories: Vec::new(),
            selected_repository: None,
            repositories_loading: false,
            error: Some("directory does not exist".to_owned()),
        });
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::StartSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::GitHub,
            local_directory_available: false,
            filter_subscription: None,
            repositories: vec![GitHubRepository {
                full_name: "owner/project".to_owned(),
                description: Some("example repository".to_owned()),
                clone_url: "https://github.com/owner/project.git".to_owned(),
                private: false,
                default_branch: "main".to_owned(),
            }],
            selected_repository: Some("owner/project".to_owned()),
            repositories_loading: false,
            error: None,
        });
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::StartSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::GitHub,
            local_directory_available: true,
            filter_subscription: None,
            repositories: Vec::new(),
            selected_repository: None,
            repositories_loading: true,
            error: None,
        });
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::AddToSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::GitHub,
            local_directory_available: false,
            filter_subscription: None,
            repositories: Vec::new(),
            selected_repository: None,
            repositories_loading: false,
            error: Some("GitHub authentication is required".to_owned()),
        });
    });
    render_scenario(cx, |view| {
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::StartSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::GitHub,
            local_directory_available: true,
            filter_subscription: None,
            repositories: Vec::new(),
            selected_repository: None,
            repositories_loading: false,
            error: None,
        });
    });
    // A node with existing clones pre-selects one and renders the reuse action.
    render_scenario(cx, |view| {
        view.source_discovery.cloned_repositories = vec![ClonedRepository {
            full_name: "owner/project".to_owned(),
            clone_url: "https://github.com/owner/project.git".to_owned(),
            branch: Some("main".to_owned()),
            last_used_at: Timestamp::from_unix_millis(0),
        }];
        view.show_surface(CoveringSurface::NewProject);
        view.dialogs.source = Some(SessionSourceDialog {
            purpose: SessionSourceDialogPurpose::StartSession,
            target_node_id: String::new(),
            choice: SessionSourceChoice::GitHub,
            local_directory_available: true,
            filter_subscription: None,
            repositories: Vec::new(),
            selected_repository: Some("owner/project".to_owned()),
            repositories_loading: false,
            error: None,
        });
    });
}

#[gpui_kit::test]
fn review_panel_renders_workspace_and_git_changes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario_with_context(cx, |view, cx| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.review.repositories_loaded = true;
        view.review.changes = vec![SessionFilesystemChange {
            sequence: loom_core::EventSequence::new(1),
            session_id: view.active_session.id,
            path: "src/new.rs".to_owned(),
            kind: WorkspaceChangeKind::Created,
            revision: Some("revision-1".to_owned()),
        }];
        view.review.vcs = Some(GitRepositoryStatus {
            root: "/workspace".to_owned(),
            branch: Some("main".to_owned()),
            head: Some("abc123".to_owned()),
            files: vec![GitFileStatus {
                path: "src/lib.rs".to_owned(),
                original_path: None,
                index: GitFileStatusKind::Modified,
                worktree: GitFileStatusKind::Modified,
                conflicted: false,
                index_additions: 1,
                index_deletions: 0,
                worktree_additions: 2,
                worktree_deletions: 1,
            }],
            conflicts: Vec::new(),
            clean: false,
            captured_at: Timestamp::from_unix_millis(0),
        });
        view.review.selected_path = Some("src/lib.rs".to_owned());
        view.review.show_diff(
            GitDiff {
                path: Some("src/lib.rs".to_owned()),
                staged: false,
                patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,2 @@\n context\n+new line\n"
                    .to_owned(),
                binary: false,
                hunks: Vec::new(),
                truncated: false,
            },
            cx,
        );
        assert!(view.review.diff_view.is_some());
    });
}

/// The selected diff renders inside the pane at a real height, which is what
/// tells the component's own scrolling has a viewport to work with.
#[gpui_kit::test]
fn review_pane_gives_the_diff_surface_the_remaining_height(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.review.open = true;
            view.sessions = vec![view.active_session.clone()];
            view.review.selected_path = Some("src/lib.rs".to_owned());
            view.review.show_diff(
                GitDiff {
                    path: Some("src/lib.rs".to_owned()),
                    staged: false,
                    patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,0 +1,1 @@\n+added\n"
                        .to_owned(),
                    binary: false,
                    truncated: false,
                    hunks: Vec::new(),
                },
                cx,
            );
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let surface = window.find("review-diff-surface");
        assert!(surface.visible());
        assert!(surface.bounds().size.height > px(0.));
    })
    .unwrap();
}

#[gpui_kit::test]
fn review_panel_renders_loading_file_and_binary_diff_states(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.review.repositories_loaded = false;
    });
    render_scenario(cx, |view| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.review.repositories_loaded = true;
        view.review.selected_path = Some("README.md".to_owned());
        view.review.selected_file = Some(SessionFilesystemFile {
            session_id: view.active_session.id,
            path: "README.md".to_owned(),
            content: "Workspace file contents".to_owned(),
            revision: "revision-2".to_owned(),
        });
    });
    render_scenario(cx, |view| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.review.repositories_loaded = true;
        view.review.selected_path = Some("assets/image.png".to_owned());
        view.review.selected_diff = Some(GitDiff {
            path: Some("assets/image.png".to_owned()),
            staged: false,
            patch: String::new(),
            binary: true,
            hunks: Vec::new(),
            truncated: false,
        });
    });
    render_scenario(cx, |view| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.review.repositories_loaded = true;
        view.review.selected_path = Some("src/large.rs".to_owned());
        view.review.selected_diff = Some(GitDiff {
            path: Some("src/large.rs".to_owned()),
            staged: false,
            patch: String::new(),
            binary: false,
            hunks: Vec::new(),
            truncated: true,
        });
    });
    render_scenario(cx, |view| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.session_repositories = vec![
            SessionRepository {
                id: loom_core::RepositoryId::new(),
                source: "https://github.com/owner/first".to_owned(),
                path: "/workspace/first".to_owned(),
                revision: None,
                attached_at: Timestamp::from_unix_millis(1),
            },
            SessionRepository {
                id: loom_core::RepositoryId::new(),
                source: "https://github.com/owner/second/".to_owned(),
                path: "/workspace/second".to_owned(),
                revision: None,
                attached_at: Timestamp::from_unix_millis(2),
            },
        ];
        view.selected_repository_id = view.session_repositories.first().map(|repo| repo.id);
        view.review.changes = vec![SessionFilesystemChange {
            sequence: loom_core::EventSequence::new(2),
            session_id: view.active_session.id,
            path: "notes/todo.md".to_owned(),
            kind: WorkspaceChangeKind::Modified,
            revision: None,
        }];
    });
}

#[gpui_kit::test]
fn inspector_renders_the_consolidated_run_tab(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Run;
        view.active_run_id = Some(RunId::new());
        view.active_run = Some(loom_protocol::AgentRunSnapshot {
            id: RunId::new(),
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 0,
            session_id: view.active_session.id,
            task: "review the right pane".to_owned(),
            jev: None,
            model: ModelId::new("deterministic/demo"),
            state: loom_protocol::AgentRunState::Executing,
            started_at: Timestamp::from_unix_millis(1),
            updated_at: Timestamp::from_unix_millis(2),
            completed_at: None,
            summary: None,
            evidence: vec![loom_core::EvidenceLink {
                label: "pr".to_owned(),
                uri: "https://example.com/pr/1".to_owned(),
            }],
            approval_policy: None,
        });
        view.review.usage.session = Some(UsageSnapshot {
            input_tokens: 1_200,
            output_tokens: 400,
            cached_input_tokens: 100,
            tool_calls: 3,
            cost_micros: 12_500,
            elapsed_ms: 65_000,
            decider: loom_core::DeciderUsage {
                model: "jev-1.13".to_owned(),
                calls: 2,
                input_tokens: 300,
                output_tokens: 40,
                cached_input_tokens: 0,
                ..Default::default()
            },
        });
        view.review.usage.session_provider = Some(ProviderUsageSummary {
            requests: 2,
            cost_micros: 12_500,
            ..ProviderUsageSummary::default()
        });
        view.plan = Some(crate::state::PlanState {
            steps: vec!["Inspect".to_owned(), "Edit".to_owned()],
            completed: BTreeSet::from([0]),
            active: Some(1),
        });
        view.session.context_inspection = Some(ContextInspection {
            items: Vec::new(),
            total_tokens: 210,
            included_tokens: 120,
            omitted_tokens: 90,
            budget: ContextBudget::new(Some(100), None, 50).unwrap(),
            compacted: false,
            summary: None,
        });
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // The plan, usage, and context figures share one tab instead of three.
        assert!(window.find("run-status").visible());
        assert!(window.find("plan-checklist").visible());
        assert!(window.find(("plan-step", 0usize)).visible());
        assert!(window.find(("plan-step", 1usize)).visible());
        assert!(window.find("run-usage").visible());
        assert!(window.find("run-context").visible());
        // The context card owns the refresh control.
        assert!(window.find("refresh-context").visible());

        // The cards stack in one column without overlapping.
        let status = window.find("run-status").bounds();
        let usage = window.find("run-usage").bounds();
        let context = window.find("run-context").bounds();
        assert!(
            status.bottom() <= usage.top(),
            "the status and usage cards overlap"
        );
        assert!(
            usage.bottom() <= context.top(),
            "the usage and context cards overlap"
        );

        // The checklist collapses behind the plan heading; the figures stay.
        window.click("toggle-plan", cx);
        window.render_frame(cx);
        view.update(cx, |view, _| assert!(view.session.plan_collapsed));
        assert!(window.try_find(("plan-step", 0usize)).is_none());
        assert!(window.find("run-usage").visible());
    })
    .unwrap();
}

/// A phone pane is the narrowest place the Run tab renders, so its figures must
/// stay inside the viewport there.
#[gpui_kit::test]
fn run_tab_figures_fit_a_phone_pane(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Run;
        view.review.usage.session = Some(UsageSnapshot {
            input_tokens: 1_200_000,
            output_tokens: 400_000,
            cached_input_tokens: 1_000_000,
            tool_calls: 1_200,
            cost_micros: 12_500_000,
            elapsed_ms: 3_725_000,
            ..UsageSnapshot::default()
        });
        view.review.usage.limits = Some(loom_model::UsageLimits {
            status: "allowed_warning".to_owned(),
            windows: vec![
                loom_model::UsageLimitWindow {
                    name: "five_hour".to_owned(),
                    used_percent: Some(92),
                    resets_at: Some(u64::MAX),
                    status: Some("allowed_warning".to_owned()),
                },
                loom_model::UsageLimitWindow {
                    name: "seven_day_sonnet".to_owned(),
                    used_percent: None,
                    resets_at: None,
                    status: None,
                },
            ],
            using_overage: false,
            reported_at: None,
        });
        view.plan = Some(crate::state::PlanState {
            steps: vec![
                "Inspect the repository layout".to_owned(),
                "Edit".to_owned(),
            ],
            completed: BTreeSet::from([0]),
            active: Some(1),
        });
        view.session.context_inspection = Some(ContextInspection {
            items: Vec::new(),
            total_tokens: 210_000,
            included_tokens: 120_000,
            omitted_tokens: 90_000,
            budget: ContextBudget::new(Some(100_000), None, 50_000).unwrap(),
            compacted: false,
            summary: None,
        });
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.viewport_size();
        for id in [
            "run-status",
            "run-usage",
            "plan-limits",
            "run-context",
            "plan-checklist",
        ] {
            let bounds = window.find(id).bounds();
            assert!(
                bounds.right() <= viewport.width,
                "{id} ran off the right edge: {bounds:?}"
            );
            assert!(
                bounds.left() >= px(0.),
                "{id} started off the left edge: {bounds:?}"
            );
        }
    })
    .unwrap();
}

/// Everything on the Run tab is optional, so a session without a run must show
/// its status and then stop, not render empty shells for the missing figures.
#[gpui_kit::test]
fn run_tab_omits_the_figures_a_session_without_a_run_cannot_have(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Run;
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("run-status").visible());
        assert!(window.try_find("plan-checklist").is_none());
        assert!(window.try_find("run-usage").is_none());
        assert!(window.try_find("run-context").is_none());
    })
    .unwrap();
}

/// A run blocked on the user keeps an attention dot on the Run tab, so a
/// collapsed checklist cannot hide a request for an answer.
#[gpui_kit::test]
fn run_tab_marks_a_run_blocked_on_the_user(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Changes;
        view.pending_input = Some("Which branch should I use?".to_owned());
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("tab-attention").visible());
    })
    .unwrap();
}

/// The Changes tab previews the selected file, so the removed Files tab left no
/// gap in the review flow.
#[gpui_kit::test]
fn changes_tab_previews_a_file_with_wrapping(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    render_scenario(cx, |view| {
        view.review.open = true;
        view.sessions = vec![view.active_session.clone()];
        view.review.repositories_loaded = true;
        view.review.wrap_lines = true;
        view.review.selected_path = Some("README.md".to_owned());
        view.review.selected_file = Some(SessionFilesystemFile {
            session_id: view.active_session.id,
            path: "README.md".to_owned(),
            content: "line one\nline two".to_owned(),
            revision: "rev".to_owned(),
        });
    });
}

#[gpui_kit::test]
fn run_usage_events_update_inspector_usage(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run_id = RunId::new();
        view.consume_agent_event(&loom_protocol::AgentEvent::RunUsage {
            run_id,
            usage: loom_model::TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_input_tokens: 10,
            },
        });
        let run = view.review.usage.run.as_ref().unwrap();
        assert_eq!(run.input_tokens, 100);
        assert_eq!(run.output_tokens, 50);
        view.consume_agent_event(&loom_protocol::AgentEvent::RunUsageUpdated {
            run_id,
            usage: UsageSnapshot {
                input_tokens: 200,
                output_tokens: 60,
                cached_input_tokens: 10,
                tool_calls: 2,
                cost_micros: 5_000,
                elapsed_ms: 1_000,
                ..UsageSnapshot::default()
            },
        });
        let run = view.review.usage.run.as_ref().unwrap();
        assert_eq!(run.tool_calls, 2);
        assert_eq!(run.cost_micros, 5_000);
    });
}

#[gpui_kit::test]
fn reported_plan_limits_survive_a_session_switch(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let limits = loom_model::UsageLimits {
            status: "allowed".to_owned(),
            ..Default::default()
        };
        view.consume_agent_event(&loom_protocol::AgentEvent::UsageLimitsReported {
            run_id: RunId::new(),
            limits: limits.clone(),
        });
        assert_eq!(view.review.usage.limits.as_ref(), Some(&limits));
        view.review.usage.session = Some(UsageSnapshot::default());
        view.activate_session(view.active_session.clone());
        assert!(view.review.usage.session.is_none());
        assert_eq!(view.review.usage.limits.as_ref(), Some(&limits));
    });
}

#[gpui_kit::test]
fn plan_progress_tracks_steps_and_resets_with_a_new_run(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run_id = RunId::new();
        view.consume_agent_event(&loom_protocol::AgentEvent::PlanProposed {
            run_id,
            plan: loom_protocol::AgentPlan {
                steps: vec![
                    loom_protocol::AgentPlanStep {
                        id: "one".to_owned(),
                        description: "First".to_owned(),
                    },
                    loom_protocol::AgentPlanStep {
                        id: "two".to_owned(),
                        description: "Second".to_owned(),
                    },
                ],
                title: None,
            },
        });
        let plan = view.plan.as_ref().unwrap();
        assert_eq!(plan.total(), 2);
        assert_eq!(plan.done_count(), 0);

        view.consume_agent_event(&loom_protocol::AgentEvent::StepStarted {
            run_id,
            step_id: loom_core::StepId::new(),
            index: 1,
        });
        assert_eq!(view.plan.as_ref().unwrap().active_step(), Some("Second"));

        view.consume_agent_event(&loom_protocol::AgentEvent::StepCompleted {
            run_id,
            step_id: loom_core::StepId::new(),
            index: 1,
        });
        let plan = view.plan.as_ref().unwrap();
        assert_eq!(plan.done_count(), 1);
        assert_eq!(plan.active_step(), None);

        // A plan belongs to one run, so a new run starts without one.
        view.consume_agent_event(&loom_protocol::AgentEvent::RunStarted {
            snapshot: loom_protocol::AgentRunSnapshot {
                id: RunId::new(),
                attempt_id: loom_core::RunAttemptId::new(),
                control_revision: 0,
                session_id: view.active_session.id,
                task: "next".to_owned(),
                jev: None,
                model: ModelId::new("deterministic/demo"),
                state: loom_protocol::AgentRunState::Planning,
                started_at: Timestamp::from_unix_millis(1),
                updated_at: Timestamp::from_unix_millis(1),
                completed_at: None,
                summary: None,
                evidence: Vec::new(),
                approval_policy: None,
            },
        });
        assert!(view.plan.is_none());
    });
}

#[gpui_kit::test]
fn plan_renders_in_the_run_tab(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Run;
        view.active_run_id = Some(RunId::new());
        view.plan = Some(crate::state::PlanState {
            steps: vec!["Inspect".to_owned(), "Edit".to_owned()],
            completed: BTreeSet::from([0]),
            active: Some(1),
        });
        view.timeline = vec![
            TimelineItem::User("do the work".to_owned()),
            TimelineItem::Assistant(AssistantTurn::text("working")),
        ];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // The full checklist lives in the inspector, not above the transcript.
        assert!(window.try_find("plan-banner").is_none());
        assert!(window.find("plan-checklist").visible());
        assert!(window.find(("plan-step", 0usize)).visible());
        assert!(window.find(("plan-step", 1usize)).visible());

        window.click("toggle-plan", cx);
        window.render_frame(cx);
        view.update(cx, |view, _| assert!(view.session.plan_collapsed));
        // The collapsed heading stays; only the step list is hidden.
        assert!(window.find("toggle-plan").visible());
        assert!(window.try_find(("plan-step", 0usize)).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn unread_markers_follow_changes_and_plan_events(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        assert!(!view.review.has_unread());

        let run_id = RunId::new();
        view.consume_agent_event(&loom_protocol::AgentEvent::PlanProposed {
            run_id,
            plan: loom_protocol::AgentPlan {
                steps: vec![loom_protocol::AgentPlanStep {
                    id: "one".to_owned(),
                    description: "First".to_owned(),
                }],
                title: None,
            },
        });
        assert!(view.review.unread.plan);

        view.consume_event(&loom_protocol::ServerEvent::SessionFilesystemChanged {
            change: SessionFilesystemChange {
                sequence: loom_core::EventSequence::new(1),
                session_id: view.active_session.id,
                path: "src/lib.rs".to_owned(),
                kind: WorkspaceChangeKind::Modified,
                revision: None,
            },
        });
        assert!(view.review.unread.changes);

        // Content that arrives while its tab is already displayed is viewed,
        // so it does not re-mark that tab.
        view.review.open = true;
        view.review.tab = InspectorTab::Run;
        view.review.clear_unread(InspectorTab::Run);
        view.consume_agent_event(&loom_protocol::AgentEvent::StepStarted {
            run_id,
            step_id: loom_core::StepId::new(),
            index: 0,
        });
        assert!(!view.review.unread.plan);

        // A tab that is not displayed stays unread as new content arrives.
        view.consume_event(&loom_protocol::ServerEvent::SessionFilesystemChanged {
            change: SessionFilesystemChange {
                sequence: loom_core::EventSequence::new(2),
                session_id: view.active_session.id,
                path: "src/main.rs".to_owned(),
                kind: WorkspaceChangeKind::Modified,
                revision: None,
            },
        });
        assert!(view.review.unread.changes);
    });
}

/// The Changes tab renders a fetched snapshot, so a change event is unviewed
/// content exactly when the snapshot does not already contain it - even while
/// the tab is displayed.
#[gpui_kit::test]
fn change_events_are_compared_with_the_fetched_changes_snapshot(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Changes;
        // The snapshot the tab renders already covers sequence 4.
        view.review.changes = vec![SessionFilesystemChange {
            sequence: loom_core::EventSequence::new(4),
            session_id: view.active_session.id,
            path: "src/lib.rs".to_owned(),
            kind: WorkspaceChangeKind::Modified,
            revision: None,
        }];
        view.review.clear_unread(InspectorTab::Changes);
        assert!(!view.review.unread.changes);

        // An event the fetched snapshot already covers is ignored.
        view.consume_event(&loom_protocol::ServerEvent::SessionFilesystemChanged {
            change: SessionFilesystemChange {
                sequence: loom_core::EventSequence::new(4),
                session_id: view.active_session.id,
                path: "src/lib.rs".to_owned(),
                kind: WorkspaceChangeKind::Modified,
                revision: None,
            },
        });
        assert!(!view.review.unread.changes);

        // A newer change marks even though the tab is displayed, because the
        // list the user sees is still the older snapshot.
        view.consume_event(&loom_protocol::ServerEvent::SessionFilesystemChanged {
            change: SessionFilesystemChange {
                sequence: loom_core::EventSequence::new(5),
                session_id: view.active_session.id,
                path: "src/main.rs".to_owned(),
                kind: WorkspaceChangeKind::Modified,
                revision: None,
            },
        });
        assert!(view.review.unread.changes);
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        view.update(cx, |view, _| {
            assert!(view.review.open && view.review.tab == InspectorTab::Changes);
        });
        assert!(window.find(("tab-unread", 0usize)).visible());
    })
    .unwrap();
}

/// Selecting the tab that is already displayed is the user's way of picking up
/// review content that arrived after the snapshot was fetched.
#[gpui_kit::test]
async fn reselecting_the_displayed_changes_tab_refreshes_its_snapshot(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        view.review.tab = InspectorTab::Changes;
        view.review.unread.changes = true;
        view.review.changes = vec![SessionFilesystemChange {
            sequence: loom_core::EventSequence::new(9),
            session_id: view.active_session.id,
            path: "src/lib.rs".to_owned(),
            kind: WorkspaceChangeKind::Modified,
            revision: None,
        }];

        view.select_inspector_tab(InspectorTab::Changes, cx);
        // The marker clears immediately and the stale snapshot stays on
        // screen until the refreshed payload arrives.
        assert!(!view.review.unread.changes);
        assert!(view.review.open);
        assert_eq!(view.review.tab, InspectorTab::Changes);
        assert_eq!(view.review.changes.len(), 1);
        view
    });
    // The refresh was really dispatched: an early return would never reach the
    // backend, while this test's backend does not know the synthetic session,
    // so the answered request is recorded as a status banner.
    cx.wait_for(handle.into(), Duration::from_secs(5), |window, cx| {
        window.root::<LoomView>().flatten().is_some_and(|view| {
            view.read(cx).status_banner.as_ref().is_some_and(|note| {
                note.heading
                    .as_deref()
                    .is_some_and(|heading| heading.starts_with("workspace review refresh"))
            })
        })
    })
    .await;
}

/// Re-selecting whichever tab is displayed refreshes that tab's data instead
/// of returning early, so the Changes snapshot can pick up content that
/// arrived after it was fetched.
#[gpui_kit::test]
fn reselecting_a_displayed_tab_refreshes_that_tab(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
        for tab in InspectorTab::ALL {
            view.review.tab = tab;
            // The first call views the tab, the second re-selects it.
            view.select_inspector_tab(tab, cx);
            view.select_inspector_tab(tab, cx);
            assert_eq!(view.review.tab, tab);
            assert!(!view.review.has_unread());
        }
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn unread_indicators_mark_and_clear_when_viewed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.review.open = false;
        view.review.unread.changes = true;
        view.review.unread.plan = true;
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        // The closed pane's toggle icon carries the unread dot; the tabs are
        // not rendered until the pane opens.
        assert!(window.find("review-unread-dot").visible());
        assert!(window.try_find(("tab-unread", 0usize)).is_none());
        assert!(window.try_find(("tab-unread", 1usize)).is_none());

        // Opening the pane views the selected Changes tab, clearing only it.
        window.click("toggle-review-sidebar", cx);
        view.update(cx, |view, _| {
            assert!(view.review.open);
            assert!(!view.review.unread.changes);
            assert!(view.review.unread.plan);
        });
        window.render_frame(cx);
        // The pane dot persists because the plan is still unread.
        assert!(window.find("review-unread-dot").visible());
        assert!(window.try_find(("tab-unread", 0usize)).is_none());
        assert!(window.find(("tab-unread", 1usize)).visible());

        // Selecting the Run tab clears the plan marker and the pane dot.
        view.update(cx, |view, cx| {
            view.select_inspector_tab(InspectorTab::Run, cx);
        });
        window.render_frame(cx);
        view.update(cx, |view, _| assert!(!view.review.has_unread()));
        assert!(window.try_find("review-unread-dot").is_none());
        assert!(window.try_find(("tab-unread", 1usize)).is_none());
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn transcript_renders_all_message_and_activity_variants(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "write_file".to_owned(),
        arguments: serde_json::json!({"path":"src/lib.rs"}),
    };
    let activity = AgentActivityRecord {
        id: ActivityId::new(),
        run_id: RunId::new(),
        timeline_ordinal: 0,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::File,
        status: AgentActivityStatus::Completed,
        started_at: Timestamp::from_unix_millis(0),
        completed_at: None,
        elapsed_ms: Some(1500),
        data: AgentActivityData::File {
            call: call.clone(),
            operation: FileActivityOperation::Write,
            path: Some("src/lib.rs".to_owned()),
            result: Some(ToolResult::success(&call, "updated file".to_owned())),
        },
    };
    render_scenario(cx, |view| {
        view.session.expanded_tools.insert(call.id, true);
        view.activity_records.insert(activity.id, activity);
        view.plan = Some(crate::state::PlanState {
            steps: vec!["Inspect".to_owned(), "Edit".to_owned()],
            completed: BTreeSet::from([0]),
            active: Some(1),
        });
        view.timeline = vec![
            TimelineItem::User("Please update the file".to_owned()),
            TimelineItem::Assistant(AssistantTurn {
                parts: vec![
                    AssistantPart::Reasoning("The file needs a small edit.".to_owned()),
                    AssistantPart::Text("# Done\nThe file is updated.".to_owned()),
                    AssistantPart::Tool(Box::new(ToolPart {
                        id: call.id,
                        name: "write_file".to_owned(),
                        title: "Edit src/lib.rs".to_owned(),
                        status: ToolPartStatus::Completed,
                        detail: Some("src/lib.rs".to_owned()),
                        output: Some("updated file".to_owned()),
                        elapsed_ms: Some(1500),
                        approval_pending: false,
                        policy: None,
                    })),
                    AssistantPart::Evidence(vec![EvidenceText {
                        label: "src/lib.rs".to_owned(),
                        uri: "https://example.com/diff".to_owned(),
                    }]),
                ],
                streaming: true,
            }),
            TimelineItem::System(SystemNote::status("Working".to_owned())),
            TimelineItem::System(SystemNote {
                tone: SystemTone::Error,
                heading: Some("save · persistence".to_owned()),
                text: "write failed".to_owned(),
                details: None,
                progress: None,
                retryable: true,
            }),
        ];
        view.pending_input = Some("Which branch should I use?".to_owned());
        view.pending_approval = Some(call);
        view.model = ModelId::new("deterministic/demo");
    });
}

#[gpui_kit::test]
fn reasoning_visibility_follows_the_settings_toggle(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let key = super::tool_element_id(0, 0);

    for (show_reasoning, expected) in [(false, false), (true, true)] {
        let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
            let view = cx.new(|cx| {
                let mut view = LoomView::new_for_test(cx.focus_handle());
                view.show_reasoning = show_reasoning;
                view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
                    parts: vec![
                        AssistantPart::Reasoning("weighed the options".to_owned()),
                        AssistantPart::Text("the answer".to_owned()),
                    ],
                    streaming: false,
                })];
                view
            });
            gpui_kit::component::Root::new(view, window, cx)
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.try_find(("reasoning", key)).is_some(),
                expected,
                "reasoning visibility should be {expected}"
            );
        })
        .unwrap();
    }
}

/// One agent entry holding a tool call with a body, gathered reasoning, and
/// text, so every disclosure a detail level controls applies to it.
fn output_detail_turn() -> TimelineItem {
    TimelineItem::Assistant(AssistantTurn {
        parts: vec![
            AssistantPart::Tool(Box::new(ToolPart {
                id: ToolCallId::new(),
                name: "web_search".to_owned(),
                title: "Web search \"needle\"".to_owned(),
                status: ToolPartStatus::Completed,
                detail: None,
                output: Some(r#"{"results":[]}"#.to_owned()),
                elapsed_ms: Some(12),
                approval_pending: false,
                policy: None,
            })),
            AssistantPart::Reasoning("weighed the options".to_owned()),
            AssistantPart::Text("the answer".to_owned()),
        ],
        streaming: false,
    })
}

#[gpui_kit::test]
fn medium_output_detail_keeps_tool_activity_collapsed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.output_detail = OutputDetail::Medium;
            view.sessions = vec![view.active_session.clone()];
            view.timeline = vec![output_detail_turn()];
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Medium is today's transcript: the run stays behind its usage summary,
        // and reasoning stays behind the Show model reasoning switch.
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("tool", 0u64)).is_none());
        assert!(window.try_find(("copy-tool-output", 0u64)).is_none());
        assert!(window.try_find(("reasoning-header", 1u64)).is_none());
        assert!(window.try_find(("assistant-text", 2u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn low_output_detail_shows_only_the_agent_replies(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.output_detail = OutputDetail::Low;
            // Even with reasoning switched on, Low shows the replies only.
            view.show_reasoning = true;
            view.sessions = vec![view.active_session.clone()];
            view.timeline = vec![output_detail_turn()];
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("tool-usage-header", 0u64)).is_none());
        assert!(window.try_find(("reasoning-header", 1u64)).is_none());
        assert!(window.try_find(("assistant-text", 2u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn low_output_detail_keeps_a_blocked_tool_run_reachable(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let call = loom_model::ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::Value::Null,
    };
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.output_detail = OutputDetail::Low;
            view.sessions = vec![view.active_session.clone()];
            view.pending_approval = Some(call.clone());
            view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
                parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                    id: call.id,
                    name: "run_command".to_owned(),
                    title: "Run cargo test".to_owned(),
                    status: ToolPartStatus::AwaitingApproval,
                    detail: Some("cargo test".to_owned()),
                    output: None,
                    elapsed_ms: None,
                    approval_pending: true,
                    policy: None,
                }))],
                streaming: false,
            })];
            view
        });
        gpui_kit::component::Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // A run blocked on the user keeps its usage block at every level, so the
        // decision control stays reachable without a click.
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        assert!(window.try_find(("approve-tool", 0u64)).is_some());
        assert!(window.try_find(("reject-tool", 0u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn high_output_detail_opens_the_disclosures_without_a_click(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.output_detail = OutputDetail::High;
        view.show_reasoning = true;
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![output_detail_turn()];
        view
    });
    cx.update_window(handle.into(), |view, window, cx| {
        let view = view.downcast::<LoomView>().unwrap();
        window.render_frame(cx);
        assert!(window.try_find(("reasoning-header", 1u64)).is_some());
        assert!(window.try_find(("reasoning-body", 1u64)).is_some());
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("copy-tool-output", 0u64)).is_some());
        // The disclosures are open because the level is High, not because a
        // click was recorded: High is a display default, not a lock.
        view.update(cx, |view, _| {
            assert!(view.session.expanded_reasoning.is_empty());
            assert!(view.session.expanded_tool_usage.is_empty());
            assert!(view.session.expanded_tools.is_empty());
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn high_output_detail_lets_the_user_close_an_open_disclosure(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.output_detail = OutputDetail::High;
        view.show_reasoning = true;
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![output_detail_turn()];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("copy-tool-output", 0u64)).is_some());

        // A click closes the summary the level opened, and the level must not
        // spring it back open on the next frame.
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-usage-header", 0u64)).is_some());
        assert!(window.try_find(("tool-header", 0u64)).is_none());
        assert!(window.try_find(("copy-tool-output", 0u64)).is_none());

        // The gathered reasoning disclosure is the user's to close as well.
        window.click(("reasoning-header", 1u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("reasoning-header", 1u64)).is_some());
        assert!(window.try_find(("reasoning-body", 1u64)).is_none());

        // Clicking again opens the summary, so the choice toggles both ways.
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("copy-tool-output", 0u64)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_running_tool_block_can_be_closed_after_it_opens(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::Assistant(AssistantTurn {
            parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                id: ToolCallId::new(),
                name: "web_search".to_owned(),
                title: "Web search \"needle\"".to_owned(),
                status: ToolPartStatus::Running,
                detail: None,
                output: Some(r#"{"results":[]}"#.to_owned()),
                elapsed_ms: None,
                approval_pending: false,
                policy: None,
            }))],
            streaming: false,
        })];
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("tool-usage-header", 0u64), cx);
        window.render_frame(cx);
        // A running call opens its own block so its progress is visible.
        assert!(window.try_find(("copy-tool-output", 0u64)).is_some());

        // The user can still close it while it runs.
        window.click(("tool-header", 0u64), cx);
        window.render_frame(cx);
        assert!(window.try_find(("tool-header", 0u64)).is_some());
        assert!(window.try_find(("copy-tool-output", 0u64)).is_none());
    })
    .unwrap();
}
