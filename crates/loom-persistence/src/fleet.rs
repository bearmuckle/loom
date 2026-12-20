//! SQLite persistence for distributed Fleet Mesh state and enrollment codes.

use std::collections::BTreeMap;

use loom_core::{
    DeviceId, DeviceRecord, ErrorCode, FleetDefaults, FleetEnrollmentRecord, FleetId, FleetState,
    LoomError, Result, SecretId, SignedEntry, Timestamp, VaultSecretEnvelope, WorkerId,
    WorkerRecord,
};
use rusqlite::{OptionalExtension, params};

use super::*;

pub(crate) const FLEET_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS fleet_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    fleet_id TEXT NOT NULL,
    local_worker_id TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    state_clock INTEGER NOT NULL,
    fleet_signing_pubkey BLOB NOT NULL CHECK (length(fleet_signing_pubkey) = 32),
    defaults_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS fleet_workers (
    worker_id TEXT PRIMARY KEY,
    entry_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS fleet_devices (
    device_id TEXT PRIMARY KEY,
    entry_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS fleet_vault (
    secret_id TEXT PRIMARY KEY,
    entry_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS fleet_enrollments (
    code_sha256 BLOB PRIMARY KEY CHECK (length(code_sha256) = 32),
    record_json TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    consumed_at_ms INTEGER
);
"#;

impl FilePersistence {
    /// Loads the persisted local worker id and replicated [`FleetState`], if
    /// this database has initialized or joined a fleet.
    pub fn load_fleet_state(&self) -> Result<Option<(WorkerId, FleetState)>> {
        if !self.in_memory && !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let row = connection
            .query_row(
                "SELECT fleet_id, local_worker_id, schema_version, state_clock,
                        fleet_signing_pubkey, defaults_json
                 FROM fleet_identity
                 WHERE singleton = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u32>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Vec<u8>>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not read fleet_identity: {error}"), true)
            })?;

        let Some((
            fleet_id_raw,
            local_worker_raw,
            schema_version,
            state_clock,
            pubkey_bytes,
            defaults_json,
        )) = row
        else {
            return Ok(None);
        };

        let fleet_id = FleetId::parse(&fleet_id_raw)?;
        let local_worker_id = local_worker_raw.parse::<WorkerId>().map_err(|error| {
            persistence_error(format!("stored local_worker_id is invalid: {error}"), false)
        })?;
        let fleet_signing_pubkey: [u8; 32] = pubkey_bytes.try_into().map_err(|_| {
            persistence_error(
                "stored fleet_signing_pubkey is not 32 bytes".to_owned(),
                false,
            )
        })?;
        let defaults: SignedEntry<FleetDefaults> =
            serde_json::from_str(&defaults_json).map_err(|error| {
                persistence_error(format!("stored fleet defaults are invalid: {error}"), false)
            })?;

        let mut workers = BTreeMap::new();
        {
            let mut stmt = connection
                .prepare("SELECT worker_id, entry_json FROM fleet_workers")
                .map_err(|error| {
                    persistence_error(format!("could not prepare fleet_workers: {error}"), true)
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| {
                    persistence_error(format!("could not read fleet_workers: {error}"), true)
                })?;
            for item in rows {
                let (id_raw, json) = item.map_err(|error| {
                    persistence_error(format!("could not decode fleet_workers row: {error}"), true)
                })?;
                let id = id_raw.parse::<WorkerId>().map_err(|error| {
                    persistence_error(
                        format!("invalid worker_id in fleet_workers: {error}"),
                        false,
                    )
                })?;
                let entry: SignedEntry<WorkerRecord> =
                    serde_json::from_str(&json).map_err(|error| {
                        persistence_error(format!("invalid entry in fleet_workers: {error}"), false)
                    })?;
                workers.insert(id, entry);
            }
        }

        let mut devices = BTreeMap::new();
        {
            let mut stmt = connection
                .prepare("SELECT device_id, entry_json FROM fleet_devices")
                .map_err(|error| {
                    persistence_error(format!("could not prepare fleet_devices: {error}"), true)
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| {
                    persistence_error(format!("could not read fleet_devices: {error}"), true)
                })?;
            for item in rows {
                let (id_raw, json) = item.map_err(|error| {
                    persistence_error(format!("could not decode fleet_devices row: {error}"), true)
                })?;
                let id = id_raw.parse::<DeviceId>().map_err(|error| {
                    persistence_error(
                        format!("invalid device_id in fleet_devices: {error}"),
                        false,
                    )
                })?;
                let entry: SignedEntry<DeviceRecord> =
                    serde_json::from_str(&json).map_err(|error| {
                        persistence_error(format!("invalid entry in fleet_devices: {error}"), false)
                    })?;
                devices.insert(id, entry);
            }
        }

        let mut vault = BTreeMap::new();
        {
            let mut stmt = connection
                .prepare("SELECT secret_id, entry_json FROM fleet_vault")
                .map_err(|error| {
                    persistence_error(format!("could not prepare fleet_vault: {error}"), true)
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| {
                    persistence_error(format!("could not read fleet_vault: {error}"), true)
                })?;
            for item in rows {
                let (id_raw, json) = item.map_err(|error| {
                    persistence_error(format!("could not decode fleet_vault row: {error}"), true)
                })?;
                let id = id_raw.parse::<SecretId>().map_err(|error| {
                    persistence_error(format!("invalid secret_id in fleet_vault: {error}"), false)
                })?;
                let entry: SignedEntry<VaultSecretEnvelope> =
                    serde_json::from_str(&json).map_err(|error| {
                        persistence_error(format!("invalid entry in fleet_vault: {error}"), false)
                    })?;
                vault.insert(id, entry);
            }
        }

        Ok(Some((
            local_worker_id,
            FleetState {
                fleet_id,
                schema_version,
                state_clock: u64::try_from(state_clock).unwrap_or(0),
                fleet_signing_pubkey,
                defaults,
                workers,
                devices,
                vault,
            },
        )))
    }

    /// Atomically persists the local worker id and full [`FleetState`].
    pub fn save_fleet_state(&self, local_worker_id: WorkerId, state: &FleetState) -> Result<()> {
        let mut connection = self.connection_for_write()?;
        let tx = connection.transaction().map_err(|error| {
            persistence_error(format!("could not start fleet transaction: {error}"), true)
        })?;

        let defaults_json = serde_json::to_string(&state.defaults).map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not encode fleet defaults: {error}"),
                false,
            )
        })?;
        tx.execute(
            "INSERT INTO fleet_identity (
                 singleton, fleet_id, local_worker_id, schema_version, state_clock,
                 fleet_signing_pubkey, defaults_json
             ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(singleton) DO UPDATE SET
                 fleet_id = excluded.fleet_id,
                 local_worker_id = excluded.local_worker_id,
                 schema_version = excluded.schema_version,
                 state_clock = excluded.state_clock,
                 fleet_signing_pubkey = excluded.fleet_signing_pubkey,
                 defaults_json = excluded.defaults_json",
            params![
                state.fleet_id.as_str(),
                local_worker_id.to_string(),
                state.schema_version,
                i64::try_from(state.state_clock).unwrap_or(i64::MAX),
                state.fleet_signing_pubkey.as_slice(),
                defaults_json,
            ],
        )
        .map_err(|error| {
            persistence_error(format!("could not save fleet_identity: {error}"), true)
        })?;

        tx.execute("DELETE FROM fleet_workers", [])
            .map_err(|error| {
                persistence_error(format!("could not clear fleet_workers: {error}"), true)
            })?;
        for (worker_id, entry) in &state.workers {
            let json = serde_json::to_string(entry).map_err(|error| {
                persistence_error(format!("could not encode worker entry: {error}"), false)
            })?;
            tx.execute(
                "INSERT INTO fleet_workers (worker_id, entry_json) VALUES (?1, ?2)",
                params![worker_id.to_string(), json],
            )
            .map_err(|error| {
                persistence_error(format!("could not insert fleet_worker: {error}"), true)
            })?;
        }

        tx.execute("DELETE FROM fleet_devices", [])
            .map_err(|error| {
                persistence_error(format!("could not clear fleet_devices: {error}"), true)
            })?;
        for (device_id, entry) in &state.devices {
            let json = serde_json::to_string(entry).map_err(|error| {
                persistence_error(format!("could not encode device entry: {error}"), false)
            })?;
            tx.execute(
                "INSERT INTO fleet_devices (device_id, entry_json) VALUES (?1, ?2)",
                params![device_id.to_string(), json],
            )
            .map_err(|error| {
                persistence_error(format!("could not insert fleet_device: {error}"), true)
            })?;
        }

        tx.execute("DELETE FROM fleet_vault", []).map_err(|error| {
            persistence_error(format!("could not clear fleet_vault: {error}"), true)
        })?;
        for (secret_id, entry) in &state.vault {
            let json = serde_json::to_string(entry).map_err(|error| {
                persistence_error(format!("could not encode vault entry: {error}"), false)
            })?;
            tx.execute(
                "INSERT INTO fleet_vault (secret_id, entry_json) VALUES (?1, ?2)",
                params![secret_id.to_string(), json],
            )
            .map_err(|error| {
                persistence_error(format!("could not insert fleet_vault: {error}"), true)
            })?;
        }

        tx.commit().map_err(|error| {
            persistence_error(format!("could not commit fleet state: {error}"), true)
        })?;
        Ok(())
    }

    /// Saves a new single-use enrollment code record (stored by its SHA-256 digest).
    pub fn save_fleet_enrollment(&self, record: &FleetEnrollmentRecord) -> Result<()> {
        let connection = self.connection_for_write()?;
        let json = serde_json::to_string(record).map_err(|error| {
            persistence_error(format!("could not encode fleet enrollment: {error}"), false)
        })?;
        let expires_ms = i64::try_from(record.expires_at.as_unix_millis()).unwrap_or(i64::MAX);
        let consumed_ms = record
            .consumed_at
            .map(|ts| i64::try_from(ts.as_unix_millis()).unwrap_or(i64::MAX));
        connection
            .execute(
                "INSERT OR REPLACE INTO fleet_enrollments
                     (code_sha256, record_json, expires_at_ms, consumed_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![record.code_sha256.as_slice(), json, expires_ms, consumed_ms],
            )
            .map_err(|error| {
                persistence_error(format!("could not save fleet enrollment: {error}"), true)
            })?;
        Ok(())
    }

    /// Atomically consumes a matching unconsumed, non-expired enrollment code.
    /// Returns `Ok(None)` if no code matches, or if it is already consumed or expired.
    pub fn consume_fleet_enrollment(
        &self,
        code_sha256: &[u8; 32],
        now: Timestamp,
    ) -> Result<Option<FleetEnrollmentRecord>> {
        if !self.in_memory && !self.path.exists() {
            return Ok(None);
        }
        let mut connection = self.connection_for_write()?;
        let tx = connection.transaction().map_err(|error| {
            persistence_error(format!("could not start enrollment tx: {error}"), true)
        })?;
        let now_ms = i64::try_from(now.as_unix_millis()).unwrap_or(i64::MAX);
        let row: Option<(String, i64, Option<i64>)> = tx
            .query_row(
                "SELECT record_json, expires_at_ms, consumed_at_ms
                 FROM fleet_enrollments
                 WHERE code_sha256 = ?1",
                params![code_sha256.as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not query fleet enrollment: {error}"), true)
            })?;
        let Some((json, expires_ms, consumed_ms)) = row else {
            return Ok(None);
        };
        if consumed_ms.is_some() || expires_ms <= now_ms {
            return Ok(None);
        }
        let mut record: FleetEnrollmentRecord = serde_json::from_str(&json).map_err(|error| {
            persistence_error(
                format!("stored fleet enrollment is invalid: {error}"),
                false,
            )
        })?;
        record.consumed_at = Some(now);
        let updated_json = serde_json::to_string(&record).map_err(|error| {
            persistence_error(
                format!("could not encode consumed enrollment: {error}"),
                false,
            )
        })?;
        let affected = tx
            .execute(
                "UPDATE fleet_enrollments
                 SET record_json = ?1, consumed_at_ms = ?2
                 WHERE code_sha256 = ?3 AND consumed_at_ms IS NULL",
                params![updated_json, now_ms, code_sha256.as_slice()],
            )
            .map_err(|error| {
                persistence_error(format!("could not consume fleet enrollment: {error}"), true)
            })?;
        tx.commit().map_err(|error| {
            persistence_error(format!("could not commit enrollment tx: {error}"), true)
        })?;
        if affected == 0 {
            return Ok(None);
        }
        Ok(Some(record))
    }

    /// Removes expired or already-consumed enrollment records older than `now`.
    pub fn prune_expired_fleet_enrollments(&self, now: Timestamp) -> Result<usize> {
        if !self.in_memory && !self.path.exists() {
            return Ok(0);
        }
        let connection = self.connection_for_write()?;
        let now_ms = i64::try_from(now.as_unix_millis()).unwrap_or(i64::MAX);
        let deleted = connection
            .execute(
                "DELETE FROM fleet_enrollments WHERE expires_at_ms <= ?1 OR consumed_at_ms IS NOT NULL",
                params![now_ms],
            )
            .map_err(|error| persistence_error(format!("could not prune fleet enrollments: {error}"), true))?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use loom_core::{
        DeviceRole, FLEET_STATE_SCHEMA_VERSION, FleetEnrollmentKind, WorkerConfigOverrides,
        WorkerEndpoint,
    };

    use super::*;

    #[test]
    fn fleet_state_and_single_use_enrollments_round_trip() {
        let db = FilePersistence::in_memory();
        assert!(db.load_fleet_state().unwrap().is_none());

        let fid = FleetId::from_sha256_bytes([0x11; 32]);
        let wid = WorkerId::new();
        let did = DeviceId::new();
        let state = FleetState {
            fleet_id: fid.clone(),
            schema_version: FLEET_STATE_SCHEMA_VERSION,
            state_clock: 2,
            fleet_signing_pubkey: [0x22; 32],
            defaults: SignedEntry {
                value: FleetDefaults::default(),
                clock: 1,
                author_worker_id: wid,
                signature: vec![1; 64],
            },
            workers: BTreeMap::from([(
                wid,
                SignedEntry {
                    value: WorkerRecord {
                        worker_id: wid,
                        name: "alpha".to_owned(),
                        endpoints: vec![WorkerEndpoint {
                            url: "wss://alpha.ts.net/ws".to_owned(),
                            loopback_host: None,
                        }],
                        signing_pubkey: [0x33; 32],
                        encryption_pubkey: [0x44; 32],
                        overrides: WorkerConfigOverrides::default(),
                        joined_at: Timestamp::from_unix_millis(1000),
                        retired_at: None,
                    },
                    clock: 1,
                    author_worker_id: wid,
                    signature: vec![2; 64],
                },
            )]),
            devices: BTreeMap::from([(
                did,
                SignedEntry {
                    value: DeviceRecord {
                        device_id: did,
                        name: "phone".to_owned(),
                        token_sha256: [0x55; 32],
                        role: DeviceRole::Operator,
                        created_at: Timestamp::from_unix_millis(2000),
                        last_seen: None,
                        revoked_at: None,
                    },
                    clock: 2,
                    author_worker_id: wid,
                    signature: vec![3; 64],
                },
            )]),
            vault: BTreeMap::new(),
        };

        db.save_fleet_state(wid, &state).unwrap();
        let (loaded_wid, loaded_state) = db.load_fleet_state().unwrap().unwrap();
        assert_eq!(loaded_wid, wid);
        assert_eq!(loaded_state, state);

        // Single-use enrollment code can only be consumed once and respects expiry.
        let code_hash = [0x99; 32];
        let rec = FleetEnrollmentRecord {
            code_sha256: code_hash,
            kind: FleetEnrollmentKind::Device,
            label: Some("iPhone".to_owned()),
            role: DeviceRole::Operator,
            created_at: Timestamp::from_unix_millis(100),
            expires_at: Timestamp::from_unix_millis(500),
            consumed_at: None,
        };
        db.save_fleet_enrollment(&rec).unwrap();
        // Expired attempt fails.
        assert!(
            db.consume_fleet_enrollment(&code_hash, Timestamp::from_unix_millis(500))
                .unwrap()
                .is_none()
        );
        // Valid attempt succeeds once.
        let consumed = db
            .consume_fleet_enrollment(&code_hash, Timestamp::from_unix_millis(250))
            .unwrap()
            .unwrap();
        assert_eq!(consumed.consumed_at, Some(Timestamp::from_unix_millis(250)));
        // Replay fails.
        assert!(
            db.consume_fleet_enrollment(&code_hash, Timestamp::from_unix_millis(260))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.prune_expired_fleet_enrollments(Timestamp::from_unix_millis(300))
                .unwrap(),
            1
        );
    }
}
