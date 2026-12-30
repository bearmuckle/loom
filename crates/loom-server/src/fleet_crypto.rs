//! Worker-side cryptographic primitives for the distributed Fleet Mesh.
//!
//! Uses `aws-lc-rs` (already linked via `rustls`):
//! - `Ed25519` for fleet signing keys and worker identity keys.
//! - `X25519` + `HKDF-SHA256` + `AES-256-GCM` for multi-recipient `FleetVault`
//!   envelope encryption.

use std::{fs, path::Path};

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    agreement::{self, EphemeralPrivateKey, PrivateKey, UnparsedPublicKey, X25519},
    hkdf::{HKDF_SHA256, Salt},
    rand::{SecureRandom, SystemRandom},
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey as SigUnparsedPublicKey},
};
use loom_core::{
    ErrorCode, FleetId, LoomError, Result, SecretId, SignedEntry, Timestamp, VaultSecretEnvelope,
    VaultSecretKind, WorkerId, WrappedKey, canonical_signing_bytes,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

fn crypto_err(context: &str) -> LoomError {
    LoomError::new(
        ErrorCode::Internal,
        format!("fleet cryptography error: {context}"),
        false,
    )
}

/// Generates `N` cryptographically random bytes.
pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| crypto_err("could not generate random bytes"))?;
    Ok(out)
}

/// Encodes `bytes` as lowercase hex.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Decodes lowercase or uppercase hex into bytes.
pub(crate) fn hex_decode(raw: &str) -> Result<Vec<u8>> {
    let raw = raw.trim();
    if !raw.len().is_multiple_of(2) {
        return Err(LoomError::invalid_request("hex payload has odd length"));
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for idx in (0..raw.len()).step_by(2) {
        let byte = u8::from_str_radix(&raw[idx..idx + 2], 16)
            .map_err(|_| LoomError::invalid_request("invalid hex payload"))?;
        out.push(byte);
    }
    Ok(out)
}

/// Computes `SHA-256` of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// Generates a random 256-bit prefixed secret token (`<prefix><64 hex chars>`).
pub(crate) fn generate_prefixed_secret(prefix: &str) -> Result<String> {
    let bytes = random_bytes::<32>()?;
    Ok(format!("{prefix}{}", hex_encode(&bytes)))
}

/// Fleet-wide Ed25519 signing key shared among active workers via `FleetVault`.
pub(crate) struct FleetSigningKey {
    pkcs8: Vec<u8>,
    keypair: Ed25519KeyPair,
    pubkey: [u8; 32],
}

impl Clone for FleetSigningKey {
    fn clone(&self) -> Self {
        Self::from_pkcs8(&self.pkcs8).expect("in-memory fleet signing key pkcs8 is valid")
    }
}

impl FleetSigningKey {
    pub(crate) fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let doc = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| crypto_err("could not generate fleet signing key"))?;
        Self::from_pkcs8(doc.as_ref())
    }

    pub(crate) fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
        let keypair = Ed25519KeyPair::from_pkcs8(pkcs8)
            .map_err(|_| crypto_err("could not parse fleet signing key pkcs8"))?;
        let pubkey: [u8; 32] = keypair
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| crypto_err("unexpected Ed25519 public key length"))?;
        Ok(Self {
            pkcs8: pkcs8.to_vec(),
            keypair,
            pubkey,
        })
    }

    pub(crate) fn pkcs8_bytes(&self) -> &[u8] {
        &self.pkcs8
    }

    pub(crate) fn pubkey(&self) -> [u8; 32] {
        self.pubkey
    }

    pub(crate) fn fleet_id(&self) -> FleetId {
        FleetId::from_sha256_bytes(sha256(&self.pubkey))
    }

    /// Derives the deterministic fleet peer authentication token shared by
    /// active workers for `SyncFleetState` pushes.
    pub(crate) fn derive_peer_token(&self) -> Result<String> {
        let salt = Salt::new(HKDF_SHA256, b"loom-fleet-peer-auth-v1");
        let prk = salt.extract(&self.pkcs8);
        let okm = prk
            .expand(&[b"peer-bearer"], HkdfKeyLen32)
            .map_err(|_| crypto_err("could not expand peer token"))?;
        let mut raw = [0u8; 32];
        okm.fill(&mut raw)
            .map_err(|_| crypto_err("could not fill peer token"))?;
        Ok(format!("loom_peer_{}", hex_encode(&raw)))
    }

    /// Signs a fleet CRDT entry under the canonical domain-separated payload.
    pub(crate) fn sign_entry<T: Serialize>(
        &self,
        fleet_id: &FleetId,
        domain: &str,
        clock: u64,
        author_worker_id: WorkerId,
        value: T,
    ) -> Result<SignedEntry<T>> {
        let message = canonical_signing_bytes(fleet_id, domain, clock, author_worker_id, &value)?;
        let sig = self.keypair.sign(&message);
        Ok(SignedEntry {
            value,
            clock,
            author_worker_id,
            signature: sig.as_ref().to_vec(),
        })
    }
}

