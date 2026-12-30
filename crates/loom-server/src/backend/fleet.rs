//! Distributed Fleet Mesh state management, auth sync, vault hydration, and
//! peer replication for [`InProcessBackend`].

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use loom_core::{
    DEVICE_ENROLL_PREFIX, DEVICE_TOKEN_PREFIX, DeviceId, DeviceRecord, DeviceRole, ErrorCode,
    FLEET_STATE_SCHEMA_VERSION, FleetDefaults, FleetEnrollmentKind, FleetEnrollmentRecord, FleetId,
    FleetState, LoomError, ParticipantIdentity, Result, SIGNING_DOMAIN_DEFAULTS,
    SIGNING_DOMAIN_DEVICE, SIGNING_DOMAIN_VAULT, SIGNING_DOMAIN_WORKER, SecretId, Timestamp,
    VaultSecretKind, VaultSecretSummary, WORKER_ENROLL_PREFIX, WorkerConfigOverrides,
    WorkerEndpoint, WorkerId, WorkerRecord,
};
use loom_model::{ProviderId, WorkspaceEvent};
use loom_protocol::{
    CURRENT_PROTOCOL_VERSION, ClientRequest, ControlRequest, FleetRequest, FleetResponse,
    RequestEnvelope, ServerResponse,
};

use super::*;
use crate::{
    AuthTokenStore, AuthorizationScope,
    fleet_crypto::{
        FleetSigningKey, VaultSecretSpec, WorkerKeypair, add_recipient_to_vault_secret,
        generate_prefixed_secret, open_vault_secret, seal_vault_secret, sha256, verify_ed25519,
    },
};

const MAX_ENROLLMENT_TTL_SECS: u32 = 24 * 60 * 60;
const MIN_ENROLLMENT_TTL_SECS: u32 = 30;

pub(crate) struct FleetService {
    inner: Mutex<FleetInner>,
}

struct FleetInner {
    local_worker_id: WorkerId,
    worker_keys: WorkerKeypair,
    signing_key: Option<FleetSigningKey>,
    state: FleetState,
    enrollments: BTreeMap<[u8; 32], FleetEnrollmentRecord>,
    advertised_endpoints: Vec<WorkerEndpoint>,
}

impl FleetService {
    /// Initializes or restores the local fleet state and worker keypair.
    pub(crate) fn initialize(
        node_name: &str,
        persistence: Option<&Arc<dyn loom_persistence::Persistence>>,
    ) -> Result<Self> {
        let key_path = persistence.map(|p| {
            p.path()
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("worker.key")
        });
        let worker_keys = match &key_path {
            Some(path) => WorkerKeypair::load_or_create(path)?,
            None => WorkerKeypair::generate()?,
        };

        if let Some(db) = persistence
            && let Some((local_worker_id, state)) = db.load_fleet_state()?
        {
            let signing_key =
                Self::unwrap_fleet_signing_key(&state, local_worker_id, &worker_keys)?;
            return Ok(Self {
                inner: Mutex::new(FleetInner {
                    local_worker_id,
                    worker_keys,
                    signing_key,
                    state,
                    enrollments: BTreeMap::new(),
                    advertised_endpoints: Vec::new(),
                }),
            });
        }

        // Genesis: initialize a fresh 1-node fleet with this worker.
        let local_worker_id = WorkerId::new();
        let signing_key = FleetSigningKey::generate()?;
        let fleet_id = signing_key.fleet_id();
        let now = Timestamp::now();

        let defaults = signing_key.sign_entry(
            &fleet_id,
            SIGNING_DOMAIN_DEFAULTS,
            1,
            local_worker_id,
            FleetDefaults::default(),
        )?;
        let worker_record = WorkerRecord {
            worker_id: local_worker_id,
            name: node_name.to_owned(),
            endpoints: Vec::new(),
            signing_pubkey: worker_keys.signing_pubkey(),
            encryption_pubkey: worker_keys.encryption_pubkey(),
            overrides: WorkerConfigOverrides::default(),
            joined_at: now,
            retired_at: None,
        };
        let worker_entry = signing_key.sign_entry(
            &fleet_id,
            SIGNING_DOMAIN_WORKER,
            1,
            local_worker_id,
            worker_record,
        )?;
        let signing_secret_id = SecretId::new();
        let signing_envelope = seal_vault_secret(
            &fleet_id,
            VaultSecretSpec {
                secret_id: signing_secret_id,
                kind: VaultSecretKind::FleetSigningKey,
                label: "Fleet signing key".to_owned(),
                version: 1,
                plaintext: signing_key.pkcs8_bytes(),
                recipients: &[(local_worker_id, worker_keys.encryption_pubkey())],
                updated_at: now,
            },
        )?;
        let vault_entry = signing_key.sign_entry(
            &fleet_id,
            SIGNING_DOMAIN_VAULT,
            1,
            local_worker_id,
            signing_envelope,
        )?;

        let state = FleetState {
            fleet_id,
            schema_version: FLEET_STATE_SCHEMA_VERSION,
            state_clock: 1,
            fleet_signing_pubkey: signing_key.pubkey(),
            defaults,
            workers: BTreeMap::from([(local_worker_id, worker_entry)]),
            devices: BTreeMap::new(),
            vault: BTreeMap::from([(signing_secret_id, vault_entry)]),
        };

        if let Some(db) = persistence {
            db.save_fleet_state(local_worker_id, &state)?;
        }

        Ok(Self {
            inner: Mutex::new(FleetInner {
                local_worker_id,
                worker_keys,
                signing_key: Some(signing_key),
                state,
                enrollments: BTreeMap::new(),
                advertised_endpoints: Vec::new(),
            }),
        })
    }

