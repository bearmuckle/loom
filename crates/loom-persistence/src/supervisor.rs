//! Durable persistence for workspace/project-scoped supervisor policies and
//! global supervisor presets.

use std::str::FromStr;

use loom_core::SupervisorPresetId;
use loom_supervisor::{
    StoredSupervisorPolicy, SupervisorPolicy, SupervisorPolicyDocument, SupervisorPreset,
    SupervisorScope, default_engineering_lead_preset, validate_preset_name,
};

use super::*;

impl FilePersistence {
    /// Seeds the built-in "Engineering lead" preset iff no row with its
    /// well-known ID exists yet. Never overwrites user edits.
    pub fn seed_builtin_supervisor_presets(&self, now: Timestamp) -> Result<()> {
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin supervisor preset seed: {error}"),
                true,
            )
        })?;
        seed_builtin_supervisor_presets_in_tx(&transaction, now)?;
        transaction.commit().map_err(|error| {
            persistence_error(
                format!("could not commit supervisor preset seed: {error}"),
                true,
            )
        })?;
        Ok(())
    }

    /// Loads one global supervisor preset by ID, or `None` when absent.
    pub fn load_supervisor_preset(
        &self,
        id: SupervisorPresetId,
    ) -> Result<Option<SupervisorPreset>> {
        if !self.in_memory && !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let row = connection
            .query_row(
                "SELECT id, name, builtin, version, json, created_at, updated_at
                 FROM supervisor_presets
                 WHERE id=?1",
                params![id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not read supervisor preset: {error}"), true)
            })?;
        row.map(decode_preset_row).transpose()
    }

    /// Loads every global supervisor preset (built-ins first, then alphabetical by name).
    pub fn load_all_supervisor_presets(&self) -> Result<Vec<SupervisorPreset>> {
        if !self.in_memory && !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, name, builtin, version, json, created_at, updated_at
                 FROM supervisor_presets
                 ORDER BY builtin DESC, lower(name) ASC, id ASC",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare supervisor preset listing: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read supervisor presets: {error}"), true)
            })?;
        let mut presets = Vec::new();
        for row in rows {
            let tuple = row.map_err(|error| {
                persistence_error(format!("could not read supervisor presets: {error}"), true)
            })?;
            presets.push(decode_preset_row(tuple)?);
        }
        Ok(presets)
    }

    /// Creates or updates a global supervisor preset under optimistic
    /// concurrency (`expected_version: 0` creates a new preset). Rejects
    /// duplicate names (case-insensitive) with `ErrorCode::Conflict`.
    pub fn save_supervisor_preset(
        &self,
        id: SupervisorPresetId,
        expected_version: u64,
        name: &str,
        bundle: &SupervisorPolicy,
        builtin: bool,
        now: Timestamp,
    ) -> Result<SupervisorPreset> {
        let valid_name = validate_preset_name(name)?.to_owned();
        let normalized_bundle = bundle.normalized()?;
        let bundle_json = serde_json::to_string(&normalized_bundle).map_err(|error| {
            LoomError::malformed_payload(format!("could not encode supervisor preset: {error}"))
        })?;
        let id_str = id.to_string();
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin supervisor preset write: {error}"),
                true,
            )
        })?;

        let name_collision: Option<String> = transaction
            .query_row(
                "SELECT id FROM supervisor_presets WHERE lower(name) = lower(?1) AND id != ?2",
                params![valid_name, id_str],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not check supervisor preset name uniqueness: {error}"),
                    true,
                )
            })?;
        if name_collision.is_some() {
            return Err(LoomError::conflict(format!(
                "a supervisor preset named '{valid_name}' already exists"
            )));
        }

        let existing = transaction
            .query_row(
                "SELECT builtin, version, created_at FROM supervisor_presets WHERE id=?1",
                params![id_str],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not inspect supervisor preset version: {error}"),
                    true,
                )
            })?;

        let (current_version, effective_builtin, created_at) = match existing {
            Some((existing_builtin, version_i64, created_i64)) => {
                let version = u64::try_from(version_i64).map_err(|_| {
                    LoomError::malformed_payload("stored supervisor preset version is negative")
                })?;
                let created_at = u64::try_from(created_i64)
                    .map(Timestamp::from_unix_millis)
                    .map_err(|_| {
                        LoomError::malformed_payload(
                            "stored supervisor preset timestamp is negative",
                        )
                    })?;
                (version, existing_builtin != 0, created_at)
            }
            None => (
                0,
                builtin || id == loom_supervisor::ENGINEERING_LEAD_PRESET_ID,
                now,
            ),
        };

        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor preset version conflict for {id}: expected {expected_version}, current \
                 version is {current_version}"
            )));
        }

        let effective_now = if now < created_at { created_at } else { now };
        let next_version = current_version.saturating_add(1);
        let version_i64 = i64::try_from(next_version).map_err(|_| {
            LoomError::invalid_request("supervisor preset version exceeded storage limit")
        })?;
        let created_at_i64 = i64::try_from(created_at.as_unix_millis()).map_err(|_| {
            LoomError::invalid_request("supervisor preset timestamp exceeded storage limit")
        })?;
        let updated_at_i64 = i64::try_from(effective_now.as_unix_millis()).map_err(|_| {
            LoomError::invalid_request("supervisor preset timestamp exceeded storage limit")
        })?;
        let builtin_i64 = i64::from(effective_builtin);

        if current_version == 0 {
            transaction
                .execute(
                    "INSERT INTO supervisor_presets(id, name, builtin, version, json, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        id_str,
                        valid_name,
                        builtin_i64,
                        version_i64,
                        bundle_json,
                        created_at_i64,
                        updated_at_i64,
                    ],
                )
                .map_err(|error| {
                    persistence_error(format!("could not insert supervisor preset: {error}"), true)
                })?;
        } else {
            transaction
                .execute(
                    "UPDATE supervisor_presets
                     SET name=?2, version=?3, json=?4, updated_at=?5
                     WHERE id=?1",
                    params![id_str, valid_name, version_i64, bundle_json, updated_at_i64,],
                )
                .map_err(|error| {
                    persistence_error(format!("could not update supervisor preset: {error}"), true)
                })?;
        }
        transaction.commit().map_err(|error| {
            persistence_error(format!("could not commit supervisor preset: {error}"), true)
        })?;
        Ok(SupervisorPreset {
            id,
            name: valid_name,
            builtin: effective_builtin,
            version: next_version,
            bundle: normalized_bundle,
            created_at,
            updated_at: effective_now,
        })
    }

    /// Deletes a non-built-in supervisor preset iff no workspace or project
    /// policy currently applies it.
    pub fn delete_supervisor_preset(&self, id: SupervisorPresetId) -> Result<()> {
        let id_str = id.to_string();
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin supervisor preset delete: {error}"),
                true,
            )
        })?;

        let builtin: Option<i64> = transaction
            .query_row(
                "SELECT builtin FROM supervisor_presets WHERE id=?1",
                params![id_str],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not inspect supervisor preset: {error}"),
                    true,
                )
            })?;
        let Some(builtin) = builtin else {
            return Err(LoomError::not_found("supervisor preset", id));
        };
        if builtin != 0 {
            return Err(LoomError::invalid_request(
                "built-in supervisor preset cannot be deleted; edit it instead",
            ));
        }

        let mut stmt = transaction
            .prepare("SELECT scope_kind, scope_id, policy_json FROM supervisor_policies")
            .map_err(|error| {
                persistence_error(
                    format!("could not scan supervisor policies before preset delete: {error}"),
                    true,
                )
            })?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not scan supervisor policies: {error}"), true)
            })?;
        for row in rows {
            let (kind, id_bytes, policy_json) = row.map_err(|error| {
                persistence_error(
                    format!("could not read supervisor policy row: {error}"),
                    true,
                )
            })?;
            let doc = SupervisorPolicyDocument::from_json_str(&policy_json)?;
            if doc.applied_preset_id == Some(id) {
                let scope = SupervisorScope::from_parts(&kind, &id_bytes)?;
                return Err(LoomError::conflict(format!(
                    "supervisor preset {id} is still applied to {scope}; detach it before deleting"
                )));
            }
        }
        drop(stmt);

        transaction
            .execute(
                "DELETE FROM supervisor_presets WHERE id=?1",
                params![id_str],
            )
            .map_err(|error| {
                persistence_error(format!("could not delete supervisor preset: {error}"), true)
            })?;
        transaction.commit().map_err(|error| {
            persistence_error(
                format!("could not commit supervisor preset delete: {error}"),
                true,
            )
        })?;
        Ok(())
    }

    /// Loads the stored supervisor policy for `scope`, or `None` when none has
    /// been saved yet.
    pub fn load_supervisor_policy(
        &self,
        scope: SupervisorScope,
    ) -> Result<Option<StoredSupervisorPolicy>> {
        if !self.in_memory && !self.path.exists() {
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
        if !self.in_memory && !self.path.exists() {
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
        let document = SupervisorPolicyDocument {
            policy: policy.clone(),
            applied_preset_id: None,
            overrides: Default::default(),
        };
        self.save_supervisor_policy_document(scope, expected_version, &document, updated_at)
    }

    /// Atomically creates or updates a [`SupervisorPolicyDocument`] (supporting
    /// `instructions`, `applied_preset_id`, and `overrides`) under optimistic
    /// concurrency on `expected_version`.
    pub fn save_supervisor_policy_document(
        &self,
        scope: SupervisorScope,
        expected_version: u64,
        document: &SupervisorPolicyDocument,
        updated_at: Timestamp,
    ) -> Result<StoredSupervisorPolicy> {
        let normalized_doc = document.normalized()?;
        let policy_json = serde_json::to_string(&normalized_doc).map_err(|error| {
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
            policy: normalized_doc.policy,
            applied_preset_id: normalized_doc.applied_preset_id,
            overrides: normalized_doc.overrides,
            updated_at,
        })
    }
}

pub(crate) fn seed_builtin_supervisor_presets_in_tx(
    transaction: &Transaction<'_>,
    now: Timestamp,
) -> Result<()> {
    let preset = default_engineering_lead_preset(now);
    let json = serde_json::to_string(&preset.bundle).map_err(|error| {
        LoomError::malformed_payload(format!("could not encode built-in preset: {error}"))
    })?;
    let version_i64 = i64::try_from(preset.version).map_err(|_| {
        LoomError::invalid_request("built-in supervisor preset version exceeded storage limit")
    })?;
    let created_i64 = i64::try_from(preset.created_at.as_unix_millis()).map_err(|_| {
        LoomError::invalid_request("built-in supervisor preset timestamp exceeded storage limit")
    })?;
    let updated_i64 = i64::try_from(preset.updated_at.as_unix_millis()).map_err(|_| {
        LoomError::invalid_request("built-in supervisor preset timestamp exceeded storage limit")
    })?;
    transaction
        .execute(
            "INSERT OR IGNORE INTO supervisor_presets(id, name, builtin, version, json, created_at, updated_at)
             VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6)",
            params![
                preset.id.to_string(),
                preset.name,
                version_i64,
                json,
                created_i64,
                updated_i64,
            ],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not seed built-in supervisor preset: {error}"),
                true,
            )
        })?;
    Ok(())
}

