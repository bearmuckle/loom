# Distributed Fleet Mesh Design

## Status

Proposed design (breaking change, protocol 13.0). Replaces the ad-hoc
`WorkspaceConfig.worker_nodes` list, per-worker client bearer tokens, and
asymmetric "starting worker" model with a distributed, peer-replicated **Fleet**
shared across all workers and clients.

Related:
- Issue #327 (per-device enrollment and revocation — absorbed at fleet scope)
- Issue #480 (`loom-fleet` / `loom-bridge` — optional gateway/proxy peer for
  sleeping cloud VMs and NAT-bound workers)
- [Security and trust model](security.md)
- [Protocol specification](protocol.md)

---

## Motivation

Managing multiple Loom workers across multiple clients (desktop machines,
browser tabs, phones, CLI) currently suffers from an **N × M** scaling problem:

1. **URLs travel; credentials don't.** `WorkspaceConfig.worker_nodes` shares
   only worker URLs through whichever worker a client treats as "home".
   Access tokens are stored per-client in native credential files or browser
   `localStorage` (`crates/loom-ui/src/peer_tokens.rs`). Pairing a phone via QR
   code (`crates/loom-ui/src/view/pairing.rs`) pairs one worker; every other
   worker appears offline until configured again on that device.
2. **Asymmetric starting worker.** Each client boots into one "starting"
   worker. If that worker goes offline or is retired, client startup and roster
   discovery break.
3. **Configuration and secret drift.** Installing a new worker generates an
   isolated `loom-<uuid>` bearer token, empty provider credentials, empty
   GitHub repository access, empty retention policy, and default agent limits.
   Every worker has to be configured by hand on its own.
4. **No fleet-wide revocation.** Losing a phone requires revoking credentials
   on every worker individually.

---

## Goals and Non-Goals

### Goals
- **Distributed first, zero SPOF:** Every `loom-server` is an equal fleet peer.
  No separate central server is required; any online worker serves as an entry
  point.
- **Pair a client once:** Desktop, browser, phone, and CLI enroll once against
  any online worker (one QR scan or enrollment code) and immediately reach the
  entire fleet with **zero per-worker tokens** stored on clients.
- **One-command worker join:** Installing a new worker (`install.sh --join …`
  or `ssh://` from any client) registers it in the fleet so it appears online
  on every client automatically.
- **Inherited defaults and credentials:** Newly joined workers automatically
  inherit fleet default policies (retention, concurrency, auto-archive,
  auto-title, admin logins) **and** shared secrets (provider API keys, GitHub
  repository credentials) without exposing raw secrets to clients.
- **Clean break (pre-1.0):** Replace `WorkspaceConfig.worker_nodes`,
  `peer_tokens.rs`, and the special "starting worker" concept cleanly rather
  than carrying two parallel multi-worker models.
- **Forward-compatible with `#480` (`loom-bridge`):** A future gateway/proxy
  for NAT-bound workers, 1-WebSocket mobile mode, and sleeping cloud VMs plugs
  in as an ordinary fleet peer without redesigning identity or sync.

### Non-Goals
- **Not a distributed SQLite database for session transcripts.** Sessions,
  working trees, and transcripts remain owned by the single worker that runs
  them (moved explicitly via project migration, or mirrored optionally by
  `#480` `loom-bridge`).
- **Not consensus-based (no Raft/Paxos).** A personal/small-team fleet has 2–20
  workers that go offline routinely (laptops, home servers, VMs). Quorum
  protocols stall when half the nodes sleep; state sync must work with **any
  single node online** via signed, monotonic CRDT merges.
- **Not multi-tenant SaaS.** A fleet represents one operator or tightly trusted
  team sharing a pool of workers and credentials.

---

## Topology and Data Path Trade-Offs

### Distributed Mesh vs Central Hub
- **Why distributed mesh first:** No extra service to host, no single point of
  failure, works immediately on an existing Tailscale tailnet where each worker
  already has a `wss://<host>.<tailnet>.ts.net/ws` address.