    fn unwrap_fleet_signing_key(
        state: &FleetState,
        local_worker_id: WorkerId,
        worker_keys: &WorkerKeypair,
    ) -> Result<Option<FleetSigningKey>> {
        let entry = state.vault.values().find(|entry| {
            entry.value.is_active() && entry.value.kind == VaultSecretKind::FleetSigningKey
        });
        let Some(entry) = entry else {
            return Ok(None);
        };
        match open_vault_secret(
            &state.fleet_id,
            &entry.value,
            local_worker_id,
            worker_keys.encryption_seed(),
        ) {
            Ok(pkcs8) => Ok(Some(FleetSigningKey::from_pkcs8(&pkcs8)?)),
            Err(_) => Ok(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FleetInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn active_recipients(state: &FleetState) -> Vec<(WorkerId, [u8; 32])> {
        state
            .active_workers()
            .map(|w| (w.worker_id, w.encryption_pubkey))
            .collect()
    }
}

impl InProcessBackend {
    /// Returns this worker's stable fleet [`WorkerId`].
    pub fn fleet_worker_id(&self) -> WorkerId {
        self.fleet.lock().local_worker_id
    }

    /// Returns this worker's local keypair public keys `(signing, encryption)`.
    pub fn fleet_worker_pubkeys(&self) -> ([u8; 32], [u8; 32]) {
        let guard = self.fleet.lock();
        (
            guard.worker_keys.signing_pubkey(),
            guard.worker_keys.encryption_pubkey(),
        )
    }

    /// Returns a client-safe snapshot of [`FleetState`] (no vault ciphertexts).
    pub fn fleet_state_for_client(&self) -> (WorkerId, FleetState, Vec<VaultSecretSummary>) {
        let guard = self.fleet.lock();
        (
            guard.local_worker_id,
            guard.state.without_vault(),
            guard.state.vault_summaries(),
        )
    }

    /// Returns whether this worker has been tombstoned/retired in its fleet.
    pub fn is_fleet_retired(&self) -> bool {
        let guard = self.fleet.lock();
        guard
            .state
            .workers
            .get(&guard.local_worker_id)
            .is_some_and(|entry| entry.value.retired_at.is_some())
    }

    /// Returns whether any single-use worker/device enrollment code is active.
    pub(crate) fn has_active_fleet_enrollment(&self) -> bool {
        let now = Timestamp::now().as_unix_millis();
        let guard = self.fleet.lock();
        guard
            .enrollments
            .values()
            .any(|rec| rec.consumed_at.is_none() && rec.expires_at.as_unix_millis() > now)
    }

    /// Sets the reachable WebSocket endpoints this worker advertises in
    /// `FleetState.workers`, persisting and replicating if changed.
    pub fn set_fleet_advertised_endpoints(&self, endpoints: Vec<WorkerEndpoint>) -> Result<()> {
        for ep in &endpoints {
            if !crate::util::worker_node_url_is_safe(&ep.url) {
                return Err(LoomError::invalid_request(format!(
                    "unsafe advertised worker endpoint URL: {}",
                    ep.url
                )));
            }
        }
        let changed = {
            let mut guard = self.fleet.lock();
            guard.advertised_endpoints = endpoints.clone();
            let local_id = guard.local_worker_id;
            let Some(current) = guard.state.workers.get(&local_id).cloned() else {
                return Ok(());
            };
            if current.value.endpoints == endpoints || current.value.retired_at.is_some() {
                false
            } else {
                let Some(signing_key) = guard.signing_key.clone() else {
                    return Ok(());
                };
                let mut updated_record = current.value;
                updated_record.endpoints = endpoints;
                let clock = guard.state.next_clock();
                let signed = signing_key.sign_entry(
                    &guard.state.fleet_id,
                    SIGNING_DOMAIN_WORKER,
                    clock,
                    local_id,
                    updated_record,
                )?;
                guard.state.workers.insert(local_id, signed);
                if let Some(db) = &self.persistence {
                    db.save_fleet_state(local_id, &guard.state)?;
                }
                true
            }
        };
        if changed {
            self.after_fleet_state_changed(true);
        }
        Ok(())
    }

    /// Replaces local genesis fleet state after joining an existing fleet via
    /// `loom-server --join <sponsor> --enroll <code>`.
    pub fn adopt_joined_fleet(&self, state: FleetState) -> Result<()> {
        {
            let mut guard = self.fleet.lock();
            let local_id = guard.local_worker_id;
            let signing_key =
                FleetService::unwrap_fleet_signing_key(&state, local_id, &guard.worker_keys)?;
            if signing_key.is_none() {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "joined fleet state did not contain a fleet signing key wrapped for this worker",
                    false,
                ));
            }
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &state)?;
            }
            guard.state = state;
            guard.signing_key = signing_key;
        }
        self.hydrate_fleet_into_runtime()?;
        self.after_fleet_state_changed(false);
        Ok(())
    }

    /// Synchronizes all fleet devices and the fleet peer sync token into `store`.
    pub(crate) fn sync_fleet_auth_into_store(&self, store: &AuthTokenStore) {
        let guard = self.fleet.lock();
        if let Some(signing_key) = &guard.signing_key
            && let Ok(peer_token) = signing_key.derive_peer_token()
        {
            let scope = AuthorizationScope {
                capabilities: Some(CapabilitySet::new([
                    Capability::ReadFleet,
                    Capability::ManageFleet,
                ])),
                ..AuthorizationScope::all()
            };
            let _ = store.upsert_hashed_token(
                "fleet-peer-sync".to_owned(),
                AuthTokenStore::token_digest(&peer_token),
                scope,
                None,
                false,
            );
        }
        for entry in guard.state.devices.values() {
            let device = &entry.value;
            let participant = match &device.role {
                DeviceRole::Operator => None,
                DeviceRole::Participant {
                    participant_id,
                    display_name,
                } => Some(ParticipantIdentity {
                    id: *participant_id,
                    display_name: display_name.clone(),
                }),
            };
            let scope = match &participant {
                Some(identity) => self.person_token_scope(identity),
                None => AuthorizationScope::all(),
            };
            let _ = store.upsert_hashed_token(
                format!("fleet-device:{}", device.device_id),
                device.token_sha256,
                scope,
                participant,
                device.revoked_at.is_some(),
            );
        }
    }

    /// Hydrates inherited `FleetDefaults` and decrypted `FleetVault` secrets
    /// (provider API keys + GitHub repo token) into this worker's runtime.
    pub(crate) fn hydrate_fleet_into_runtime(&self) -> Result<()> {
        let (defaults, overrides, decrypted_secrets) = {
            let guard = self.fleet.lock();
            let local_id = guard.local_worker_id;
            let defaults = guard.state.defaults.value.clone();
            let overrides = guard
                .state
                .workers
                .get(&local_id)
                .map(|e| e.value.overrides.clone())
                .unwrap_or_default();
            let mut decrypted = Vec::new();
            for entry in guard.state.vault.values() {
                if !entry.value.is_active() || entry.value.kind == VaultSecretKind::FleetSigningKey
                {
                    continue;
                }
                if let Ok(plain) = open_vault_secret(
                    &guard.state.fleet_id,
                    &entry.value,
                    local_id,
                    guard.worker_keys.encryption_seed(),
                ) {
                    decrypted.push((entry.value.kind.clone(), plain));
                }
            }
            (defaults, overrides, decrypted)
        };

        // Apply effective retention and workspace config defaults only when
        // FleetDefaults or local overrides have been explicitly configured
        // (or inherited from a joined fleet), leaving untouched standalone
        // 1-node defaults alone.
        let fleet_defaults_configured = {
            let guard = self.fleet.lock();
            guard.state.defaults.clock > 1
                || guard.state.workers.len() > 1
                || guard
                    .state
                    .workers
                    .get(&guard.local_worker_id)
                    .is_some_and(|w| w.value.overrides != WorkerConfigOverrides::default())
        };
        if fleet_defaults_configured {
            let effective_retention = defaults.resolve_retention(&overrides);
            if let Ok(mut retention) = self.archive_retention.lock() {
                *retention = effective_retention;
            }
            let _ = self
                .providers
                .set_github_write_access(defaults.github_writes_enabled);
        }

        // Apply admin logins from FleetDefaults (additive with CLI flags).
        if !defaults.admin_logins.is_empty() {
            let mut cfg = self.identity.config();
            for login in &defaults.admin_logins {
                if !cfg
                    .admins
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(login))
                {
                    cfg.admins.push(login.clone());
                }
            }
            self.set_github_sign_in_config(cfg);
        }

        // Apply shared custom OpenAI-compatible provider entries first.
        for shared in &defaults.provider_configs {
            if shared.kind == "openai_compatible"
                && let Some(base_url) = &shared.base_url
            {
                let models = shared
                    .default_model
                    .clone()
                    .into_iter()
                    .map(ModelId::new)
                    .collect::<Vec<_>>();
                let _ = self.providers.configure_openai_compatible_provider(
                    ProviderId::new(shared.provider_id.clone()),
                    base_url.clone(),
                    models,
                );
            }
        }

        // Hydrate decrypted provider API keys and GitHub repo token.
        for (kind, plain) in decrypted_secrets {
            let Ok(secret) = String::from_utf8(plain) else {
                continue;
            };
            if secret.trim().is_empty() {
                continue;
            }
            match kind {
                VaultSecretKind::ProviderApiKey { provider_id } => {
                    let pid = ProviderId::new(provider_id);
                    if let Err(error) = self.providers.ensure_api_key_provider(&pid, secret) {
                        log::debug!(
                            "[loom-server] could not hydrate fleet API key for '{}': {}",
                            pid.as_str(),
                            error.message
                        );
                    }
                }
                VaultSecretKind::GitHubRepositoryToken => {
                    if let Err(error) = self.providers.configure_github_repository(secret) {
                        log::debug!(
                            "[loom-server] could not hydrate fleet GitHub repo token: {}",
                            error.message
                        );
                    }
                }
                VaultSecretKind::FleetSigningKey | VaultSecretKind::Custom { .. } => {}
            }
        }

        // Apply effective workspace config defaults to existing workspaces when
        // fleet defaults or overrides are active.
        if fleet_defaults_configured && let Ok(mut configs) = self.workspace_configs() {
            for config in configs.values_mut() {
                let resolved = defaults.resolve_workspace_config(
                    &overrides,
                    config.cpu_pulse_threshold_percent,
                    config.revision,
                );
                *config = resolved;
            }
        }

        Ok(())
    }

    /// Seals a provider API key into `FleetVault` for all active workers so
    /// peers and newly joined workers inherit it automatically.
    pub(crate) fn seal_fleet_provider_api_key(
        &self,
        provider_id: &ProviderId,
        api_key: &str,
    ) -> Result<()> {
        let kind = VaultSecretKind::ProviderApiKey {
            provider_id: provider_id.as_str().to_owned(),
        };
        let label = format!("Provider API key ({})", provider_id.as_str());
        self.upsert_fleet_vault_secret(kind, label, api_key.as_bytes())
    }

    /// Tombstones a removed provider API key in `FleetVault`.
    pub(crate) fn delete_fleet_provider_api_key(&self, provider_id: &ProviderId) -> Result<()> {
        let kind = VaultSecretKind::ProviderApiKey {
            provider_id: provider_id.as_str().to_owned(),
        };
        self.delete_fleet_vault_secret(&kind)
    }

    /// Seals the worker-wide GitHub repository token into `FleetVault`.
    pub(crate) fn seal_fleet_github_repository_token(&self, token: &str) -> Result<()> {
        self.upsert_fleet_vault_secret(
            VaultSecretKind::GitHubRepositoryToken,
            "GitHub repository access".to_owned(),
            token.as_bytes(),
        )
    }

    /// Updates `FleetDefaults.github_writes_enabled` and replicates it.
    pub(crate) fn update_fleet_github_write_access(&self, enabled: bool) -> Result<()> {
        let mut defaults = self.fleet.lock().state.defaults.value.clone();
        if defaults.github_writes_enabled == enabled {
            return Ok(());
        }
        defaults.github_writes_enabled = enabled;
        self.update_fleet_defaults(defaults)?;
        Ok(())
    }

    fn upsert_fleet_vault_secret(
        &self,
        kind: VaultSecretKind,
        label: String,
        plaintext: &[u8],
    ) -> Result<()> {
        {
            let mut guard = self.fleet.lock();
            let Some(signing_key) = guard.signing_key.clone() else {
                return Ok(());
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let recipients = FleetService::active_recipients(&guard.state);
            let existing = guard
                .state
                .vault
                .values()
                .find(|entry| entry.value.kind == kind && entry.value.is_active())
                .map(|entry| (entry.value.secret_id, entry.value.version));
            let (secret_id, version) = match existing {
                Some((id, v)) => (id, v.saturating_add(1)),
                None => (SecretId::new(), 1),
            };
            let envelope = seal_vault_secret(
                &fleet_id,
                VaultSecretSpec {
                    secret_id,
                    kind,
                    label,
                    version,
                    plaintext,
                    recipients: &recipients,
                    updated_at: Timestamp::now(),
                },
            )?;
            let clock = guard.state.next_clock();
            let signed = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_VAULT,
                clock,
                local_id,
                envelope,
            )?;
            guard.state.vault.insert(secret_id, signed);
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
        }
        self.after_fleet_state_changed(true);
        Ok(())
    }

    fn delete_fleet_vault_secret(&self, kind: &VaultSecretKind) -> Result<()> {
        let changed = {
            let mut guard = self.fleet.lock();
            let Some(signing_key) = guard.signing_key.clone() else {
                return Ok(());
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let target = guard
                .state
                .vault
                .values()
                .find(|entry| entry.value.kind == *kind && entry.value.is_active())
                .cloned();
            let Some(mut entry) = target else {
                return Ok(());
            };
            entry.value.version = entry.value.version.saturating_add(1);
            entry.value.ciphertext.clear();
            entry.value.recipients.clear();
            entry.value.deleted_at = Some(Timestamp::now());
            entry.value.updated_at = Timestamp::now();
            let secret_id = entry.value.secret_id;
            let clock = guard.state.next_clock();
            let signed = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_VAULT,
                clock,
                local_id,
                entry.value,
            )?;
            guard.state.vault.insert(secret_id, signed);
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            true
        };
        if changed {
            self.after_fleet_state_changed(true);
        }
        Ok(())
    }

    /// Mints a single-use worker enrollment code.
    pub(crate) fn create_worker_enrollment(
        &self,
        ttl_secs: u32,
        label: Option<String>,
    ) -> Result<(String, Timestamp, Vec<String>)> {
        let ttl = ttl_secs.clamp(MIN_ENROLLMENT_TTL_SECS, MAX_ENROLLMENT_TTL_SECS);
        let code = generate_prefixed_secret(WORKER_ENROLL_PREFIX)?;
        let now = Timestamp::now();
        let expires_at =
            Timestamp::from_unix_millis(now.as_unix_millis().saturating_add(u64::from(ttl) * 1000));
        let record = FleetEnrollmentRecord {
            code_sha256: sha256(code.as_bytes()),
            kind: FleetEnrollmentKind::Worker,
            label,
            role: DeviceRole::Operator,
            created_at: now,
            expires_at,
            consumed_at: None,
        };
        let sponsor_urls = {
            let mut guard = self.fleet.lock();
            if let Some(db) = &self.persistence {
                db.save_fleet_enrollment(&record)?;
            }
            guard.enrollments.insert(record.code_sha256, record);
            Self::collect_seed_urls(&guard)
        };
        Ok((code, expires_at, sponsor_urls))
    }

    /// Consumes a single-use `loom_join_` code, adds the joining worker to
    /// `FleetState`, wraps every active `FleetVault` DEK for it, and returns
    /// the full `FleetState` (including `FleetVault`).
    pub(crate) fn handle_join_fleet(
        &self,
        enroll_code: &str,
        worker_id: WorkerId,
        name: String,
        endpoints: Vec<WorkerEndpoint>,
        signing_pubkey: [u8; 32],
        encryption_pubkey: [u8; 32],
    ) -> Result<FleetState> {
        if !enroll_code.starts_with(WORKER_ENROLL_PREFIX) {
            return Err(LoomError::new(
                ErrorCode::AuthenticationFailed,
                "invalid worker enrollment code; generate a fresh join command and try again",
                false,
            ));
        }
        let code_hash = sha256(enroll_code.as_bytes());
        let now = Timestamp::now();

        let state = {
            let mut guard = self.fleet.lock();
            let record = self.consume_enrollment_locked(&mut guard, &code_hash, now)?;
            let Some(record) = record else {
                return Err(LoomError::new(
                    ErrorCode::AuthenticationFailed,
                    "worker enrollment code is expired or already used; generate a new join command",
                    false,
                ));
            };
            if record.kind != FleetEnrollmentKind::Worker {
                return Err(LoomError::new(
                    ErrorCode::AuthenticationFailed,
                    "enrollment code is not a worker join code",
                    false,
                ));
            }
            if guard
                .state
                .workers
                .get(&worker_id)
                .is_some_and(|w| w.value.retired_at.is_some())
            {
                return Err(LoomError::conflict(
                    "this worker id was previously retired and cannot rejoin",
                ));
            }
            let Some(signing_key) = guard.signing_key.clone() else {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "this worker cannot sponsor joins without the fleet signing key",
                    false,
                ));
            };
            let sponsor_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();

            let worker_name = record
                .label
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| {
                    let trimmed = name.trim();
                    if trimmed.is_empty() {
                        format!("worker-{}", &worker_id.to_string()[..8])
                    } else {
                        trimmed.to_owned()
                    }
                });
            for ep in &endpoints {
                if !crate::util::worker_node_url_is_safe(&ep.url) {
                    return Err(LoomError::invalid_request(format!(
                        "unsafe worker endpoint URL: {}",
                        ep.url
                    )));
                }
            }
            let worker_record = WorkerRecord {
                worker_id,
                name: worker_name,
                endpoints,
                signing_pubkey,
                encryption_pubkey,
                overrides: WorkerConfigOverrides::default(),
                joined_at: now,
                retired_at: None,
            };
            let clock = guard.state.next_clock();
            let signed_worker = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_WORKER,
                clock,
                sponsor_id,
                worker_record,
            )?;
            guard.state.workers.insert(worker_id, signed_worker);

            // Wrap every active vault secret's DEK for the newly joining worker.
            let secret_ids: Vec<SecretId> = guard.state.vault.keys().copied().collect();
            for secret_id in secret_ids {
                let Some(entry) = guard.state.vault.get(&secret_id).cloned() else {
                    continue;
                };
                if !entry.value.is_active() {
                    continue;
                }
                let updated_env = add_recipient_to_vault_secret(
                    &fleet_id,
                    &entry.value,
                    sponsor_id,
                    guard.worker_keys.encryption_seed(),
                    worker_id,
                    &encryption_pubkey,
                )?;
                let vclock = guard.state.next_clock();
                let signed_env = signing_key.sign_entry(
                    &fleet_id,
                    SIGNING_DOMAIN_VAULT,
                    vclock,
                    sponsor_id,
                    updated_env,
                )?;
                guard.state.vault.insert(secret_id, signed_env);
            }

            if let Some(db) = &self.persistence {
                db.save_fleet_state(sponsor_id, &guard.state)?;
            }
            guard.state.clone()
        };

        self.after_fleet_state_changed(true);
        Ok(state)
    }

    /// Retires `worker_id`, re-keys all active vault secrets without it, and
    /// returns the updated client-safe state plus external secret labels.
    pub(crate) fn retire_worker(&self, worker_id: WorkerId) -> Result<(FleetState, Vec<String>)> {
        let (client_state, labels) = {
            let mut guard = self.fleet.lock();
            let Some(current) = guard.state.workers.get(&worker_id).cloned() else {
                return Err(LoomError::not_found("worker", worker_id.to_string()));
            };
            let Some(signing_key) = guard.signing_key.clone() else {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "worker cannot retire peers without fleet signing key",
                    false,
                ));
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let now = Timestamp::now();

            let mut retired_record = current.value;
            retired_record.retired_at = Some(now);
            let clock = guard.state.next_clock();
            let signed_worker = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_WORKER,
                clock,
                local_id,
                retired_record,
            )?;
            guard.state.workers.insert(worker_id, signed_worker);

            // Re-key all active vault secrets to remaining active workers only.
            let remaining_recipients = FleetService::active_recipients(&guard.state);
            let mut shared_labels = Vec::new();
            let secret_ids: Vec<SecretId> = guard.state.vault.keys().copied().collect();
            for secret_id in secret_ids {
                let Some(entry) = guard.state.vault.get(&secret_id).cloned() else {
                    continue;
                };
                if !entry.value.is_active() {
                    continue;
                }
                if entry.value.kind != VaultSecretKind::FleetSigningKey {
                    shared_labels.push(entry.value.label.clone());
                }
                if let Ok(plain) = open_vault_secret(
                    &fleet_id,
                    &entry.value,
                    local_id,
                    guard.worker_keys.encryption_seed(),
                ) {
                    let rekeyed = seal_vault_secret(
                        &fleet_id,
                        VaultSecretSpec {
                            secret_id,
                            kind: entry.value.kind.clone(),
                            label: entry.value.label.clone(),
                            version: entry.value.version.saturating_add(1),
                            plaintext: &plain,
                            recipients: &remaining_recipients,
                            updated_at: now,
                        },
                    )?;
                    let vclock = guard.state.next_clock();
                    let signed_env = signing_key.sign_entry(
                        &fleet_id,
                        SIGNING_DOMAIN_VAULT,
                        vclock,
                        local_id,
                        rekeyed,
                    )?;
                    guard.state.vault.insert(secret_id, signed_env);
                }
            }

            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            (guard.state.without_vault(), shared_labels)
        };

        self.after_fleet_state_changed(true);
        Ok((client_state, labels))
    }

    /// Mints a single-use device pairing code (`loom_pair_...`).
    pub(crate) fn create_device_enrollment(
        &self,
        ttl_secs: u32,
        role: DeviceRole,
    ) -> Result<(String, Timestamp, Vec<String>)> {
        let ttl = ttl_secs.clamp(MIN_ENROLLMENT_TTL_SECS, MAX_ENROLLMENT_TTL_SECS);
        let code = generate_prefixed_secret(DEVICE_ENROLL_PREFIX)?;
        let now = Timestamp::now();
        let expires_at =
            Timestamp::from_unix_millis(now.as_unix_millis().saturating_add(u64::from(ttl) * 1000));
        let record = FleetEnrollmentRecord {
            code_sha256: sha256(code.as_bytes()),
            kind: FleetEnrollmentKind::Device,
            label: None,
            role,
            created_at: now,
            expires_at,
            consumed_at: None,
        };
        let seed_urls = {
            let mut guard = self.fleet.lock();
            if let Some(db) = &self.persistence {
                db.save_fleet_enrollment(&record)?;
            }
            guard.enrollments.insert(record.code_sha256, record);
            Self::collect_seed_urls(&guard)
        };
        Ok((code, expires_at, seed_urls))
    }

    /// Consumes a single-use `loom_pair_` code and issues a fleet-wide device
    /// bearer token (`loom_dev_...`).
    pub(crate) fn redeem_device_enrollment(
        &self,
        enroll_code: &str,
        device_name: String,
    ) -> Result<(FleetId, DeviceId, String, FleetState)> {
        if !enroll_code.starts_with(DEVICE_ENROLL_PREFIX) {
            return Err(LoomError::new(
                ErrorCode::AuthenticationFailed,
                "invalid pairing code; pair again from an enrolled client",
                false,
            ));
        }
        let code_hash = sha256(enroll_code.as_bytes());
        let now = Timestamp::now();
        let device_id = DeviceId::new();
        let device_token = generate_prefixed_secret(DEVICE_TOKEN_PREFIX)?;
        let token_sha256 = AuthTokenStore::token_digest(&device_token);

        let (fleet_id, client_state) = {
            let mut guard = self.fleet.lock();
            let record = self.consume_enrollment_locked(&mut guard, &code_hash, now)?;
            let Some(record) = record else {
                return Err(LoomError::new(
                    ErrorCode::AuthenticationFailed,
                    "pairing code has expired or was already used; pair again",
                    false,
                ));
            };
            if record.kind != FleetEnrollmentKind::Device {
                return Err(LoomError::new(
                    ErrorCode::AuthenticationFailed,
                    "enrollment code is not a client pairing code",
                    false,
                ));
            }
            let Some(signing_key) = guard.signing_key.clone() else {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "this worker cannot enroll devices without the fleet signing key",
                    false,
                ));
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let clean_name = {
                let trimmed = device_name.trim();
                if trimmed.is_empty() {
                    format!("device-{}", &device_id.to_string()[..8])
                } else {
                    trimmed.chars().take(64).collect()
                }
            };
            let device_record = DeviceRecord {
                device_id,
                name: clean_name,
                token_sha256,
                role: record.role,
                created_at: now,
                last_seen: Some(now),
                revoked_at: None,
            };
            let clock = guard.state.next_clock();
            let signed_device = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_DEVICE,
                clock,
                local_id,
                device_record,
            )?;
            guard.state.devices.insert(device_id, signed_device);
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            (fleet_id, guard.state.without_vault())
        };

        self.after_fleet_state_changed(true);
        Ok((fleet_id, device_id, device_token, client_state))
    }

    pub(crate) fn list_fleet_devices(&self) -> Vec<DeviceRecord> {
        let guard = self.fleet.lock();
        guard
            .state
            .devices
            .values()
            .map(|entry| entry.value.clone())
            .collect()
    }

    pub(crate) fn revoke_fleet_device(&self, device_id: DeviceId) -> Result<u64> {
        let clock = {
            let mut guard = self.fleet.lock();
            let Some(current) = guard.state.devices.get(&device_id).cloned() else {
                return Err(LoomError::not_found("device", device_id.to_string()));
            };
            let Some(signing_key) = guard.signing_key.clone() else {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "worker cannot revoke devices without fleet signing key",
                    false,
                ));
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let mut revoked = current.value;
            if revoked.revoked_at.is_none() {
                revoked.revoked_at = Some(Timestamp::now());
            }
            let clock = guard.state.next_clock();
            let signed = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_DEVICE,
                clock,
                local_id,
                revoked,
            )?;
            guard.state.devices.insert(device_id, signed);
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            clock
        };
        self.after_fleet_state_changed(true);
        Ok(clock)
    }

    pub(crate) fn update_fleet_defaults(&self, defaults: FleetDefaults) -> Result<FleetState> {
        if !(loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY
            ..=loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY)
            .contains(&defaults.project_agent_concurrency)
            || !(loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS
                ..=loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS)
                .contains(&defaults.run_admission_timeout_secs)
        {
            return Err(LoomError::invalid_request(
                "fleet defaults concurrency or admission timeout is out of range",
            ));
        }
        let client_state = {
            let mut guard = self.fleet.lock();
            let Some(signing_key) = guard.signing_key.clone() else {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "worker cannot update fleet defaults without fleet signing key",
                    false,
                ));
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let clock = guard.state.next_clock();
            let signed = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_DEFAULTS,
                clock,
                local_id,
                defaults,
            )?;
            guard.state.defaults = signed;
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            guard.state.without_vault()
        };
        self.hydrate_fleet_into_runtime()?;
        self.after_fleet_state_changed(true);
        Ok(client_state)
    }

    pub(crate) fn set_worker_overrides(
        &self,
        worker_id: WorkerId,
        overrides: WorkerConfigOverrides,
    ) -> Result<FleetState> {
        if let Some(c) = overrides.project_agent_concurrency
            && !(loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY
                ..=loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY)
                .contains(&c)
        {
            return Err(LoomError::invalid_request(
                "worker override concurrency is out of range",
            ));
        }
        if let Some(t) = overrides.run_admission_timeout_secs
            && !(loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS
                ..=loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS)
                .contains(&t)
        {
            return Err(LoomError::invalid_request(
                "worker override admission timeout is out of range",
            ));
        }
        let client_state = {
            let mut guard = self.fleet.lock();
            let Some(current) = guard.state.workers.get(&worker_id).cloned() else {
                return Err(LoomError::not_found("worker", worker_id.to_string()));
            };
            let Some(signing_key) = guard.signing_key.clone() else {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "worker cannot update overrides without fleet signing key",
                    false,
                ));
            };
            let local_id = guard.local_worker_id;
            let fleet_id = guard.state.fleet_id.clone();
            let mut updated = current.value;
            updated.overrides = overrides;
            let clock = guard.state.next_clock();
            let signed = signing_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_WORKER,
                clock,
                local_id,
                updated,
            )?;
            guard.state.workers.insert(worker_id, signed);
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            guard.state.without_vault()
        };
        self.hydrate_fleet_into_runtime()?;
        self.after_fleet_state_changed(true);
        Ok(client_state)
    }

    /// Merges an incoming signed [`FleetState`] (from a peer worker or client
    /// gossip) after verifying every signature against `fleet_signing_pubkey`.
    pub(crate) fn sync_fleet_state(
        &self,
        incoming: FleetState,
        include_vault_in_reply: bool,
    ) -> Result<(WorkerId, FleetState, Vec<VaultSecretSummary>)> {
        let (changed, reply) = {
            let mut guard = self.fleet.lock();
            let changed = guard.state.merge(incoming, verify_ed25519)?;
            if changed {
                let local_id = guard.local_worker_id;
                if guard.signing_key.is_none() {
                    guard.signing_key = FleetService::unwrap_fleet_signing_key(
                        &guard.state,
                        local_id,
                        &guard.worker_keys,
                    )?;
                }
                if let Some(db) = &self.persistence {
                    db.save_fleet_state(local_id, &guard.state)?;
                }
            }
            let state_out = if include_vault_in_reply {
                guard.state.clone()
            } else {
                guard.state.without_vault()
            };
            (
                changed,
                (
                    guard.local_worker_id,
                    state_out,
                    guard.state.vault_summaries(),
                ),
            )
        };
        if changed {
            let _ = self.hydrate_fleet_into_runtime();
            self.after_fleet_state_changed(false);
        }
        Ok(reply)
    }

    /// Rotates the fleet signing key, re-seals all active vault secrets for
    /// active workers, and re-signs all fleet entries.
    pub(crate) fn rotate_fleet_keys(&self) -> Result<FleetState> {
        let client_state = {
            let mut guard = self.fleet.lock();
            let local_id = guard.local_worker_id;
            let new_key = FleetSigningKey::generate()?;
            let fleet_id = guard.state.fleet_id.clone();
            let now = Timestamp::now();
            let recipients = FleetService::active_recipients(&guard.state);

            guard.state.fleet_signing_pubkey = new_key.pubkey();
            let next_clock = guard.state.next_clock();

            let defaults_val = guard.state.defaults.value.clone();
            guard.state.defaults = new_key.sign_entry(
                &fleet_id,
                SIGNING_DOMAIN_DEFAULTS,
                next_clock,
                local_id,
                defaults_val,
            )?;

            let workers_old = guard.state.workers.clone();
            for (wid, entry) in workers_old {
                let c = guard.state.next_clock();
                let signed = new_key.sign_entry(
                    &fleet_id,
                    SIGNING_DOMAIN_WORKER,
                    c,
                    local_id,
                    entry.value,
                )?;
                guard.state.workers.insert(wid, signed);
            }

            let devices_old = guard.state.devices.clone();
            for (did, entry) in devices_old {
                let c = guard.state.next_clock();
                let signed = new_key.sign_entry(
                    &fleet_id,
                    SIGNING_DOMAIN_DEVICE,
                    c,
                    local_id,
                    entry.value,
                )?;
                guard.state.devices.insert(did, signed);
            }

            // Re-seal FleetSigningKey and re-sign all vault entries.
            let vault_old = guard.state.vault.clone();
            for (sid, entry) in vault_old {
                let mut env = entry.value;
                if env.kind == VaultSecretKind::FleetSigningKey && env.is_active() {
                    env = seal_vault_secret(
                        &fleet_id,
                        VaultSecretSpec {
                            secret_id: sid,
                            kind: VaultSecretKind::FleetSigningKey,
                            label: env.label,
                            version: env.version.saturating_add(1),
                            plaintext: new_key.pkcs8_bytes(),
                            recipients: &recipients,
                            updated_at: now,
                        },
                    )?;
                }
                let c = guard.state.next_clock();
                let signed =
                    new_key.sign_entry(&fleet_id, SIGNING_DOMAIN_VAULT, c, local_id, env)?;
                guard.state.vault.insert(sid, signed);
            }

            guard.signing_key = Some(new_key);
            if let Some(db) = &self.persistence {
                db.save_fleet_state(local_id, &guard.state)?;
            }
            guard.state.without_vault()
        };
        self.after_fleet_state_changed(true);
        Ok(client_state)
    }

    fn consume_enrollment_locked(
        &self,
        guard: &mut FleetInner,
        code_hash: &[u8; 32],
        now: Timestamp,
    ) -> Result<Option<FleetEnrollmentRecord>> {
        if let Some(db) = &self.persistence {
            let consumed = db.consume_fleet_enrollment(code_hash, now)?;
            if consumed.is_some() {
                guard.enrollments.remove(code_hash);
            }
            return Ok(consumed);
        }
        let Some(rec) = guard.enrollments.get_mut(code_hash) else {
            return Ok(None);
        };
        if rec.consumed_at.is_some() || rec.expires_at.as_unix_millis() <= now.as_unix_millis() {
            return Ok(None);
        }
        rec.consumed_at = Some(now);
        Ok(Some(rec.clone()))
    }

    fn collect_seed_urls(guard: &FleetInner) -> Vec<String> {
        let mut urls = Vec::new();
        for ep in &guard.advertised_endpoints {
            if ep.loopback_host.is_none() && !urls.contains(&ep.url) {
                urls.push(ep.url.clone());
            }
        }
        for worker in guard.state.active_workers() {
            for ep in &worker.endpoints {
                if ep.loopback_host.is_none() && !urls.contains(&ep.url) {
                    urls.push(ep.url.clone());
                }
            }
        }
        if urls.is_empty() {
            for ep in &guard.advertised_endpoints {
                if !urls.contains(&ep.url) {
                    urls.push(ep.url.clone());
                }
            }
        }
        urls
    }

    fn after_fleet_state_changed(&self, push_to_peers: bool) {
        if let Some(store) = self.person_token_store() {
            self.sync_fleet_auth_into_store(&store);
        }
        let state_clock = self.fleet.lock().state.state_clock;
        if let Ok(workspaces) = self.workspace_records()
            && let Ok(mut journal) = self.journal()
        {
            for workspace in workspaces.list() {
                journal.append_workspace(
                    workspace.id,
                    WorkspaceEvent::FleetStateUpdated { state_clock },
                );
            }
        }
        if push_to_peers {
            self.spawn_peer_fleet_push();
        }
    }

    /// Asynchronously pushes the full signed `FleetState` (including encrypted
    /// `FleetVault`) to all active peer workers over WebSocket.
    fn spawn_peer_fleet_push(&self) {
        let (peer_urls, peer_token, state) = {
            let guard = self.fleet.lock();
            let local_id = guard.local_worker_id;
            let Some(signing_key) = &guard.signing_key else {
                return;
            };
            let Ok(token) = signing_key.derive_peer_token() else {
                return;
            };
            let urls = guard
                .state
                .active_workers()
                .filter(|w| w.worker_id != local_id)
                .filter_map(|w| w.preferred_url(None).map(str::to_owned))
                .collect::<Vec<_>>();
            if urls.is_empty() {
                return;
            }
            (urls, token, guard.state.clone())
        };

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = self
            .self_reference
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        handle.spawn(async move {
            for url in peer_urls {
                match push_fleet_state_to_url(&url, &peer_token, &state).await {
                    Ok(remote_state) => {
                        if let Some(backend) = weak.upgrade() {
                            let _ = backend.sync_fleet_state(remote_state, false);
                        }
                    }
                    Err(error) => {
                        log::debug!(
                            "[loom-server] peer fleet sync to '{url}' skipped: {}",
                            error.message
                        );
                    }
                }
            }
        });
    }
}

