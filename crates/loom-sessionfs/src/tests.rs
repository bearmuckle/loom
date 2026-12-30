use std::{fs, path::PathBuf};

use loom_core::{AgentSessionId, ErrorCode};

use super::*;

fn workspace() -> (Workspace, PathBuf) {
    let session_id = AgentSessionId::new();
    let root = std::env::temp_dir().join(format!("loom-sessionfs-{session_id}"));
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("README.md"), "hello\n").unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u8 { 1 }\n").unwrap();
    (Workspace::open(session_id, &root).unwrap(), root)
}

#[test]
fn filesystem_change_retention_keeps_the_newest_sequences() {
    let session_id = AgentSessionId::new();
    let mut changes = (1..=(MAX_RETAINED_FILESYSTEM_CHANGES as u64 + 1))
        .map(|sequence| SessionFilesystemChange {
            sequence: EventSequence::new(sequence),
            session_id,
            path: format!("file-{sequence}"),
            kind: WorkspaceChangeKind::Created,
            revision: None,
        })
        .collect::<Vec<_>>();
    trim_filesystem_change_history(&mut changes);
    assert_eq!(changes.len(), MAX_RETAINED_FILESYSTEM_CHANGES);
    assert_eq!(changes.first().unwrap().sequence, EventSequence::new(2));
    assert_eq!(changes.last().unwrap().sequence, EventSequence::new(2049));
}

