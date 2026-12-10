//! In-process tests: moving a project's stored state to another worker.

#[allow(unused_imports)]
use super::support::*;
use super::*;
use loom_core::ProjectMigrationWarningKind;

struct Worker {
    backend: Arc<InProcessBackend>,
    connection: InProcessConnection,
    workspace: loom_core::WorkspaceId,
    dir: PathBuf,
}

fn worker(name: &str) -> Worker {
    let dir = std::env::temp_dir().join(format!("loom-migration-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let backend = InProcessBackend::new_persistent(dir.join("state.sqlite")).unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace { name: name.into() },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace.id,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    Worker {
        backend,
        connection,
        workspace,
        dir,
    }
}

fn create_project(worker: &Worker, name: &str) -> AgentSessionId {
    match worker
        .connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: worker.workspace,
                name: name.into(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
        response => panic!("unexpected session response: {response:?}"),
    }
}

fn project_request(worker: &Worker, request: ProjectRequest) -> Result<ProjectResponse> {
    match worker
        .connection
        .request(RequestEnvelope::new(ClientRequest::Project(request)))
        .result?
    {
        ServerResponse::Project(response) => Ok(response),
        response => panic!("unexpected response: {response:?}"),
    }
}

fn preflight(worker: &Worker, project_id: AgentSessionId) -> loom_core::ProjectMigrationPreflight {
    match project_request(
        worker,
        ProjectRequest::PreflightProjectMigration { project_id },
    )
    .unwrap()
    {
        ProjectResponse::ProjectMigrationPreflight(preflight) => preflight,
        response => panic!("unexpected response: {response:?}"),
    }
}

/// Reads a whole export in chunks of `chunk` bytes.
fn export_all(
    worker: &Worker,
    project_id: AgentSessionId,
    acknowledge: bool,
    chunk: u32,
) -> Result<(Vec<u8>, String)> {
    let mut bytes = Vec::new();
    loop {
        let response = project_request(
            worker,
            ProjectRequest::ExportProject {
                project_id,
                acknowledge_local_state: acknowledge,
                offset: bytes.len() as u64,
                max_bytes: chunk,
            },
        )?;
        let ProjectResponse::ProjectExportChunk {
            total_bytes,
            digest: chunk_digest,
            offset,
            data,
        } = response
        else {
            panic!("unexpected export response: {response:?}");
        };
        assert_eq!(offset, bytes.len() as u64);
        bytes.extend_from_slice(&data);
        if bytes.len() as u64 >= total_bytes {
            return Ok((bytes, chunk_digest));
        }
    }
}

/// Delivers `bytes` to `target` in chunks and returns the final response.
fn import_all(
    target: &Worker,
    bytes: &[u8],
    digest: &str,
    chunk: usize,
) -> Result<ProjectResponse> {
    let upload_id = uuid::Uuid::new_v4().to_string();
    let mut offset = 0;
    loop {
        let end = (offset + chunk).min(bytes.len());
        let response = project_request(
            target,
            ProjectRequest::ImportProject {
                upload_id: upload_id.clone(),
                workspace_id: target.workspace,
                total_bytes: bytes.len() as u64,
                digest: digest.to_owned(),
                offset: offset as u64,
                data: bytes[offset..end].to_vec(),
            },
        )?;
        if end == bytes.len() {
            return Ok(response);
        }
        assert!(
            matches!(response, ProjectResponse::ProjectImportProgress { received } if received == end as u64)
        );
        offset = end;
    }
}

#[test]
fn a_project_moves_in_chunks_and_the_target_serves_it() {
    let source = worker("Source");
    let target = worker("Target");
    let project = create_project(&source, "Moving project");

    let clean = preflight(&source, project);
    assert!(clean.can_move() && !clean.needs_acknowledgement());
    assert_eq!(clean.session_count, 1);

    let (bytes, digest) = export_all(&source, project, false, 4096).unwrap();
    let ProjectResponse::ProjectImported {
        project_id,
        sessions,
        digest: stored_digest,
        detached,
    } = import_all(&target, &bytes, &digest, 4096).unwrap()
    else {
        panic!("expected the import to finish");
    };
    assert_eq!(project_id, project);
    assert_eq!(sessions, 1);
    assert_eq!(stored_digest, digest);
    assert!(detached.is_empty());

    // The live target serves the project under its own workspace.
    let session = target.backend.sessions().unwrap().get(project).unwrap();
    assert_eq!(session.name, "Moving project");
    assert_eq!(session.workspace_id, target.workspace);
    // The source keeps its copy until the caller archives it.
    assert!(source.backend.sessions().unwrap().get(project).is_ok());

    // A later save must not prune what was imported.
    target.backend.persist_state().unwrap();
    let stored = target
        .backend
        .persistence
        .as_ref()
        .unwrap()
        .load_sessions()
        .unwrap()
        .unwrap();
    assert!(stored.sessions.contains_key(&project));

    // The same project cannot be imported twice.
    let again = import_all(&target, &bytes, &digest, 4096).unwrap_err();
    assert_eq!(again.code, ErrorCode::Conflict);

    let _ = (&source.dir, &target.dir);
}

#[test]
fn local_checkout_state_must_be_acknowledged_before_a_move() {
    let source = worker("Source");
    let project = create_project(&source, "With checkout");
    let repository = git_repository();
    let attached = source
        .connection
        .request(RequestEnvelope::new(ClientRequest::Repository(
            RepositoryRequest::AttachSessionRepository {
                session_id: project,
                source: repository.display().to_string(),
                path: "repo".to_owned(),
                revision: None,
                reuse_local: false,
            },
        )));
    let Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositoryAttached(attached))) =
        attached.result
    else {
        panic!("expected the checkout to attach");
    };

    // A fresh clone of a remote loses nothing.
    assert!(preflight(&source, project).warnings.is_empty());

    let checkout = source
        .backend
        .restore_session_filesystem(project)
        .unwrap()
        .directory_path(&attached.path)
        .unwrap();
    fs::write(checkout.join("scratch.txt"), "unsaved").unwrap();

    let report = preflight(&source, project);
    assert!(report.can_move() && report.needs_acknowledgement());
    let warning = &report.warnings[0];
    assert_eq!(warning.session_id, project);
    assert!(matches!(
        &warning.kind,
        ProjectMigrationWarningKind::LocalGitState(state) if state.uncommitted_files == 1
    ));

    let refused = export_all(&source, project, false, 4096).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(export_all(&source, project, true, 4096).is_ok());
}

