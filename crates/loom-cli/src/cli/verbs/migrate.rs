//! `project migrate`: move a project's stored state to another worker.
//!
//! The command talks to two workers. It reads the preflight from the source,
//! streams the exported project chunk by chunk into the target, checks that the
//! digest the target read back equals the exported one, and only then archives
//! the source. Working files are never moved.

use std::{io::Write, path::PathBuf};

use loom_core::{
    AgentSessionId, LoomError, ProjectDetachedSource, ProjectMigrationPreflight,
    ProjectMigrationWarning, ProjectMigrationWarningKind, RequestId, WorkspaceId,
    is_remote_repository_source,
};
use loom_protocol::{
    ClientRequest, FilesystemRequest, FilesystemResponse, ProjectRequest, ProjectResponse,
    RepositoryRequest, RepositoryResponse, ServerResponse, SessionRequest, SessionResponse,
    WorkspaceRequest, WorkspaceResponse,
};
use serde_json::{Value, json};

use crate::cli::args::{Invocation, MigrateArgs};
use crate::cli::client::{Client, RemoteClient};
use crate::cli::text::escape;

use super::{Caller, Failure, Outcome, emit, handshake};

/// How much one export request asks for; the worker caps it too.
const CHUNK_BYTES: u32 = 128 * 1024;

/// `project migrate`, connecting to the target named on the command line.
pub(super) async fn migrate<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    project_id: AgentSessionId,
    args: &MigrateArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut target = match (&args.to, args.dry_run) {
        (Some(url), false) => Some(connect_target(invocation, url, args).await?),
        _ => None,
    };
    migrate_between(client, target.as_mut(), invocation, project_id, args, out).await
}