- **Real cons of pure distributed (and how this design mitigates them):**
  1. **NAT / non-Tailscale workers:** Direct peer-to-peer requires reachable
     `wss://` endpoints (Tailscale Serve or public TLS). Workers behind strict
     NAT without Tailscale require an optional relay/gateway peer (Layer 2 /
     `#480`).
  2. **Eventual consistency for offline workers:** A worker that is asleep when
     a device is revoked or a key is rotated will not learn until it reconnects.
     Mitigated by both **peer-to-peer sync** and **client-mediated gossip** of
     the signed `FleetState` on connect.
  3. **No offline transcript reading for sleeping machines:** Clients keep
     their local persistent transcript cache (`transcript-cache.json` /
     `localStorage`), and full offline mirrors remain the job of `#480`.

### Data Path: Direct vs Proxied

| Dimension | Direct (`Client ↔ each Worker`) — **Phase 1–4 default** | Proxied (`Client ↔ Gateway ↔ Workers`) — **Optional Layer 2 / `#480`** |
| --- | --- | --- |
| Single point of failure | **None.** Any online worker works when all others are down. | **Gateway is SPOF** unless clients retain direct URL fallback. |
| Latency & bandwidth | **Lowest.** Diffs, streams, and project migrations go direct. | Extra network hop for every frame. |
| Mobile / browser sockets | Holds **N** WebSockets (fine for 2–5 Tailscale workers; heavier at 10+). | **1** WebSocket; cleanest on flaky mobile networks. |
| NAT & sleeping VMs | Requires Tailscale or reachable TLS per worker; cannot wake a sleeping VM directly. | Workers dial **out** to gateway; gateway wakes sleeping VMs and queues sends. |
| Operational burden | **Zero extra infra** — only `loom-server`. | Requires one always-on gateway process. |

Because both paths share the exact same **Fleet Identity**, **signed
`FleetState`**, and **stable `worker_id` routing**, shipping the distributed
direct mesh first gives immediate relief with zero extra infrastructure while
leaving the door wide open for `#480` `loom-bridge` as an optional gateway peer.

---

## Cryptographic Trust Model

Every fleet has a globally unique `fleet_id` (the SHA-256 fingerprint of its
root public key) and three distinct key roles. All worker-side cryptography
uses `aws-lc-rs` (already in the workspace via `rustls`), adding zero new C
dependencies; browser/wasm clients never touch vault decryption keys.

### Key Hierarchy

1. **Fleet Authority Keypair (`Ed25519`)** — defines the fleet (`fleet_id`).
   - Signs `FleetState` membership and policy updates? **No — avoid requiring
     one offline root key for day-to-day edits.** Instead, each enrolled
     **admin worker** holds its own `Ed25519` signing keypair, and the Fleet
     Authority signs the initial genesis record + authorizes/revokes worker
     keys (delegated authority).
   - Specifically, to keep UX frictionless in a distributed mesh without a
     separate HSM:
     - **Genesis:** The first worker creates the fleet, generating a
       **Fleet Signing Keypair (`Ed25519`)** stored in its encrypted
       `FleetVault` (so every active **full** worker can co-sign new worker
       joins, device enrollments, and vault re-seals when any other worker is
       offline!).
     - Every worker also has its own **Worker Identity Keypair (`Ed25519`)**
       for peer auth and **Worker Encryption Keypair (`X25519`)** for decrypting
       `FleetVault` entries.
     - *Trade-off acknowledged:* Storing the Fleet Signing Key inside the
       active-worker `FleetVault` means any active worker can sponsor a new
       worker or enroll a device even if all other workers are offline (true
       multi-master availability). Compromising a worker therefore requires
       rotating the Fleet Signing Key (via an explicit `loom fleet rotate-keys`
       command) in addition to rotating external provider/GitHub credentials.
       This matches Loom's single-operator / trusted-team threat model.