/// Verifies an Ed25519 signature over `message` against `pubkey`.
pub(crate) fn verify_ed25519(pubkey: &[u8; 32], message: &[u8], signature: &[u8]) -> Result<()> {
    if signature.len() != 64 {
        return Err(LoomError::invalid_request(
            "fleet entry signature is not 64 bytes",
        ));
    }
    SigUnparsedPublicKey::new(&ED25519, pubkey)
        .verify(message, signature)
        .map_err(|_| {
            LoomError::invalid_request("fleet entry Ed25519 signature verification failed")
        })
}

/// Local worker identity (`Ed25519`) and vault decryption (`X25519`) keypair.
/// Private material never leaves this worker.
pub(crate) struct WorkerKeypair {
    signing_pkcs8: Vec<u8>,
    signing_pubkey: [u8; 32],
    encryption_seed: [u8; 32],
    encryption_pubkey: [u8; 32],
}

#[derive(Deserialize, Serialize)]
struct StoredWorkerKeyFile {
    signing_pkcs8_hex: String,
    encryption_seed_hex: String,
}

impl WorkerKeypair {
    pub(crate) fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let signing_doc = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| crypto_err("could not generate worker signing key"))?;
        let encryption_seed = random_bytes::<32>()?;
        Self::from_raw(signing_doc.as_ref(), encryption_seed)
    }

    fn from_raw(signing_pkcs8: &[u8], encryption_seed: [u8; 32]) -> Result<Self> {
        let signing_kp = Ed25519KeyPair::from_pkcs8(signing_pkcs8)
            .map_err(|_| crypto_err("could not parse worker signing key"))?;
        let signing_pubkey: [u8; 32] = signing_kp
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| crypto_err("unexpected worker Ed25519 pubkey length"))?;
        let x25519_priv = PrivateKey::from_private_key(&X25519, &encryption_seed)
            .map_err(|_| crypto_err("could not parse worker X25519 private key"))?;
        let x25519_pub = x25519_priv
            .compute_public_key()
            .map_err(|_| crypto_err("could not compute worker X25519 public key"))?;
        let encryption_pubkey: [u8; 32] = x25519_pub
            .as_ref()
            .try_into()
            .map_err(|_| crypto_err("unexpected worker X25519 pubkey length"))?;
        Ok(Self {
            signing_pkcs8: signing_pkcs8.to_vec(),
            signing_pubkey,
            encryption_seed,
            encryption_pubkey,
        })
    }

    /// Loads `worker.key` from `path`, or generates and persists a new keypair
    /// with owner-only (`0600`) permissions when absent.
    pub(crate) fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let content = fs::read_to_string(path).map_err(|error| {
                LoomError::new(
                    ErrorCode::Persistence,
                    format!(
                        "could not read worker key file '{}': {error}",
                        path.display()
                    ),
                    true,
                )
            })?;
            let stored: StoredWorkerKeyFile = serde_json::from_str(&content).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("worker key file '{}' is malformed: {error}", path.display()),
                    false,
                )
            })?;
            let signing_pkcs8 = hex_decode(&stored.signing_pkcs8_hex)?;
            let seed_vec = hex_decode(&stored.encryption_seed_hex)?;
            let encryption_seed: [u8; 32] = seed_vec.try_into().map_err(|_| {
                LoomError::invalid_request("worker encryption seed is not 32 bytes")
            })?;
            return Self::from_raw(&signing_pkcs8, encryption_seed);
        }
        let generated = Self::generate()?;
        generated.save(path)?;
        Ok(generated)
    }

    pub(crate) fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                LoomError::new(
                    ErrorCode::Persistence,
                    format!(
                        "could not create worker key dir '{}': {error}",
                        parent.display()
                    ),
                    true,
                )
            })?;
        }
        let stored = StoredWorkerKeyFile {
            signing_pkcs8_hex: hex_encode(&self.signing_pkcs8),
            encryption_seed_hex: hex_encode(&self.encryption_seed),
        };
        let encoded = serde_json::to_string_pretty(&stored).map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not serialize worker key file: {error}"),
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
                            "could not write worker key file '{}': {error}",
                            path.display()
                        ),
                        true,
                    )
                })?;
            file.write_all(encoded.as_bytes()).map_err(|error| {
                LoomError::new(
                    ErrorCode::Persistence,
                    format!(
                        "could not write worker key file '{}': {error}",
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
                        "could not write worker key file '{}': {error}",
                        path.display()
                    ),
                    true,
                )
            })?;
        }
        Ok(())
    }

    pub(crate) fn signing_pubkey(&self) -> [u8; 32] {
        self.signing_pubkey
    }

    pub(crate) fn encryption_pubkey(&self) -> [u8; 32] {
        self.encryption_pubkey
    }

    pub(crate) fn encryption_seed(&self) -> &[u8; 32] {
        &self.encryption_seed
    }
}

