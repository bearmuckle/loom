//! Durable persistence for workspace- and project-scoped supervisor policies.

use loom_supervisor::{StoredSupervisorPolicy, SupervisorPolicy, SupervisorScope};

use super::*;

impl FilePersistence {
    /// Loads the stored supervisor policy for `scope`, or `None` when none has
    /// been saved yet.
    pub fn load_supervisor_policy(
        &self,
        scope: SupervisorScope,
    ) -> Result<Option<StoredSupervisorPolicy>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let row = connection
            .query_row(
                "SELECT version, policy_json, updated_at
                 FROM supervisor_policies
                 WHERE scope_kind=?1 AND scope_id=?2",
                params![scope.kind_str(), scope.id_bytes().as_slice()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not read supervisor policy: {error}"), true)
            })?;
        let Some((version, policy_json, updated_at)) = row else {
            return Ok(None);
        };
        Ok(Some(decode_policy_row(
            scope,
            version,
            &policy_json,
            updated_at,
        )?))
    }

    /// Loads every stored supervisor policy across all workspaces and projects.
    pub fn load_all_supervisor_policies(&self) -> Result<Vec<StoredSupervisorPolicy>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT scope_kind, scope_id, version, policy_json, updated_at
                 FROM supervisor_policies
                 ORDER BY scope_kind, scope_id",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare supervisor policy listing: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read supervisor policies: {error}"), true)
            })?;
        let mut policies = Vec::new();
        for row in rows {
            let (kind, id_bytes, version, policy_json, updated_at) = row.map_err(|error| {
                persistence_error(format!("could not read supervisor policies: {error}"), true)
            })?;
            let scope = SupervisorScope::from_parts(&kind, &id_bytes)?;
            policies.push(decode_policy_row(scope, version, &policy_json, updated_at)?);
        }
        Ok(policies)
    }

    /// Atomically creates or updates the supervisor policy for `scope` using
    /// optimistic concurrency on `expected_version` (`0` means creating a new
    /// row when none exists). Returns `ErrorCode::Conflict` on version mismatch.
    pub fn save_supervisor_policy(
        &self,
        scope: SupervisorScope,
        expected_version: u64,
        policy: &SupervisorPolicy,
        updated_at: Timestamp,
    ) -> Result<StoredSupervisorPolicy> {
        let normalized = policy.normalized()?;
        let policy_json = serde_json::to_string(&normalized).map_err(|error| {
            LoomError::malformed_payload(format!("could not encode supervisor policy: {error}"))
        })?;
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin supervisor policy write: {error}"),
                true,
            )
        })?;
        let scope_kind = scope.kind_str();
        let scope_id = scope.id_bytes();
        let current_version: u64 = transaction
            .query_row(
                "SELECT version FROM supervisor_policies WHERE scope_kind=?1 AND scope_id=?2",
                params![scope_kind, scope_id.as_slice()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not inspect supervisor policy version: {error}"),
                    true,
                )
            })?
            .map(|value| {
                u64::try_from(value).map_err(|_| {
                    LoomError::malformed_payload("stored supervisor policy version is negative")
                })
            })
            .transpose()?
            .unwrap_or(0);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }
        let next_version = current_version.saturating_add(1);
        let version_i64 = i64::try_from(next_version).map_err(|_| {
            LoomError::invalid_request("supervisor policy version exceeded storage limit")
        })?;
        let updated_at_i64 = i64::try_from(updated_at.as_unix_millis()).map_err(|_| {
            LoomError::invalid_request("supervisor policy timestamp exceeded storage limit")
        })?;
        if current_version == 0 {
            transaction
                .execute(
                    "INSERT INTO supervisor_policies(scope_kind, scope_id, version, policy_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        scope_kind,
                        scope_id.as_slice(),
                        version_i64,
                        policy_json,
                        updated_at_i64,
                    ],
                )
                .map_err(|error| {
                    persistence_error(format!("could not insert supervisor policy: {error}"), true)
                })?;
        } else {
            transaction
                .execute(
                    "UPDATE supervisor_policies
                     SET version=?3, policy_json=?4, updated_at=?5
                     WHERE scope_kind=?1 AND scope_id=?2",
                    params![
                        scope_kind,
                        scope_id.as_slice(),
                        version_i64,
                        policy_json,
                        updated_at_i64,
                    ],
                )
                .map_err(|error| {
                    persistence_error(format!("could not update supervisor policy: {error}"), true)
                })?;
        }
        transaction.commit().map_err(|error| {
            persistence_error(format!("could not commit supervisor policy: {error}"), true)
        })?;
        Ok(StoredSupervisorPolicy {
            scope,
            version: next_version,
            policy: normalized,
            updated_at,
        })
    }
}

fn decode_policy_row(
    scope: SupervisorScope,
    version: i64,
    policy_json: &str,
    updated_at: i64,
) -> Result<StoredSupervisorPolicy> {
    let version = u64::try_from(version).map_err(|_| {
        LoomError::malformed_payload("stored supervisor policy version is negative")
    })?;
    let updated_at = u64::try_from(updated_at)
        .map(Timestamp::from_unix_millis)
        .map_err(|_| {
            LoomError::malformed_payload("stored supervisor policy timestamp is negative")
        })?;
    let policy = SupervisorPolicy::from_json_str(policy_json)?;
    Ok(StoredSupervisorPolicy {
        scope,
        version,
        policy,
        updated_at,
    })
}
