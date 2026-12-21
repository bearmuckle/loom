//! Moving a project to another worker.
//!
//! The client holds a connection to every worker, so a move needs no address or
//! token: it reads the preflight from the source, streams the exported project
//! chunk by chunk into the target, checks that the digest the target read back
//! equals the exported one, and only then archives the source. Working files are
//! never moved. The same steps back `loom-cli project migrate`.

use super::*;
use loom_core::{
    ProjectDetachedSource, ProjectMigrationPreflight, ProjectMigrationWarning,
    ProjectMigrationWarningKind, is_remote_repository_source,
};

/// How much one export request asks for; the worker caps it too.
const CHUNK_BYTES: u32 = 128 * 1024;

/// What the source worker reported the move would leave behind.
#[derive(Clone, Debug)]
pub(crate) enum MigrationPreflightState {
    Loading,
    Ready(ProjectMigrationPreflight),
    Failed(String),
}

/// How far the move has come.
#[derive(Clone, Debug)]
pub(crate) enum MigrationPhase {
    /// Choosing the worker and reading what the move leaves behind.
    Choosing,
    /// Copying the project. `total` is 0 until the first chunk names it.
    Moving {
        received: u64,
        total: u64,
    },
    /// Cloning remote Git repositories onto the target worker.
    Reattaching {
        current: usize,
        total: usize,
        path: String,
    },
    Done(MigrationOutcome),
    /// The move stopped. Nothing was archived on the source.
    Failed(String),
}

/// A remote Git repository that could not be cloned automatically onto the
/// target worker after the project moved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MigrationReattachFailure {
    pub(crate) source: ProjectDetachedSource,
    pub(crate) reason: String,
}

/// What a finished move did.
#[derive(Clone, Debug)]
pub(crate) struct MigrationOutcome {
    pub(crate) target_name: String,
    pub(crate) sessions: u32,
    /// Set when the copy is on the target but archiving the source failed, so
    /// the project exists on both workers.
    pub(crate) source_not_archived: Option<String>,
    /// Remote Git repositories cloned onto the target worker during the move.
    pub(crate) reattached: Vec<ProjectDetachedSource>,
    /// Remote Git repositories that could not be cloned onto the target worker.
    pub(crate) reattach_failures: Vec<MigrationReattachFailure>,
    /// Remaining local-only attachments the target dropped because their files
    /// did not move.
    pub(crate) detached: Vec<ProjectDetachedSource>,
}

/// The dialog that moves one project to another worker.
#[derive(Clone, Debug)]
pub(crate) struct ProjectMigrationDialog {
    pub(crate) project_id: AgentSessionId,
    pub(crate) name: String,
    pub(crate) source_node_id: String,
    pub(crate) target_node_id: Option<String>,
    pub(crate) preflight: MigrationPreflightState,
    /// The person accepted that local state stays on the source worker.
    pub(crate) acknowledged: bool,
    pub(crate) phase: MigrationPhase,
}

impl ProjectMigrationDialog {
    /// Whether the move can be started with what has been chosen.
    pub(crate) fn can_start(&self) -> bool {
        let MigrationPreflightState::Ready(preflight) = &self.preflight else {
            return false;
        };
        matches!(self.phase, MigrationPhase::Choosing)
            && self.target_node_id.is_some()
            && preflight.can_move()
            && (!preflight.needs_acknowledgement() || self.acknowledged)
    }
}

/// One warning as a sentence.
pub(crate) fn describe_migration_warning(warning: &ProjectMigrationWarning) -> String {
    let place = format!("'{}'", warning.location);
    match &warning.kind {
        ProjectMigrationWarningKind::LocalGitState(state) => {
            let mut parts = Vec::new();
            if state.uncommitted_files > 0 {
                parts.push(format!("{} uncommitted file(s)", state.uncommitted_files));
            }
            for branch in &state.unpushed {
                parts.push(format!(
                    "{} unpushed commit(s) on {}",
                    branch.commits, branch.branch
                ));
            }
            if !state.has_remote {
                parts.push("no remote".to_owned());
            }
            format!("{place}: {}", parts.join(", "))
        }
        ProjectMigrationWarningKind::MountedFolder { source } => {
            format!("{place}: the mounted folder {source} stays on the source worker")
        }
        ProjectMigrationWarningKind::Unreadable { reason } => {
            format!("{place}: could not be inspected ({reason})")
        }
    }
}

