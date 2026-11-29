//! Persistence tests: schema.

#[allow(unused_imports)]
use super::support::*;
use super::*;

#[test]
fn migrates_populated_v7_model_storage_without_cascading_dependents() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&super::super::schema::DATABASE_SCHEMA.replace(
            "length(CAST(model AS BLOB)) <= 4096",
            "length(model) <= 256",
        ))
        .unwrap();
    connection.execute_batch(
        "PRAGMA foreign_keys=ON;
         PRAGMA user_version=7;
         INSERT INTO sessions(id, workspace_id, name, state, title_source, created_at, updated_at)
             VALUES (zeroblob(16), zeroblob(16), 'session', 'idle', 'auto', 1, 1);
         INSERT INTO run_summaries (
             run_id, session_id, attempt_id, control_revision, state, started_at, updated_at,
             completed_at, task, model, summary, input_tokens, output_tokens,
             cached_input_tokens, tool_calls, cost_micros, elapsed_ms)
             VALUES (
             zeroblob(16), zeroblob(16), zeroblob(16), 0, 'executing', 1, 1, NULL,
             'task', 'legacy-model', NULL, 0, 0, 0, 0, 0, 0);
         INSERT INTO run_attempts VALUES (
             zeroblob(16), zeroblob(16), zeroblob(16), 1, 'executing', NULL, 1, NULL);
         INSERT INTO run_execution_state (
             run_id, session_id, attempt_id, control_revision, state, step_index,
             provider_cursor, next_message_id
         ) VALUES (zeroblob(16), zeroblob(16), zeroblob(16), 0, 'executing', 0, 0, 0);
         INSERT INTO run_messages (run_id, session_id, ordinal, role)
             VALUES (zeroblob(16), zeroblob(16), 0, 'assistant');
         INSERT INTO run_plan_steps VALUES (zeroblob(16), zeroblob(16), 0, 'step', 'keep plan');
         INSERT INTO run_evidence VALUES (zeroblob(16), zeroblob(16), 0, 'evidence', 'keep://uri');
         INSERT INTO run_queued_directions VALUES (zeroblob(16), zeroblob(16), 0, 'keep direction', 1);"
    ).unwrap();
    super::super::schema::initialize_schema(&connection).unwrap();
    for table in [
        "run_summaries",
        "run_attempts",
        "run_execution_state",
        "run_messages",
        "run_plan_steps",
        "run_evidence",
        "run_queued_directions",
    ] {
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1, "migration must preserve {table}");
    }
    let model: String = connection
        .query_row("SELECT model FROM run_summaries", [], |row| row.get(0))
        .unwrap();
    assert_eq!(model, "legacy-model");
    let selector = ModelId::for_provider(
        &loom_model::ProviderId::new("provider"),
        &ModelId::new("m".repeat(256)),
    );
    connection
        .execute("UPDATE run_summaries SET model=?1", [selector.as_str()])
        .unwrap();
    assert!(
        connection
            .execute(
                "UPDATE run_summaries SET model=?1",
                ["x".repeat(MAX_MODEL_ID_BYTES + 1)]
            )
            .is_err()
    );
    let foreign_keys: bool = connection
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .unwrap();
    assert!(foreign_keys);
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    super::super::schema::initialize_schema(&connection).unwrap();
    connection.execute("DELETE FROM run_summaries", []).unwrap();
    let remaining: i64 = connection
        .query_row("SELECT count(*) FROM run_messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        remaining, 0,
        "foreign key cascades remain active after migration"
    );
}

#[test]
fn failed_v8_migration_rolls_back_and_restores_foreign_keys() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(super::super::schema::DATABASE_SCHEMA)
        .unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
         PRAGMA user_version=7;
         INSERT INTO run_queued_directions VALUES (zeroblob(16), zeroblob(16), 0, 'orphan', 1);
         PRAGMA foreign_keys=ON;",
        )
        .unwrap();
    assert!(super::super::schema::initialize_schema(&connection).is_err());
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 7);
    let foreign_keys: bool = connection
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .unwrap();
    assert!(foreign_keys);
}

#[test]
fn sqlite_connections_are_lazy_shared_by_clones_and_observe_other_handles() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let first = FilePersistence::open(&path).unwrap();
    let clone = first.clone();
    assert!(!first.exists());
    assert!(first.load_sessions().unwrap().is_none());
    assert!(!first.exists(), "read-only construction must stay lazy");
    assert!(Arc::ptr_eq(&first.connection, &clone.connection));
    drop((first, clone));
}

#[test]
fn non_sqlite_file_is_rejected_without_migration() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    fs::write(&path, b"{not json").unwrap();
    let store = FilePersistence::open(&path).unwrap();
    let error = store.load_feed_header().unwrap_err();
    assert_eq!(error.code, ErrorCode::Persistence);
    assert!(!path.with_extension("json.legacy").exists());
    fs::remove_file(path).unwrap();
}

#[test]
fn persistence_rejects_empty_paths() {
    assert_eq!(
        FilePersistence::open("").unwrap_err().code,
        ErrorCode::InvalidRequest
    );
}

