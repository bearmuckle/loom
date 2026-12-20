//! Distributed Fleet Mesh domain model, CRDT merge, and pairing links.
//!
//! This module is pure data + deterministic merge logic so it compiles on both
//! native targets and `wasm32-unknown-unknown`. Cryptographic signing,
//! verification, and multi-recipient `FleetVault` sealing live in native
//! worker code (`loom-server`), reusing `aws-lc-rs`.

use std::{collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::{
    ArchiveRetentionPolicy, DEFAULT_RUN_ADMISSION_TIMEOUT_SECS, DeviceId, ErrorCode, JevSettings,
    LoomError, ParticipantId, Result, SecretId, Timestamp, WorkerId, WorkspaceConfig,
};

/// Current schema version for serialized [`FleetState`] payloads.
pub const FLEET_STATE_SCHEMA_VERSION: u32 = 1;

/// Prefix for single-use worker join enrollment codes.
pub const WORKER_ENROLL_PREFIX: &str = "loom_join_";

/// Prefix for single-use client device pairing enrollment codes.
pub const DEVICE_ENROLL_PREFIX: &str = "loom_pair_";

/// Prefix for permanent per-device bearer credentials.
pub const DEVICE_TOKEN_PREFIX: &str = "loom_dev_";

/// Domain tags for canonical `SignedEntry` payloads.
pub const SIGNING_DOMAIN_DEFAULTS: &str = "fleet-defaults";
pub const SIGNING_DOMAIN_WORKER: &str = "fleet-worker";
pub const SIGNING_DOMAIN_DEVICE: &str = "fleet-device";
pub const SIGNING_DOMAIN_VAULT: &str = "fleet-vault";

/// Globally unique identifier for a Loom fleet (64 lowercase hex characters:
/// SHA-256 of the fleet's genesis signing public key).
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct FleetId(String);

impl FleetId {
    pub fn from_sha256_bytes(bytes: [u8; 32]) -> Self {
        let mut hex = String::with_capacity(64);
        for byte in bytes {
            use fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Self(hex)
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(LoomError::invalid_request(
                "fleet_id must be a 64-character hexadecimal SHA-256 fingerprint",
            ));
        }
        Ok(Self(trimmed))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FleetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for FleetId {
    type Err = LoomError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

/// Reachable WebSocket endpoint advertised by a worker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerEndpoint {
    pub url: String,
    /// When set, this endpoint is loopback-only and should only be preferred
    /// by a client running on the matching hostname.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loopback_host: Option<String>,
}

/// Optional per-worker overrides applied on top of [`FleetDefaults`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerConfigOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_retention: Option<ArchiveRetentionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_agent_concurrency: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_archive_completed_agents: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_admission_timeout_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_title_projects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev: Option<JevSettings>,
}

/// Non-secret provider configuration shared across every worker in a fleet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SharedProviderConfig {
    pub provider_id: String,
    pub kind: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_id: Option<SecretId>,
}

/// Fleet-wide default configuration inherited by every worker unless overridden.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FleetDefaults {
    #[serde(default)]
    pub archive_retention: ArchiveRetentionPolicy,
    #[serde(default = "default_project_agent_concurrency")]
    pub project_agent_concurrency: u8,
    #[serde(default = "default_auto_archive_completed_agents")]
    pub auto_archive_completed_agents: bool,
    #[serde(default = "default_run_admission_timeout_secs")]
    pub run_admission_timeout_secs: u32,
    #[serde(default = "default_auto_title_projects")]
    pub auto_title_projects: bool,
    #[serde(default)]
    pub jev: JevSettings,
    #[serde(default)]
    pub admin_logins: Vec<String>,
    #[serde(default)]
    pub provider_configs: Vec<SharedProviderConfig>,
    #[serde(default)]
    pub github_writes_enabled: bool,
}

const fn default_project_agent_concurrency() -> u8 {
    4
}

const fn default_auto_archive_completed_agents() -> bool {
    true
}

const fn default_run_admission_timeout_secs() -> u32 {
    DEFAULT_RUN_ADMISSION_TIMEOUT_SECS
}

const fn default_auto_title_projects() -> bool {
    true
}