/// Sends one request and returns its answer.
async fn call(
    backend: &BackendWorker,
    request: ClientRequest,
) -> Result<ServerResponse, LoomError> {
    backend
        .submit(RequestEnvelope::new(request))
        .wait()
        .await
        .result
}

/// The target's most recently updated workspace, where a client creates new
/// projects. A worker that has none gets a `Default`, as in the app.
async fn target_workspace(
    backend: &BackendWorker,
    known: Option<WorkspaceId>,
) -> Result<WorkspaceId, LoomError> {
    if let Some(workspace_id) = known {
        return Ok(workspace_id);
    }
    let response = call(
        backend,
        ClientRequest::Workspace(WorkspaceRequest::ListWorkspaces),
    )
    .await?;
    let ServerResponse::Workspace(WorkspaceResponse::Workspaces { workspaces }) = response else {
        return Err(unexpected_response("workspace list", response));
    };
    if let Some(workspace) = workspaces.iter().max_by_key(|item| item.updated_at) {
        return Ok(workspace.id);
    }
    let response = call(
        backend,
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: "Default".to_owned(),
        }),
    )
    .await?;
    match response {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => {
            Ok(workspace.id)
        }
        response => Err(unexpected_response("workspace creation", response)),
    }
}

impl LoomView {
    /// The workers a project on `source_node_id` can be moved to: the other
    /// connected, online ones that are signed in.
    pub(crate) fn migration_targets(&self, source_node_id: &str) -> Vec<(String, String)> {
        self.worker_nodes
            .iter()
            .filter(|node| {
                node.status.node_id != source_node_id
                    && node.connection.is_some()
                    && node.connection_state == WorkerConnectionState::Connected
                    && node.status.online
                    && self.node_backends.contains_key(&node.status.node_id)
                    && !self.awaiting_sign_in_nodes.contains(&node.status.node_id)
            })
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect()
    }