struct HkdfKeyLen32;

impl aws_lc_rs::hkdf::KeyType for HkdfKeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

fn vault_payload_aad(fleet_id: &FleetId, secret_id: SecretId, version: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(96);
    aad.extend_from_slice(b"loom-vault-v1\0");
    aad.extend_from_slice(fleet_id.as_str().as_bytes());
    aad.push(0);
    aad.extend_from_slice(secret_id.as_uuid().as_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    aad
}

fn vault_wrap_aad(
    fleet_id: &FleetId,
    secret_id: SecretId,
    version: u64,
    worker_id: WorkerId,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(112);
    aad.extend_from_slice(b"loom-vault-wrap-v1\0");
    aad.extend_from_slice(fleet_id.as_str().as_bytes());
    aad.push(0);
    aad.extend_from_slice(secret_id.as_uuid().as_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    aad.extend_from_slice(worker_id.as_uuid().as_bytes());
    aad
}

fn derive_kek(shared_secret: &[u8], fleet_id: &FleetId, worker_id: WorkerId) -> Result<[u8; 32]> {
    let salt = Salt::new(HKDF_SHA256, fleet_id.as_str().as_bytes());
    let prk = salt.extract(shared_secret);
    let info = [
        b"loom-vault-kek-v1".as_slice(),
        worker_id.as_uuid().as_bytes(),
    ];
    let okm = prk
        .expand(&info, HkdfKeyLen32)
        .map_err(|_| crypto_err("could not derive vault KEK"))?;
    let mut kek = [0u8; 32];
    okm.fill(&mut kek)
        .map_err(|_| crypto_err("could not fill vault KEK"))?;
    Ok(kek)
}

fn wrap_dek_for_recipient(
    fleet_id: &FleetId,
    secret_id: SecretId,
    version: u64,
    dek: &[u8; 32],
    worker_id: WorkerId,
    recipient_pubkey: &[u8; 32],
) -> Result<WrappedKey> {
    let rng = SystemRandom::new();
    let ephemeral = EphemeralPrivateKey::generate(&X25519, &rng)
        .map_err(|_| crypto_err("could not generate ephemeral X25519 key"))?;
    let ephemeral_pub_bytes = ephemeral
        .compute_public_key()
        .map_err(|_| crypto_err("could not compute ephemeral X25519 pubkey"))?;
    let ephemeral_pubkey: [u8; 32] = ephemeral_pub_bytes
        .as_ref()
        .try_into()
        .map_err(|_| crypto_err("unexpected ephemeral X25519 pubkey length"))?;
    let peer = UnparsedPublicKey::new(&X25519, recipient_pubkey);
    let kek = agreement::agree_ephemeral(
        ephemeral,
        peer,
        crypto_err("X25519 agree failed"),
        |shared| derive_kek(shared, fleet_id, worker_id),
    )?;
    let nonce_bytes = random_bytes::<12>()?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &kek)
            .map_err(|_| crypto_err("could not initialize AES-256-GCM wrap key"))?,
    );
    let aad = vault_wrap_aad(fleet_id, secret_id, version, worker_id);
    let mut in_out = dek.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(&aad),
        &mut in_out,
    )
    .map_err(|_| crypto_err("could not wrap DEK"))?;
    Ok(WrappedKey {
        worker_id,
        ephemeral_pubkey,
        nonce: nonce_bytes,
        ciphertext: in_out,
    })
}

