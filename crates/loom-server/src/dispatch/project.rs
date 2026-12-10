use super::*;

impl InProcessConnection {
    pub(super) fn project_dispatch(
        &self,
        request: ClientRequest,
        request_id: RequestId,
    ) -> Result<ServerResponse> {
        match request {
            ClientRequest::Project(ProjectRequest::GetProjectSnapshot { project_id }) => {
                Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    self.load_project_snapshot(project_id)?,
                )))
            }
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id }) => {
                Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    self.load_project_snapshot_for_session(session_id)?,
                )))
            }
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotsForSessions {
                session_ids,
            }) => {
                let readable = self.readable_sessions()?;
                let mut snapshots: Vec<loom_core::ProjectSnapshot> = Vec::new();
                for session_id in session_ids.into_iter().take(MAX_SESSION_SNAPSHOTS) {
                    if readable
                        .as_ref()
                        .is_some_and(|readable| !readable.contains(&session_id))
                    {
                        continue;
                    }
                    let Ok(snapshot) = self.load_project_snapshot_for_session(session_id) else {
                        // A session with no project answers for itself; one that
                        // does not exist is left out.
                        continue;
                    };
                    if snapshots
                        .iter()
                        .any(|known| known.project_id == snapshot.project_id)
                    {
                        continue;
                    }
                    snapshots.push(snapshot);
                }
                Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshots {
                    snapshots,
                }))
            }
            ClientRequest::Project(ProjectRequest::PreflightProjectMigration { project_id }) => Ok(
                ServerResponse::Project(ProjectResponse::ProjectMigrationPreflight(
                    self.backend.project_migration_preflight(project_id)?,
                )),
            ),
            ClientRequest::Project(ProjectRequest::ExportProject {
                project_id,
                acknowledge_local_state,
                offset,
                max_bytes,
            }) => {
                let chunk = self.backend.project_export_chunk(
                    project_id,
                    acknowledge_local_state,
                    offset,
                    max_bytes,
                )?;
                Ok(ServerResponse::Project(
                    ProjectResponse::ProjectExportChunk {
                        total_bytes: chunk.total_bytes,
                        digest: chunk.digest,
                        offset: chunk.offset,
                        data: chunk.data,
                    },
                ))
            }
            ClientRequest::Project(ProjectRequest::ImportProject {
                upload_id,
                workspace_id,
                total_bytes,
                digest,
                offset,
                data,
            }) => {
                let owner = self.participant().map(|participant| participant.id);
                Ok(ServerResponse::Project(
                    match self.backend.project_import_chunk(
                        crate::backend::ProjectImportChunk {
                            upload_id,
                            workspace_id,
                            total_bytes,
                            digest,
                            offset,
                            data,
                        },
                        owner,
                    )? {
                        crate::backend::ProjectImportOutcome::Progress { received } => {
                            ProjectResponse::ProjectImportProgress { received }
                        }
                        crate::backend::ProjectImportOutcome::Imported { report, detached } => {
                            ProjectResponse::ProjectImported {
                                project_id: report.project_id,
                                sessions: u32::try_from(report.sessions).unwrap_or(u32::MAX),
                                digest: report.digest,
                                detached,
                            }
                        }
                    },
                ))
            }
            ClientRequest::Project(ProjectRequest::CreateSubProject {
                parent_session_id,
                name,
            }) => self.create_sub_project(parent_session_id, name),
            ClientRequest::Project(ProjectRequest::GetProjectChildModels { session_id }) => {
                self.get_project_child_models(session_id)
            }
            ClientRequest::Project(ProjectRequest::SetProjectChildModels {
                session_id,
                policy,
            }) => self.set_project_child_models(session_id, policy),
            ClientRequest::Project(ProjectRequest::SendProjectAgentMessage { message }) => {
                self.send_project_agent_message(request_id, message)
            }
            ClientRequest::Project(ProjectRequest::ListProjectAgentMessages {
                project_id,
                session_id,
                after_project_sequence,
                limit,
            }) => self.list_project_agent_messages(
                project_id,
                session_id,
                after_project_sequence.unwrap_or(0),
                limit,
            ),
            ClientRequest::Project(ProjectRequest::ControlProjectChild {
                project_id,
                manager_session_id,
                task_id,
                action,
                onto,
            }) => {
                let outcome = self.control_project_child(
                    manager_session_id,
                    project_id,
                    task_id,
                    action,
                    None,
                    onto,
                )?;
                // A rebase moves the child's own branch, so it answers with the
                // worktree record that names the new base and result revision.
                if action == ProjectChildControlAction::Rebase
                    && let Some(worktree) = outcome.worktree
                {
                    return Ok(ServerResponse::Project(
                        ProjectResponse::ProjectChildWorktreeUpdated(Box::new(worktree)),
                    ));
                }
                Ok(ServerResponse::Project(
                    ProjectResponse::ProjectChildControlled {
                        task: Box::new(outcome.task),
                        run: outcome.run.map(Box::new),
                    },
                ))
            }
            ClientRequest::Project(ProjectRequest::GetProjectChildReview {
                project_id,
                manager_session_id,
                task_id,
            }) => self.get_project_child_review(project_id, manager_session_id, task_id),
            ClientRequest::Project(ProjectRequest::IntegrateProjectChild {
                project_id,
                manager_session_id,
                task_id,
                expected_parent_revision,
            }) => self.integrate_project_child(
                request_id,
                project_id,
                manager_session_id,
                task_id,
                ProjectChildIntegrationRequest {
                    expected_parent_revision,
                    // The wire request carries no scope override, so a client
                    // that is not the manager's tool surface can never land a
                    // commit its child's declaration leaves out of scope. It
                    // also chooses no integration strategy, so it gets the
                    // default fast-forward and a refusal when one is not
                    // applicable.
                    scope_override: None,
                    strategy: loom_core::ProjectWorktreeIntegrationStrategy::FastForward,
                    allow_merge: false,
                },
            ),
            ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree {
                project_id,
                manager_session_id,
                task_id,
                disposition,
            }) => self.cleanup_project_child_worktree(
                project_id,
                manager_session_id,
                task_id,
                disposition,
            ),
            _ => unreachable!("request was routed to the wrong dispatch domain"),
        }
    }
}

/// How many sessions one project-snapshot read may name.
const MAX_SESSION_SNAPSHOTS: usize = 256;