/// Connects to a peer worker over WebSocket using `peer_token`, negotiates
/// protocol 13.0, and executes `FleetRequest::SyncFleetState`.
async fn push_fleet_state_to_url(
    url: &str,
    peer_token: &str,
    state: &FleetState,
) -> Result<FleetState> {
    let mut client = crate::WebSocketTransport::new(url, peer_token)
        .connect()
        .await?;
    let neg = client
        .request(RequestEnvelope::new(ClientRequest::Control(
            ControlRequest::Negotiate {
                client_version: CURRENT_PROTOCOL_VERSION,
                capabilities: CapabilitySet::new([Capability::ReadFleet, Capability::ManageFleet]),
            },
        )))
        .await?;
    neg.result?;
    let response = client
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::SyncFleetState {
                state: Box::new(state.clone()),
            },
        )))
        .await?;
    match response.result? {
        ServerResponse::Fleet(FleetResponse::FleetState { state, .. }) => Ok(*state),
        other => Err(LoomError::new(
            ErrorCode::Internal,
            format!("unexpected peer sync response: {other:?}"),
            true,
        )),
    }
}

/// Parameters for [`join_remote_fleet`].
pub struct RemoteFleetJoin<'a> {
    pub sponsor_url: &'a str,
    pub enroll_code: &'a str,
    pub worker_id: WorkerId,
    pub name: String,
    pub endpoints: Vec<WorkerEndpoint>,
    pub signing_pubkey: [u8; 32],
    pub encryption_pubkey: [u8; 32],
    pub allow_insecure_remote: bool,
}

