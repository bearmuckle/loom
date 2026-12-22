//! Moving a project's stored state to another worker.
//!
//! The source worker serializes the project once, then serves it in chunks; the
//! target worker collects chunks and imports the whole bundle in one
//! transaction. Neither side moves working files: the preflight reports
//! what the move would leave behind so the caller can acknowledge it.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use loom_core::{
    GitLocalState, ParticipantId, ProjectDetachedSource, ProjectMigrationPreflight,
    ProjectMigrationWarning, ProjectMigrationWarningKind,
};
use loom_persistence::{ProjectBundle, ProjectImportReport};

use super::*;

/// The most one chunk carries, so a frame stays far below the frame limit.
pub(crate) const PROJECT_TRANSFER_CHUNK_BYTES: u32 = 128 * 1024;
/// The largest serialized project a worker accepts or serves.
const PROJECT_TRANSFER_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// Open transfers per direction, so abandoned ones cannot hold memory.
const PROJECT_TRANSFER_MAX_OPEN: usize = 4;
const PROJECT_TRANSFER_TTL: Duration = Duration::from_secs(15 * 60);

struct ExportSlot {
    bytes: Arc<Vec<u8>>,
    digest: String,
    created: Instant,
}

struct ImportSlot {
    bytes: Vec<u8>,
    total: u64,
    digest: String,
    created: Instant,
}

/// Transfers in flight on this worker.
#[derive(Default)]
pub(crate) struct ProjectTransfers {
    exports: Mutex<BTreeMap<AgentSessionId, ExportSlot>>,
    imports: Mutex<BTreeMap<String, ImportSlot>>,
}

/// One chunk of an exported project.
pub(crate) struct ProjectExportChunk {
    pub total_bytes: u64,
    pub digest: String,
    pub offset: u64,
    pub data: Vec<u8>,
}

/// One chunk of an incoming project.
pub(crate) struct ProjectImportChunk {
    pub upload_id: String,
    pub workspace_id: WorkspaceId,
    pub total_bytes: u64,
    pub digest: String,
    pub offset: u64,
    pub data: Vec<u8>,
}

/// The result of one import chunk.
pub(crate) enum ProjectImportOutcome {
    Progress {
        received: u64,
    },
    Imported {
        report: ProjectImportReport,
        detached: Vec<ProjectDetachedSource>,
    },
}

fn unsupported() -> LoomError {
    LoomError::new(
        ErrorCode::UnsupportedCapability,
        "moving a project requires durable storage",
        false,
    )
}

fn lock_error() -> LoomError {
    LoomError::new(ErrorCode::Internal, "transfer state was poisoned", true)
}