impl Default for FleetDefaults {
    fn default() -> Self {
        Self {
            archive_retention: ArchiveRetentionPolicy::default(),
            project_agent_concurrency: default_project_agent_concurrency(),
            auto_archive_completed_agents: default_auto_archive_completed_agents(),
            run_admission_timeout_secs: default_run_admission_timeout_secs(),
            auto_title_projects: default_auto_title_projects(),
            jev: JevSettings::default(),
            admin_logins: Vec::new(),
            provider_configs: Vec::new(),
            github_writes_enabled: false,
        }
    }
}

impl FleetDefaults {
    /// Resolves effective [`WorkspaceConfig`] for a worker given its overrides.
    pub fn resolve_workspace_config(
        &self,
        overrides: &WorkerConfigOverrides,
        cpu_pulse_threshold_percent: u8,
        revision: u64,
    ) -> WorkspaceConfig {
        WorkspaceConfig {
            revision,
            cpu_pulse_threshold_percent,
            project_agent_concurrency: overrides
                .project_agent_concurrency
                .unwrap_or(self.project_agent_concurrency),
            auto_archive_completed_agents: overrides
                .auto_archive_completed_agents
                .unwrap_or(self.auto_archive_completed_agents),
            run_admission_timeout_secs: overrides
                .run_admission_timeout_secs
                .unwrap_or(self.run_admission_timeout_secs),
            auto_title_projects: overrides
                .auto_title_projects
                .unwrap_or(self.auto_title_projects),
            jev: overrides.jev.unwrap_or(self.jev),
        }
    }

    /// Resolves effective [`ArchiveRetentionPolicy`] for a worker given its overrides.
    pub fn resolve_retention(&self, overrides: &WorkerConfigOverrides) -> ArchiveRetentionPolicy {
        overrides
            .archive_retention
            .unwrap_or(self.archive_retention)
    }
}

/// Replicated metadata for one worker in a fleet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerRecord {
    pub worker_id: WorkerId,
    pub name: String,
    #[serde(default)]
    pub endpoints: Vec<WorkerEndpoint>,
    pub signing_pubkey: [u8; 32],
    pub encryption_pubkey: [u8; 32],
    #[serde(default)]
    pub overrides: WorkerConfigOverrides,
    pub joined_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_at: Option<Timestamp>,
}

impl WorkerRecord {
    pub fn is_active(&self) -> bool {
        self.retired_at.is_none()
    }

    /// Best reachable URL for a client running on `local_host` (if known).
    pub fn preferred_url(&self, local_host: Option<&str>) -> Option<&str> {
        if let Some(host) = local_host
            && let Some(ep) = self.endpoints.iter().find(|ep| {
                ep.loopback_host
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(host))
            })
        {
            return Some(ep.url.as_str());
        }
        self.endpoints
            .iter()
            .find(|ep| ep.loopback_host.is_none())
            .or_else(|| self.endpoints.first())
            .map(|ep| ep.url.as_str())
    }
}

/// Role granted to an enrolled client device across the fleet.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DeviceRole {
    #[default]
    Operator,
    Participant {
        participant_id: ParticipantId,
        display_name: String,
    },
}

/// Replicated record for an enrolled client device (desktop, phone, browser, CLI).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeviceRecord {
    pub device_id: DeviceId,
    pub name: String,
    pub token_sha256: [u8; 32],
    #[serde(default)]
    pub role: DeviceRole,
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<Timestamp>,
}

impl DeviceRecord {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// Classification of a secret stored in [`FleetState::vault`].
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum VaultSecretKind {
    FleetSigningKey,
    ProviderApiKey { provider_id: String },
    GitHubRepositoryToken,
    Custom { name: String },
}

/// Data encryption key wrapped for one recipient worker's X25519 public key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WrappedKey {
    pub worker_id: WorkerId,
    pub ephemeral_pubkey: [u8; 32],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

/// Multi-recipient encrypted secret replicated across workers.
///
/// Clients never receive [`VaultSecretEnvelope`] ciphertexts; only workers
/// holding a matching X25519 private key can unwrap a DEK and decrypt it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VaultSecretEnvelope {
    pub secret_id: SecretId,
    pub kind: VaultSecretKind,
    pub label: String,
    pub version: u64,
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
    pub recipients: Vec<WrappedKey>,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<Timestamp>,
}

impl VaultSecretEnvelope {
    pub fn is_active(&self) -> bool {
        self.deleted_at.is_none()
    }

    pub fn summary(&self) -> VaultSecretSummary {
        VaultSecretSummary {
            secret_id: self.secret_id,
            kind: self.kind.clone(),
            label: self.label.clone(),
            version: self.version,
            updated_at: self.updated_at,
            deleted: self.deleted_at.is_some(),
        }
    }
}