    /// Opens the dialog that moves `project_id` and reads what the move would
    /// leave behind.
    pub(crate) fn begin_project_migration(
        &mut self,
        project_id: AgentSessionId,
        cx: &mut Context<Self>,
    ) {
        let source_node_id = self
            .session_node_ids
            .get(&project_id)
            .cloned()
            .unwrap_or_else(|| self.default_backend_node_id.clone());
        let name = self
            .sessions
            .iter()
            .find(|session| session.id == project_id)
            .map(|session| session.name.clone())
            .unwrap_or_else(|| self.active_session.name.clone());
        let targets = self.migration_targets(&source_node_id);
        // One other worker leaves nothing to choose.
        let target_node_id = match targets.as_slice() {
            [(node_id, _)] => Some(node_id.clone()),
            _ => None,
        };
        self.show_surface(CoveringSurface::MigrateProject);
        self.migration_dialog = Some(ProjectMigrationDialog {
            project_id,
            name,
            source_node_id: source_node_id.clone(),
            target_node_id,
            preflight: MigrationPreflightState::Loading,
            acknowledged: false,
            phase: MigrationPhase::Choosing,
        });
        self.dispatch_to_node(
            cx,
            source_node_id,
            ClientRequest::Project(ProjectRequest::PreflightProjectMigration { project_id }),
            move |view, response, cx| {
                let Some(dialog) = view
                    .migration_dialog
                    .as_mut()
                    .filter(|dialog| dialog.project_id == project_id)
                else {
                    return;
                };
                dialog.preflight = match response.result {
                    Ok(ServerResponse::Project(ProjectResponse::ProjectMigrationPreflight(
                        preflight,
                    ))) => MigrationPreflightState::Ready(preflight),
                    Err(error) if crate::collaboration::is_unsupported_error(&error) => {
                        MigrationPreflightState::Failed(
                            "This worker is too old to move projects; update it.".to_owned(),
                        )
                    }
                    Err(error) => MigrationPreflightState::Failed(error.message),
                    Ok(response) => MigrationPreflightState::Failed(
                        unexpected_response("migration preflight", response).message,
                    ),
                };
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(crate) fn select_migration_target(&mut self, node_id: String, cx: &mut Context<Self>) {
        if let Some(dialog) = self.migration_dialog.as_mut()
            && matches!(dialog.phase, MigrationPhase::Choosing)
        {
            dialog.target_node_id = Some(node_id);
            cx.notify();
        }
    }

    pub(crate) fn set_migration_acknowledged(
        &mut self,
        acknowledged: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.migration_dialog.as_mut() {
            dialog.acknowledged = acknowledged;
            cx.notify();
        }
    }

    /// Closes the dialog. A move in progress keeps running; its result is
    /// applied to the project lists when it ends.
    pub(crate) fn close_migration_dialog(&mut self, cx: &mut Context<Self>) {
        if self.covering_surface() == Some(CoveringSurface::MigrateProject) {
            self.close_covering_surface();
        } else {
            self.migration_dialog = None;
        }
        cx.notify();
    }

    /// Opens the moved project, now on the target.
    pub(crate) fn open_migrated_project(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.migration_dialog.clone() else {
            return;
        };
        self.close_migration_dialog(cx);
        if let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.id == dialog.project_id)
            .cloned()
        {
            self.select_session(session, cx);
        }
    }

    /// Starts the move: copy to the target, verify, then archive the source.
    pub(crate) fn start_project_migration(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.migration_dialog.as_mut() else {
            return;
        };
        if !dialog.can_start() {
            return;
        }
        let project_id = dialog.project_id;
        let source_node_id = dialog.source_node_id.clone();
        let Some(target_node_id) = dialog.target_node_id.clone() else {
            return;
        };
        let acknowledge = matches!(
            &dialog.preflight,
            MigrationPreflightState::Ready(preflight) if preflight.needs_acknowledgement()
        );
        dialog.phase = MigrationPhase::Moving {
            received: 0,
            total: 0,
        };
        let (Some(source), Some(target)) = (
            self.node_backends.get(&source_node_id).cloned(),
            self.node_backends.get(&target_node_id).cloned(),
        ) else {
            self.fail_migration("A worker is no longer connected.".to_owned(), cx);
            return;
        };
        let target_name = self
            .node_names
            .get(&target_node_id)
            .cloned()
            .unwrap_or_else(|| target_node_id.clone());
        let known_workspace = self
            .node_workspaces
            .get(&target_node_id)
            .and_then(|workspaces| active_workspace(workspaces))
            .map(|workspace| workspace.id);
        cx.notify();
        cx.spawn(async move |view, cx| {
            // Read the source root's attached repositories and mounted folders
            // before exporting and archiving so remote Git repositories (and
            // older records whose origin URL is only known from the checkout)
            // can be cloned onto the target right after import.
            let (mounted_paths, source_repos) = read_source_repositories(&source, project_id).await;
            let result = copy_project(
                &source,
                &target,
                known_workspace,
                project_id,
                acknowledge,
                |received, total| {
                    view.update(cx, |view, cx| {
                        if let Some(dialog) = view.migration_dialog.as_mut()
                            && dialog.project_id == project_id
                        {
                            dialog.phase = MigrationPhase::Moving { received, total };
                            cx.notify();
                        }
                    })
                    .ok();
                },
            )
            .await;
            let outcome = match result {
                Ok((sessions, detached)) => {
                    // The copy is verified, so the source can give the project up.
                    let archived = call(
                        &source,
                        ClientRequest::Session(SessionRequest::ArchiveAgentSession {
                            session_id: project_id,
                        }),
                    )
                    .await;
                    let source_not_archived = match archived {
                        Ok(ServerResponse::Session(SessionResponse::AgentSessionArchived(_))) => {
                            None
                        }
                        Ok(response) => {
                            Some(unexpected_response("session archive", response).message)
                        }
                        Err(error) => Some(error.message),
                    };
                    let (reattached, reattach_failures, detached) = reattach_remote_repositories(
                        &target,
                        project_id,
                        &mounted_paths,
                        &source_repos,
                        detached,
                        |current, total, path| {
                            view.update(cx, |view, cx| {
                                if let Some(dialog) = view.migration_dialog.as_mut()
                                    && dialog.project_id == project_id
                                {
                                    dialog.phase = MigrationPhase::Reattaching {
                                        current,
                                        total,
                                        path,
                                    };
                                    cx.notify();
                                }
                            })
                            .ok();
                        },
                    )
                    .await;
                    Ok(MigrationOutcome {
                        target_name,
                        sessions,
                        source_not_archived,
                        reattached,
                        reattach_failures,
                        detached,
                    })
                }
                Err(error) => Err(error),
            };
            view.update(cx, |view, cx| {
                view.finish_project_migration(project_id, outcome, cx)
            })
            .ok();
        })
        .detach();
    }

    fn fail_migration(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(dialog) = self.migration_dialog.as_mut() {
            dialog.phase = MigrationPhase::Failed(message);
        }
        cx.notify();
    }

    fn finish_project_migration(
        &mut self,
        project_id: AgentSessionId,
        outcome: Result<MigrationOutcome, LoomError>,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .migration_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.project_id == project_id);
        match outcome {
            Ok(outcome) => {
                if current && let Some(dialog) = self.migration_dialog.as_mut() {
                    dialog.phase = MigrationPhase::Done(outcome);
                }
                // The project is now listed by the target and archived on the
                // source, so every worker's list is read again.
                self.reload_sessions(cx);
            }
            Err(error) => {
                log::warn!(
                    "[loom-ui] moving project {project_id} failed: {:?}: {}",
                    error.code,
                    error.message
                );
                if current {
                    self.fail_migration(error.message, cx);
                } else {
                    self.record_backend_error("move project", error);
                }
            }
        }
        cx.notify();
    }
}

/// Copies a project from `source` to `target`, calling `progress` after every
/// chunk, and returns how many sessions arrived and which attachments the
/// target dropped. The source is not changed.
async fn copy_project(
    source: &BackendWorker,
    target: &BackendWorker,
    known_workspace: Option<WorkspaceId>,
    project_id: AgentSessionId,
    acknowledge_local_state: bool,
    mut progress: impl FnMut(u64, u64),
) -> Result<(u32, Vec<ProjectDetachedSource>), LoomError> {
    let workspace_id = target_workspace(target, known_workspace).await?;
    let upload_id = loom_core::RequestId::new().to_string();
    let mut offset = 0_u64;
    loop {
        let response = call(
            source,
            ClientRequest::Project(ProjectRequest::ExportProject {
                project_id,
                acknowledge_local_state,
                offset,
                max_bytes: CHUNK_BYTES,
            }),
        )
        .await?;
        let ServerResponse::Project(ProjectResponse::ProjectExportChunk {
            total_bytes,
            digest,
            data,
            ..
        }) = response
        else {
            return Err(unexpected_response("project export", response));
        };
        // An empty chunk short of the end would repeat forever.
        if data.is_empty() {
            return Err(LoomError::invalid_state(
                "the source worker returned an empty export chunk",
            ));
        }
        let length = data.len() as u64;
        let response = call(
            target,
            ClientRequest::Project(ProjectRequest::ImportProject {
                upload_id: upload_id.clone(),
                workspace_id,
                total_bytes,
                digest: digest.clone(),
                offset,
                data,
            }),
        )
        .await?;
        offset += length;
        progress(offset, total_bytes);
        match response {
            ServerResponse::Project(ProjectResponse::ProjectImportProgress { received })
                if received == offset && offset < total_bytes => {}
            ServerResponse::Project(ProjectResponse::ProjectImported {
                project_id: imported,
                sessions,
                digest: stored,
                detached,
            }) if imported == project_id && offset == total_bytes => {
                if stored != digest {
                    return Err(LoomError::invalid_state(
                        "the target stored a different project than was exported; the source is \
                         unchanged",
                    ));
                }
                return Ok((sessions, detached));
            }
            response => return Err(unexpected_response("project import", response)),
        }
    }
}

/// Reads the project root's mounted directory paths and attached repositories
/// from the source worker before the move archives it.
///
/// Listing repositories on the source worker also resolves legacy display-name
/// records from their checkout's `origin` remote URL. Errors degrade to empty
/// lists so a read failure never blocks the move itself.
async fn read_source_repositories(
    source: &BackendWorker,
    project_id: AgentSessionId,
) -> (Vec<String>, Vec<(String, String)>) {
    let mounted_paths = match call(
        source,
        ClientRequest::Filesystem(FilesystemRequest::ListSessionDirectories {
            session_id: project_id,
        }),
    )
    .await
    {
        Ok(ServerResponse::Filesystem(FilesystemResponse::SessionDirectories { directories })) => {
            directories.into_iter().map(|dir| dir.path).collect()
        }
        Ok(response) => {
            log::warn!(
                "[loom-ui] unexpected response reading mounted directories before moving {project_id}: {response:?}"
            );
            Vec::new()
        }
        Err(error) => {
            log::warn!(
                "[loom-ui] could not list mounted directories before moving {project_id}: {}",
                error.message
            );
            Vec::new()
        }
    };
    let repositories = match call(
        source,
        ClientRequest::Repository(RepositoryRequest::ListSessionRepositories {
            session_id: project_id,
        }),
    )
    .await
    {
        Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositories {
            repositories,
        })) => repositories
            .into_iter()
            .filter(|repo| {
                !mounted_paths
                    .iter()
                    .any(|mount| path_is_within(&repo.path, mount))
            })
            .map(|repo| (repo.path, repo.source))
            .collect(),
        Ok(response) => {
            log::warn!(
                "[loom-ui] unexpected response reading repositories before moving {project_id}: {response:?}"
            );
            Vec::new()
        }
        Err(error) => {
            log::warn!(
                "[loom-ui] could not list repositories before moving {project_id}: {}",
                error.message
            );
            Vec::new()
        }
    };
    (mounted_paths, repositories)
}

