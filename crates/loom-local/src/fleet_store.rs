//! Shared native client fleet profile storage (`<config_dir>/fleet.json`,
//! mode `0600`).
//!
//! Used by both native `loom-ui` and `loom-cli` so pairing once on a machine
//! authenticates every client to every worker in the fleet, with cached worker
//! endpoints for multi-seed failover when any single worker is offline.

use std::{
    fs,
    path::{Path, PathBuf},
};

use loom_core::{
    DeviceId, ErrorCode, FleetId, FleetState, LoomError, Result, WorkerEndpoint, WorkerId,
};
use serde::{Deserialize, Serialize};

/// Cached metadata for one active worker in the paired fleet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CachedFleetWorker {
    pub worker_id: WorkerId,
    pub name: String,
    pub endpoints: Vec<WorkerEndpoint>,
}

/// Persisted native fleet profile for this device.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FleetProfile {
    pub fleet_id: FleetId,
    pub device_id: DeviceId,
    pub device_token: String,
    #[serde(default)]
    pub cached_workers: Vec<CachedFleetWorker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_state: Option<FleetState>,
}

impl FleetProfile {
    /// Builds a profile from a newly redeemed device enrollment.
    pub fn from_enrolled(
        fleet_id: FleetId,
        device_id: DeviceId,
        device_token: String,
        state: &FleetState,
    ) -> Self {
        let mut profile = Self {
            fleet_id,
            device_id,
            device_token,
            cached_workers: Vec::new(),
            cached_state: None,
        };
        profile.update_from_fleet_state(state);
        profile
    }

    /// Refreshes `cached_workers` and `cached_state` from a client-safe
    /// [`FleetState`] snapshot.
    pub fn update_from_fleet_state(&mut self, state: &FleetState) {
        self.cached_workers = state
            .active_workers()
            .map(|w| CachedFleetWorker {
                worker_id: w.worker_id,
                name: w.name.clone(),
                endpoints: w.endpoints.clone(),
            })
            .collect();
        self.cached_state = Some(state.without_vault());
    }

    /// Ordered candidate URLs to connect to across the fleet, preferring
    /// matching-host loopback endpoints where available.
    pub fn candidate_urls(&self, local_host: Option<&str>) -> Vec<String> {
        let mut urls = Vec::new();
        for worker in &self.cached_workers {
            if let Some(local) = local_host {
                for ep in &worker.endpoints {
                    if ep
                        .loopback_host
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case(local))
                        && !urls.contains(&ep.url)
                    {
                        urls.push(ep.url.clone());
                    }
                }
            }
            for ep in &worker.endpoints {
                if ep.loopback_host.is_none() && !urls.contains(&ep.url) {
                    urls.push(ep.url.clone());
                }
            }
            for ep in &worker.endpoints {
                if !urls.contains(&ep.url) {
                    urls.push(ep.url.clone());
                }
            }
        }
        urls
    }
}

/// Default path of the shared native fleet profile (`<config_dir>/fleet.json`).
pub fn default_fleet_profile_path() -> PathBuf {
    loom_core::config_dir().join("fleet.json")
}

/// Loads the saved [`FleetProfile`] from `path`, returning `Ok(None)` if absent.
pub fn load_fleet_profile(path: &Path) -> Result<Option<FleetProfile>> {
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path).map_err(|error| {
        LoomError::new(
            ErrorCode::Persistence,
            format!("could not read fleet profile '{}': {error}", path.display()),
            true,
        )
    })?;
    let profile: FleetProfile = serde_json::from_str(&content).map_err(|error| {
        LoomError::new(
            ErrorCode::MalformedPayload,
            format!("fleet profile '{}' is invalid: {error}", path.display()),
            false,
        )
    })?;
    Ok(Some(profile))
}

/// Saves `profile` to `path` with owner-only (`0600`) permissions.
pub fn save_fleet_profile(path: &Path, profile: &FleetProfile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!(
                    "could not create fleet profile dir '{}': {error}",
                    parent.display()
                ),
                true,
            )
        })?;
    }
    let encoded = serde_json::to_string_pretty(profile).map_err(|error| {
        LoomError::new(
            ErrorCode::Internal,
            format!("could not serialize fleet profile: {error}"),
            false,
        )
    })?;
    #[cfg(unix)]
    {
        use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::Persistence,
                    format!(
                        "could not write fleet profile '{}': {error}",
                        path.display()
                    ),
                    true,
                )
            })?;
        file.write_all(encoded.as_bytes()).map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!(
                    "could not write fleet profile '{}': {error}",
                    path.display()
                ),
                true,
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, encoded).map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!(
                    "could not write fleet profile '{}': {error}",
                    path.display()
                ),
                true,
            )
        })?;
    }
    Ok(())
}

/// Deletes the saved fleet profile at `path` if it exists.
pub fn clear_fleet_profile(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_file(path).map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!(
                    "could not remove fleet profile '{}': {error}",
                    path.display()
                ),
                true,
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_profile_saves_with_owner_only_permissions_and_ranks_urls() {
        let dir = std::env::temp_dir().join(format!("loom-fleet-store-{}", uuid::Uuid::new_v4()));
        let path = dir.join("fleet.json");
        let profile = FleetProfile {
            fleet_id: FleetId::from_sha256_bytes([0xaa; 32]),
            device_id: DeviceId::new(),
            device_token: "loom_dev_secret".to_owned(),
            cached_workers: vec![CachedFleetWorker {
                worker_id: WorkerId::new(),
                name: "devbox".to_owned(),
                endpoints: vec![
                    WorkerEndpoint {
                        url: "wss://devbox.tailnet.ts.net/ws".to_owned(),
                        loopback_host: None,
                    },
                    WorkerEndpoint {
                        url: "ws://127.0.0.1:8765/ws".to_owned(),
                        loopback_host: Some("devbox".to_owned()),
                    },
                ],
            }],
            cached_state: None,
        };
        save_fleet_profile(&path, &profile).unwrap();
        let loaded = load_fleet_profile(&path).unwrap().unwrap();
        assert_eq!(loaded, profile);

        assert_eq!(
            loaded.candidate_urls(Some("devbox")),
            vec![
                "ws://127.0.0.1:8765/ws".to_owned(),
                "wss://devbox.tailnet.ts.net/ws".to_owned()
            ]
        );
        assert_eq!(
            loaded.candidate_urls(Some("laptop")),
            vec![
                "wss://devbox.tailnet.ts.net/ws".to_owned(),
                "ws://127.0.0.1:8765/ws".to_owned()
            ]
        );

        clear_fleet_profile(&path).unwrap();
        assert!(load_fleet_profile(&path).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