/// Non-secret summary of a vault entry safe to expose to clients.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VaultSecretSummary {
    pub secret_id: SecretId,
    pub kind: VaultSecretKind,
    pub label: String,
    pub version: u64,
    pub updated_at: Timestamp,
    pub deleted: bool,
}

/// Signed, versioned CRDT entry in [`FleetState`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SignedEntry<T> {
    pub value: T,
    pub clock: u64,
    pub author_worker_id: WorkerId,
    pub signature: Vec<u8>,
}

impl<T: Serialize> SignedEntry<T> {
    /// Deterministic byte representation covered by [`Self::signature`].
    pub fn canonical_signing_bytes(&self, fleet_id: &FleetId, domain: &str) -> Result<Vec<u8>> {
        canonical_signing_bytes(
            fleet_id,
            domain,
            self.clock,
            self.author_worker_id,
            &self.value,
        )
    }
}

/// Builds the canonical signing message for a fleet CRDT entry.
pub fn canonical_signing_bytes<T: Serialize>(
    fleet_id: &FleetId,
    domain: &str,
    clock: u64,
    author_worker_id: WorkerId,
    value: &T,
) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(value).map_err(|error| {
        LoomError::new(
            ErrorCode::Internal,
            format!("could not serialize fleet entry for signing: {error}"),
            false,
        )
    })?;
    let mut out = Vec::with_capacity(64 + domain.len() + payload.len());
    out.extend_from_slice(b"loom-fleet-v1\0");
    out.extend_from_slice(fleet_id.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(domain.as_bytes());
    out.push(0);
    out.extend_from_slice(&clock.to_be_bytes());
    out.extend_from_slice(author_worker_id.as_uuid().as_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Whether a single-use enrollment code enrolls a worker or a client device.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetEnrollmentKind {
    Worker,
    Device,
}

/// Durable record of a short-lived, single-use enrollment code (stored hashed).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FleetEnrollmentRecord {
    pub code_sha256: [u8; 32],
    pub kind: FleetEnrollmentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub role: DeviceRole,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<Timestamp>,
}

/// Replicated, signed state of a Loom fleet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FleetState {
    pub fleet_id: FleetId,
    pub schema_version: u32,
    pub state_clock: u64,
    pub fleet_signing_pubkey: [u8; 32],
    pub defaults: SignedEntry<FleetDefaults>,
    #[serde(default)]
    pub workers: BTreeMap<WorkerId, SignedEntry<WorkerRecord>>,
    #[serde(default)]
    pub devices: BTreeMap<DeviceId, SignedEntry<DeviceRecord>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vault: BTreeMap<SecretId, SignedEntry<VaultSecretEnvelope>>,
}

impl FleetState {
    /// Returns a client-safe copy with all encrypted vault envelopes stripped.
    pub fn without_vault(&self) -> Self {
        let mut copy = self.clone();
        copy.vault.clear();
        copy
    }

    /// Returns non-secret summaries of all vault entries.
    pub fn vault_summaries(&self) -> Vec<VaultSecretSummary> {
        self.vault
            .values()
            .map(|entry| entry.value.summary())
            .collect()
    }

    /// Returns active (non-retired) worker records.
    pub fn active_workers(&self) -> impl Iterator<Item = &WorkerRecord> {
        self.workers
            .values()
            .map(|entry| &entry.value)
            .filter(|worker| worker.is_active())
    }

    /// Returns active (non-revoked) device records.
    pub fn active_devices(&self) -> impl Iterator<Item = &DeviceRecord> {
        self.devices
            .values()
            .map(|entry| &entry.value)
            .filter(|device| device.is_active())
    }

    /// Allocates the next monotonic Lamport clock for a local mutation.
    pub fn next_clock(&mut self) -> u64 {
        self.state_clock = self.state_clock.saturating_add(1);
        self.state_clock
    }

