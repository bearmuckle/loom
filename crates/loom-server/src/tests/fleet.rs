//! End-to-end in-process tests for the distributed Fleet Mesh (Slice 2).

use super::*;
use loom_core::{
    ArchiveRetentionPolicy, DeviceRole, FleetDefaults, WorkerConfigOverrides, WorkerEndpoint,
};
use loom_protocol::{FleetRequest, FleetResponse};

fn negotiate_fleet(connection: &InProcessConnection) {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: CapabilitySet::new([
                Capability::ReadFleet,
                Capability::ManageFleet,
                Capability::ListProviders,
                Capability::ConfigureProviders,
                Capability::ReadWorkerNodeStatus,
                Capability::ConfigureArchiveRetention,
                Capability::ReadWorkspaceConfig,
                Capability::ManageWorkspaces,
            ]),
        },
    )));
    assert!(response.result.is_ok(), "negotiate failed: {response:?}");
}

#[test]
fn worker_join_inherits_secrets_defaults_and_single_device_token_works_across_fleet() {
    // Isolate each worker's credential store under a temporary directory: the
    // configured store defaults to the per-user configuration file, and this
    // test writes GitHub tokens through the protocol, which must never reach a
    // live worker's saved credentials.
    let root = std::env::temp_dir().join(format!("loom-fleet-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let worker = |name: &str| {
        let credentials = Arc::new(
            FileCredentialStore::open(root.join(format!("{name}.credentials.json"))).unwrap(),
        );
        InProcessBackend::with_provider_registry_persistent_credentials_named(
            ProviderRegistry::configured(credentials).unwrap(),
            None,
            None,
        )
        .unwrap()
    };
    let worker_a = worker("a");
    let worker_b = worker("b");
    let auth_a = Arc::new(AuthTokenStore::new());
    let auth_b = Arc::new(AuthTokenStore::new());
    worker_a.attach_person_token_store(Arc::clone(&auth_a));
    worker_b.attach_person_token_store(Arc::clone(&auth_b));

    let conn_a = worker_a.connect();
    negotiate_fleet(&conn_a);

    // Configure an API key, GitHub repository token, write access, and fleet defaults on Worker A.
    assert!(
        conn_a
            .request(RequestEnvelope::new(ClientRequest::Provider(
                ProviderRequest::ConfigureGitHubRepository {
                    access_token: "gho_fleet_inherited_repo_token".to_owned(),
                },
            )))
            .result
            .is_ok()
    );
    assert!(
        conn_a
            .request(RequestEnvelope::new(ClientRequest::Provider(
                ProviderRequest::ConfigureGitHubWriteAccess { enabled: true },
            )))
            .result
            .is_ok()
    );
    let defaults = FleetDefaults {
        project_agent_concurrency: 7,
        github_writes_enabled: true,
        archive_retention: ArchiveRetentionPolicy {
            retention_ms: Some(48 * 60 * 60 * 1000),
            force_discard_worktrees: true,
            sub_agent_retention_ms: Some(12 * 60 * 60 * 1000),
        },
        ..Default::default()
    };
    assert!(
        conn_a
            .request(RequestEnvelope::new(ClientRequest::Fleet(
                FleetRequest::UpdateFleetDefaults {
                    defaults: Box::new(defaults.clone()),
                },
            )))
            .result
            .is_ok()
    );

    // Enroll a device on Worker A using a single-use pairing code via a pre-login connection.
    let pair_code = match conn_a
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::CreateDeviceEnrollment {
                ttl_secs: 300,
                role: DeviceRole::Operator,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Fleet(FleetResponse::DeviceEnrollment { enroll_code, .. }) => enroll_code,
        other => panic!("unexpected device enrollment response: {other:?}"),
    };

    let pre_login = worker_a.connect_pre_login();
    negotiate_fleet(&pre_login);
    let (device_id, device_token, client_state) = match pre_login
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::RedeemDeviceEnrollment {
                enroll_code: pair_code.clone(),
                device_name: "Phone".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Fleet(FleetResponse::DeviceEnrolled {
            device_id,
            device_token,
            state,
            ..
        }) => (device_id, device_token, *state),
        other => panic!("unexpected redeem response: {other:?}"),
    };
    // Client-safe state never leaks vault ciphertexts.
    assert!(client_state.vault.is_empty());
    // Replaying the single-use code is refused.
    assert!(
        pre_login
            .request(RequestEnvelope::new(ClientRequest::Fleet(
                FleetRequest::RedeemDeviceEnrollment {
                    enroll_code: pair_code,
                    device_name: "Replay".to_owned(),
                },
            )))
            .result
            .is_err()
    );
    // Device token authenticates against Worker A immediately.
    assert!(auth_a.authenticate(&device_token).is_ok());

    // Mint a worker join code on Worker A and join Worker B.
    let join_code = match conn_a
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::CreateWorkerEnrollment {
                ttl_secs: 300,
                label: Some("worker-b".to_owned()),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Fleet(FleetResponse::WorkerEnrollment { enroll_code, .. }) => enroll_code,
        other => panic!("unexpected worker enrollment response: {other:?}"),
    };

    let (b_sig_pub, b_enc_pub) = worker_b.fleet_worker_pubkeys();
    let joined_state = match pre_login
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::JoinFleet {
                enroll_code: join_code,
                worker_id: worker_b.fleet_worker_id(),
                name: "worker-b".to_owned(),
                endpoints: vec![WorkerEndpoint {
                    url: "wss://worker-b.tailnet.ts.net/ws".to_owned(),
                    loopback_host: None,
                }],
                signing_pubkey: b_sig_pub,
                encryption_pubkey: b_enc_pub,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Fleet(FleetResponse::JoinedFleet { state }) => *state,
        other => panic!("unexpected join response: {other:?}"),
    };
    worker_b.adopt_joined_fleet(joined_state).unwrap();

    // Worker B now authenticates the SAME single device token enrolled on Worker A!
    assert!(auth_b.authenticate(&device_token).is_ok());
    // Worker B automatically inherited GitHub repo token, write access, and retention defaults!
    assert!(worker_b.providers.github_write_access());
    assert_eq!(worker_b.archive_retention(), defaults.archive_retention);
    assert!(worker_b.providers.github_repository_token().is_ok());

    // Per-worker override beats fleet default on Worker B only.
    let conn_b = worker_b.connect();
    negotiate_fleet(&conn_b);
    let custom_retention = ArchiveRetentionPolicy {
        retention_ms: Some(12 * 60 * 60 * 1000),
        force_discard_worktrees: false,
        sub_agent_retention_ms: Some(60 * 60 * 1000),
    };
    assert!(
        conn_b
            .request(RequestEnvelope::new(ClientRequest::Fleet(
                FleetRequest::SetWorkerOverrides {
                    worker_id: worker_b.fleet_worker_id(),
                    overrides: Box::new(WorkerConfigOverrides {
                        archive_retention: Some(custom_retention),
                        ..WorkerConfigOverrides::default()
                    }),
                },
            )))
            .result
            .is_ok()
    );
    assert_eq!(worker_b.archive_retention(), custom_retention);
    assert_eq!(worker_a.archive_retention(), defaults.archive_retention);

    // Revoking the device on Worker B propagates via client-gossip SyncFleetState to Worker A.
    assert!(
        conn_b
            .request(RequestEnvelope::new(ClientRequest::Fleet(
                FleetRequest::RevokeDevice { device_id },
            )))
            .result
            .is_ok()
    );
    assert!(auth_b.authenticate(&device_token).is_err());

    let (_, b_client_state, _) = worker_b.fleet_state_for_client();
    assert!(
        conn_a
            .request(RequestEnvelope::new(ClientRequest::Fleet(
                FleetRequest::SyncFleetState {
                    state: Box::new(b_client_state),
                },
            )))
            .result
            .is_ok()
    );
    assert!(
        auth_a.authenticate(&device_token).is_err(),
        "revocation gossiped from Worker B must immediately revoke device on Worker A"
    );

    // Retiring Worker B removes it from vault recipients and returns shared secret labels.
    let labels = match conn_a
        .request(RequestEnvelope::new(ClientRequest::Fleet(
            FleetRequest::RetireWorker {
                worker_id: worker_b.fleet_worker_id(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Fleet(FleetResponse::WorkerRetired {
            shared_secret_labels,
            ..
        }) => shared_secret_labels,
        other => panic!("unexpected retire response: {other:?}"),
    };
    assert!(
        labels.iter().any(|l| l.contains("GitHub")),
        "retiring a worker must report external secrets previously shared with it: {labels:?}"
    );
    let _ = fs::remove_dir_all(&root);
}