fn unwrap_dek(
    fleet_id: &FleetId,
    secret_id: SecretId,
    version: u64,
    wrapped: &WrappedKey,
    worker_encryption_seed: &[u8; 32],
) -> Result<[u8; 32]> {
    let priv_key = PrivateKey::from_private_key(&X25519, worker_encryption_seed)
        .map_err(|_| crypto_err("could not load worker X25519 private key"))?;
    let peer = UnparsedPublicKey::new(&X25519, &wrapped.ephemeral_pubkey);
    let kek = agreement::agree(
        &priv_key,
        peer,
        crypto_err("X25519 unwrap agree failed"),
        |shared| derive_kek(shared, fleet_id, wrapped.worker_id),
    )?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &kek)
            .map_err(|_| crypto_err("could not initialize AES-256-GCM unwrap key"))?,
    );
    let aad = vault_wrap_aad(fleet_id, secret_id, version, wrapped.worker_id);
    let mut in_out = wrapped.ciphertext.clone();
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(wrapped.nonce),
            Aad::from(&aad),
            &mut in_out,
        )
        .map_err(|_| {
            LoomError::new(
                ErrorCode::AuthorizationDenied,
                "could not unwrap vault DEK",
                false,
            )
        })?;
    plain
        .try_into()
        .map_err(|_| crypto_err("unwrapped DEK is not 32 bytes"))
}

/// Inputs for [`seal_vault_secret`].
pub(crate) struct VaultSecretSpec<'a> {
    pub(crate) secret_id: SecretId,
    pub(crate) kind: VaultSecretKind,
    pub(crate) label: String,
    pub(crate) version: u64,
    pub(crate) plaintext: &'a [u8],
    pub(crate) recipients: &'a [(WorkerId, [u8; 32])],
    pub(crate) updated_at: Timestamp,
}

/// Seals `plaintext` into a multi-recipient [`VaultSecretEnvelope`].
pub(crate) fn seal_vault_secret(
    fleet_id: &FleetId,
    spec: VaultSecretSpec<'_>,
) -> Result<VaultSecretEnvelope> {
    let VaultSecretSpec {
        secret_id,
        kind,
        label,
        version,
        plaintext,
        recipients,
        updated_at,
    } = spec;
    let dek = random_bytes::<32>()?;
    let nonce_bytes = random_bytes::<12>()?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &dek)
            .map_err(|_| crypto_err("could not initialize AES-256-GCM payload key"))?,
    );
    let aad = vault_payload_aad(fleet_id, secret_id, version);
    let mut ciphertext = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(&aad),
        &mut ciphertext,
    )
    .map_err(|_| crypto_err("could not encrypt vault secret"))?;

    let mut wrapped = Vec::with_capacity(recipients.len());
    for (worker_id, pubkey) in recipients {
        wrapped.push(wrap_dek_for_recipient(
            fleet_id, secret_id, version, &dek, *worker_id, pubkey,
        )?);
    }
    Ok(VaultSecretEnvelope {
        secret_id,
        kind,
        label,
        version,
        nonce: nonce_bytes,
        ciphertext,
        recipients: wrapped,
        updated_at,
        deleted_at: None,
    })
}

/// Opens a [`VaultSecretEnvelope`] using `local_worker_id`'s X25519 private key.
pub(crate) fn open_vault_secret(
    fleet_id: &FleetId,
    envelope: &VaultSecretEnvelope,
    local_worker_id: WorkerId,
    worker_encryption_seed: &[u8; 32],
) -> Result<Vec<u8>> {
    let wrapped = envelope
        .recipients
        .iter()
        .find(|entry| entry.worker_id == local_worker_id)
        .ok_or_else(|| {
            LoomError::new(
                ErrorCode::AuthorizationDenied,
                format!(
                    "worker {local_worker_id} is not a recipient of vault secret {}",
                    envelope.secret_id
                ),
                false,
            )
        })?;
    let dek = unwrap_dek(
        fleet_id,
        envelope.secret_id,
        envelope.version,
        wrapped,
        worker_encryption_seed,
    )?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &dek)
            .map_err(|_| crypto_err("could not initialize AES-256-GCM open key"))?,
    );
    let aad = vault_payload_aad(fleet_id, envelope.secret_id, envelope.version);
    let mut in_out = envelope.ciphertext.clone();
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(envelope.nonce),
            Aad::from(&aad),
            &mut in_out,
        )
        .map_err(|_| {
            LoomError::new(
                ErrorCode::AuthorizationDenied,
                "vault ciphertext authentication failed",
                false,
            )
        })?;
    Ok(plain.to_vec())
}

