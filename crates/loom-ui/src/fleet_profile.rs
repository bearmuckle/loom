//! Platform-neutral client fleet profile model (`loom.fleet_profile` in
//! browser `localStorage`, or `<config_dir>/fleet.json` on native).
//!
//! Replaces per-worker client token maps (`peer_tokens.rs`) with a single
//! per-device fleet credential (`device_token`) plus cached worker endpoints
//! for multi-seed failover when any single worker is offline.

use loom_core::{DeviceId, FleetId, FleetState, WorkerEndpoint, WorkerId};
use serde::{Deserialize, Serialize};

/// Cached metadata for one active worker in the paired fleet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct CachedFleetWorker {
    pub(crate) worker_id: WorkerId,
    pub(crate) name: String,
    pub(crate) endpoints: Vec<WorkerEndpoint>,
}

/// Persisted client fleet profile (single per-device credential + failover roster).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ClientFleetProfile {
    pub(crate) fleet_id: FleetId,
    pub(crate) device_id: DeviceId,
    pub(crate) device_token: String,
    #[serde(default)]
    pub(crate) cached_workers: Vec<CachedFleetWorker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cached_state: Option<FleetState>,
}

impl ClientFleetProfile {
    pub(crate) fn from_enrolled(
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

    pub(crate) fn update_from_fleet_state(&mut self, state: &FleetState) {
        self.cached_workers = state
            .active_workers()
            .map(|worker| CachedFleetWorker {
                worker_id: worker.worker_id,
                name: worker.name.clone(),
                endpoints: worker.endpoints.clone(),
            })
            .collect();
        self.cached_state = Some(state.without_vault());
    }

    pub(crate) fn candidate_urls(&self, local_host: Option<&str>) -> Vec<String> {
        let mut urls = Vec::new();
        for worker in &self.cached_workers {
            if let Some(host) = local_host {
                for ep in &worker.endpoints {
                    if ep
                        .loopback_host
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case(host))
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

    pub(crate) fn parse(serialized: Option<&str>) -> Option<Self> {
        serialized
            .and_then(|raw| serde_json::from_str::<Self>(raw).ok())
            .filter(|profile| !profile.device_token.trim().is_empty())
    }

    pub(crate) fn to_json(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loom_core::{
        FLEET_STATE_SCHEMA_VERSION, FleetDefaults, SignedEntry, Timestamp, WorkerConfigOverrides,
        WorkerRecord,
    };
    use std::collections::BTreeMap;

    #[test]
    fn client_fleet_profile_round_trips_and_ranks_failover_urls() {
        let fid = FleetId::from_sha256_bytes([0x42; 32]);
        let w1 = WorkerId::new();
        let w2 = WorkerId::new();
        let state = FleetState {
            fleet_id: fid.clone(),
            schema_version: FLEET_STATE_SCHEMA_VERSION,
            state_clock: 2,
            fleet_signing_pubkey: [1; 32],
            defaults: SignedEntry {
                value: FleetDefaults::default(),
                clock: 1,
                author_worker_id: w1,
                signature: vec![0; 64],
            },
            workers: BTreeMap::from([
                (
                    w1,
                    SignedEntry {
                        value: WorkerRecord {
                            worker_id: w1,
                            name: "alpha".to_owned(),
                            endpoints: vec![WorkerEndpoint {
                                url: "wss://alpha.ts.net/ws".to_owned(),
                                loopback_host: None,
                            }],
                            signing_pubkey: [2; 32],
                            encryption_pubkey: [3; 32],
                            overrides: WorkerConfigOverrides::default(),
                            joined_at: Timestamp::from_unix_millis(100),
                            retired_at: None,
                        },
                        clock: 1,
                        author_worker_id: w1,
                        signature: vec![0; 64],
                    },
                ),
                (
                    w2,
                    SignedEntry {
                        value: WorkerRecord {
                            worker_id: w2,
                            name: "retired-box".to_owned(),
                            endpoints: vec![WorkerEndpoint {
                                url: "wss://retired.ts.net/ws".to_owned(),
                                loopback_host: None,
                            }],
                            signing_pubkey: [4; 32],
                            encryption_pubkey: [5; 32],
                            overrides: WorkerConfigOverrides::default(),
                            joined_at: Timestamp::from_unix_millis(100),
                            retired_at: Some(Timestamp::from_unix_millis(200)),
                        },
                        clock: 2,
                        author_worker_id: w1,
                        signature: vec![0; 64],
                    },
                ),
            ]),
            devices: BTreeMap::new(),
            vault: BTreeMap::new(),
        };

        let profile = ClientFleetProfile::from_enrolled(
            fid,
            DeviceId::new(),
            "loom_dev_abc123".to_owned(),
            &state,
        );
        // Retired worker is excluded from cached_workers and failover URLs.
        assert_eq!(profile.cached_workers.len(), 1);
        assert_eq!(
            profile.candidate_urls(None),
            vec!["wss://alpha.ts.net/ws".to_owned()]
        );

        let json = profile.to_json().unwrap();
        let parsed = ClientFleetProfile::parse(Some(&json)).unwrap();
        assert_eq!(parsed, profile);
        assert!(ClientFleetProfile::parse(Some("not json")).is_none());
    }
}