#[test]
fn running_work_refuses_a_move_even_when_acknowledged() {
    let source = worker("Source");
    let root = create_project(&source, "Busy project");
    let spec = loom_core::DelegatedTaskSpec {
        intent: "Review a bounded task".into(),
        model_id: "deterministic/demo".into(),
        context_references: vec![],
        dependencies: vec![],
        code_change: false,
        permissions: loom_core::ProjectAgentPermissions::default(),
        scope: None,
    };
    source
        .connection
        .create_project_child(RequestId::new(), root, "worker-1".into(), spec)
        .unwrap();

    let report = preflight(&source, root);
    assert!(!report.can_move());
    let refused = export_all(&source, root, true, 4096).unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidState);
}

#[test]
fn a_damaged_or_out_of_order_transfer_is_refused() {
    let source = worker("Source");
    let target = worker("Target");
    let project = create_project(&source, "Damaged");
    let (bytes, digest) = export_all(&source, project, false, 4096).unwrap();

    // A chunk that skips ahead is refused before anything is stored.
    let skipped = project_request(
        &target,
        ProjectRequest::ImportProject {
            upload_id: "skip".into(),
            workspace_id: target.workspace,
            total_bytes: bytes.len() as u64,
            digest: digest.clone(),
            offset: 10,
            data: vec![0; 1],
        },
    )
    .unwrap_err();
    assert_eq!(skipped.code, ErrorCode::InvalidState);

    // Bytes that differ from the announced digest do not import.
    let mut damaged = bytes.clone();
    let last = damaged.len() - 1;
    damaged[last] ^= 0xff;
    assert!(import_all(&target, &damaged, &digest, 4096).is_err());
    assert!(target.backend.sessions().unwrap().get(project).is_err());

    // The intact bytes still import afterwards.
    assert!(import_all(&target, &bytes, &digest, 4096).is_ok());
}

#[test]
fn a_moved_session_opens_on_the_target_without_the_files_it_had_attached() {
    let source = worker("Source");
    let target = worker("Target");
    let project = create_project(&source, "With checkout");
    let repository = git_repository();
    let attached = source
        .connection
        .request(RequestEnvelope::new(ClientRequest::Repository(
            RepositoryRequest::AttachSessionRepository {
                session_id: project,
                source: repository.display().to_string(),
                path: "repo".to_owned(),
                revision: None,
                reuse_local: false,
            },
        )));
    assert!(attached.result.is_ok(), "{:?}", attached.result);

    let (bytes, digest) = export_all(&source, project, false, 4096).unwrap();
    let ProjectResponse::ProjectImported { detached, .. } =
        import_all(&target, &bytes, &digest, 4096).unwrap()
    else {
        panic!("expected the import to finish");
    };
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0].session_id, project);
    assert_eq!(detached[0].path, "repo");
    assert_eq!(detached[0].source, repository.display().to_string());

    // The session has a filesystem of its own on the target.
    let filesystem = target.backend.restore_session_filesystem(project).unwrap();
    let root = filesystem.root().to_path_buf();
    assert!(root.starts_with(fs::canonicalize(&target.dir).unwrap()));
    assert!(!root.join("repo").exists());

    // And it still does after the worker restarts.
    let dir = target.dir.clone();
    let Worker {
        backend,
        connection,
        ..
    } = target;
    drop(connection);
    backend.shutdown().unwrap();
    drop(backend);
    let reopened = InProcessBackend::new_persistent(dir.join("state.sqlite")).unwrap();
    assert_eq!(
        reopened.restore_session_filesystem(project).unwrap().root(),
        root.as_path()
    );
    assert!(
        reopened
            .session_repositories()
            .unwrap()
            .get(&project)
            .unwrap()
            .is_empty()
    );
}