/// The move itself, over two already connected clients. `target` is `None`
/// only for a dry run.
pub(crate) async fn migrate_between<S: Client, T: Client>(
    source: &mut S,
    target: Option<&mut T>,
    invocation: &Invocation,
    project_id: AgentSessionId,
    args: &MigrateArgs,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let text = !invocation.globals.json;
    let mut source = Caller::new(source);
    handshake(&mut source, &invocation.verb).await?;
    let (request_id, response) = source
        .call(ClientRequest::Project(
            ProjectRequest::PreflightProjectMigration { project_id },
        ))
        .await?;
    let ServerResponse::Project(ProjectResponse::ProjectMigrationPreflight(preflight)) = response
    else {
        return Err(Failure::unexpected(request_id, "migration preflight"));
    };
    if text {
        report_preflight(&preflight, out)?;
    }
    if args.dry_run {
        let data = preflight_json(&preflight);
        return Ok(Outcome::new(data, source.primary));
    }
    if !preflight.can_move() {
        return Err(Failure::Server {
            request_id,
            error: LoomError::invalid_state(format!(
                "the project cannot be moved yet: {}",
                preflight.blockers.join("; ")
            )),
        });
    }
    if preflight.needs_acknowledgement() && !args.acknowledge_local_state {
        let listed = preflight
            .warnings
            .iter()
            .map(describe)
            .collect::<Vec<_>>()
            .join("; ");
        return Err(Failure::Usage(format!(
            "moving the project leaves local state behind: {listed}. Push or copy it first, or \
             pass --acknowledge-local-state"
        )));
    }
    let Some(target) = target else {
        return Err(Failure::Usage(
            "project migrate requires --to <url> unless --dry-run is given".to_owned(),
        ));
    };
    let mut target = Caller::new(target);
    handshake(&mut target, &invocation.verb).await?;
    let workspace_id = match args.to_workspace {
        Some(workspace_id) => workspace_id,
        None => latest_workspace(&mut target).await?,
    };
    let (mounted_paths, source_repos) = read_source_repositories(&mut source, project_id).await;

    let upload_id = RequestId::new().to_string();
    let mut offset = 0_u64;
    let (digest, sessions, detached) = loop {
        let (request_id, response) = source
            .call(ClientRequest::Project(ProjectRequest::ExportProject {
                project_id,
                acknowledge_local_state: args.acknowledge_local_state,
                offset,
                max_bytes: CHUNK_BYTES,
            }))
            .await?;
        let ServerResponse::Project(ProjectResponse::ProjectExportChunk {
            total_bytes,
            digest,
            data,
            ..
        }) = response
        else {
            return Err(Failure::unexpected(request_id, "project export"));
        };
        // An empty chunk short of the end would repeat forever.
        if data.is_empty() {
            return Err(Failure::unexpected(request_id, "project export"));
        }
        let length = data.len() as u64;
        let (request_id, response) = target
            .call(ClientRequest::Project(ProjectRequest::ImportProject {
                upload_id: upload_id.clone(),
                workspace_id,
                total_bytes,
                digest: digest.clone(),
                offset,
                data,
            }))
            .await?;
        offset += length;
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
                    return Err(Failure::Internal(
                        "the target stored a different project than was exported; the source is \
                         unchanged"
                            .to_owned(),
                    ));
                }
                break (digest, sessions, detached);
            }
            _ => return Err(Failure::unexpected(request_id, "project import")),
        }
    };
    if text {
        emit(
            out,
            &format!("copied {project_id}: {sessions} session(s), {offset} bytes\n"),
        )?;
    }

    let archived = !args.keep_source;
    if archived {
        let (request_id, response) = source
            .call(ClientRequest::Session(
                SessionRequest::ArchiveAgentSession {
                    session_id: project_id,
                },
            ))
            .await?;
        if !matches!(
            response,
            ServerResponse::Session(SessionResponse::AgentSessionArchived(_))
        ) {
            return Err(Failure::unexpected(request_id, "session archive"));
        }
    }
    let (reattached, reattach_failures, detached) = reattach_remote_repositories(
        &mut target,
        project_id,
        &mounted_paths,
        &source_repos,
        detached,
    )
    .await;
    if text {
        for source in &reattached {
            emit(
                out,
                &format!(
                    "reattached repository on the target: session {} '{}' from {}\n",
                    source.session_id,
                    escape(&source.path),
                    escape(&source.source)
                ),
            )?;
        }
        for (source, reason) in &reattach_failures {
            emit(
                out,
                &format!(
                    "could not reattach repository on the target: session {} '{}' from {}: {}\n",
                    source.session_id,
                    escape(&source.path),
                    escape(&source.source),
                    escape(reason)
                ),
            )?;
        }
        for source in &detached {
            emit(
                out,
                &format!(
                    "attach again on the target: session {} '{}' from {}\n",
                    source.session_id,
                    escape(&source.path),
                    escape(&source.source)
                ),
            )?;
        }
        emit(
            out,
            if archived {
                "archived the project on the source worker\n"
            } else {
                "kept the project on the source worker\n"
            },
        )?;
    }
    let data = json!({
        "project_id": project_id.to_string(),
        "workspace_id": workspace_id.to_string(),
        "sessions": sessions,
        "bytes": offset,
        "digest": digest,
        "source_archived": archived,
        "reattached": reattached
            .iter()
            .map(|source| json!({
                "session_id": source.session_id.to_string(),
                "path": source.path,
                "source": source.source,
            }))
            .collect::<Vec<_>>(),
        "reattach_failures": reattach_failures
            .iter()
            .map(|(source, reason)| json!({
                "session_id": source.session_id.to_string(),
                "path": source.path,
                "source": source.source,
                "reason": reason,
            }))
            .collect::<Vec<_>>(),
        "detached": detached
            .iter()
            .map(|source| json!({
                "session_id": source.session_id.to_string(),
                "path": source.path,
                "source": source.source,
            }))
            .collect::<Vec<_>>(),
        "preflight": preflight_json(&preflight),
    });
    Ok(Outcome::new(data, source.primary))
}

async fn read_source_repositories<C: Client>(
    source: &mut Caller<'_, C>,
    project_id: AgentSessionId,
) -> (Vec<String>, Vec<(String, String)>) {
    let mounted_paths = match source
        .call(ClientRequest::Filesystem(
            FilesystemRequest::ListSessionDirectories {
                session_id: project_id,
            },
        ))
        .await
    {
        Ok((
            _,
            ServerResponse::Filesystem(FilesystemResponse::SessionDirectories { directories }),
        )) => directories.into_iter().map(|dir| dir.path).collect(),
        _ => Vec::new(),
    };
    let repositories = match source
        .call(ClientRequest::Repository(
            RepositoryRequest::ListSessionRepositories {
                session_id: project_id,
            },
        ))
        .await
    {
        Ok((
            _,
            ServerResponse::Repository(RepositoryResponse::SessionRepositories { repositories }),
        )) => repositories
            .into_iter()
            .filter(|repo| {
                !mounted_paths
                    .iter()
                    .any(|mount| path_is_within(&repo.path, mount))
            })
            .map(|repo| (repo.path, repo.source))
            .collect(),
        _ => Vec::new(),
    };
    (mounted_paths, repositories)
}