/// Wraps an existing envelope's DEK for a newly joining worker without
/// re-encrypting the payload.
pub(crate) fn add_recipient_to_vault_secret(
    fleet_id: &FleetId,
    envelope: &VaultSecretEnvelope,
    sponsor_worker_id: WorkerId,
    sponsor_encryption_seed: &[u8; 32],
    new_worker_id: WorkerId,
    new_worker_pubkey: &[u8; 32],
) -> Result<VaultSecretEnvelope> {
    let sponsor_wrapped = envelope
        .recipients
        .iter()
        .find(|entry| entry.worker_id == sponsor_worker_id)
        .ok_or_else(|| {
            LoomError::new(
                ErrorCode::AuthorizationDenied,
                "sponsor worker cannot unwrap vault secret",
                false,
            )
        })?;
    let dek = unwrap_dek(
        fleet_id,
        envelope.secret_id,
        envelope.version,
        sponsor_wrapped,
        sponsor_encryption_seed,
    )?;
    let new_wrapped = wrap_dek_for_recipient(
        fleet_id,
        envelope.secret_id,
        envelope.version,
        &dek,
        new_worker_id,
        new_worker_pubkey,
    )?;
    let mut updated = envelope.clone();
    updated.recipients.retain(|r| r.worker_id != new_worker_id);
    updated.recipients.push(new_wrapped);
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_signing_and_tamper_detection() {
        let key = FleetSigningKey::generate().unwrap();
        let fleet_id = key.fleet_id();
        let wid = WorkerId::new();
        let entry = key
            .sign_entry(&fleet_id, "test", 1, wid, "hello-fleet".to_owned())
            .unwrap();
        let msg = entry.canonical_signing_bytes(&fleet_id, "test").unwrap();
        verify_ed25519(&key.pubkey(), &msg, &entry.signature).unwrap();

        let mut bad_msg = msg.clone();
        bad_msg[0] ^= 0xff;
        assert!(verify_ed25519(&key.pubkey(), &bad_msg, &entry.signature).is_err());
    }

    #[test]
    fn vault_multi_recipient_seal_add_and_rekey_without_retired_worker() {
        let fleet_key = FleetSigningKey::generate().unwrap();
        let fleet_id = fleet_key.fleet_id();
        let w1 = WorkerId::new();
        let w2 = WorkerId::new();
        let w3 = WorkerId::new();
        let k1 = WorkerKeypair::generate().unwrap();
        let k2 = WorkerKeypair::generate().unwrap();
        let k3 = WorkerKeypair::generate().unwrap();

        let secret_id = SecretId::new();
        let env = seal_vault_secret(
            &fleet_id,
            VaultSecretSpec {
                secret_id,
                kind: VaultSecretKind::ProviderApiKey {
                    provider_id: "openai".to_owned(),
                },
                label: "OpenAI API key".to_owned(),
                version: 1,
                plaintext: b"sk-secret-1234",
                recipients: &[(w1, k1.encryption_pubkey()), (w2, k2.encryption_pubkey())],
                updated_at: Timestamp::from_unix_millis(100),
            },
        )
        .unwrap();

        assert_eq!(
            open_vault_secret(&fleet_id, &env, w1, k1.encryption_seed()).unwrap(),
            b"sk-secret-1234"
        );
        assert_eq!(
            open_vault_secret(&fleet_id, &env, w2, k2.encryption_seed()).unwrap(),
            b"sk-secret-1234"
        );
        assert!(open_vault_secret(&fleet_id, &env, w3, k3.encryption_seed()).is_err());

        // Add w3 on join.
        let with_w3 = add_recipient_to_vault_secret(
            &fleet_id,
            &env,
            w1,
            k1.encryption_seed(),
            w3,
            &k3.encryption_pubkey(),
        )
        .unwrap();
        assert_eq!(
            open_vault_secret(&fleet_id, &with_w3, w3, k3.encryption_seed()).unwrap(),
            b"sk-secret-1234"
        );

        // Retire w2 and re-key to v2 for (w1, w3) only.
        let plain = open_vault_secret(&fleet_id, &with_w3, w1, k1.encryption_seed()).unwrap();
        let rekeyed = seal_vault_secret(
            &fleet_id,
            VaultSecretSpec {
                secret_id,
                kind: with_w3.kind.clone(),
                label: with_w3.label.clone(),
                version: 2,
                plaintext: &plain,
                recipients: &[(w1, k1.encryption_pubkey()), (w3, k3.encryption_pubkey())],
                updated_at: Timestamp::from_unix_millis(200),
            },
        )
        .unwrap();
        assert_eq!(
            open_vault_secret(&fleet_id, &rekeyed, w1, k1.encryption_seed()).unwrap(),
            b"sk-secret-1234"
        );
        assert_eq!(
            open_vault_secret(&fleet_id, &rekeyed, w3, k3.encryption_seed()).unwrap(),
            b"sk-secret-1234"
        );
        assert!(open_vault_secret(&fleet_id, &rekeyed, w2, k2.encryption_seed()).is_err());

        // AAD mismatch rejects tampered version.
        let mut tampered = rekeyed.clone();
        tampered.version = 99;
        assert!(open_vault_secret(&fleet_id, &tampered, w1, k1.encryption_seed()).is_err());
    }
}