#[test]
fn dirty_workspace_snapshots_skip_clean_state_and_keep_newer_mutations() {
    let (workspace, root) = workspace();
    let initial = workspace.export_state_if_dirty().unwrap().unwrap();
    workspace
        .acknowledge_persisted_generation(initial.generation)
        .unwrap();
    assert!(workspace.export_state_if_dirty().unwrap().is_none());

    let before = workspace.read_file("README.md").unwrap();
    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: before.content.trim_end().to_owned(),
            new_text: "first".to_owned(),
            expected_revision: Some(before.revision),
        })
        .unwrap();
    let captured = workspace.export_state_if_dirty().unwrap().unwrap();
    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "first".to_owned(),
            new_text: "second".to_owned(),
            expected_revision: None,
        })
        .unwrap();
    workspace
        .acknowledge_persisted_generation(captured.generation)
        .unwrap();
    let newer = workspace.export_state_if_dirty().unwrap().unwrap();
    assert!(newer.generation > captured.generation);
    assert_eq!(
        newer.state.edits.last().unwrap().after_revision,
        revision("second\n")
    );
    workspace
        .acknowledge_persisted_generation(newer.generation)
        .unwrap();
    assert!(workspace.export_state_if_dirty().unwrap().is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn filesystem_delta_tracks_stable_edit_deletes_and_checkpoint_updates_per_generation() {
    let (workspace, root) = workspace();
    let initial = workspace.export_delta_if_dirty().unwrap().unwrap();
    workspace
        .acknowledge_persisted_generation(initial.generation)
        .unwrap();
    let checkpoint = workspace.create_checkpoint("baseline").unwrap();
    let checkpoint_capture = workspace.export_delta_if_dirty().unwrap().unwrap();
    assert_eq!(
        checkpoint_capture
            .delta
            .checkpoints
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![checkpoint.id]
    );
    workspace
        .acknowledge_persisted_generation(checkpoint_capture.generation)
        .unwrap();

    let before = workspace.read_file("README.md").unwrap();
    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "hello".to_owned(),
            new_text: "first".to_owned(),
            expected_revision: Some(before.revision),
        })
        .unwrap();
    let first = workspace.export_delta_if_dirty().unwrap().unwrap();
    assert_eq!(first.delta.edits.len(), 1);
    assert_eq!(first.delta.checkpoints.len(), 1);
    let first_id = first.delta.edits[0].id;

    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "first".to_owned(),
            new_text: "second".to_owned(),
            expected_revision: None,
        })
        .unwrap();
    workspace
        .acknowledge_persisted_generation(first.generation)
        .unwrap();
    let second = workspace.export_delta_if_dirty().unwrap().unwrap();
    assert_eq!(second.delta.edits.len(), 1);
    assert!(second.delta.edits[0].id > first_id);
    assert_eq!(second.delta.checkpoints.len(), 1);

    let second_id = second.delta.edits[0].id;
    workspace.undo_last_agent_edit().unwrap();
    let undone = workspace.export_delta_if_dirty().unwrap().unwrap();
    assert!(undone.delta.deleted_edits.contains(&second_id));
    assert!(!undone.delta.edits.iter().any(|edit| edit.id == second_id));
    assert!(
        undone
            .delta
            .checkpoints
            .iter()
            .any(|row| row.id == checkpoint.id)
    );
    workspace
        .acknowledge_persisted_generation(undone.generation)
        .unwrap();
    assert!(workspace.export_delta_if_dirty().unwrap().is_none());
    let restored = Workspace::open(workspace.session_id(), &root).unwrap();
    restored.restore_state(workspace.state().unwrap()).unwrap();
    let current = restored.read_file("README.md").unwrap();
    restored
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "first".to_owned(),
            new_text: "after restart".to_owned(),
            expected_revision: Some(current.revision),
        })
        .unwrap();
    assert!(restored.state().unwrap().edits.last().unwrap().id > second_id);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn snapshots_and_reads_are_workspace_scoped() {
    let (workspace, root) = workspace();
    fs::create_dir_all(root.join("dist")).unwrap();
    fs::write(root.join("dist/generated.wasm"), [0_u8; 1024]).unwrap();
    let snapshot = workspace.snapshot().unwrap();
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| entry.path == "README.md")
    );
    assert!(
        snapshot
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("dist"))
    );
    assert_eq!(workspace.read_file("README.md").unwrap().content, "hello\n");
    let error = workspace.read_file("../outside").unwrap_err();
    assert_eq!(error.code, ErrorCode::WorkspaceAccessDenied);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn watcher_reports_created_modified_and_deleted_paths_in_sequence() {
    let (workspace, root) = workspace();
    let watcher = workspace.watch();
    assert!(watcher.poll().unwrap().is_empty());

    // Creation through an agent edit.
    workspace
        .apply_edit(WorkspaceEdit {
            path: "new.txt".to_owned(),
            old_text: String::new(),
            new_text: "created".to_owned(),
            expected_revision: None,
        })
        .unwrap();
    let created = watcher.poll().unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].path, "new.txt");
    assert_eq!(created[0].kind, WorkspaceChangeKind::Created);

    // Modification through a second agent edit.
    workspace
        .apply_edit(WorkspaceEdit {
            path: "new.txt".to_owned(),
            old_text: "created".to_owned(),
            new_text: "updated".to_owned(),
            expected_revision: None,
        })
        .unwrap();
    let modified = watcher.poll().unwrap();
    assert_eq!(modified.len(), 1);
    assert_eq!(modified[0].kind, WorkspaceChangeKind::Modified);

    // A file created and then undone yields a deletion.
    workspace
        .apply_edit(WorkspaceEdit {
            path: "gone.txt".to_owned(),
            old_text: String::new(),
            new_text: "temporary".to_owned(),
            expected_revision: None,
        })
        .unwrap();
    assert_eq!(watcher.poll().unwrap().len(), 1);
    workspace.undo_last_agent_edit().unwrap();
    let deleted = watcher.poll().unwrap();
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].path, "gone.txt");
    assert_eq!(deleted[0].kind, WorkspaceChangeKind::Deleted);
    assert!(deleted[0].revision.is_none());
    assert!(deleted[0].sequence > modified[0].sequence);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn writes_and_edits_reject_stale_revisions_and_duplicate_text() {
    let (workspace, root) = workspace();
    let stale_write = workspace
        .write_file_bytes("README.md", b"overwrite".to_vec(), Some("stale"))
        .unwrap_err();
    assert_eq!(stale_write.code, ErrorCode::ExternalChange);

    let stale_edit = workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "hello".to_owned(),
            new_text: "updated".to_owned(),
            expected_revision: Some("stale".to_owned()),
        })
        .unwrap_err();
    assert_eq!(stale_edit.code, ErrorCode::Conflict);

    let duplicate = workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "l".to_owned(),
            new_text: "x".to_owned(),
            expected_revision: None,
        })
        .unwrap_err();
    assert_eq!(duplicate.code, ErrorCode::Conflict);

    let missing = workspace.read_file("missing.txt").unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn mounted_directory_edits_the_original_and_unmount_keeps_it() {
    let (workspace, root) = workspace();
    let source = std::env::temp_dir().join(format!("loom-source-{}", AgentSessionId::new()));
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "before").unwrap();
    workspace.mount_directory("sources/local", &source).unwrap();
    assert_eq!(
        workspace
            .read_file("sources/local/note.txt")
            .unwrap()
            .content,
        "before"
    );
    assert!(
        workspace
            .list("sources/local", None, 1000)
            .unwrap()
            .iter()
            .any(|entry| entry.path == "sources/local/note.txt")
    );
    workspace
        .write_file_bytes("sources/local/note.txt", b"after".to_vec(), None)
        .unwrap();
    assert_eq!(
        fs::read_to_string(source.join("note.txt")).unwrap(),
        "after"
    );
    workspace.unmount_directory("sources/local").unwrap();
    assert!(source.join("note.txt").exists());
    assert!(!root.join("sources/local").exists());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(source).unwrap();
}