    /// Deterministically merges `incoming` into `self` after verifying every
    /// incoming entry's signature with `verify(fleet_signing_pubkey, message, signature)`.
    ///
    /// Returns `Ok(true)` if any entry changed.
    ///
    /// Security invariants:
    /// - `fleet_id` and `fleet_signing_pubkey` must match `self`.
    /// - Every incoming entry is verified before mutating `self`.
    /// - **Tombstone dominance:** a retired worker (`retired_at.is_some()`),
    ///   revoked device (`revoked_at.is_some()`), or deleted secret
    ///   (`deleted_at.is_some()`) always wins over an active entry, regardless
    ///   of clock skew.
    /// - Otherwise, the entry with higher `(clock, author_worker_id)` wins.
    pub fn merge<F>(&mut self, incoming: FleetState, verify: F) -> Result<bool>
    where
        F: Fn(&[u8; 32], &[u8], &[u8]) -> Result<()>,
    {
        if incoming.fleet_id != self.fleet_id {
            return Err(LoomError::invalid_request(format!(
                "fleet_id mismatch: local {} != incoming {}",
                self.fleet_id, incoming.fleet_id
            )));
        }
        if incoming.fleet_signing_pubkey != self.fleet_signing_pubkey {
            return Err(LoomError::invalid_request(
                "fleet_signing_pubkey mismatch during fleet state merge",
            ));
        }

        // Verify ALL incoming entries before mutating `self` so a partially
        // invalid payload never leaves local state half-merged.
        let key = &self.fleet_signing_pubkey;
        verify_entry(
            key,
            &self.fleet_id,
            SIGNING_DOMAIN_DEFAULTS,
            &incoming.defaults,
            &verify,
        )?;
        for (worker_id, entry) in &incoming.workers {
            if entry.value.worker_id != *worker_id {
                return Err(LoomError::invalid_request(
                    "fleet worker map key does not match record worker_id",
                ));
            }
            verify_entry(key, &self.fleet_id, SIGNING_DOMAIN_WORKER, entry, &verify)?;
        }
        for (device_id, entry) in &incoming.devices {
            if entry.value.device_id != *device_id {
                return Err(LoomError::invalid_request(
                    "fleet device map key does not match record device_id",
                ));
            }
            verify_entry(key, &self.fleet_id, SIGNING_DOMAIN_DEVICE, entry, &verify)?;
        }
        for (secret_id, entry) in &incoming.vault {
            if entry.value.secret_id != *secret_id {
                return Err(LoomError::invalid_request(
                    "fleet vault map key does not match envelope secret_id",
                ));
            }
            verify_entry(key, &self.fleet_id, SIGNING_DOMAIN_VAULT, entry, &verify)?;
        }

        let mut changed = false;

        if incoming_wins(&self.defaults, &incoming.defaults, false, false) {
            self.defaults = incoming.defaults;
            changed = true;
        }

        for (worker_id, entry) in incoming.workers {
            match self.workers.get(&worker_id) {
                None => {
                    self.workers.insert(worker_id, entry);
                    changed = true;
                }
                Some(current) => {
                    if incoming_wins(
                        current,
                        &entry,
                        current.value.retired_at.is_some(),
                        entry.value.retired_at.is_some(),
                    ) {
                        self.workers.insert(worker_id, entry);
                        changed = true;
                    }
                }
            }
        }

        for (device_id, entry) in incoming.devices {
            match self.devices.get(&device_id) {
                None => {
                    self.devices.insert(device_id, entry);
                    changed = true;
                }
                Some(current) => {
                    if incoming_wins(
                        current,
                        &entry,
                        current.value.revoked_at.is_some(),
                        entry.value.revoked_at.is_some(),
                    ) {
                        self.devices.insert(device_id, entry);
                        changed = true;
                    }
                }
            }
        }

        for (secret_id, entry) in incoming.vault {
            match self.vault.get(&secret_id) {
                None => {
                    self.vault.insert(secret_id, entry);
                    changed = true;
                }
                Some(current) => {
                    if incoming_wins(
                        current,
                        &entry,
                        current.value.deleted_at.is_some(),
                        entry.value.deleted_at.is_some(),
                    ) {
                        self.vault.insert(secret_id, entry);
                        changed = true;
                    }
                }
            }
        }

        let max_clock = self
            .state_clock
            .max(incoming.state_clock)
            .max(self.defaults.clock)
            .max(self.workers.values().map(|e| e.clock).max().unwrap_or(0))
            .max(self.devices.values().map(|e| e.clock).max().unwrap_or(0))
            .max(self.vault.values().map(|e| e.clock).max().unwrap_or(0));
        if max_clock > self.state_clock {
            self.state_clock = max_clock;
            changed = true;
        }

        Ok(changed)
    }
}

