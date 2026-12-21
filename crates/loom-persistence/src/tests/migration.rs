//! Persistence tests: project export and import.

use super::*;
use crate::migration::{BundleValue, NOT_EXPORTED};

fn id_bytes(id: AgentSessionId) -> Vec<u8> {
    id.as_uuid().as_bytes().to_vec()
}

fn count(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn temp_store() -> (PathBuf, FilePersistence) {
    let path = std::env::temp_dir().join(format!("loom-migration-{}.db", Uuid::new_v4()));
    let store = FilePersistence::open(&path).unwrap();
    store
        .save_state_with_sessions(&SessionManager::default().export_state())
        .unwrap();
    (path, store)
}

/// A project with a child session, a run, and a checkpoint whose body lives in
/// the content store.
fn seeded_source() -> (PathBuf, FilePersistence, AgentSessionId, AgentSessionId) {
    let (path, store) = temp_store();
    let workspace = WorkspaceId::new();
    let mut manager = SessionManager::default();
    let (root, _) = manager.create_in_workspace(workspace, "Moving").unwrap();
    store
        .save_state_with_sessions(&manager.export_state())
        .unwrap();
    let child = AgentSessionId::new();
    let run = RunId::new();
    let attempt = RunAttemptId::new();
    let checkpoint = CheckpointId::new();
    let hash = vec![7u8; 32];
    let connection = Connection::open(&path).unwrap();
    connection
        .execute(
            "INSERT INTO sessions(id, workspace_id, name, state, created_at, updated_at)
             VALUES (?1, ?2, 'child', 'idle', 1, 1)",
            params![id_bytes(child), workspace.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO sessions_hierarchy(project_id, session_id, parent_session_id, depth)
             VALUES (?1, ?2, ?1, 2)",
            params![id_bytes(root.id), id_bytes(child)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO run_summaries(
                run_id, session_id, attempt_id, control_revision, state, started_at,
                updated_at, completed_at, task, model, summary, input_tokens,
                output_tokens, cached_input_tokens, tool_calls, cost_micros, elapsed_ms
             ) VALUES (?1, ?2, ?3, 1, 'completed', 1, 2, 2, 'work', 'model', NULL,
                       1, 1, 0, 0, 0, 0)",
            params![
                run.as_uuid().as_bytes().to_vec(),
                id_bytes(child),
                attempt.as_uuid().as_bytes().to_vec()
            ],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO content_objects(hash, raw_size, inline_codec, inline_payload)
             VALUES (?1, 5, 0, x'68656c6c6f')",
            [&hash],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_filesystems(session_id, root, control, payload_hash,
                raw_size, payload_codec, payload)
             VALUES (?1, '/work', 'agent', ?2, 0, 0, x'')",
            params![id_bytes(root.id), vec![1u8; 32]],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO checkpoints(session_id, checkpoint_id, label, created_at)
             VALUES (?1, ?2, 'before', 1)",
            params![id_bytes(root.id), checkpoint.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO checkpoint_files(session_id, checkpoint_id, path, existed, revision,
                expected_revision, content_hash)
             VALUES (?1, ?2, 'a.txt', 1, 'r1', 'r0', ?3)",
            params![
                id_bytes(root.id),
                checkpoint.as_uuid().as_bytes().to_vec(),
                hash
            ],
        )
        .unwrap();
    (path, store, root.id, child)
}

fn target_with_workspace() -> (PathBuf, FilePersistence, WorkspaceId) {
    let (path, store) = temp_store();
    let workspace = WorkspaceId::new();
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO workspaces(id, name, created_at, updated_at) VALUES (?1, 'Target', 1, 1)",
            [workspace.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    (path, store, workspace)
}

#[test]
fn every_table_is_exported_or_has_a_reason_it_is_not() {
    let (path, _store) = temp_store();
    let connection = Connection::open(&path).unwrap();
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    let tables: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|name: rusqlite::Result<String>| name.unwrap())
        .collect();
    let classified = |name: &str| {
        crate::migration::TABLES
            .iter()
            .any(|(table, _)| *table == name)
            || crate::migration::CONTENT_TABLES.contains(&name)
            || NOT_EXPORTED.iter().any(|(table, _)| *table == name)
    };
    let unclassified: Vec<_> = tables.iter().filter(|name| !classified(name)).collect();
    assert!(
        unclassified.is_empty(),
        "classify these tables in migration.rs: {unclassified:?}"
    );
}

#[test]
fn a_project_round_trips_into_another_database_under_its_workspace() {
    let (source_path, source, root, child) = seeded_source();
    let bundle = source.export_project(root).unwrap();
    assert_eq!(bundle.session_ids, vec![root, child]);

    let (target_path, target, workspace) = target_with_workspace();
    let report = target.import_project(&bundle, workspace).unwrap();
    assert_eq!(report.sessions, 2);
    assert_eq!(report.digest, bundle.digest);

    let connection = Connection::open(&target_path).unwrap();
    assert_eq!(count(&connection, "SELECT count(*) FROM sessions"), 2);
    assert_eq!(count(&connection, "SELECT count(*) FROM run_summaries"), 1);
    assert_eq!(
        count(&connection, "SELECT count(*) FROM checkpoint_files"),
        1
    );
    assert_eq!(
        count(&connection, "SELECT count(*) FROM content_objects"),
        1
    );
    let stored_workspace: Vec<u8> = connection
        .query_row("SELECT DISTINCT workspace_id FROM sessions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored_workspace, workspace.as_uuid().as_bytes().to_vec());

    // The target exports the same project, so a later move can chain.
    assert_eq!(target.export_project(root).unwrap().digest, bundle.digest);
    // The source is untouched.
    assert_eq!(
        count(
            &Connection::open(&source_path).unwrap(),
            "SELECT count(*) FROM sessions"
        ),
        2
    );
}

#[test]
fn an_import_refuses_what_it_cannot_store_faithfully() {
    let (_source_path, source, root, _child) = seeded_source();
    let bundle = source.export_project(root).unwrap();
    let (target_path, target, workspace) = target_with_workspace();

    let unknown = target
        .import_project(&bundle, WorkspaceId::new())
        .unwrap_err();
    assert_eq!(unknown.code, ErrorCode::NotFound);

    let mut other_schema = bundle.clone();
    other_schema.schema_version += 1;
    assert_eq!(
        target
            .import_project(&other_schema, workspace)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let mut tampered = bundle.clone();
    let table = tampered
        .tables
        .iter_mut()
        .find(|table| table.name == "run_summaries")
        .unwrap();
    let task = table.columns.iter().position(|c| c == "task").unwrap();
    table.rows[0][task] = BundleValue::Text("other".to_string());
    assert_eq!(
        target
            .import_project(&tampered, workspace)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let mut foreign = bundle.clone();
    foreign.tables[0].name = "participants".to_string();
    foreign.digest = crate::migration::bundle_digest(&foreign.tables);
    assert_eq!(
        target.import_project(&foreign, workspace).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    // Nothing was stored by the refused imports.
    assert_eq!(
        count(
            &Connection::open(&target_path).unwrap(),
            "SELECT count(*) FROM sessions"
        ),
        0
    );

    target.import_project(&bundle, workspace).unwrap();
    assert_eq!(
        target.import_project(&bundle, workspace).unwrap_err().code,
        ErrorCode::Conflict
    );
}

#[test]
fn exporting_a_session_that_is_not_a_project_root_is_refused() {
    let (_path, source, _root, child) = seeded_source();
    assert!(source.export_project(child).is_err());
    assert_eq!(
        source
            .export_project(AgentSessionId::new())
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[test]
fn import_succeeds_across_different_column_and_row_orders() {
    let (_source_path, source, root, _child) = seeded_source();
    let mut bundle = source.export_project(root).unwrap();

    // Simulate a source database whose schema was upgraded via `ALTER TABLE ADD
    // COLUMN`, placing columns in a different physical `cid` order than a fresh
    // target database, plus a different row order within a table.
    let sessions = bundle
        .tables
        .iter_mut()
        .find(|table| table.name == "sessions")
        .unwrap();
    sessions.columns.reverse();
    for row in &mut sessions.rows {
        row.reverse();
    }
    sessions.rows.reverse();

    // Also simulate an older exporter that emitted empty `content_parts.columns`
    // when a bundle had no multi-part content rows.
    if let Some(parts) = bundle
        .tables
        .iter_mut()
        .find(|table| table.name == "content_parts")
        && parts.rows.is_empty()
    {
        parts.columns.clear();
    }
    bundle.digest = crate::migration::bundle_digest(&bundle.tables);

    let (target_path, target, workspace) = target_with_workspace();
    let report = target.import_project(&bundle, workspace).unwrap();
    assert_eq!(report.sessions, 2);
    assert_eq!(report.digest, bundle.digest);
    assert_eq!(
        count(
            &Connection::open(&target_path).unwrap(),
            "SELECT count(*) FROM sessions"
        ),
        2
    );
}