impl InProcessBackend {
    /// Reads what moving `project_id` would leave behind, without changing
    /// anything. Work that is still running refuses the move; local Git state
    /// and mounted folders are warnings.
    pub(crate) fn project_migration_preflight(
        &self,
        project_id: AgentSessionId,
    ) -> Result<ProjectMigrationPreflight> {
        let persistence = self.persistence.as_ref().ok_or_else(unsupported)?;
        let project = persistence
            .load_project_snapshot_for_session(project_id)?
            .filter(|project| project.root_session_id == project_id)
            .ok_or_else(|| LoomError::not_found("project", project_id))?;
        let mut sessions = project
            .agents
            .iter()
            .map(|agent| agent.session_id)
            .collect::<BTreeSet<_>>();
        sessions.insert(project_id);

        let mut blockers = BTreeSet::new();
        blockers.extend(self.non_terminal_runs_of_sessions(&sessions)?);
        for (run_id, summary) in persistence.load_active_run_summaries()? {
            if sessions.contains(&summary.snapshot.session_id)
                && !is_terminal_agent_run_state(summary.snapshot.state)
            {
                blockers.insert(format!("{run_id} ({:?})", summary.snapshot.state));
            }
        }
        let mut blockers = blockers
            .into_iter()
            .map(|run| format!("run {run} is not finished"))
            .collect::<Vec<_>>();
        for task in &project.tasks {
            if !matches!(
                task.status,
                loom_core::DelegatedTaskStatus::Completed
                    | loom_core::DelegatedTaskStatus::Failed
                    | loom_core::DelegatedTaskStatus::Cancelled
            ) {
                blockers.push(format!("task for {} is {:?}", task.child_name, task.status));
            }
        }

        let mut warnings = Vec::new();
        for session_id in &sessions {
            let filesystem = match self.restore_session_filesystem(*session_id) {
                Ok(filesystem) => filesystem,
                Err(error) => {
                    warnings.push(ProjectMigrationWarning {
                        session_id: *session_id,
                        location: String::new(),
                        kind: ProjectMigrationWarningKind::Unreadable {
                            reason: error.message,
                        },
                    });
                    continue;
                }
            };
            let repositories = self
                .session_repositories()?
                .get(session_id)
                .map(|repositories| repositories.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            for repository in repositories {
                let state: Result<GitLocalState> = self
                    .session_git(*session_id, repository.id)
                    .and_then(|git| git.local_state());
                match state {
                    Ok(state) if state.is_fully_pushed() => {}
                    Ok(state) => warnings.push(ProjectMigrationWarning {
                        session_id: *session_id,
                        location: repository.path.clone(),
                        kind: ProjectMigrationWarningKind::LocalGitState(state),
                    }),
                    Err(error) => warnings.push(ProjectMigrationWarning {
                        session_id: *session_id,
                        location: repository.path.clone(),
                        kind: ProjectMigrationWarningKind::Unreadable {
                            reason: error.message,
                        },
                    }),
                }
            }
            for (path, source) in filesystem.mounted_directories()? {
                warnings.push(ProjectMigrationWarning {
                    session_id: *session_id,
                    location: path,
                    kind: ProjectMigrationWarningKind::MountedFolder {
                        source: source.display().to_string(),
                    },
                });
            }
        }
        Ok(ProjectMigrationPreflight {
            project_id,
            session_count: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
            blockers,
            warnings,
        })
    }

    /// Serves one chunk of a project's serialized state.
    ///
    /// The first chunk (`offset` 0) runs the preflight, refuses a project with
    /// running work or with unacknowledged local state, and takes the snapshot
    /// that the later chunks read, so a project that changes mid-transfer is
    /// still read as one consistent state.
    pub(crate) fn project_export_chunk(
        &self,
        project_id: AgentSessionId,
        acknowledge_local_state: bool,
        offset: u64,
        max_bytes: u32,
    ) -> Result<ProjectExportChunk> {
        let persistence = self.persistence.as_ref().ok_or_else(unsupported)?;
        if offset == 0 {
            let preflight = self.project_migration_preflight(project_id)?;
            if !preflight.can_move() {
                return Err(LoomError::invalid_state(format!(
                    "the project cannot be moved yet: {}",
                    preflight.blockers.join("; ")
                )));
            }
            if preflight.needs_acknowledgement() && !acknowledge_local_state {
                return Err(LoomError::conflict(format!(
                    "moving the project leaves {} local item(s) behind; \
                     acknowledge them to continue",
                    preflight.warnings.len()
                )));
            }
            // The export reads the database, so write the live state first.
            self.persist_state()?;
            let bundle = persistence.export_project(project_id)?;
            let digest = bundle.digest.clone();
            let bytes = rmp_serde::to_vec_named(&bundle).map_err(|error| {
                LoomError::new(
                    ErrorCode::Internal,
                    format!("could not encode the project: {error}"),
                    false,
                )
            })?;
            if bytes.len() as u64 > PROJECT_TRANSFER_MAX_BYTES {
                return Err(LoomError::invalid_request(
                    "the project is too large to move in one transfer",
                ));
            }
            let mut exports = self
                .project_transfers
                .exports
                .lock()
                .map_err(|_| lock_error())?;
            exports.retain(|_, slot| slot.created.elapsed() < PROJECT_TRANSFER_TTL);
            if !exports.contains_key(&project_id) && exports.len() >= PROJECT_TRANSFER_MAX_OPEN {
                return Err(LoomError::invalid_state(
                    "too many project exports are open on this worker",
                ));
            }
            exports.insert(
                project_id,
                ExportSlot {
                    bytes: Arc::new(bytes),
                    digest,
                    created: Instant::now(),
                },
            );
        }
        let (bytes, digest) = {
            let mut exports = self
                .project_transfers
                .exports
                .lock()
                .map_err(|_| lock_error())?;
            exports.retain(|_, slot| slot.created.elapsed() < PROJECT_TRANSFER_TTL);
            let slot = exports.get(&project_id).ok_or_else(|| {
                LoomError::invalid_state("no export is open for this project; start at offset 0")
            })?;
            (slot.bytes.clone(), slot.digest.clone())
        };
        let total = bytes.len() as u64;
        if offset > total {
            return Err(LoomError::invalid_request("export offset is past the end"));
        }
        let length =
            u64::from(max_bytes.clamp(1, PROJECT_TRANSFER_CHUNK_BYTES)).min(total - offset);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = start + usize::try_from(length).unwrap_or(0);
        let data = bytes[start..end].to_vec();
        if offset + length >= total {
            // The last chunk was served; a re-read starts a new export.
            self.project_transfers
                .exports
                .lock()
                .map_err(|_| lock_error())?
                .remove(&project_id);
        }
        Ok(ProjectExportChunk {
            total_bytes: total,
            digest,
            offset,
            data,
        })
    }

    /// Collects one chunk of an incoming project and imports it with the last.
    pub(crate) fn project_import_chunk(
        &self,
        chunk: ProjectImportChunk,
        owner: Option<ParticipantId>,
    ) -> Result<ProjectImportOutcome> {
        let ProjectImportChunk {
            upload_id,
            workspace_id,
            total_bytes,
            digest,
            offset,
            data,
        } = chunk;
        if self.persistence.is_none() {
            return Err(unsupported());
        }
        if total_bytes == 0 || total_bytes > PROJECT_TRANSFER_MAX_BYTES {
            return Err(LoomError::invalid_request(
                "the project transfer size is out of range",
            ));
        }
        if data.len() > PROJECT_TRANSFER_CHUNK_BYTES as usize {
            return Err(LoomError::invalid_request("the chunk is too large"));
        }
        let complete = {
            let mut imports = self
                .project_transfers
                .imports
                .lock()
                .map_err(|_| lock_error())?;
            imports.retain(|_, slot| slot.created.elapsed() < PROJECT_TRANSFER_TTL);
            if offset == 0 {
                if !imports.contains_key(&upload_id) && imports.len() >= PROJECT_TRANSFER_MAX_OPEN {
                    return Err(LoomError::invalid_state(
                        "too many project imports are open on this worker",
                    ));
                }
                imports.insert(
                    upload_id.clone(),
                    ImportSlot {
                        bytes: Vec::new(),
                        total: total_bytes,
                        digest: digest.clone(),
                        created: Instant::now(),
                    },
                );
            }
            let slot = imports.get_mut(&upload_id).ok_or_else(|| {
                LoomError::invalid_state("no import is open under this id; start at offset 0")
            })?;
            if slot.total != total_bytes || slot.digest != digest {
                imports.remove(&upload_id);
                return Err(LoomError::invalid_request(
                    "the transfer changed size or digest part way",
                ));
            }
            if slot.bytes.len() as u64 != offset
                || slot.bytes.len() as u64 + data.len() as u64 > slot.total
            {
                let received = slot.bytes.len() as u64;
                return Err(LoomError::invalid_request(format!(
                    "chunk at offset {offset} does not follow the {received} bytes received"
                )));
            }
            slot.bytes.extend_from_slice(&data);
            if slot.bytes.len() as u64 == slot.total {
                imports.remove(&upload_id)
            } else {
                return Ok(ProjectImportOutcome::Progress {
                    received: slot.bytes.len() as u64,
                });
            }
        };
        let Some(slot) = complete else {
            return Err(LoomError::invalid_state("the import slot disappeared"));
        };
        let bundle: ProjectBundle = rmp_serde::from_slice(&slot.bytes).map_err(|error| {
            LoomError::invalid_request(format!("the project transfer is malformed: {error}"))
        })?;
        if bundle.digest != slot.digest {
            return Err(LoomError::invalid_request(
                "the project transfer does not match its announced digest",
            ));
        }
        let (report, detached) = self.adopt_imported_project(&bundle, workspace_id, owner)?;
        // Writes the relocated filesystems; the adoption holds the save gate,
        // so this has to follow it.
        self.persist_state()?;
        Ok(ProjectImportOutcome::Imported { report, detached })
    }

    /// Stores an imported project and makes the live worker see it.
    ///
    /// Stored rows alone are not enough: the worker keeps its session catalog,
    /// policies and filesystem index in memory and saves them back, so rows
    /// the memory does not know would be pruned by the next save. The save
    /// gate is held from the import to the end of the adoption, so no save can
    /// run in between.
    fn adopt_imported_project(
        &self,
        bundle: &ProjectBundle,
        workspace_id: WorkspaceId,
        owner: Option<ParticipantId>,
    ) -> Result<(ProjectImportReport, Vec<ProjectDetachedSource>)> {
        let persistence = self.persistence.as_ref().ok_or_else(unsupported)?;
        let _archive = self.archive_gate()?;
        self.workspace_records()?.get(workspace_id)?;
        for session_id in &bundle.session_ids {
            if self.sessions()?.get(*session_id).is_ok() {
                return Err(LoomError::conflict(format!(
                    "session '{session_id}' already exists on this worker"
                )));
            }
        }
        // Write the live state before the gate closes: a save needs the gate.
        self.persist_state()?;
        let _persist = self.state_persist_gate.write().map_err(|_| {
            LoomError::new(
                ErrorCode::Internal,
                "state persistence lock was poisoned",
                true,
            )
        })?;
        let report = persistence.import_project(bundle, workspace_id)?;
        let ids = bundle.session_ids.iter().copied().collect::<BTreeSet<_>>();
        let detached = match self.adopt_stored_sessions(bundle.project_id, &ids, owner) {
            Ok(detached) => detached,
            Err(error) => {
                log::error!(
                    "[loom-server] could not adopt imported project {}: {}; removing it",
                    bundle.project_id,
                    error.message
                );
                for id in &ids {
                    let _ = self.sessions().map(|mut sessions| sessions.remove(*id));
                    self.session_filesystems()?.remove(id);
                    self.persisted_session_filesystems()?.remove(id);
                    self.session_repositories()?.remove(id);
                }
                persistence.delete_sessions(&ids)?;
                return Err(error);
            }
        };
        log::info!(
            "[loom-server] imported project {} with {} session(s), {} row(s)",
            bundle.project_id,
            report.sessions,
            report.rows
        );
        Ok((report, detached))
    }

    fn adopt_stored_sessions(
        &self,
        project_id: AgentSessionId,
        ids: &BTreeSet<AgentSessionId>,
        owner: Option<ParticipantId>,
    ) -> Result<Vec<ProjectDetachedSource>> {
        let persistence = self.persistence.as_ref().ok_or_else(unsupported)?;
        let stored = persistence
            .load_sessions()?
            .ok_or_else(|| LoomError::invalid_state("the imported sessions were not stored"))?;
        {
            let mut sessions = self.sessions()?;
            let mut state = sessions.export_state();
            for id in ids {
                let snapshot = stored.sessions.get(id).cloned().ok_or_else(|| {
                    LoomError::invalid_state(format!("imported session {id} was not stored"))
                })?;
                state.sessions.insert(*id, snapshot);
            }
            state.next_sequence = state.next_sequence.max(stored.next_sequence);
            *sessions = loom_session::SessionManager::from_state(state)?;
        }
        let settings = persistence.load_session_settings()?;
        for id in ids {
            if let Some(policy) = settings.approval_policies.get(id) {
                self.session_policies()?.insert(*id, policy.clone());
            }
            if let Some(auto) = settings.auto_approve_actions.get(id) {
                self.auto_approve_actions()?.insert(*id, *auto);
            }
        }
        let mut detached = Vec::new();
        for id in persistence.list_filesystem_sessions()? {
            if ids.contains(&id) {
                let session_detached = self.relocate_session_filesystem(id)?;
                // Completed, failed, cancelled, or archived sub-agent sessions
                // cannot meaningfully have sources re-attached by the user on
                // the target worker; their filesystems are still relocated and
                // cleared, without cluttering the user-facing detached list.
                let is_finished_child = id != project_id
                    && (self
                        .sessions()?
                        .get(id)
                        .is_ok_and(|session| session.state == AgentSessionState::Archived)
                        || persistence
                            .load_delegated_task_for_target(id)?
                            .is_some_and(|task| {
                                matches!(
                                    task.status,
                                    loom_core::DelegatedTaskStatus::Completed
                                        | loom_core::DelegatedTaskStatus::Failed
                                        | loom_core::DelegatedTaskStatus::Cancelled
                                )
                            }));
                if !is_finished_child {
                    detached.extend(session_detached);
                }
            }
        }
        // Working files and child Git worktrees stay on the source worker, so
        // any imported worktree that was not already integrated or removed is
        // marked removed here instead of pointing at a nonexistent checkout.
        if let Some(project) = persistence.load_project_snapshot_for_session(project_id)? {
            let now = Timestamp::now();
            for mut worktree in project.worktrees {
                if !matches!(
                    worktree.status,
                    loom_core::ProjectWorktreeStatus::Integrated
                        | loom_core::ProjectWorktreeStatus::Removed
                ) {
                    worktree.status = loom_core::ProjectWorktreeStatus::Removed;
                    worktree.conflict_paths.clear();
                    worktree.error = Some(
                        "checkout stayed on the source worker when this project moved".to_owned(),
                    );
                    worktree.updated_at = now;
                    persistence.save_project_worktree(&worktree)?;
                }
            }
        }
        if let Some(owner) = owner {
            for id in ids {
                self.access.add_owner(*id, owner);
            }
        }
        Ok(detached)
    }

    /// Gives an imported session an empty filesystem on this worker.
    ///
    /// The stored record names a directory of the source worker, and its
    /// repositories and folders do not exist here, so the session gets a fresh
    /// root with its history (checkpoints, edits) and no attachments. A
    /// delegated session that shared its project root's filesystem shares the
    /// new one.
    fn relocate_session_filesystem(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Vec<ProjectDetachedSource>> {
        self.persisted_session_filesystems()?.insert(session_id);
        let Some(mut persisted) = self.persisted_filesystem_record(session_id)? else {
            return Ok(Vec::new());
        };
        let workspace_id = self.sessions()?.get(session_id)?.workspace_id;
        let shared_with = self.project_root_owner(session_id)?.filter(|owner| {
            *owner != session_id && persisted.filesystem.root.contains(&owner.to_string())
        });
        let directory =
            self.session_filesystem_dir(workspace_id, shared_with.unwrap_or(session_id));
        let root = fs::create_dir_all(&directory)
            .and_then(|()| fs::canonicalize(&directory))
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!("could not create the filesystem of session {session_id}: {error}"),
                    false,
                )
            })?;
        let detached = persisted
            .repositories
            .values()
            .map(|repository| (repository.path.clone(), repository.source.clone()))
            .chain(
                persisted
                    .directories
                    .iter()
                    .map(|directory| (directory.path.clone(), directory.source.clone())),
            )
            .map(|(path, source)| ProjectDetachedSource {
                session_id,
                path,
                source,
            })
            .collect();
        persisted.filesystem.root = root.display().to_string();
        let filesystem = Workspace::open_for_restore(session_id, &root)?;
        filesystem.restore_state(persisted.filesystem)?;
        filesystem.mark_state_dirty()?;
        self.session_filesystems()?.insert(session_id, filesystem);
        self.session_repositories()?
            .insert(session_id, BTreeMap::new());
        self.persisted_session_filesystems()?.remove(&session_id);
        Ok(detached)
    }
}