fn verify_entry<T, F>(
    pubkey: &[u8; 32],
    fleet_id: &FleetId,
    domain: &str,
    entry: &SignedEntry<T>,
    verify: &F,
) -> Result<()>
where
    T: Serialize,
    F: Fn(&[u8; 32], &[u8], &[u8]) -> Result<()>,
{
    let message = entry.canonical_signing_bytes(fleet_id, domain)?;
    verify(pubkey, &message, &entry.signature)
}

fn incoming_wins<T: PartialEq>(
    current: &SignedEntry<T>,
    incoming: &SignedEntry<T>,
    current_tombstone: bool,
    incoming_tombstone: bool,
) -> bool {
    if current == incoming {
        return false;
    }
    match (current_tombstone, incoming_tombstone) {
        (false, true) => return true,
        (true, false) => return false,
        _ => {}
    }
    (incoming.clock, incoming.author_worker_id) > (current.clock, current.author_worker_id)
}

/// Parsed single-use fleet pairing link carried exclusively in the URL fragment:
/// `<base>#join=<url1>,<url2>&enroll=loom_pair_<code>`.
///
/// Query strings carrying `token` or `enroll` are refused so secrets never hit
/// server logs or browser history referrers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FleetPairingLink {
    pub seed_urls: Vec<String>,
    pub enroll_code: String,
}

impl FleetPairingLink {
    /// Formats a hosted client pairing link with credentials in `#fragment` only.
    pub fn format(client_base_url: &str, seed_urls: &[String], enroll_code: &str) -> String {
        let base = client_base_url
            .split(['?', '#'])
            .next()
            .unwrap_or(client_base_url);
        let encoded_seeds = seed_urls
            .iter()
            .map(|url| percent_encode_component(url.trim()))
            .collect::<Vec<_>>()
            .join(",");
        let encoded_code = percent_encode_component(enroll_code.trim());
        format!("{base}#join={encoded_seeds}&enroll={encoded_code}")
    }

    /// Parses either a full URL (`https://...#join=...&enroll=...`) or a bare
    /// `#join=...&enroll=...` fragment string.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let (before_hash, fragment) = match trimmed.split_once('#') {
            Some((before, frag)) => (before, frag),
            None => {
                if trimmed.contains("join=")
                    && trimmed.contains("enroll=")
                    && !trimmed.contains('?')
                {
                    ("", trimmed)
                } else {
                    return Err(LoomError::invalid_request(
                        "fleet pairing link must carry #join=<url>&enroll=<code> in the URL fragment",
                    ));
                }
            }
        };
        if let Some((_, query)) = before_hash.split_once('?') {
            for pair in query.split('&').filter(|p| !p.is_empty()) {
                let key = pair.split_once('=').map_or(pair, |(k, _)| k);
                if key.eq_ignore_ascii_case("token") || key.eq_ignore_ascii_case("enroll") {
                    return Err(LoomError::invalid_request(
                        "pairing credentials must be in the URL #fragment, never the query string",
                    ));
                }
            }
        }
        let mut seed_urls = Vec::new();
        let mut enroll_code = None;
        for pair in fragment.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key.eq_ignore_ascii_case("join") {
                for raw_url in value.split(',').filter(|u| !u.is_empty()) {
                    let decoded = percent_decode_component(raw_url)?;
                    let decoded = decoded.trim().to_owned();
                    if !decoded.is_empty() && !seed_urls.contains(&decoded) {
                        seed_urls.push(decoded);
                    }
                }
            } else if key.eq_ignore_ascii_case("enroll") {
                let decoded = percent_decode_component(value)?;
                let decoded = decoded.trim().to_owned();
                if !decoded.is_empty() {
                    enroll_code = Some(decoded);
                }
            }
        }
        if seed_urls.is_empty() {
            return Err(LoomError::invalid_request(
                "fleet pairing link contains no seed worker URLs",
            ));
        }
        let Some(enroll_code) = enroll_code else {
            return Err(LoomError::invalid_request(
                "fleet pairing link is missing the enroll code",
            ));
        };
        if !enroll_code.starts_with(DEVICE_ENROLL_PREFIX) {
            return Err(LoomError::invalid_request(format!(
                "fleet pairing enroll code must start with '{DEVICE_ENROLL_PREFIX}'"
            )));
        }
        Ok(Self {
            seed_urls,
            enroll_code,
        })
    }
}