fn decode_preset_row(
    (id_str, name, builtin, version, json, created_at, updated_at): (
        String,
        String,
        i64,
        i64,
        String,
        i64,
        i64,
    ),
) -> Result<SupervisorPreset> {
    let id = SupervisorPresetId::from_str(&id_str).map_err(|error| {
        LoomError::malformed_payload(format!("invalid supervisor preset id '{id_str}': {error}"))
    })?;
    let version = u64::try_from(version).map_err(|_| {
        LoomError::malformed_payload("stored supervisor preset version is negative")
    })?;
    let created_at = u64::try_from(created_at)
        .map(Timestamp::from_unix_millis)
        .map_err(|_| {
            LoomError::malformed_payload("stored supervisor preset created_at is negative")
        })?;
    let updated_at = u64::try_from(updated_at)
        .map(Timestamp::from_unix_millis)
        .map_err(|_| {
            LoomError::malformed_payload("stored supervisor preset updated_at is negative")
        })?;
    let bundle = SupervisorPolicy::from_json_str(&json)?;
    SupervisorPreset {
        id,
        name,
        builtin: builtin != 0,
        version,
        bundle,
        created_at,
        updated_at,
    }
    .normalized()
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
    let document = SupervisorPolicyDocument::from_json_str(policy_json)?;
    Ok(StoredSupervisorPolicy {
        scope,
        version,
        policy: document.policy,
        applied_preset_id: document.applied_preset_id,
        overrides: document.overrides,
        updated_at,
    })
}