2. **Worker Encryption Keypair (`X25519`, one per worker)**
   - Generated locally on each worker at first start (`<instance-dir>/worker.key`,
     mode `0600`). Private key never leaves the worker.
   - Public key is published in `FleetState.workers[worker_id]`.

3. **Device Credentials (`#327`, one per client installation)**
   - Each enrolled client (desktop, browser, phone, CLI) receives **one**
     opaque device token (`loom_dev_<id>.<random_secret>`) during single-use
     enrollment.
   - `FleetState.devices[device_id]` stores only `{ device_id, name,
     token_sha256, role, participant, created_at, revoked_at }` — **never** the
     raw token.
   - Because `FleetState.devices` is replicated across every worker, **every
     worker in the fleet authenticates that single device token locally**, and
     revoking `device_id` on *any* worker propagates a signed tombstone to all
     workers.

### Inherited Secrets: Multi-Recipient `FleetVault`

Provider API keys (OpenAI, DeepSeek, custom gateways) and GitHub repository
credentials must inherit automatically to newly joined workers while **never**
being readable by clients or exposed in plaintext logs/snapshots
([docs/security.md](security.md)).

- Each secret entry in `FleetVault` is encrypted using standard envelope
  encryption (identical in shape to `age` multi-recipient encryption):
  1. Generate a fresh 256-bit Data Encryption Key (`DEK`).
  2. Encrypt the secret payload with `AES-256-GCM` (or `ChaCha20-Poly1305`)
     bound to AAD `(fleet_id, secret_id, secret_version)`.
  3. Wrap `DEK` separately for **each active (non-retired) worker** using
     ephemeral `X25519` + `HKDF-SHA256` + AEAD to that worker's `X25519` public
     key.
- **When a secret is created/updated on any worker:**
  - That worker wraps `DEK` for every active worker in `FleetState.workers` and
    writes the new `(ciphertext, wrapped_deks[])` into `FleetVault`, bumping
    the secret's Lamport version, then replicates `FleetState` to peers.
- **When a new worker joins (`--join`):**
  - The sponsoring worker already holds the plaintext (or can unwrap every
    current `DEK` with its own `X25519` private key).
  - It adds the new worker's `X25519` public key to `FleetState.workers`, adds
    a wrapped `DEK` entry for the new worker on every active vault secret, and
    sends the updated `FleetState` + `FleetVault` back in the join response.
  - The new worker immediately decrypts and hydrates all provider credentials
    and GitHub repository credentials into its local runtime — **zero manual
    re-authorization**.
- **When a worker is retired/removed:**
  - Its entry is tombstoned in `FleetState.workers`.
  - Every active vault secret is re-encrypted with a fresh `DEK` wrapped only
    for the remaining active workers, so the retired worker cannot decrypt any
    future secret updates.
  - The UI explicitly reminds the operator which external secrets (e.g. OpenAI
    API key, GitHub token) were previously shared with the retired worker in
    case the machine was lost or compromised.
- **Client isolation:** Clients **never** receive `FleetVault` ciphertexts by
  default (or only opaque secret metadata: `{ secret_id, kind, label, version,
  updated_at }`). Clients cannot decrypt vault entries even if they relay
  opaque signed `FleetState` envelopes during client-mediated gossip.

---

## Replicated `FleetState` Data Model & Merge Rules

Total size of `FleetState` for a 20-worker, 20-device fleet is well under
100 KiB, so full-state or delta-by-version sync fits comfortably in a single
protocol frame.

```rust
pub struct FleetState {
    pub fleet_id: FleetId,
    pub schema_version: u32,
    pub state_clock: u64, // max Lamport clock across all entries
    pub defaults: Versioned<FleetDefaults>,
    pub workers: BTreeMap<WorkerId, SignedEntry<WorkerRecord>>,
    pub devices: BTreeMap<DeviceId, SignedEntry<DeviceRecord>>,
    pub vault_meta: BTreeMap<SecretId, SignedEntry<VaultSecretEnvelope>>, // omitted or opaque to clients
}
```