async fn reattach_remote_repositories<C: Client>(
    target: &mut Caller<'_, C>,
    project_id: AgentSessionId,
    mounted_paths: &[String],
    source_repos: &[(String, String)],
    detached: Vec<ProjectDetachedSource>,
) -> (
    Vec<ProjectDetachedSource>,
    Vec<(ProjectDetachedSource, String)>,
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

    let mut reattached = Vec::new();
    let mut failures = Vec::new();
    for (path, url) in &candidates {
        let entry = ProjectDetachedSource {
            session_id: project_id,
            path: path.clone(),
            source: url.clone(),
        };
        match target
            .call(ClientRequest::Repository(
                RepositoryRequest::AttachSessionRepository {
                    session_id: project_id,
                    source: url.clone(),
                    path: path.clone(),
                    revision: None,
                    reuse_local: true,
                },
            ))
            .await
        {
            Ok((
                _,
                ServerResponse::Repository(RepositoryResponse::SessionRepositoryAttached(_)),
            )) => {
                reattached.push(entry);
            }
            Ok((_, _)) => {
                failures.push((entry, "unexpected response attaching repository".to_owned()));
            }
            Err(Failure::Server { error, .. } | Failure::Transport { error, .. }) => {
                failures.push((entry, error.message));
            }
            Err(other) => {
                failures.push((entry, format!("{other:?}")));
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

/// Opens the target connection with the global transport settings and the
/// target's own token.
async fn connect_target(
    invocation: &Invocation,
    url: &str,
    args: &MigrateArgs,
) -> Result<RemoteClient, Failure> {
    let globals = &invocation.globals;
    // `LOOM_TOKEN_FILE` names the source's token, so only the flag or the path
    // derived from the target URL apply here.
    let token_file = crate::cli::args::resolve_token_file(
        args.to_token_file.clone(),
        None,
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        &loom_core::state_dir(),
        url,
    )
    .map_err(Failure::Usage)?;
    let token = std::fs::read_to_string(&token_file.path).map_err(|error| {
        Failure::Usage(format!(
            "could not read the target token file '{}': {error}",
            token_file.path.display()
        ))
    })?;
    let mut transport = loom_local::WebSocketTransport::new(url, token.trim().to_owned())
        .with_insecure_remote_allowed(globals.allow_insecure_remote);
    if let Some(max_frame_bytes) = globals.max_frame_bytes {
        transport = transport
            .with_max_frame_bytes(max_frame_bytes)
            .map_err(|error| Failure::Usage(error.message))?;
    }
    if let Some(ca_file) = &globals.ca_file {
        transport = transport
            .with_ca_certificate_file(ca_file)
            .map_err(|error| Failure::Usage(error.message))?;
    }
    let connection = transport
        .connect()
        .await
        .map_err(|error| Failure::Transport {
            request_id: None,
            error,
        })?;
    Ok(RemoteClient::new(connection))
}

/// The target's most recently updated workspace, where a client creates new
/// projects. A worker that has none gets a `Default`, as in the app.
async fn latest_workspace<C: Client>(target: &mut Caller<'_, C>) -> Result<WorkspaceId, Failure> {
    let (request_id, response) = target
        .call(ClientRequest::Workspace(WorkspaceRequest::ListWorkspaces))
        .await?;
    let ServerResponse::Workspace(WorkspaceResponse::Workspaces { workspaces }) = response else {
        return Err(Failure::unexpected(request_id, "workspace list"));
    };
    if let Some(workspace) = workspaces.iter().max_by_key(|item| item.updated_at) {
        return Ok(workspace.id);
    }
    let (request_id, response) = target
        .call(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Default".to_owned(),
            },
        ))
        .await?;
    match response {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => {
            Ok(workspace.id)
        }
        _ => Err(Failure::unexpected(request_id, "workspace creation")),
    }
}

fn report_preflight(
    preflight: &ProjectMigrationPreflight,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    emit(
        out,
        &format!(
            "project {}: {} session(s)\n",
            preflight.project_id, preflight.session_count
        ),
    )?;
    for blocker in &preflight.blockers {
        emit(out, &format!("blocker: {}\n", escape(blocker)))?;
    }
    for warning in &preflight.warnings {
        emit(out, &format!("warning: {}\n", escape(&describe(warning))))?;
    }
    if preflight.can_move() && !preflight.needs_acknowledgement() {
        emit(out, "nothing local would be left behind\n")?;
    }
    Ok(())
}

/// One warning as a sentence.
fn describe(warning: &ProjectMigrationWarning) -> String {
    let place = format!("session {} '{}'", warning.session_id, warning.location);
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
            format!("{place}: mounted folder {source} stays on the source worker")
        }
        ProjectMigrationWarningKind::Unreadable { reason } => {
            format!("{place}: could not be inspected ({reason})")
        }
    }
}

fn preflight_json(preflight: &ProjectMigrationPreflight) -> Value {
    json!({
        "project_id": preflight.project_id.to_string(),
        "sessions": preflight.session_count,
        "can_move": preflight.can_move(),
        "blockers": preflight.blockers,
        "warnings": preflight.warnings.iter().map(describe).collect::<Vec<_>>(),
    })
}