/// Executes a pre-auth `FleetRequest::JoinFleet` against `sponsor_url` and
/// returns the signed `FleetState` (with `FleetVault` wrapped for this worker).
pub async fn join_remote_fleet(join: RemoteFleetJoin<'_>) -> Result<FleetState> {
    let RemoteFleetJoin {
        sponsor_url,
        enroll_code,
        worker_id,
        name,
        endpoints,
        signing_pubkey,
        encryption_pubkey,
        allow_insecure_remote,
    } = join;
    let mut client = crate::WebSocketTransport::new(sponsor_url, "")
        .with_insecure_remote_allowed(allow_insecure_remote)
        .connect()
        .await?;
    let neg = client
        .request(RequestEnvelope::new(ClientRequest::Control(
            ControlRequest::Negotiate {
                client_version: CURRENT_PROTOCOL_VERSION,
                capabilities: CapabilitySet::new([Capability::ReadFleet, Capability::ManageFleet]),
            },
        )))
        .await?;
    neg.result?;
    let response = client
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::JoinFleet {
                enroll_code: enroll_code.to_owned(),
                worker_id,
                name,
                endpoints,
                signing_pubkey,
                encryption_pubkey,
            },
        )))
        .await?;
    match response.result? {
        ServerResponse::Fleet(FleetResponse::JoinedFleet { state }) => Ok(*state),
        other => Err(LoomError::new(
            ErrorCode::Internal,
            format!("unexpected JoinFleet response: {other:?}"),
            false,
        )),
    }
}