#[test]
fn missing_database_reads_stay_lazy_and_return_empty_state() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let store = FilePersistence::open(&path).unwrap();
    let session_id = AgentSessionId::new();
    let run_id = RunId::new();
    assert!(!store.exists());
    assert!(store.load_sessions().unwrap().is_none());
    assert!(store.load_workspaces().unwrap().is_none());
    assert!(store.load_run_messages(run_id).unwrap().is_empty());
    assert!(
        store
            .load_run_message_page(run_id, None, 1)
            .unwrap()
            .is_empty()
    );
    assert!(store.load_filesystem_record(session_id).unwrap().is_none());
    assert!(store.load_feed_state().unwrap().is_none());
    assert!(store.load_feed_header().unwrap().is_none());
    assert!(
        store
            .load_feed_session_cursor(session_id)
            .unwrap()
            .is_none()
    );
    assert!(store.load_feed_events_since(None, None).unwrap().is_empty());
    assert!(!store.exists());
}

#[test]
fn database_with_user_tables_is_rejected_without_importing_or_modifying_it() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let repeated = "large checkpoint content ".repeat(1000);
    let legacy_value = serde_json::json!({
        "sessions": [
            {"id": "first", "checkpoint": repeated},
            {"id": "second", "checkpoint": repeated}
        ],
        "next_sequence": 17
    });
    let connection = Connection::open(&path).unwrap();
    let original_journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sections (
                name TEXT PRIMARY KEY NOT NULL,
                schema_version INTEGER NOT NULL,
                payload BLOB NOT NULL
            );",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO sections(name, schema_version, payload) VALUES ('legacy', 2, ?1)",
            [serde_json::to_vec(&legacy_value).unwrap()],
        )
        .unwrap();
    drop(connection);

    let store = FilePersistence::open(&path).unwrap();
    assert_eq!(
        store.load_feed_header().unwrap_err().code,
        ErrorCode::MalformedPayload
    );
    let connection = Connection::open(&path).unwrap();
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, original_journal_mode);
    let raw_payload: Vec<u8> = connection
        .query_row(
            "SELECT payload FROM sections WHERE name='legacy'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw_payload, serde_json::to_vec(&legacy_value).unwrap());
    let typed_schema_exists: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sessions')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!typed_schema_exists);
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 0);
    fs::remove_file(path).unwrap();
}

#[test]
fn previous_database_version_is_rejected_without_schema_changes() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE sentinel(value TEXT); PRAGMA user_version=40;")
        .unwrap();
    let original_journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    drop(connection);

    let store = FilePersistence::open(&path).unwrap();
    assert_eq!(
        store.load_feed_header().unwrap_err().code,
        ErrorCode::MalformedPayload
    );

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    let has_feed_meta: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='feed_session_meta')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, 40);
    assert_eq!(journal_mode, original_journal_mode);
    assert!(!has_feed_meta);
    fs::remove_file(path).unwrap();
}

#[test]
fn future_database_version_is_rejected_without_schema_changes() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sentinel(value TEXT);
             INSERT INTO sentinel(value) VALUES ('keep');
             PRAGMA user_version=52;",
        )
        .unwrap();
    let original_journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    drop(connection);

    let store = FilePersistence::open(&path).unwrap();
    assert_eq!(
        store.load_feed_header().unwrap_err().code,
        ErrorCode::MalformedPayload
    );

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    let sentinel: String = connection
        .query_row("SELECT value FROM sentinel", [], |row| row.get(0))
        .unwrap();
    let has_feed_meta: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='feed_session_meta')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, 52);
    assert_eq!(journal_mode, original_journal_mode);
    assert_eq!(sentinel, "keep");
    assert!(!has_feed_meta);
    fs::remove_file(path).unwrap();
}

#[test]
fn fresh_database_uses_typed_schema_without_generic_section_tables() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let store = FilePersistence::open(&path).unwrap();
    store
        .save_state_with_sessions(&SessionManager::default().export_state())
        .unwrap();

    let connection = Connection::open(&path).unwrap();
    let generic_tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type='table' AND name IN ('section_meta', 'state_nodes')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(generic_tables, 0);
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    drop(connection);
    drop(store);
    fs::remove_file(path).unwrap();
}