fn percent_encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use fmt::Write as _;
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn percent_decode_component(raw: &str) -> Result<String> {
    if !raw.contains('%') {
        return Ok(raw.to_owned());
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            let hex = raw.get(idx + 1..idx + 3).ok_or_else(|| {
                LoomError::invalid_request(format!("'{raw}' ends in a partial percent escape"))
            })?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| {
                LoomError::invalid_request(format!(
                    "'{raw}' has an invalid percent escape '%{hex}'"
                ))
            })?;
            out.push(byte);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| LoomError::invalid_request(format!("'{raw}' is not valid UTF-8")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_fleet_id() -> FleetId {
        FleetId::from_sha256_bytes([0xab; 32])
    }

    fn sign_fake<T: Serialize>(
        fleet_id: &FleetId,
        domain: &str,
        clock: u64,
        author: WorkerId,
        value: T,
    ) -> SignedEntry<T> {
        let bytes = canonical_signing_bytes(fleet_id, domain, clock, author, &value).unwrap();
        let mut sig = vec![0u8; 64];
        for (i, b) in bytes.iter().enumerate() {
            sig[i % 64] ^= *b;
        }
        SignedEntry {
            value,
            clock,
            author_worker_id: author,
            signature: sig,
        }
    }

    fn verify_fake(_pubkey: &[u8; 32], message: &[u8], signature: &[u8]) -> Result<()> {
        let mut expected = vec![0u8; 64];
        for (i, b) in message.iter().enumerate() {
            expected[i % 64] ^= *b;
        }
        if signature == expected {
            Ok(())
        } else {
            Err(LoomError::invalid_request("bad signature"))
        }
    }

    fn empty_state(fleet_id: &FleetId, author: WorkerId) -> FleetState {
        FleetState {
            fleet_id: fleet_id.clone(),
            schema_version: FLEET_STATE_SCHEMA_VERSION,
            state_clock: 1,
            fleet_signing_pubkey: [1u8; 32],
            defaults: sign_fake(
                fleet_id,
                SIGNING_DOMAIN_DEFAULTS,
                1,
                author,
                FleetDefaults::default(),
            ),
            workers: BTreeMap::new(),
            devices: BTreeMap::new(),
            vault: BTreeMap::new(),
        }
    }

    fn worker_entry(
        fleet_id: &FleetId,
        worker_id: WorkerId,
        name: &str,
        clock: u64,
        author: WorkerId,
        retired_at: Option<Timestamp>,
    ) -> SignedEntry<WorkerRecord> {
        sign_fake(
            fleet_id,
            SIGNING_DOMAIN_WORKER,
            clock,
            author,
            WorkerRecord {
                worker_id,
                name: name.to_owned(),
                endpoints: vec![WorkerEndpoint {
                    url: format!("wss://{name}.ts.net/ws"),
                    loopback_host: None,
                }],
                signing_pubkey: [2u8; 32],
                encryption_pubkey: [3u8; 32],
                overrides: WorkerConfigOverrides::default(),
                joined_at: Timestamp::from_unix_millis(100),
                retired_at,
            },
        )
    }

    fn device_entry(
        fleet_id: &FleetId,
        device_id: DeviceId,
        name: &str,
        clock: u64,
        author: WorkerId,
        revoked_at: Option<Timestamp>,
    ) -> SignedEntry<DeviceRecord> {
        sign_fake(
            fleet_id,
            SIGNING_DOMAIN_DEVICE,
            clock,
            author,
            DeviceRecord {
                device_id,
                name: name.to_owned(),
                token_sha256: [9u8; 32],
                role: DeviceRole::Operator,
                created_at: Timestamp::from_unix_millis(100),
                last_seen: None,
                revoked_at,
            },
        )
    }

    #[test]
    fn fleet_merge_is_commutative_associative_and_idempotent() {
        let fid = test_fleet_id();
        let w1 = WorkerId::new();
        let w2 = WorkerId::new();
        let d1 = DeviceId::new();

        let mut a = empty_state(&fid, w1);
        a.workers
            .insert(w1, worker_entry(&fid, w1, "alpha", 2, w1, None));
        a.devices
            .insert(d1, device_entry(&fid, d1, "phone", 3, w1, None));
        a.state_clock = 3;

        let mut b = empty_state(&fid, w1);
        b.workers
            .insert(w2, worker_entry(&fid, w2, "beta", 2, w2, None));
        b.workers
            .insert(w1, worker_entry(&fid, w1, "alpha-renamed", 4, w2, None));
        b.state_clock = 4;

        let mut ab = a.clone();
        assert!(ab.merge(b.clone(), verify_fake).unwrap());
        // Idempotent
        assert!(!ab.merge(b.clone(), verify_fake).unwrap());

        let mut ba = b.clone();
        assert!(ba.merge(a.clone(), verify_fake).unwrap());
        assert_eq!(ab, ba);
        assert_eq!(ab.workers[&w1].value.name, "alpha-renamed");
        assert!(ab.workers.contains_key(&w2));
        assert!(ab.devices.contains_key(&d1));
    }

    #[test]
    fn tombstones_always_dominate_even_against_higher_clocks() {
        let fid = test_fleet_id();
        let w1 = WorkerId::new();
        let d1 = DeviceId::new();

        let mut state_active_high_clock = empty_state(&fid, w1);
        state_active_high_clock
            .devices
            .insert(d1, device_entry(&fid, d1, "phone", 99, w1, None));
        state_active_high_clock
            .workers
            .insert(w1, worker_entry(&fid, w1, "box", 99, w1, None));

        let mut state_revoked_low_clock = empty_state(&fid, w1);
        state_revoked_low_clock.devices.insert(
            d1,
            device_entry(
                &fid,
                d1,
                "phone",
                5,
                w1,
                Some(Timestamp::from_unix_millis(500)),
            ),
        );
        state_revoked_low_clock.workers.insert(
            w1,
            worker_entry(
                &fid,
                w1,
                "box",
                5,
                w1,
                Some(Timestamp::from_unix_millis(500)),
            ),
        );

        assert!(
            state_active_high_clock
                .merge(state_revoked_low_clock.clone(), verify_fake)
                .unwrap()
        );
        assert!(
            state_active_high_clock.devices[&d1]
                .value
                .revoked_at
                .is_some()
        );
        assert!(
            state_active_high_clock.workers[&w1]
                .value
                .retired_at
                .is_some()
        );

        // Merging active high-clock back into revoked state must NOT resurrect either.
        let mut stale_active = empty_state(&fid, w1);
        stale_active
            .devices
            .insert(d1, device_entry(&fid, d1, "phone", 500, w1, None));
        assert!(
            !state_active_high_clock
                .merge(stale_active, verify_fake)
                .unwrap()
        );
        assert!(
            state_active_high_clock.devices[&d1]
                .value
                .revoked_at
                .is_some()
        );
    }

    #[test]
    fn tampered_signature_rejects_entire_merge_atomically() {
        let fid = test_fleet_id();
        let w1 = WorkerId::new();
        let w2 = WorkerId::new();

        let mut base = empty_state(&fid, w1);
        let mut bad = empty_state(&fid, w1);
        bad.workers
            .insert(w1, worker_entry(&fid, w1, "good", 2, w1, None));
        let mut tampered = worker_entry(&fid, w2, "evil", 3, w1, None);
        tampered.value.name = "modified-after-sign".to_owned();
        bad.workers.insert(w2, tampered);

        assert!(base.merge(bad, verify_fake).is_err());
        assert!(
            base.workers.is_empty(),
            "failed merge must not partially mutate state"
        );
    }

    #[test]
    fn pairing_link_round_trips_and_refuses_query_secrets() {
        let seeds = vec![
            "wss://alpha.tailnet.ts.net/ws".to_owned(),
            "wss://beta.tailnet.ts.net/ws".to_owned(),
        ];
        let code = "loom_pair_deadbeef1234";
        let link = FleetPairingLink::format("https://loom-ai.org/client/", &seeds, code);
        assert!(link.contains("#join="));
        assert!(!link.contains('?'));

        let parsed = FleetPairingLink::parse(&link).unwrap();
        assert_eq!(parsed.seed_urls, seeds);
        assert_eq!(parsed.enroll_code, code);

        // Query-string credentials are refused.
        assert!(
            FleetPairingLink::parse(
                "https://loom-ai.org/client/?token=secret#join=wss://a.ts.net/ws&enroll=loom_pair_1"
            )
            .is_err()
        );
        assert!(
            FleetPairingLink::parse(
                "https://loom-ai.org/client/?enroll=loom_pair_1#join=wss://a.ts.net/ws&enroll=loom_pair_1"
            )
            .is_err()
        );
    }
}
