//! Export and import of one project's stored state, for moving it to another
//! worker.
//!
//! The bundle is table driven: every table is classified in [`TABLES`] as
//! exported by a row filter, or in [`NOT_EXPORTED`] with the reason. A test
//! fails when a table is in neither list, so a schema change cannot silently
//! leave project state behind.
//!
//! Content (message and checkpoint bodies) is found through the foreign keys
//! that point at `content_objects`, so a new content-bearing column is carried
//! without a change here.

use super::*;
use serde::Deserialize;

/// Version of the bundle layout, separate from the database schema version.
pub const PROJECT_BUNDLE_FORMAT: u32 = 1;

/// One stored SQLite value.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum BundleValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

/// The rows of one table, with the column names they were read under.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct BundleTable {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<BundleValue>>,
}

/// A project's stored state, ready to be imported into another database.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ProjectBundle {
    pub format: u32,
    /// Database schema version the rows were read from. Import requires the
    /// target to be at the same version.
    pub schema_version: u32,
    pub project_id: AgentSessionId,
    pub session_ids: Vec<AgentSessionId>,
    /// Content tables first, then [`TABLES`] in import order.
    pub tables: Vec<BundleTable>,
    /// SHA-256 over the rows, hex encoded. It ignores the workspace the
    /// sessions belong to, so source and target compute the same value.
    pub digest: String,
}

/// What an import stored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectImportReport {
    pub project_id: AgentSessionId,
    pub sessions: usize,
    pub rows: usize,
    pub digest: String,
}

/// Tables exported by a row filter over the staged session ids (`_mig_sessions`).
/// Parents come before the rows that reference them.
pub(crate) const TABLES: &[(&str, &str)] = &[
    ("sessions", "id IN (SELECT id FROM _mig_sessions)"),
    (
        "sessions_hierarchy",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_parents",
        "project_id IN (SELECT id FROM _mig_sessions)
         AND parent_project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_summaries",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "runtime_configurations",
        "configuration_hash IN (SELECT configuration_hash FROM run_runtime_config
            WHERE run_id IN (SELECT run_id FROM run_summaries
                WHERE session_id IN (SELECT id FROM _mig_sessions)))",
    ),
    (
        "run_runtime_config",
        "run_id IN (SELECT run_id FROM run_summaries
            WHERE session_id IN (SELECT id FROM _mig_sessions))",
    ),
    (
        "run_action_sequences",
        "run_id IN (SELECT run_id FROM run_summaries
            WHERE session_id IN (SELECT id FROM _mig_sessions))",
    ),
    (
        "run_plan_steps",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_evidence",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_attempts",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_execution_state",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_interactions",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_messages",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_context_checkpoints",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_queued_directions",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_activities",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "run_tool_calls",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "session_filesystems",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "filesystem_change_state",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "filesystem_edits",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "filesystem_changes",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "session_repositories",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "session_directories",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "checkpoints",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "checkpoint_files",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "session_settings",
        "session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "archived_project_members",
        "root_session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_child_models",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "delegated_tasks",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "delegated_task_context_references",
        "task_id IN (SELECT task_id FROM delegated_tasks
            WHERE project_id IN (SELECT id FROM _mig_sessions))",
    ),
    (
        // An edge to a task of another project cannot be kept.
        "delegated_task_dependencies",
        "task_id IN (SELECT task_id FROM delegated_tasks
            WHERE project_id IN (SELECT id FROM _mig_sessions))
         AND dependency_task_id IN (SELECT task_id FROM delegated_tasks
            WHERE project_id IN (SELECT id FROM _mig_sessions))",
    ),
    (
        "project_message_sequences",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_agent_messages",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_worktrees",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_worktree_conflict_paths",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_manager_waits",
        "manager_session_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_manager_wait_children",
        "wait_id IN (SELECT wait_id FROM project_manager_waits
            WHERE manager_session_id IN (SELECT id FROM _mig_sessions))",
    ),
    (
        "project_cancellation_cascades",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
    (
        "project_cancellation_cascade_members",
        "project_id IN (SELECT id FROM _mig_sessions)",
    ),
];

/// Content tables, written before [`TABLES`] and read by hash.
pub(crate) const CONTENT_TABLES: &[&str] = &["content_blobs", "content_objects", "content_parts"];