### Entity Records

- **`WorkerRecord`**
  - `worker_id: WorkerId` (stable UUIDv7 generated once per installation)
  - `name: String` (editable label; defaults to hostname)
  - `endpoints: Vec<WorkerEndpoint>` (e.g. `wss://box.tailnet.ts.net/ws`,
    optional `ws://127.0.0.1:8765/ws` tagged `loopback_host: Option<String>` so
    a desktop running on that same host can prefer loopback while phones skip
    it)
  - `signing_pubkey: [u8; 32]` (`Ed25519`)
  - `encryption_pubkey: [u8; 32]` (`X25519`)
  - `overrides: WorkerConfigOverrides` (optional per-field overrides of
    `FleetDefaults`: `Option<ArchiveRetentionPolicy>`, `Option<u8>` concurrency,
    `Option<u32>` admission timeout, `Option<bool>` auto-archive/auto-title,
    `Option<JevSettings>`)
  - `joined_at: Timestamp`
  - `retired_at: Option<Timestamp>` (tombstone; once retired, a worker cannot
    re-join under the same `worker_id`)

- **`DeviceRecord`** (`#327` at fleet scope)
  - `device_id: DeviceId` (UUIDv7)
  - `name: String` (e.g. "Björn's iPhone", "ThinkPad X1", "CLI on devbox")
  - `token_sha256: [u8; 32]`
  - `role: DeviceRole` (`Operator` | `Participant(ParticipantId)`)
  - `created_at: Timestamp`
  - `revoked_at: Option<Timestamp>` (tombstone; monotonic — once revoked,
    cannot be un-revoked)

- **`FleetDefaults`**
  - `archive_retention: ArchiveRetentionPolicy`
  - `project_agent_concurrency: u8`
  - `auto_archive_completed_agents: bool`
  - `run_admission_timeout_secs: u32`
  - `auto_title_projects: bool`
  - `jev: JevSettings`
  - `admin_logins: Vec<String>` (GitHub logins granted admin across the fleet)
  - `provider_configs: Vec<SharedProviderConfig>` (non-secret provider entries:
    id, kind, base URL, default model, linked `SecretId`)

### Deterministic Conflict-Free Merge (CRDT)
Every mutable unit (`defaults`, each `WorkerRecord`, each `DeviceRecord`, each
`VaultSecretEnvelope`) carries `(lamport_clock: u64, author_worker_id: WorkerId)`
and an `Ed25519` signature from an authorized worker (or the Fleet Signing Key).

Merge of `local` and `remote` is commutative, associative, and idempotent:
1. Verify `fleet_id` matches and verify the entry's signature before accepting.
2. For each key in `workers`, `devices`, `vault_meta`, and for `defaults`:
   - **Tombstone dominance (security invariant):** For `DeviceRecord.revoked_at`
     and `WorkerRecord.retired_at`, a revoked/retired state **always** wins over
     a non-revoked state regardless of clock skew, so a stale peer can never
     resurrect a revoked phone or retired worker.
   - Otherwise, higher `lamport_clock` wins; ties break deterministically by
     lexicographically larger `author_worker_id`.
3. `state_clock = max(local.state_clock, remote.state_clock)`.