#[test]
fn baseline_schema_consolidates_project_grants_into_single_json_columns() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let store = FilePersistence::open(&path).unwrap();
    store
        .save_state_with_sessions(&SessionManager::default().export_state())
        .unwrap();

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);

    let run_columns: Vec<String> = connection
        .prepare(
            "SELECT name FROM pragma_table_info('run_runtime_config')
             WHERE name LIKE 'project_%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(run_columns, vec!["project_grants".to_owned()]);

    let task_columns: Vec<String> = connection
        .prepare(
            "SELECT name FROM pragma_table_info('delegated_tasks')
             WHERE name LIKE 'permission_%' OR name = 'permissions' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(task_columns, vec!["permissions".to_owned()]);

    drop(connection);
    drop(store);
    fs::remove_file(path).unwrap();
}

#[test]
fn baseline_schema_folds_transcript_and_tool_state_into_parent_rows() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let store = FilePersistence::open(&path).unwrap();
    store
        .save_state_with_sessions(&SessionManager::default().export_state())
        .unwrap();

    let connection = Connection::open(&path).unwrap();
    let child_tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN (
                'run_message_fragments', 'run_message_tool_calls', 'run_tool_attempts'
             )",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(child_tables, 0);

    let message_columns: Vec<String> = connection
        .prepare(
            "SELECT name FROM pragma_table_info('run_messages')
             WHERE name IN ('tool_calls', 'fragments') ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(
        message_columns,
        vec!["fragments".to_owned(), "tool_calls".to_owned()]
    );

    let call_columns: Vec<String> = connection
        .prepare(
            "SELECT name FROM pragma_table_info('run_tool_calls')
             WHERE name = 'attempts'",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(call_columns, vec!["attempts".to_owned()]);

    drop(connection);
    drop(store);
    fs::remove_file(path).unwrap();
}

fn schema_object_names(connection: &Connection) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare(
            "SELECT type, name FROM sqlite_master
             WHERE name NOT LIKE 'sqlite_%' AND name NOT LIKE '_loom_%'
             ORDER BY type, name",
        )
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<Vec<(String, String)>, _>>()
        .unwrap()
}

#[test]
fn opens_and_migrates_an_older_schema_in_place() {
    let fresh_path =
        std::env::temp_dir().join(format!("loom-persistence-fresh-{}.db", Uuid::new_v4()));
    let connection = Connection::open(&fresh_path).unwrap();
    initialize_schema(&connection).unwrap();
    let baseline_objects = schema_object_names(&connection);
    let baseline_indexes = baseline_objects
        .iter()
        .filter(|(kind, _)| kind == "index")
        .map(|(_, name)| name.as_str())
        .collect::<Vec<_>>();
    for expected in [
        "run_messages_by_content",
        "run_context_checkpoints_by_summary",
        "run_activities_by_content",
        "run_tool_calls_by_arguments",
        "runtime_configurations_by_system_instructions",
        "runtime_configurations_by_repository_instructions",
    ] {
        assert!(
            baseline_indexes.contains(&expected),
            "the baseline is missing content garbage-collection index {expected}"
        );
    }
    drop(connection);

    for database_version in [2u32, 3u32] {
        let path = std::env::temp_dir().join(format!(
            "loom-persistence-migrate-v{database_version}-{}.db",
            Uuid::new_v4()
        ));
        let run_id = RunId::new();
        {
            let connection = Connection::open(&path).unwrap();
            // Minimal layout for the requested version: `run_messages` without
            // the v3 reasoning column, plus the run tables the v4 direction
            // queue migration touches. The baseline batches must fill in every
            // other table, index, and trigger.
            let reasoning_column = if database_version >= 3 {
                "reasoning_content TEXT,"
            } else {
                ""
            };
            connection
                .execute_batch(
                    super::super::schema::DATABASE_SCHEMA
                        .split_once("CREATE TABLE IF NOT EXISTS run_summaries (")
                        .unwrap()
                        .1
                        .split_once("CREATE INDEX IF NOT EXISTS runs_by_session_activity")
                        .map(|(definition, _)| format!("CREATE TABLE run_summaries ({definition}"))
                        .unwrap()
                        .as_str(),
                )
                .unwrap();
            connection
                .execute_batch(&format!(
                    "CREATE TABLE run_messages (
                        run_id BLOB NOT NULL,
                        session_id BLOB NOT NULL,
                        ordinal INTEGER NOT NULL,
                        timeline_ordinal INTEGER NOT NULL DEFAULT 0,
                        role TEXT NOT NULL,
                        content_hash BLOB,
                        name TEXT,
                        tool_call_id BLOB,
                        tool_calls TEXT NOT NULL DEFAULT '[]',
                        {reasoning_column}
                        fragments TEXT NOT NULL DEFAULT '[]',
                        PRIMARY KEY(run_id, ordinal)
                    ) WITHOUT ROWID, STRICT;
                    CREATE TABLE run_execution_state (
                        run_id BLOB PRIMARY KEY NOT NULL,
                        session_id BLOB,
                        state TEXT
                    ) WITHOUT ROWID, STRICT;
                    PRAGMA user_version = {database_version};"
                ))
                .unwrap();
            connection
                .execute(
                    "INSERT INTO run_messages(
                        run_id, session_id, ordinal, timeline_ordinal, role, tool_calls, fragments)
                     VALUES (?1, ?2, 0, 0, 'assistant', '[]', '[]')",
                    params![run_id.as_uuid().as_bytes().as_slice(), [0u8; 16].as_slice()],
                )
                .unwrap();
        }

        let store = FilePersistence::open(&path).unwrap();
        let messages = store.load_run_messages(run_id).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].reasoning_content, None);
        drop(store);

        let connection = Connection::open(&path).unwrap();
        let version: u32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, DATABASE_SCHEMA_VERSION);
        let has_column: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_messages')
                 WHERE name='reasoning_content')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_column, "migration adds the reasoning_content column");
        assert_eq!(
            schema_object_names(&connection),
            baseline_objects,
            "a database migrated from v{database_version} must hold every baseline table, index, and trigger"
        );
        drop(connection);
        fs::remove_file(path).unwrap();
    }
    fs::remove_file(fresh_path).unwrap();
}