/// Tables that are not exported, and why. Together with [`TABLES`] and
/// [`CONTENT_TABLES`] this covers every table in the schema.
#[cfg(test)]
pub(crate) const NOT_EXPORTED: &[(&str, &str)] = &[
    ("session_store_meta", "worker-wide event counter"),
    ("workspaces", "belongs to the worker"),
    ("workspace_configs", "belongs to the worker"),
    ("archive_retention_policy", "worker-wide policy"),
    ("participants", "people of the source worker"),
    ("person_tokens", "credentials stay on their worker"),
    (
        "fleet_identity",
        "fleet-wide state replicates via FleetSync",
    ),
    ("fleet_workers", "fleet-wide state replicates via FleetSync"),
    ("fleet_devices", "fleet-wide state replicates via FleetSync"),
    (
        "fleet_vault",
        "fleet-wide encrypted vault replicates via FleetSync",
    ),
    (
        "fleet_enrollments",
        "single-use enrollment codes stay on the issuing worker",
    ),
    ("session_grants", "access is granted again on the target"),
    (
        "session_access_requests",
        "access is granted again on the target",
    ),
    ("idempotency_records", "request replay cache of the source"),
    ("provider_configs", "credentials stay on their worker"),
    ("provider_health", "worker-wide"),
    ("provider_usage_limits", "worker-wide"),
    ("provider_usage_totals", "worker-wide"),
    ("feed_store_meta", "event cursors restart on the target"),
    ("feed_events", "event cursors restart on the target"),
    ("feed_session_meta", "event cursors restart on the target"),
    ("feed_workspace_meta", "event cursors restart on the target"),
    (
        "workspace_feed_events",
        "event cursors restart on the target",
    ),
    ("content_gc_candidates", "garbage collection queue"),
];

impl FilePersistence {
    /// Reads a project's stored state in one snapshot.
    ///
    /// `project_id` must be a project root. Every session of the project is
    /// included.
    pub fn export_project(&self, project_id: AgentSessionId) -> Result<ProjectBundle> {
        let connection = self.connection()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(format!("could not begin project export: {error}"), true)
        })?;
        let session_ids = stage_project_sessions(&transaction, project_id)?;
        let tables = read_bundle_tables(&transaction)?;
        let digest = bundle_digest(&tables);
        Ok(ProjectBundle {
            format: PROJECT_BUNDLE_FORMAT,
            schema_version: DATABASE_SCHEMA_VERSION,
            project_id,
            session_ids,
            tables,
            digest,
        })
    }

    /// Stores a project exported by [`FilePersistence::export_project`] under
    /// `workspace_id`, in one transaction.
    ///
    /// The import refuses a bundle of another format or schema version, a
    /// bundle whose rows do not match its digest, a project or session that
    /// already exists, and an unknown workspace. Before it commits it reads
    /// the stored rows back and compares them with the bundle's digest, so a
    /// row that did not survive is an error and nothing is stored.
    pub fn import_project(
        &self,
        bundle: &ProjectBundle,
        workspace_id: WorkspaceId,
    ) -> Result<ProjectImportReport> {
        if bundle.format != PROJECT_BUNDLE_FORMAT {
            return Err(LoomError::invalid_request(format!(
                "project bundle format {} is not supported (this worker reads {})",
                bundle.format, PROJECT_BUNDLE_FORMAT
            )));
        }
        if bundle.schema_version != DATABASE_SCHEMA_VERSION {
            return Err(LoomError::invalid_request(format!(
                "project bundle is from database schema {} but this worker uses {}; \
                 update both workers to the same version",
                bundle.schema_version, DATABASE_SCHEMA_VERSION
            )));
        }
        if bundle_digest(&bundle.tables) != bundle.digest {
            return Err(LoomError::invalid_request(
                "project bundle rows do not match its digest",
            ));
        }
        validate_bundle_tables(bundle)?;
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(format!("could not begin project import: {error}"), true)
        })?;
        let workspace_known: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id=?1)",
                [workspace_id.as_uuid().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .map_err(|error| {
                persistence_error(format!("could not look up the workspace: {error}"), true)
            })?;
        if !workspace_known {
            return Err(LoomError::not_found("workspace", workspace_id));
        }
        for session_id in &bundle.session_ids {
            let exists: bool = transaction
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
                    [session_id.as_uuid().as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .map_err(|error| {
                    persistence_error(format!("could not look up a session: {error}"), true)
                })?;
            if exists {
                return Err(LoomError::conflict(format!(
                    "session '{session_id}' already exists on this worker"
                )));
            }
        }
        transaction
            .execute_batch("PRAGMA defer_foreign_keys = ON")
            .map_err(|error| {
                persistence_error(format!("could not defer foreign keys: {error}"), true)
            })?;
        let mut rows = 0;
        for table in &bundle.tables {
            rows += insert_bundle_table(&transaction, table, workspace_id)?;
        }
        let violations: i64 = transaction
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .map_err(|error| {
                persistence_error(format!("could not check foreign keys: {error}"), true)
            })?;
        if violations > 0 {
            return Err(LoomError::invalid_request(format!(
                "project bundle leaves {violations} dangling references"
            )));
        }
        stage_session_ids(&transaction, &bundle.session_ids)?;
        let stored = read_bundle_tables(&transaction)?;
        if canonical_bundle_digest(&stored) != canonical_bundle_digest(&bundle.tables) {
            log_bundle_mismatch(&bundle.tables, &stored);
            return Err(persistence_error(
                "imported project does not read back as exported".to_string(),
                false,
            ));
        }
        transaction.commit().map_err(|error| {
            persistence_error(format!("could not commit project import: {error}"), true)
        })?;
        Ok(ProjectImportReport {
            project_id: bundle.project_id,
            sessions: bundle.session_ids.len(),
            rows,
            digest: bundle.digest.clone(),
        })
    }
}