/// Re-clones every remote Git repository attached to `project_id` onto
/// `target`, returning what was reattached, what failed to clone, and the
/// remaining local-only detached entries.
async fn reattach_remote_repositories(
    target: &BackendWorker,
    project_id: AgentSessionId,
    mounted_paths: &[String],
    source_repos: &[(String, String)],
    detached: Vec<ProjectDetachedSource>,
    mut progress: impl FnMut(usize, usize, String),
) -> (
    Vec<ProjectDetachedSource>,
    Vec<MigrationReattachFailure>,
    Vec<ProjectDetachedSource>,
) {
    let mut candidates: Vec<(String, String)> = Vec::new();
    for (path, url) in source_repos {
        if is_remote_repository_source(url)
            && !candidates.iter().any(|(existing, _)| existing == path)
        {
            candidates.push((path.clone(), url.clone()));
        }
    }
    for entry in &detached {
        if entry.session_id == project_id
            && !mounted_paths
                .iter()
                .any(|mount| path_is_within(&entry.path, mount))
            && is_remote_repository_source(&entry.source)
            && !candidates
                .iter()
                .any(|(existing, _)| existing == &entry.path)
        {
            candidates.push((entry.path.clone(), entry.source.clone()));
        }
    }

    let total = candidates.len();
    let mut reattached = Vec::new();
    let mut failures = Vec::new();
    for (index, (path, url)) in candidates.iter().enumerate() {
        progress(index + 1, total, path.clone());
        let entry = ProjectDetachedSource {
            session_id: project_id,
            path: path.clone(),
            source: url.clone(),
        };
        let response = call(
            target,
            ClientRequest::Repository(RepositoryRequest::AttachSessionRepository {
                session_id: project_id,
                source: url.clone(),
                path: path.clone(),
                revision: None,
                reuse_local: true,
            }),
        )
        .await;
        match response {
            Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositoryAttached(_))) => {
                reattached.push(entry);
            }
            Ok(response) => {
                let reason = unexpected_response("repository attachment", response).message;
                log::warn!(
                    "[loom-ui] could not reattach {url} at {path} on moved project {project_id}: {reason}"
                );
                failures.push(MigrationReattachFailure {
                    source: entry,
                    reason,
                });
            }
            Err(error) => {
                log::warn!(
                    "[loom-ui] could not reattach {url} at {path} on moved project {project_id}: {}",
                    error.message
                );
                failures.push(MigrationReattachFailure {
                    source: entry,
                    reason: error.message,
                });
            }
        }
    }

    let remaining_detached = detached
        .into_iter()
        .filter(|entry| {
            !(entry.session_id == project_id
                && candidates.iter().any(|(path, _)| path == &entry.path))
        })
        .collect();
    (reattached, failures, remaining_detached)
}

fn path_is_within(path: &str, mount: &str) -> bool {
    path == mount || path.starts_with(&format!("{mount}/"))
}