#[test]
fn migrates_a_v11_database_by_adding_the_session_title_source_column() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v11-{}.db",
        Uuid::new_v4()
    ));
    let session_id = AgentSessionId::new();
    let workspace_id = WorkspaceId::new();
    {
        let connection = Connection::open(&path).unwrap();
        // A v11 database predates the title source column. The fixture is the
        // current baseline without that one column, so the v13 step is what
        // adds it back.
        connection
            .execute_batch(&super::super::schema::DATABASE_SCHEMA.replace(
                "    title_source TEXT NOT NULL DEFAULT 'auto' \
                     CHECK(title_source IN ('auto', 'manual')),\n",
                "",
            ))
            .unwrap();
        connection
            .execute(
                "INSERT INTO session_store_meta(singleton, next_sequence) VALUES (1, 3)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sessions(id, workspace_id, name, state, created_at, updated_at)
                 VALUES (?1, ?2, 'An older project', 'idle', 1, 1)",
                params![
                    session_id.as_uuid().as_bytes().as_slice(),
                    workspace_id.as_uuid().as_bytes().as_slice(),
                ],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", 11u32)
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    let restored = store.load_sessions().unwrap().unwrap();
    assert_eq!(
        restored.sessions[&session_id].name, "An older project",
        "a migration keeps the stored name"
    );
    assert_eq!(
        restored.sessions[&session_id].title_source,
        SessionTitleSource::Auto,
        "a session written before the column is not pinned"
    );
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let has_column: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions')
             WHERE name='title_source')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(has_column, "the v13 migration adds the title source column");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v13_database_by_adding_the_session_goal_column() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v13-{}.db",
        Uuid::new_v4()
    ));
    let session_id = AgentSessionId::new();
    let workspace_id = WorkspaceId::new();
    {
        let connection = Connection::open(&path).unwrap();
        // A v13 database predates the goal column, so the fixture is the
        // current baseline without it.
        let schema = super::super::schema::DATABASE_SCHEMA;
        let start = schema
            .find("    -- The stated goal")
            .expect("baseline contains the goal column");
        let end = start
            + schema[start..]
                .find("    ),\n")
                .expect("baseline contains the goal column end")
            + "    ),\n".len();
        let mut older_schema = schema.to_owned();
        older_schema.replace_range(start..end, "");
        connection.execute_batch(&older_schema).unwrap();
        connection
            .execute(
                "INSERT INTO session_store_meta(singleton, next_sequence) VALUES (1, 3)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sessions(id, workspace_id, name, state, created_at, updated_at)
                 VALUES (?1, ?2, 'A goal-less project', 'idle', 1, 1)",
                params![
                    session_id.as_uuid().as_bytes().as_slice(),
                    workspace_id.as_uuid().as_bytes().as_slice(),
                ],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", 13u32)
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    let restored = store.load_sessions().unwrap().unwrap();
    assert_eq!(
        restored.sessions[&session_id].goal, None,
        "a session written before the column has no goal"
    );
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let has_column: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions')
             WHERE name='goal')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(has_column, "the v14 migration adds the goal column");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v14_database_by_adding_the_person_token_table() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v14-{}.db",
        Uuid::new_v4()
    ));
    {
        let connection = Connection::open(&path).unwrap();
        // A v14 database predates the person credentials a sign-in issues. The
        // baseline the ladder re-applies is what adds the table.
        connection
            .execute_batch(
                "CREATE TABLE sentinel(value TEXT);
                 INSERT INTO sentinel(value) VALUES ('keep');
                 PRAGMA user_version = 14;",
            )
            .unwrap();
    }

    // Opening is lazy; the first read runs the migration ladder.
    let store = FilePersistence::open(&path).unwrap();
    assert!(store.load_person_tokens().unwrap().is_empty());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    for (kind, name) in [
        ("table", "person_tokens"),
        ("index", "person_tokens_by_participant"),
    ] {
        let present: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type=?1 AND name=?2)",
                params![kind, name],
                |row| row.get(0),
            )
            .unwrap();
        assert!(present, "the v15 migration adds the baseline {kind} {name}");
    }
    let sentinel: String = connection
        .query_row("SELECT value FROM sentinel", [], |row| row.get(0))
        .unwrap();
    assert_eq!(sentinel, "keep", "a migration keeps unrelated tables");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v4_database_by_adding_the_archive_retention_policy_table() {
    let path =
        std::env::temp_dir().join(format!("loom-persistence-migrate-v4-{}.db", Uuid::new_v4()));
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE sentinel(value TEXT);
                 INSERT INTO sentinel(value) VALUES ('keep');
                 PRAGMA user_version = 4;",
            )
            .unwrap();
    }

    // Opening the database runs the ladder; a v4 database has no retention row
    // yet.
    let store = FilePersistence::open(&path).unwrap();
    assert_eq!(store.load_archive_retention_policy().unwrap(), None);
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let has_table: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master
             WHERE type='table' AND name='archive_retention_policy')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        has_table,
        "the v5 migration adds the retention policy table"
    );
    let sentinel: String = connection
        .query_row("SELECT value FROM sentinel", [], |row| row.get(0))
        .unwrap();
    assert_eq!(sentinel, "keep", "a migration keeps unrelated tables");
    let has_column: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('archive_retention_policy')
             WHERE name='sub_agent_retention_ms')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(has_column, "the v9 migration adds the sub-agent window");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v6_database_by_adding_the_worktree_base_refresh_column() {
    let path =
        std::env::temp_dir().join(format!("loom-persistence-migrate-v6-{}.db", Uuid::new_v4()));
    {
        let connection = Connection::open(&path).unwrap();
        // A v6 database holds the worktree table without the recorded base
        // refresh, and pre-existing rows must survive the upgrade. The fixture
        // carries the columns the baseline indexes name.
        connection
            .execute_batch(
                "CREATE TABLE project_worktrees (
                     task_id BLOB PRIMARY KEY NOT NULL,
                     project_id BLOB NOT NULL,
                     status TEXT NOT NULL,
                     updated_at INTEGER NOT NULL,
                     base_revision TEXT NOT NULL,
                     UNIQUE(project_id, task_id)
                 ) STRICT;
                 INSERT INTO project_worktrees(task_id, project_id, status, updated_at, base_revision)
                     VALUES (x'00000000000000000000000000000001',
                             x'00000000000000000000000000000002', 'creating', 0, 'base-sha');
                 PRAGMA user_version = 6;",
            )
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    // Opening is lazy; the first read runs the migration ladder.
    assert!(store.load_sessions().unwrap().is_none());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let has_column: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('project_worktrees')
             WHERE name='base_refresh')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        has_column,
        "the v7 migration adds the recorded base refresh column"
    );
    let (base_revision, base_refresh): (String, Option<String>) = connection
        .query_row(
            "SELECT base_revision, base_refresh FROM project_worktrees
             WHERE task_id = x'00000000000000000000000000000001'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(base_revision, "base-sha", "a migration keeps existing rows");
    assert_eq!(base_refresh, None);
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v17_database_by_adding_the_worktree_landing_columns() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v17-{}.db",
        Uuid::new_v4()
    ));
    {
        let connection = Connection::open(&path).unwrap();
        // A v17 database holds the worktree table without the landing columns,
        // and pre-existing rows must survive the upgrade.
        connection
            .execute_batch(
                "CREATE TABLE project_worktrees (
                     task_id BLOB PRIMARY KEY NOT NULL,
                     project_id BLOB NOT NULL,
                     status TEXT NOT NULL,
                     updated_at INTEGER NOT NULL,
                     base_revision TEXT NOT NULL,
                     integrated_revision TEXT,
                     UNIQUE(project_id, task_id)
                 ) STRICT;
                 INSERT INTO project_worktrees(
                     task_id, project_id, status, updated_at, base_revision, integrated_revision)
                     VALUES (x'00000000000000000000000000000001',
                             x'00000000000000000000000000000002', 'integrated', 0, 'base-sha',
                             'landed-sha');
                 PRAGMA user_version = 17;",
            )
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    // Opening is lazy; the first read runs the migration ladder.
    assert!(store.load_sessions().unwrap().is_none());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    for column in ["landed_by", "landed_evidence"] {
        let has_column: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('project_worktrees')
                 WHERE name=?1)",
                [column],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_column, "the v18 migration adds the {column} column");
    }
    let (base_revision, integrated_revision, landed_by, landed_evidence): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = connection
        .query_row(
            "SELECT base_revision, integrated_revision, landed_by, landed_evidence
             FROM project_worktrees WHERE task_id = x'00000000000000000000000000000001'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(base_revision, "base-sha", "a migration keeps existing rows");
    assert_eq!(integrated_revision.as_deref(), Some("landed-sha"));
    assert_eq!(landed_by, None, "an older row records no landing");
    assert_eq!(landed_evidence, None);
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v18_database_by_adding_the_child_scope_columns() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v18-{}.db",
        Uuid::new_v4()
    ));
    {
        let connection = Connection::open(&path).unwrap();
        // A v18 database holds the worktree table without the scope columns,
        // and pre-existing rows must survive the upgrade.
        connection
            .execute_batch(
                "CREATE TABLE project_worktrees (
                     task_id BLOB PRIMARY KEY NOT NULL,
                     project_id BLOB NOT NULL,
                     status TEXT NOT NULL,
                     updated_at INTEGER NOT NULL,
                     base_revision TEXT NOT NULL,
                     result_revision TEXT,
                     UNIQUE(project_id, task_id)
                 ) STRICT;
                 INSERT INTO project_worktrees(
                     task_id, project_id, status, updated_at, base_revision, result_revision)
                     VALUES (x'00000000000000000000000000000001',
                             x'00000000000000000000000000000002', 'ready', 0, 'base-sha',
                             'result-sha');
                 PRAGMA user_version = 18;",
            )
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    // Opening is lazy; the first read runs the migration ladder.
    assert!(store.load_sessions().unwrap().is_none());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    for column in ["scope", "scope_override"] {
        let has_column: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('project_worktrees')
                 WHERE name=?1)",
                [column],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_column, "the v19 migration adds the {column} column");
    }
    let (base_revision, result_revision, scope, scope_override): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = connection
        .query_row(
            "SELECT base_revision, result_revision, scope, scope_override
             FROM project_worktrees WHERE task_id = x'00000000000000000000000000000001'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(base_revision, "base-sha", "a migration keeps existing rows");
    assert_eq!(result_revision.as_deref(), Some("result-sha"));
    assert_eq!(scope, None, "an older child declares no file scope");
    assert_eq!(scope_override, None);
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v19_database_by_adding_the_worktree_rebase_column() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v19-{}.db",
        Uuid::new_v4()
    ));
    {
        let connection = Connection::open(&path).unwrap();
        // A v19 database holds the worktree table without the rebase column,
        // and pre-existing rows must survive the upgrade.
        connection
            .execute_batch(
                "CREATE TABLE project_worktrees (
                     task_id BLOB PRIMARY KEY NOT NULL,
                     project_id BLOB NOT NULL,
                     status TEXT NOT NULL,
                     updated_at INTEGER NOT NULL,
                     base_revision TEXT NOT NULL,
                     result_revision TEXT,
                     UNIQUE(project_id, task_id)
                 ) STRICT;
                 INSERT INTO project_worktrees(
                     task_id, project_id, status, updated_at, base_revision, result_revision)
                     VALUES (x'00000000000000000000000000000001',
                             x'00000000000000000000000000000002', 'ready', 0, 'base-sha',
                             'result-sha');
                 PRAGMA user_version = 19;",
            )
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    // Opening is lazy; the first read runs the migration ladder.
    assert!(store.load_sessions().unwrap().is_none());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let has_column: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('project_worktrees')
             WHERE name='rebase')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(has_column, "the v20 migration adds the rebase column");
    let (base_revision, result_revision, rebase): (String, Option<String>, Option<String>) =
        connection
            .query_row(
                "SELECT base_revision, result_revision, rebase
                 FROM project_worktrees WHERE task_id = x'00000000000000000000000000000001'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
    assert_eq!(base_revision, "base-sha", "a migration keeps existing rows");
    assert_eq!(result_revision.as_deref(), Some("result-sha"));
    assert_eq!(rebase, None, "an older child records no rebase");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v20_database_by_adding_the_worktree_integration_column() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v20-{}.db",
        Uuid::new_v4()
    ));
    {
        let connection = Connection::open(&path).unwrap();
        // A v20 database holds the worktree table without the integration
        // column, and pre-existing rows must survive the upgrade.
        connection
            .execute_batch(
                "CREATE TABLE project_worktrees (
                     task_id BLOB PRIMARY KEY NOT NULL,
                     project_id BLOB NOT NULL,
                     status TEXT NOT NULL,
                     updated_at INTEGER NOT NULL,
                     base_revision TEXT NOT NULL,
                     result_revision TEXT,
                     rebase TEXT,
                     UNIQUE(project_id, task_id)
                 ) STRICT;
                 INSERT INTO project_worktrees(
                     task_id, project_id, status, updated_at, base_revision, result_revision)
                     VALUES (x'00000000000000000000000000000001',
                             x'00000000000000000000000000000002', 'ready', 0, 'base-sha',
                             'result-sha');
                 PRAGMA user_version = 20;",
            )
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    // Opening is lazy; the first read runs the migration ladder.
    assert!(store.load_sessions().unwrap().is_none());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let has_column: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('project_worktrees')
             WHERE name='integration')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(has_column, "the v21 migration adds the integration column");
    let (base_revision, result_revision, integration): (String, Option<String>, Option<String>) =
        connection
            .query_row(
                "SELECT base_revision, result_revision, integration
                 FROM project_worktrees WHERE task_id = x'00000000000000000000000000000001'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
    assert_eq!(base_revision, "base-sha", "a migration keeps existing rows");
    assert_eq!(result_revision.as_deref(), Some("result-sha"));
    assert_eq!(integration, None, "an older child records no integration");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v22_database_by_adding_the_decider_usage_columns() {
    let path = std::env::temp_dir().join(format!(
        "loom-persistence-migrate-v22-{}.db",
        Uuid::new_v4()
    ));
    {
        let connection = Connection::open(&path).unwrap();
        // A v22 database holds a run summary without the Jev usage columns, and
        // the run it recorded must survive the upgrade.
        connection
            .execute_batch(
                "CREATE TABLE run_summaries (
                     run_id BLOB PRIMARY KEY NOT NULL CHECK(length(run_id) = 16),
                     session_id BLOB NOT NULL CHECK(length(session_id) = 16),
                     attempt_id BLOB NOT NULL CHECK(length(attempt_id) = 16),
                     control_revision INTEGER NOT NULL CHECK(control_revision >= 0),
                     state TEXT NOT NULL,
                     started_at INTEGER NOT NULL CHECK(started_at >= 0),
                     updated_at INTEGER NOT NULL CHECK(updated_at >= started_at),
                     completed_at INTEGER,
                     task TEXT NOT NULL,
                     model TEXT NOT NULL,
                     summary TEXT,
                     input_tokens INTEGER NOT NULL CHECK(input_tokens >= 0),
                     output_tokens INTEGER NOT NULL CHECK(output_tokens >= 0),
                     cached_input_tokens INTEGER NOT NULL CHECK(cached_input_tokens >= 0),
                     tool_calls INTEGER NOT NULL CHECK(tool_calls >= 0),
                     cost_micros INTEGER NOT NULL CHECK(cost_micros >= 0),
                     elapsed_ms INTEGER NOT NULL CHECK(elapsed_ms >= 0),
                     UNIQUE(run_id, session_id)
                 ) WITHOUT ROWID, STRICT;
                 INSERT INTO run_summaries(
                     run_id, session_id, attempt_id, control_revision, state, started_at,
                     updated_at, completed_at, task, model, summary, input_tokens,
                     output_tokens, cached_input_tokens, tool_calls, cost_micros, elapsed_ms)
                     VALUES (x'00000000000000000000000000000001',
                             x'00000000000000000000000000000002',
                             x'00000000000000000000000000000003', 0, 'completed', 1, 1,
                             NULL, 'before Jev', 'model', NULL, 13, 7, 0, 2, 0, 5);
                 PRAGMA user_version = 22;",
            )
            .unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    // Opening is lazy; the first read runs the migration ladder.
    assert!(store.load_sessions().unwrap().is_none());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    for column in [
        "decider_calls",
        "decider_input_tokens",
        "decider_output_tokens",
        "decider_cached_input_tokens",
        "decider_model",
    ] {
        let has_column: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_summaries') WHERE name=?1)",
                [column],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_column, "the v23 migration adds {column}");
    }
    let (input_tokens, decider_calls, decider_model): (i64, i64, String) = connection
        .query_row(
            "SELECT input_tokens, decider_calls, decider_model FROM run_summaries
             WHERE run_id = x'00000000000000000000000000000001'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(input_tokens, 13, "a migration keeps the run it recorded");
    assert_eq!(
        decider_calls, 0,
        "a run from before Jev made no counted call"
    );
    assert_eq!(decider_model, "");
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v24_database_by_adding_intended_model_and_thinking_columns() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let session_id = AgentSessionId::new();
    let workspace_id = WorkspaceId::new();
    let run_id = RunId::new();
    {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(DATABASE_SCHEMA).unwrap();
        // Recreate pre-v25 sessions and run_summaries without the v25 columns.
        connection
            .execute_batch(
                "ALTER TABLE sessions DROP COLUMN intended_model;
                 ALTER TABLE sessions DROP COLUMN intended_thinking;
                 ALTER TABLE run_summaries DROP COLUMN thinking;",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO session_store_meta(singleton, next_sequence) VALUES (1, 1)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sessions(id, workspace_id, name, state, created_at, updated_at)
                 VALUES (?1, ?2, 'v24 session', 'idle', 1, 1)",
                params![
                    session_id.as_uuid().as_bytes().as_slice(),
                    workspace_id.as_uuid().as_bytes().as_slice(),
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO run_summaries(
                     run_id, session_id, attempt_id, control_revision, state, started_at,
                     updated_at, task, model, input_tokens, output_tokens, cached_input_tokens,
                     tool_calls, cost_micros, elapsed_ms
                 ) VALUES (?1, ?2, ?3, 0, 'completed', 1, 2, 't', 'demo/m', 1, 1, 0, 0, 0, 1)",
                params![
                    run_id.as_uuid().as_bytes().as_slice(),
                    session_id.as_uuid().as_bytes().as_slice(),
                    RunAttemptId::new().as_uuid().as_bytes().as_slice(),
                ],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 24).unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    let restored_sessions = store.load_sessions().unwrap().unwrap();
    assert_eq!(restored_sessions.sessions[&session_id].intended_model, None);
    assert_eq!(
        restored_sessions.sessions[&session_id].intended_thinking,
        None
    );
    let restored_run = store.load_run_summary(run_id).unwrap().unwrap();
    assert_eq!(restored_run.snapshot.thinking, None);
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_a_v25_database_by_adding_delegated_task_thinking_column() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    let mut manager = SessionManager::default();
    let (root, _) = manager
        .create_in_workspace(WorkspaceId::new(), "parent")
        .unwrap();
    let project_id = ProjectId::from_uuid(*root.id.as_uuid());
    let child_id = AgentSessionId::new();
    let task_id = TaskId::new();
    let now = Timestamp::now();
    {
        let store = FilePersistence::open(&path).unwrap();
        store
            .save_state_with_sessions(&manager.export_state())
            .unwrap();
        let child_snapshot = AgentSessionSnapshot {
            id: child_id,
            workspace_id: root.workspace_id,
            name: "child".to_owned(),
            goal: None,
            state: AgentSessionState::Idle,
            created_at: now,
            updated_at: now,
            title_source: SessionTitleSource::Auto,
            intended_model: None,
            intended_thinking: None,
        };
        let task = DelegatedTaskRecord {
            task_id,
            project_id,
            requester_session_id: root.id,
            target_session_id: child_id,
            child_name: "child".to_owned(),
            intent: "legacy task".to_owned(),
            model_id: "demo/m".to_owned(),
            thinking: None,
            context_references: Vec::new(),
            dependencies: Vec::new(),
            code_change: false,
            permissions: ProjectAgentPermissions::default(),
            status: DelegatedTaskStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        store
            .create_project_child(
                RequestId::new(),
                &child_snapshot,
                EventSequence::new(1),
                &task,
            )
            .unwrap();
    }
    // Downgrade the table to pre-v26 shape (no `thinking` column) and schema v25.
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch("ALTER TABLE delegated_tasks DROP COLUMN thinking;")
            .unwrap();
        connection.pragma_update(None, "user_version", 25).unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();
    let restored = store.load_delegated_task(task_id).unwrap().unwrap();
    assert_eq!(restored.thinking, None);

    // Persisting a new delegated task with `thinking: Some(High)` round-trips.
    let child_two = AgentSessionId::new();
    let task_two = TaskId::new();
    let child_snapshot = AgentSessionSnapshot {
        id: child_two,
        workspace_id: root.workspace_id,
        name: "child-thinking".to_owned(),
        goal: None,
        state: AgentSessionState::Idle,
        created_at: now,
        updated_at: now,
        title_source: SessionTitleSource::Auto,
        intended_model: None,
        intended_thinking: None,
    };
    let thinking_task = DelegatedTaskRecord {
        task_id: task_two,
        project_id,
        requester_session_id: root.id,
        target_session_id: child_two,
        child_name: "child-thinking".to_owned(),
        intent: "think hard".to_owned(),
        model_id: "demo/m".to_owned(),
        thinking: Some(loom_core::ThinkingLevel::High),
        context_references: Vec::new(),
        dependencies: Vec::new(),
        code_change: false,
        permissions: ProjectAgentPermissions::default(),
        status: DelegatedTaskStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    store
        .create_project_child(
            RequestId::new(),
            &child_snapshot,
            EventSequence::new(2),
            &thinking_task,
        )
        .unwrap();
    let loaded_thinking = store.load_delegated_task(task_two).unwrap().unwrap();
    assert_eq!(
        loaded_thinking.thinking,
        Some(loom_core::ThinkingLevel::High)
    );
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    drop(connection);
    fs::remove_file(path).unwrap();
}

#[test]
fn migration_v26_to_v27_adds_supervisor_presets_seeds_builtin_and_keeps_legacy_policies() {
    let path = std::env::temp_dir().join(format!("loom-persistence-v27-{}.db", Uuid::new_v4()));
    let ws_id = WorkspaceId::new();
    let legacy_policy_json = r#"{
        "schema_version": 1,
        "afk": {
            "enabled": true,
            "read_only_auto_approve": true,
            "question_strategy": "simplest",
            "deny_after_secs": 90,
            "carry_on_message": "Legacy v26 carry on",
            "extra_read_only_tools": [],
            "extra_read_only_commands": []
        },
        "hung_watch": { "enabled": true, "threshold_secs": 300 },
        "usage_guard": { "enabled": true, "warn_at_pct": 80 }
    }"#;
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(super::super::schema::DATABASE_SCHEMA)
            .unwrap();
        connection
            .execute_batch("DROP TABLE supervisor_presets;")
            .unwrap();
        connection
            .execute(
                "INSERT INTO supervisor_policies(scope_kind, scope_id, version, policy_json, updated_at)
                 VALUES ('workspace', ?1, 4, ?2, 1000)",
                params![ws_id.as_uuid().as_bytes().as_slice(), legacy_policy_json],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 26).unwrap();
    }

    let store = FilePersistence::open(&path).unwrap();

    // Legacy v4 policy row without instructions/applied_preset_id/overrides still loads.
    let loaded = store
        .load_supervisor_policy(loom_supervisor::SupervisorScope::Workspace(ws_id))
        .unwrap()
        .expect("legacy supervisor policy survived v26->v27 migration");
    assert_eq!(loaded.version, 4);
    assert_eq!(loaded.applied_preset_id, None);
    assert!(loaded.overrides.is_empty());
    assert!(loaded.policy.instructions.is_empty());
    assert!(loaded.policy.afk.enabled);
    assert_eq!(loaded.policy.afk.carry_on_message, "Legacy v26 carry on");

    // Built-in Engineering lead preset was seeded during migration.
    let presets = store.load_all_supervisor_presets().unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].id, loom_supervisor::ENGINEERING_LEAD_PRESET_ID);
    assert_eq!(
        presets[0].name,
        loom_supervisor::ENGINEERING_LEAD_PRESET_NAME
    );
    assert!(presets[0].builtin);

    drop(store);
    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    assert_eq!(DATABASE_SCHEMA_VERSION, 27);
    drop(connection);
    let _ = fs::remove_file(path);
}

#[test]
fn schema_status_detects_incompatible_state_and_resets_only_on_request() {
    let path = std::env::temp_dir().join(format!("loom-persistence-{}.db", Uuid::new_v4()));
    assert_eq!(
        FilePersistence::schema_status(&path).unwrap(),
        SchemaStatus::Absent
    );

    let store = FilePersistence::open(&path).unwrap();
    store
        .save_state_with_sessions(&SessionManager::default().export_state())
        .unwrap();
    assert_eq!(
        FilePersistence::schema_status(&path).unwrap(),
        SchemaStatus::Current
    );
    drop(store);

    // Simulate a database written by an older Loom revision.
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "user_version", 40u32)
            .unwrap();
    }
    assert_eq!(
        FilePersistence::schema_status(&path).unwrap(),
        SchemaStatus::OtherVersion(40)
    );

    // Inspecting and refusing to wipe must leave the file untouched.
    assert_eq!(
        prepare_database(&path, false).unwrap(),
        SchemaStatus::OtherVersion(40)
    );
    assert!(path.is_file());

    // An explicit wipe removes the database and its sidecars.
    assert_eq!(prepare_database(&path, true).unwrap(), SchemaStatus::Absent);
    assert!(!path.is_file());
    fs::remove_file(&path).ok();
}

#[test]
fn schema_records_baseline_version_and_rejects_future_versions() {
    let dir = std::env::temp_dir().join(format!("loom-schema-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");

    {
        let connection = Connection::open(&path).unwrap();
        initialize_schema(&connection).unwrap();
    }
    assert_eq!(
        FilePersistence::schema_status(&path).unwrap(),
        SchemaStatus::Current
    );

    {
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "user_version", 999u32)
            .unwrap();
    }
    assert!(matches!(
        FilePersistence::schema_status(&path).unwrap(),
        SchemaStatus::OtherVersion(999)
    ));
    assert_eq!(prepare_database(&path, true).unwrap(), SchemaStatus::Absent);
    assert_eq!(
        FilePersistence::schema_status(&path).unwrap(),
        SchemaStatus::Absent
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn in_memory_backend_shares_the_sqlite_code_path() {
    let store = FilePersistence::in_memory();
    store
        .save_state_with_sessions(&SessionManager::default().export_state())
        .unwrap();
    let loaded = store.load_sessions().unwrap();
    assert!(loaded.is_none_or(|state| state.sessions.is_empty()));
}