fn stage_project_sessions(
    transaction: &Transaction<'_>,
    project_id: AgentSessionId,
) -> Result<Vec<AgentSessionId>> {
    let session_ids = {
        let mut statement = transaction
            .prepare(
                "SELECT session_id FROM sessions_hierarchy WHERE project_id=?1
                 ORDER BY depth, session_id",
            )
            .map_err(|error| {
                persistence_error(format!("could not list project sessions: {error}"), true)
            })?;
        let rows = statement
            .query_map([project_id.as_uuid().as_bytes().as_slice()], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .map_err(|error| {
                persistence_error(format!("could not list project sessions: {error}"), true)
            })?;
        rows.map(|row| {
            let bytes = row.map_err(|error| {
                persistence_error(format!("could not list project sessions: {error}"), true)
            })?;
            Ok(AgentSessionId::from_uuid(decode_uuid(
                &bytes,
                "project session id",
            )?))
        })
        .collect::<Result<Vec<_>>>()?
    };
    if !session_ids.contains(&project_id) {
        return Err(LoomError::not_found("project", project_id));
    }
    stage_session_ids(transaction, &session_ids)?;
    Ok(session_ids)
}

fn stage_session_ids(transaction: &Transaction<'_>, session_ids: &[AgentSessionId]) -> Result<()> {
    let stage_error = |error: rusqlite::Error| {
        persistence_error(format!("could not stage project sessions: {error}"), true)
    };
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _mig_sessions (
                id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _mig_sessions;",
        )
        .map_err(stage_error)?;
    for session_id in session_ids {
        transaction
            .execute(
                "INSERT OR IGNORE INTO _mig_sessions(id) VALUES (?1)",
                [session_id.as_uuid().as_bytes().as_slice()],
            )
            .map_err(stage_error)?;
    }
    Ok(())
}

fn read_bundle_tables(transaction: &Transaction<'_>) -> Result<Vec<BundleTable>> {
    let mut data = Vec::with_capacity(TABLES.len());
    let mut hashes: BTreeSet<Vec<u8>> = BTreeSet::new();
    for (name, filter) in TABLES {
        let table = read_table(transaction, name, filter, &order_for(name))?;
        for column in content_columns(transaction, name)? {
            if let Some(index) = table.columns.iter().position(|c| *c == column) {
                for row in &table.rows {
                    if let BundleValue::Blob(hash) = &row[index] {
                        hashes.insert(hash.clone());
                    }
                }
            }
        }
        data.push(table);
    }
    let mut objects = read_content(transaction, "content_objects", "hash", &hashes)?;
    let part_rows = {
        let mut table = BundleTable {
            name: "content_parts".to_string(),
            columns: table_columns(transaction, "content_parts")?,
            rows: Vec::new(),
        };
        for hash in &hashes {
            let part = read_content(
                transaction,
                "content_parts",
                "content_hash",
                &BTreeSet::from([hash.clone()]),
            )?;
            table.rows.extend(part.rows);
        }
        table
    };
    let blob_index = part_rows.columns.iter().position(|c| c == "blob_hash");
    let blob_hashes: BTreeSet<Vec<u8>> = blob_index
        .map(|index| {
            part_rows
                .rows
                .iter()
                .filter_map(|row| match &row[index] {
                    BundleValue::Blob(hash) => Some(hash.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let blobs = read_content(transaction, "content_blobs", "hash", &blob_hashes)?;
    objects.name = "content_objects".to_string();
    let mut tables = vec![blobs, objects, part_rows];
    tables.extend(data);
    Ok(tables)
}

fn order_for(name: &str) -> String {
    match name {
        "sessions_hierarchy" => "ORDER BY depth, session_id".to_string(),
        _ => String::new(),
    }
}

/// Columns of `table` that reference `content_objects`.
fn content_columns(transaction: &Transaction<'_>, table: &str) -> Result<Vec<String>> {
    let mut statement = transaction
        .prepare(&format!(
            "SELECT \"from\" FROM pragma_foreign_key_list('{table}')
             WHERE \"table\" = 'content_objects'"
        ))
        .map_err(|error| {
            persistence_error(
                format!("could not inspect {table} references: {error}"),
                true,
            )
        })?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| {
            persistence_error(
                format!("could not inspect {table} references: {error}"),
                true,
            )
        })?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| {
            persistence_error(
                format!("could not inspect {table} references: {error}"),
                true,
            )
        })
}

fn table_columns(transaction: &Transaction<'_>, table: &str) -> Result<Vec<String>> {
    let mut statement = transaction
        .prepare(&format!(
            "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .map_err(|error| {
            persistence_error(format!("could not inspect {table} columns: {error}"), true)
        })?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| {
            persistence_error(format!("could not inspect {table} columns: {error}"), true)
        })?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| {
            persistence_error(format!("could not inspect {table} columns: {error}"), true)
        })
}

fn read_table(
    transaction: &Transaction<'_>,
    name: &str,
    filter: &str,
    order: &str,
) -> Result<BundleTable> {
    let columns = table_columns(transaction, name)?;
    let list = columns
        .iter()
        .map(|column| format!("\"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    // Rows come back in deterministic total order across every column so the
    // digest is stable even on composite-key tables; the hierarchy is the one
    // table where parents must precede children.
    let order = if order.is_empty() {
        let indices = (1..=columns.len())
            .map(|index| index.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("ORDER BY {indices}")
    } else {
        order.to_string()
    };
    let sql = format!("SELECT {list} FROM {name} WHERE {filter} {order}");
    let rows = query_rows(transaction, &sql, &[], columns.len(), name)?;
    Ok(BundleTable {
        name: name.to_string(),
        columns,
        rows,
    })
}

/// Reads the rows of a content table whose `key` column is one of `hashes`.
fn read_content(
    transaction: &Transaction<'_>,
    name: &str,
    key: &str,
    hashes: &BTreeSet<Vec<u8>>,
) -> Result<BundleTable> {
    let columns = table_columns(transaction, name)?;
    let list = columns
        .iter()
        .map(|column| format!("\"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {list} FROM {name} WHERE \"{key}\" = ?1 ORDER BY 1, 2");
    let mut rows = Vec::new();
    for hash in hashes {
        rows.extend(query_rows(
            transaction,
            &sql,
            &[hash.as_slice()],
            columns.len(),
            name,
        )?);
    }
    rows.sort_by(|left, right| format!("{left:?}").cmp(&format!("{right:?}")));
    Ok(BundleTable {
        name: name.to_string(),
        columns,
        rows,
    })
}

fn query_rows(
    transaction: &Transaction<'_>,
    sql: &str,
    params: &[&[u8]],
    width: usize,
    name: &str,
) -> Result<Vec<Vec<BundleValue>>> {
    let read_error = |error: rusqlite::Error| {
        persistence_error(format!("could not read {name} for export: {error}"), true)
    };
    let mut statement = transaction.prepare(sql).map_err(read_error)?;
    let params = rusqlite::params_from_iter(params.iter().map(|value| value.to_vec()));
    let mut rows = statement.query(params).map_err(read_error)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(read_error)? {
        let mut values = Vec::with_capacity(width);
        for index in 0..width {
            values.push(match row.get::<_, SqlValue>(index).map_err(read_error)? {
                SqlValue::Null => BundleValue::Null,
                SqlValue::Integer(value) => BundleValue::Integer(value),
                SqlValue::Real(value) => BundleValue::Real(value),
                SqlValue::Text(value) => BundleValue::Text(value),
                SqlValue::Blob(value) => BundleValue::Blob(value),
            });
        }
        out.push(values);
    }
    Ok(out)
}

/// Rejects a bundle that names a table or column the importer does not know,
/// so a crafted bundle cannot write outside the exported tables.
fn validate_bundle_tables(bundle: &ProjectBundle) -> Result<()> {
    let known = |name: &str| {
        CONTENT_TABLES.contains(&name) || TABLES.iter().any(|(table, _)| *table == name)
    };
    for table in &bundle.tables {
        if !known(&table.name) {
            return Err(LoomError::invalid_request(format!(
                "project bundle names unknown table '{}'",
                table.name
            )));
        }
        let valid_identifier = |column: &String| {
            !column.is_empty()
                && column
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        if !table.columns.iter().all(valid_identifier)
            || table
                .rows
                .iter()
                .any(|row| row.len() != table.columns.len())
        {
            return Err(LoomError::invalid_request(format!(
                "project bundle table '{}' is malformed",
                table.name
            )));
        }
    }
    Ok(())
}

fn insert_bundle_table(
    transaction: &Transaction<'_>,
    table: &BundleTable,
    workspace_id: WorkspaceId,
) -> Result<usize> {
    if table.rows.is_empty() {
        return Ok(0);
    }
    let columns = table
        .columns
        .iter()
        .map(|column| format!("\"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (1..=table.columns.len())
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    // Content and runtime configurations are keyed by hash, so a row the
    // target already holds is the same row.
    let verb = if CONTENT_TABLES.contains(&table.name.as_str())
        || table.name == "runtime_configurations"
    {
        "INSERT OR IGNORE"
    } else {
        "INSERT"
    };
    let sql = format!(
        "{verb} INTO \"{}\" ({columns}) VALUES ({placeholders})",
        table.name
    );
    let workspace_column = (table.name == "sessions")
        .then(|| table.columns.iter().position(|c| c == "workspace_id"))
        .flatten();
    let mut statement = transaction.prepare(&sql).map_err(|error| {
        persistence_error(
            format!("could not prepare {} import: {error}", table.name),
            true,
        )
    })?;
    let mut stored = 0;
    for row in &table.rows {
        let values = row.iter().enumerate().map(|(index, value)| {
            if Some(index) == workspace_column {
                return SqlValue::Blob(workspace_id.as_uuid().as_bytes().to_vec());
            }
            match value {
                BundleValue::Null => SqlValue::Null,
                BundleValue::Integer(value) => SqlValue::Integer(*value),
                BundleValue::Real(value) => SqlValue::Real(*value),
                BundleValue::Text(value) => SqlValue::Text(value.clone()),
                BundleValue::Blob(value) => SqlValue::Blob(value.clone()),
            }
        });
        stored += statement
            .execute(rusqlite::params_from_iter(values))
            .map_err(|error| {
                LoomError::invalid_request(format!(
                    "project bundle row in {} was refused: {error}",
                    table.name
                ))
            })?;
    }
    Ok(stored)
}

/// Canonical digest of a bundle's rows, independent of physical SQLite column
/// ordering (`ALTER TABLE ADD COLUMN` on upgraded databases vs fresh databases)
/// and physical row ordering on composite-key tables. Every table name, column
/// name (except `sessions.workspace_id`), row count, and typed cell value is
/// still hashed verbatim.
pub(crate) fn canonical_bundle_digest(tables: &[BundleTable]) -> String {
    let mut by_name: Vec<&BundleTable> = tables.iter().collect();
    by_name.sort_by(|left, right| left.name.cmp(&right.name));
    let mut hasher = Sha256::new();
    for table in by_name {
        hasher.update(table.name.as_bytes());
        hasher.update([0]);
        let table_digest = canonical_table_digest(table);
        hasher.update(table_digest);
        hasher.update([3]);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn canonical_table_digest(table: &BundleTable) -> [u8; 32] {
    let mut hasher = Sha256::new();
    // Older exporters left `content_parts.columns` empty when a project had no
    // content objects; treat an empty `content_parts` table identically whether
    // or not its column header was populated.
    if table.name == "content_parts" && table.rows.is_empty() {
        hasher.update(0u64.to_le_bytes());
        return hasher.finalize().into();
    }
    let mut column_order: Vec<(usize, &str)> = table
        .columns
        .iter()
        .enumerate()
        .filter(|(_, col)| !(table.name == "sessions" && col.as_str() == "workspace_id"))
        .map(|(index, col)| (index, col.as_str()))
        .collect();
    column_order.sort_by(|left, right| left.1.cmp(right.1));
    for (_, column) in &column_order {
        hasher.update(column.as_bytes());
        hasher.update([1]);
    }
    let mut encoded_rows: Vec<Vec<u8>> = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let mut buf = Vec::new();
        for &(index, _) in &column_order {
            match &row[index] {
                BundleValue::Null => buf.push(0),
                BundleValue::Integer(value) => {
                    buf.push(1);
                    buf.extend_from_slice(&value.to_le_bytes());
                }
                BundleValue::Real(value) => {
                    buf.push(2);
                    buf.extend_from_slice(&value.to_le_bytes());
                }
                BundleValue::Text(value) => {
                    buf.push(3);
                    buf.extend_from_slice(&(value.len() as u64).to_le_bytes());
                    buf.extend_from_slice(value.as_bytes());
                }
                BundleValue::Blob(value) => {
                    buf.push(4);
                    buf.extend_from_slice(&(value.len() as u64).to_le_bytes());
                    buf.extend_from_slice(value);
                }
            }
        }
        encoded_rows.push(buf);
    }
    encoded_rows.sort();
    hasher.update((encoded_rows.len() as u64).to_le_bytes());
    for row in &encoded_rows {
        hasher.update((row.len() as u64).to_le_bytes());
        hasher.update(row);
        hasher.update([2]);
    }
    hasher.finalize().into()
}

fn log_bundle_mismatch(expected: &[BundleTable], stored: &[BundleTable]) {
    let expected_map: BTreeMap<&str, &BundleTable> =
        expected.iter().map(|t| (t.name.as_str(), t)).collect();
    let stored_map: BTreeMap<&str, &BundleTable> =
        stored.iter().map(|t| (t.name.as_str(), t)).collect();
    let mut all_names: BTreeSet<&str> = expected_map.keys().copied().collect();
    all_names.extend(stored_map.keys().copied());
    for name in all_names {
        match (expected_map.get(name), stored_map.get(name)) {
            (Some(exp), Some(sto)) => {
                if canonical_table_digest(exp) != canonical_table_digest(sto) {
                    log::warn!(
                        "[loom-persistence] project import mismatch in table '{name}': \
                         exported {} row(s) ({:?}), stored {} row(s) ({:?})",
                        exp.rows.len(),
                        exp.columns,
                        sto.rows.len(),
                        sto.columns,
                    );
                }
            }
            (Some(exp), None) => {
                log::warn!(
                    "[loom-persistence] project import missing table '{name}' ({} row(s))",
                    exp.rows.len()
                );
            }
            (None, Some(sto)) => {
                log::warn!(
                    "[loom-persistence] project import unexpected table '{name}' ({} row(s))",
                    sto.rows.len()
                );
            }
            (None, None) => {}
        }
    }
}

/// Digest of the bundle's rows. The workspace of each session is skipped,
/// because the target stores the project under its own workspace.
pub(crate) fn bundle_digest(tables: &[BundleTable]) -> String {
    let mut hasher = Sha256::new();
    for table in tables {
        hasher.update(table.name.as_bytes());
        hasher.update([0]);
        let skipped = (table.name == "sessions")
            .then(|| table.columns.iter().position(|c| c == "workspace_id"))
            .flatten();
        for column in &table.columns {
            hasher.update(column.as_bytes());
            hasher.update([1]);
        }
        for row in &table.rows {
            for (index, value) in row.iter().enumerate() {
                if Some(index) == skipped {
                    continue;
                }
                match value {
                    BundleValue::Null => hasher.update([0]),
                    BundleValue::Integer(value) => {
                        hasher.update([1]);
                        hasher.update(value.to_le_bytes());
                    }
                    BundleValue::Real(value) => {
                        hasher.update([2]);
                        hasher.update(value.to_le_bytes());
                    }
                    BundleValue::Text(value) => {
                        hasher.update([3]);
                        hasher.update((value.len() as u64).to_le_bytes());
                        hasher.update(value.as_bytes());
                    }
                    BundleValue::Blob(value) => {
                        hasher.update([4]);
                        hasher.update((value.len() as u64).to_le_bytes());
                        hasher.update(value);
                    }
                }
            }
            hasher.update([2]);
        }
        hasher.update([3]);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