### How Sync Happens (Two Complementary Channels)
1. **Worker-to-worker push/pull (primary):**
   - When a mutation occurs on Worker A, A pushes a `FleetSync` frame
     asynchronously to every other active worker in `FleetState.workers`
     (authenticated with Worker A's `Ed25519` key via challenge-response).
   - On startup and periodically (e.g. every 5 minutes with jitter), each worker
     exchanges `(fleet_id, state_clock)` with peers and pulls any entries with
     clock > local.
2. **Client-mediated gossip (offline/partition bridge):**
   - Every client caches the latest signed `FleetState` envelope (non-secret
     metadata + signed headers; optionally opaque encrypted `FleetVault`
     envelopes only if desired, though peer-to-peer handles vault sync cleanly
     and client gossip of `workers` + `devices` + `defaults` alone already
     propagates revocations and membership changes!).
   - On connect, the client sends its cached `state_clock` in the handshake. If
     the worker is behind, the client forwards the newer signed non-secret
     entries (e.g. a phone revocation or newly added worker URL); the worker
     verifies the signatures and merges them immediately.
   - If the worker is ahead, it sends the delta to the client, which updates
     its local roster and immediately connects to any newly added workers or
     drops retired ones.

---

## User Experience Flows

### 1. Bootstrapping the First Worker (Zero Friction)
- Installing or starting the first `loom-server` automatically initializes a
  new Fleet (`fleet_id`), creates its worker keypair, and registers itself as
  the first member. No flags required.
- Existing single-worker workflows keep working out of the box: a single worker
  is simply a 1-node fleet.

### 2. Installing & Joining a New Worker (One Step)
- **From any client (Desktop / Browser / Phone / CLI):**
  - Open **Settings → Workers → Add worker** (or `loom-cli fleet enroll-worker`).
  - **Option A — One-line command (any server/VPS/laptop):**
    The client asks *any* online worker to mint a short-lived (15 min,
    single-use) worker enrollment token (`loom_join_<code >`) and displays:
    ```sh
    curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh \
      | sh -s -- --service --tailscale \
        --join wss://box-a.tailnet.ts.net/ws \
        --enroll loom_join_...
    ```
  - **Option B — Remote SSH deploy (`ssh://user@host`):**
    Desktop (or CLI) runs the exact same `install.sh --service --tailscale
    --join … --enroll …` over SSH.
- **What happens automatically during `--join`:**
  1. `install.sh` installs `loom-server`, configures systemd/launchd +
     Tailscale Serve, and discovers its own `wss://<host>.<tailnet>.ts.net/ws`
     endpoint.
  2. `loom-server --join <sponsor-url> --enroll <code> --advertise <url>`
     connects to the sponsor worker, submits its `Ed25519` + `X25519` public
     keys and advertised URL.
  3. The sponsor validates and consumes the single-use `--enroll` code, adds
     the new worker to `FleetState`, re-seals all active `FleetVault` secrets
     to include the new worker's `X25519` pubkey, pushes the update to peers,
     and returns the signed `FleetState` + `FleetVault`.
  4. The new worker saves the fleet state, hydrates inherited provider API keys
     and GitHub repo credentials, applies `FleetDefaults`, and starts serving.
  5. **Every connected client receives a `FleetStateUpdated` event and connects
     to the new worker automatically within seconds.**

### 3. Onboarding a New Client (Phone / Second Desktop / Browser / CLI)
- **From any already-connected client:**
  - Open **Settings → Devices → Pair a new device** (replaces per-worker
    "Phone" QR button).
  - Any online worker mints a single-use, 10-minute client enrollment code
    (`loom_pair_<code>`).
  - Displays a **single QR code** (and copyable link/CLI command):
    `https://loom-ai.org/client/#join=<url1>,<url2>&enroll=loom_pair_<code>`
    (Credentials in `#fragment` only — never in `?query` — per `#327`.)
- **On the new phone / desktop / CLI:**
  1. Scan QR / open link / run `loom-cli pair <link>`.
  2. Client strips `#fragment` from the URL immediately, connects to the first
     reachable seed URL, redeems `loom_pair_<code>` for a permanent per-device
     token (`loom_dev_...`) + the full `FleetState`.
  3. Client persists `{ fleet_id, device_id, device_token, cached_workers[] }`
     locally (native 0600 file or browser `localStorage`).
  4. Client opens connections to all active workers in `cached_workers[]` using
     that **single** `device_token`.
  5. Next time the client starts, it tries all cached worker URLs in parallel —
     **there is no special "starting worker"**. Even if the worker you paired
     against is permanently offline, the client boots seamlessly via any other
     online worker and syncs the latest roster.

### 4. Managing Settings Across the Fleet
- **Settings → Fleet Defaults:** Edit retention policy, concurrency,
  auto-archive, auto-title, admin logins, providers, and GitHub repo access
  once. Changes replicate to every worker automatically.
- **Settings → Workers → `<worker>`:** Shows each worker's inherited values
  with an explicit **"Override for this worker"** toggle when one machine
  needs different limits (e.g. higher concurrency on a beefy build box, shorter
  retention on a small VPS).
- **Settings → Devices:** One list of all enrolled phones, laptops, browsers,
  and CLIs with `last_seen` and a single **Revoke** button that cuts access
  across the entire fleet.

---

## Protocol 13.0 Changes (Breaking)

Because Loom is pre-1.0 and breaking changes are explicitly accepted for this
work, protocol 13.0 cleanly replaces legacy multi-worker plumbing:

### Removed / Replaced
- Remove `WorkspaceConfig.worker_nodes` (worker membership moves entirely to
  `FleetState.workers`).
- Remove `crates/loom-ui/src/peer_tokens.rs` and per-worker token storage in
  `credential_store.rs` (replaced by one `{ fleet_id, device_id, device_token,
  cached_workers[] }` store).
- Remove the special-case "starting worker" / `is_local` home asymmetry in
  `loom-ui`; all fleet workers are uniform rows (local loopback is just an
  endpoint preference on the matching host).
- Remove `?remote=&token=` query-string pairing links in favor of
  `#join=<seeds>&enroll=<code>` single-use enrollment fragments.
- Legacy `--token` / `--token-file` remains supported only for headless scripts
  and automation (treated as a local operator token on that worker, outside
  device enrollment).

### Added Requests & Events (`Fleet` domain)
- `FleetRequest::GetFleetState { since_clock: Option<u64> }` →
  `FleetResponse::FleetState { state: FleetState }`
- `FleetRequest::SyncFleetState { state: FleetState }` (peer-to-peer and
  client-gossip merge) → `FleetResponse::FleetState { state: FleetState }`
- `FleetRequest::CreateWorkerEnrollment { ttl_secs: u32, label: Option<String> }` →
  `FleetResponse::WorkerEnrollment { enroll_code, expires_at, sponsor_urls }`
- `FleetRequest::JoinFleet { enroll_code, worker_id, name, endpoints, signing_pubkey, encryption_pubkey }` →
  `FleetResponse::JoinedFleet { state, vault }`
- `FleetRequest::RetireWorker { worker_id }` →
  `FleetResponse::WorkerRetired { state, shared_secret_labels }`
- `FleetRequest::UpdateFleetDefaults { defaults }` /
  `FleetRequest::SetWorkerOverrides { worker_id, overrides }`
- `FleetRequest::CreateDeviceEnrollment { ttl_secs: u32, role }` →
  `FleetResponse::DeviceEnrollment { enroll_code, expires_at, seed_urls }`
- `FleetRequest::RedeemDeviceEnrollment { enroll_code, device_name }` →
  `FleetResponse::DeviceEnrolled { fleet_id, device_id, device_token, state }`
- `FleetRequest::ListDevices` / `FleetRequest::RevokeDevice { device_id }`
- `ServerEvent::FleetStateUpdated { state_clock, state }` (pushed to all
  connected clients so UIs live-update when workers join/retire or defaults
  change)

### Persistence
- New SQLite tables in `loom-persistence` (schema version bump):
  - `fleet_identity` (`fleet_id`, `worker_id`, `state_clock`, local worker keys
    metadata)
  - `fleet_workers` (serialized `SignedEntry<WorkerRecord>`)
  - `fleet_devices` (serialized `SignedEntry<DeviceRecord>`)
  - `fleet_defaults` (serialized `Versioned<FleetDefaults>`)
  - `fleet_vault` (serialized `SignedEntry<VaultSecretEnvelope>`)
  - `fleet_enrollments` (short-lived single-use worker/device enrollment code
    hashes + TTL + consumed flag)

---

## Security Analysis & Edge Cases

1. **Stolen phone / browser compromise:**
   - Operator clicks **Revoke** on that device from any other client.
   - Signed tombstone `revoked_at` propagates to all online workers immediately
     and to offline workers on reconnect or via client gossip.
   - All other devices stay signed in undisturbed.
2. **Stolen or compromised worker:**
   - Operator clicks **Retire worker**.
   - Worker is tombstoned, all `FleetVault` secrets are re-keyed without its
     `X25519` pubkey, and the UI lists the external credentials (API keys,
     GitHub OAuth token) that were previously decrypted on that host so the
     operator knows to rotate them upstream.
   - `loom-cli fleet rotate-keys` rotates the Fleet Signing Key if the operator
     suspects full host compromise.
3. **Enrollment code interception:**
   - Both `loom_join_` and `loom_pair_` codes are high-entropy (256-bit),
     single-use, short-TTL (10–15 min), stored hashed (`SHA-256`), and carried
     only in URL `#fragment`s (never query strings or logs).
4. **Offline worker catches up after long sleep:**
   - On startup, it contacts peers (and accepts client-gossiped signed updates).
   - If it was retired while asleep, it verifies the signed retirement
     tombstone, refuses to serve fleet requests, and logs that it was retired.
5. **Split-brain edits while disconnected:**
   - Concurrent edits to *different* workers, devices, or secrets merge
     cleanly without loss.
   - Concurrent edits to the *same* field resolve deterministically by
     `(lamport_clock, author_worker_id)`.
   - Revocation/retirement tombstones always dominate.
6. **GitHub OAuth / Copilot sign-in:**
   - Per-person GitHub Copilot OAuth tokens remain per-participant; GitHub
     repository access credentials (worker-wide write token / app installation)
     live in `FleetVault` so newly joined workers inherit repo push access
     automatically.

---

## Compatibility with `#480` (`loom-bridge` / Cloud VMs)

When `#480` ships later:
- `loom-bridge` joins the Fleet as a special `gateway: true` worker peer.
- NAT-bound or sleeping cloud VMs join the Fleet with `endpoints: []` and
  `via_gateway: Some(bridge_worker_id)`, dialing out to `loom-bridge`.
- Clients keep their exact same single `device_token` and `FleetState`: for
  direct workers they open direct WebSockets; for gateway-routed workers (or
  when the user enables "1-connection mobile mode") they route through
  `loom-bridge`.

---

## Implementation Slices

The rollout breaks cleanly into four vertical slices:

1. **Slice 1 — Fleet Core, Crypto & Persistence (`L`):**
   `FleetState` types, CRDT merge + tombstone invariants, `Ed25519`/`X25519` +
   multi-recipient `FleetVault` envelope encryption (`aws-lc-rs`), SQLite
   schema tables, and protocol 13.0 request/event definitions + contract tests.
2. **Slice 2 — Server Auth, Peer Sync & Secret Inheritance (`L`):**
   Fleet genesis on startup, device enrollment/revocation (`#327`), worker
   enrollment (`JoinFleet`), peer-to-peer + client-gossip sync, inherited
   `FleetDefaults` with per-worker overrides, and automatic `FleetVault`
   hydration of provider API keys + GitHub repo credentials.
3. **Slice 3 — One-Step Worker Join & Installer (`M`):**
   `loom-server --join <url> --enroll <code>`, `install.sh --join … --enroll …`
   (with Tailscale endpoint auto-discovery), desktop `ssh://` auto-join, and
   Settings UI "Generate join command".
4. **Slice 4 — Fleet-Aware Clients (`loom-ui` & `loom-cli`) (`L`):**
   Replace single starting worker + `peer_tokens.rs` + `WorkspaceConfig.worker_nodes`
   with multi-seed fleet bootstrap, 1-scan `#fragment` device pairing QR,
   Devices management UI, and Fleet Defaults vs per-worker override UI.