#[cfg(unix)]
#[test]
fn a_sharing_workspace_forgets_a_mount_once_its_owner_detaches_it() {
    let (owner, root) = workspace();
    let source = std::env::temp_dir().join(format!("loom-source-{}", AgentSessionId::new()));
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "before").unwrap();
    owner.mount_directory("shared", &source).unwrap();
    let sharer = Workspace::open(AgentSessionId::new(), &root).unwrap();
    sharer.mount_directory("shared", &source).unwrap();
    assert_eq!(
        sharer.read_file("shared/note.txt").unwrap().content,
        "before"
    );

    owner.unmount_directory("shared").unwrap();
    sharer.forget_mount("shared").unwrap();
    assert_eq!(
        sharer.forget_mount("shared").unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        sharer.read_file("shared/note.txt").unwrap_err().code,
        ErrorCode::NotFound
    );
    assert!(source.join("note.txt").exists());
    assert!(sharer.mounted_directories().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(source).unwrap();
}

#[test]
fn edits_require_matching_revision_and_emit_changes() {
    let (workspace, root) = workspace();
    let before = workspace.read_file("README.md").unwrap();
    let result = workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "hello".to_owned(),
            new_text: "updated".to_owned(),
            expected_revision: Some(before.revision),
        })
        .unwrap();
    assert_ne!(result.before_revision, result.after_revision);
    assert_eq!(
        workspace.read_file("README.md").unwrap().content,
        "updated\n"
    );
    let changes = workspace.changes_since(None).unwrap();
    assert!(changes.iter().any(|change| change.path == "README.md"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn checkpoint_revert_and_user_takeover_are_conflict_safe() {
    let (workspace, root) = workspace();
    fs::write(root.join("binary.bin"), [0, 159, 146, 150]).unwrap();
    let checkpoint = workspace.create_checkpoint("before agent edit").unwrap();
    assert!(!checkpoint.files.contains_key("binary.bin"));
    let before = workspace.read_file("README.md").unwrap();
    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "hello".to_owned(),
            new_text: "agent".to_owned(),
            expected_revision: Some(before.revision),
        })
        .unwrap();
    workspace.take_control(WorkspaceControl::User).unwrap();
    let error = workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "agent".to_owned(),
            new_text: "blocked".to_owned(),
            expected_revision: None,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    workspace
        .apply_user_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "agent".to_owned(),
            new_text: "user".to_owned(),
            expected_revision: None,
        })
        .unwrap();
    let error = workspace.revert_checkpoint(checkpoint.id).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn undo_reverts_an_uncontested_agent_edit() {
    let (workspace, root) = workspace();
    let before = workspace.read_file("README.md").unwrap();
    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "hello".to_owned(),
            new_text: "agent".to_owned(),
            expected_revision: Some(before.revision),
        })
        .unwrap();
    workspace.undo_last_agent_edit().unwrap();
    assert_eq!(workspace.read_file("README.md").unwrap().content, "hello\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_state_restores_checkpoints_and_user_control() {
    let (workspace, root) = workspace();
    let checkpoint = workspace.create_checkpoint("durable checkpoint").unwrap();
    workspace.take_control(WorkspaceControl::User).unwrap();
    let state = workspace.export_state().unwrap();
    let restored = Workspace::open(workspace.session_id(), &root).unwrap();
    restored.restore_state(state).unwrap();

    assert_eq!(restored.control().unwrap(), WorkspaceControl::User);
    assert_eq!(restored.checkpoint(checkpoint.id).unwrap(), checkpoint);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mounts_reject_conflicts_nested_mounts_and_missing_unmounts() {
    let (workspace, root) = workspace();
    let source = root.with_extension("mount-source");
    let second_source = root.with_extension("mount-source-two");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&second_source).unwrap();
    assert_eq!(
        workspace
            .mount_directory("../escape", &source)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        workspace.mount_directory("inside", &root).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        workspace
            .mount_directory("README.md", &source)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    workspace.mount_directory("attached", &source).unwrap();
    assert_eq!(
        workspace
            .mounted_source_for("attached/nested/file")
            .unwrap(),
        Some(fs::canonicalize(&source).unwrap())
    );
    assert_eq!(
        workspace
            .mount_directory("attached/child", &second_source)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        workspace.unmount_directory("missing").unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        workspace.directory_path("README.md").unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    workspace.unmount_directory("attached").unwrap();
    assert!(source.is_dir());
    fs::remove_dir_all(source).unwrap();
    fs::remove_dir_all(second_source).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn restored_state_rejects_mismatched_identity_and_change_sequences() {
    let (workspace, root) = workspace();
    workspace.create_checkpoint("checkpoint").unwrap();
    let state = workspace.export_state().unwrap();
    let restored = Workspace::open(workspace.session_id(), &root).unwrap();

    let mut invalid = state.clone();
    invalid.session_id = AgentSessionId::new();
    assert_eq!(
        restored.restore_state(invalid).unwrap_err().code,
        ErrorCode::MalformedPayload
    );
    let mut invalid = state.clone();
    invalid.root.push_str("-different");
    assert_eq!(
        restored.restore_state(invalid).unwrap_err().code,
        ErrorCode::MalformedPayload
    );
    let mut invalid = state.clone();
    invalid.checkpoints[0].session_id = AgentSessionId::new();
    assert_eq!(
        restored.restore_state(invalid).unwrap_err().code,
        ErrorCode::MalformedPayload
    );

    let foreign_session = AgentSessionId::new();
    let mut invalid = state.clone();
    invalid.changes.push(SessionFilesystemChange {
        sequence: EventSequence::new(1),
        session_id: foreign_session,
        path: "README.md".to_owned(),
        kind: WorkspaceChangeKind::Modified,
        revision: None,
    });
    invalid.next_sequence = EventSequence::new(1);
    assert_eq!(
        restored.restore_state(invalid).unwrap_err().code,
        ErrorCode::MalformedPayload
    );

    let mut invalid = state.clone();
    invalid.changes = vec![
        SessionFilesystemChange {
            sequence: EventSequence::new(1),
            session_id: workspace.session_id(),
            path: "README.md".to_owned(),
            kind: WorkspaceChangeKind::Modified,
            revision: None,
        },
        SessionFilesystemChange {
            sequence: EventSequence::new(1),
            session_id: workspace.session_id(),
            path: "src/lib.rs".to_owned(),
            kind: WorkspaceChangeKind::Modified,
            revision: None,
        },
    ];
    invalid.next_sequence = EventSequence::new(1);
    assert_eq!(
        restored.restore_state(invalid).unwrap_err().code,
        ErrorCode::MalformedPayload
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_state_rejects_unsupported_revisions() {
    let (workspace, root) = workspace();
    workspace.create_checkpoint("checkpoint").unwrap();
    let before = workspace.read_file("README.md").unwrap();
    workspace
        .apply_edit(WorkspaceEdit {
            path: "README.md".to_owned(),
            old_text: "hello".to_owned(),
            new_text: "agent".to_owned(),
            expected_revision: Some(before.revision),
        })
        .unwrap();
    let state = workspace.export_state().unwrap();
    let restored = Workspace::open(workspace.session_id(), &root).unwrap();
    for field in ["revision", "expected_revision", "after_revision"] {
        let mut invalid = state.clone();
        match field {
            "revision" => {
                invalid.checkpoints[0]
                    .files
                    .get_mut("README.md")
                    .unwrap()
                    .revision = "0123456789abcdef".to_owned();
            }
            "expected_revision" => {
                invalid.checkpoints[0]
                    .files
                    .get_mut("README.md")
                    .unwrap()
                    .expected_revision = "0123456789abcdef".to_owned();
            }
            "after_revision" => {
                invalid.edits[0].after_revision = "0123456789abcdef".to_owned();
            }
            _ => unreachable!(),
        }
        let error = restored.restore_state(invalid).unwrap_err();
        assert_eq!(error.code, ErrorCode::MalformedPayload, "{field}");
        assert!(error.message.contains("revision"), "{field}: {error}");
    }
    restored.restore_state(state).unwrap();
    assert_eq!(
        restored.export_state().unwrap(),
        workspace.export_state().unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_that_escape_the_workspace() {
    use std::os::unix::fs::symlink;

    let (workspace, root) = workspace();
    let outside = root.with_extension("outside");
    fs::write(&outside, "secret\n").unwrap();
    symlink(&outside, root.join("outside-link")).unwrap();

    let read = workspace.read_file("outside-link").unwrap_err();
    assert_eq!(read.code, ErrorCode::WorkspaceAccessDenied);
    let edit = workspace
        .apply_edit(WorkspaceEdit {
            path: "outside-link".to_owned(),
            old_text: "secret".to_owned(),
            new_text: "changed".to_owned(),
            expected_revision: None,
        })
        .unwrap_err();
    assert_eq!(edit.code, ErrorCode::WorkspaceAccessDenied);

    fs::remove_file(root.join("outside-link")).unwrap();
    fs::remove_file(outside).unwrap();
    fs::remove_dir_all(root).unwrap();
}
