//! In-process tests: participant identity, session roles, revocation, roster.

#[allow(unused_imports)]
use super::support::*;
use super::*;
use loom_core::{ParticipantId, ParticipantIdentity, PresenceStatus, SessionRole};
use loom_protocol::{AccessRequest, AccessResponse};

struct People {
    backend: Arc<InProcessBackend>,
    tokens: AuthTokenStore,
}

impl People {
    fn new(backend: Arc<InProcessBackend>) -> Self {
        Self {
            backend,
            tokens: AuthTokenStore::new(),
        }
    }

    /// A connection authenticated as `identity`.
    fn connect(&self, identity: &ParticipantIdentity) -> InProcessConnection {
        let issued = self
            .tokens
            .issue_for_participant(AuthorizationScope::all(), identity.clone())
            .unwrap();
        let connection = self
            .backend
            .connect_authenticated(self.tokens.authenticate(&issued.token).unwrap());
        negotiate(&connection);
        connection
    }
}

fn person(name: &str) -> ParticipantIdentity {
    ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: name.to_owned(),
    }
}

fn send(connection: &InProcessConnection, request: ClientRequest) -> Result<ServerResponse> {
    connection.request(RequestEnvelope::new(request)).result
}

fn access(connection: &InProcessConnection, request: AccessRequest) -> Result<AccessResponse> {
    match send(connection, ClientRequest::Access(request))? {
        ServerResponse::Access(response) => Ok(response),
        response => panic!("unexpected access response: {response:?}"),
    }
}

fn create_session(connection: &InProcessConnection) -> AgentSessionId {
    let workspace = match send(
        connection,
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: "Shared".to_owned(),
        }),
    )
    .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    match send(
        connection,
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Pairing".to_owned(),
        }),
    )
    .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
        response => panic!("unexpected session response: {response:?}"),
    }
}

fn rename(connection: &InProcessConnection, session_id: AgentSessionId) -> Result<ServerResponse> {
    send(
        connection,
        ClientRequest::Session(SessionRequest::RenameAgentSession {
            session_id,
            name: "Renamed".to_owned(),
        }),
    )
}

fn start_run(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> Result<ServerResponse> {
    send(
        connection,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "hello".to_owned(),
            model: deterministic_descriptor().id,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
}

fn read(connection: &InProcessConnection, session_id: AgentSessionId) -> Result<ServerResponse> {
    send(
        connection,
        ClientRequest::Session(SessionRequest::GetAgentSession { session_id }),
    )
}

fn denied(result: Result<impl std::fmt::Debug>) {
    assert_eq!(result.unwrap_err().code, ErrorCode::AuthorizationDenied);
}

#[test]
fn identity_is_bound_by_the_server_and_creators_own_their_sessions() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Björn");
    let connection = people.connect(&owner);
    assert_eq!(
        access(&connection, AccessRequest::GetCurrentParticipant).unwrap(),
        AccessResponse::CurrentParticipant {
            participant: Some(owner.clone())
        }
    );
    let operator = backend.connect();
    negotiate(&operator);
    assert_eq!(
        access(&operator, AccessRequest::GetCurrentParticipant).unwrap(),
        AccessResponse::CurrentParticipant { participant: None }
    );

    let session_id = create_session(&connection);
    let AccessResponse::SessionRoster { entries, .. } =
        access(&connection, AccessRequest::GetSessionRoster { session_id }).unwrap()
    else {
        panic!("expected a roster");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].participant, owner);
    assert_eq!(entries[0].role, SessionRole::Owner);
    assert_eq!(entries[0].presence, PresenceStatus::Online);
}

/// Adoption grants an owner only where a session has no grant at all.
#[test]
fn adoption_makes_the_signed_in_person_owner_of_sessions_without_one() {
    let backend = InProcessBackend::new();
    let adopter = person("Adopter");
    let owner = person("Owner");
    let guest = person("Guest");
    backend
        .register_participants(&[adopter.clone(), owner.clone(), guest.clone()])
        .unwrap();

    let ownerless = AgentSessionId::new();
    let owned = AgentSessionId::new();
    let shared = AgentSessionId::new();
    backend.access.add_owner(owned, owner.id);
    backend.access.add_owner(shared, owner.id);
    backend
        .access
        .grant(shared, guest.id, Some(owner.id))
        .unwrap();

    let adopted = backend
        .access
        .adopt_ownerless_sessions(adopter.id, [ownerless, owned, shared]);
    assert_eq!(adopted, vec![ownerless]);
    assert_eq!(
        backend.access.role(ownerless, adopter.id),
        Some(SessionRole::Owner)
    );

    // A session that already has an owner is untouched.
    assert_eq!(backend.access.role(owned, adopter.id), None);
    assert_eq!(
        backend
            .access
            .roster(owned)
            .iter()
            .map(|entry| (entry.participant.id, entry.role))
            .collect::<Vec<_>>(),
        vec![(owner.id, SessionRole::Owner)]
    );
    // So is a session whose grants are not an ownership: the grant entry means
    // the session already has an owner, who stays the only one.
    assert_eq!(backend.access.role(shared, adopter.id), None);
    assert_eq!(backend.access.roster(shared).len(), 2);

    // A second adoption over the same sessions changes nothing.
    assert!(
        backend
            .access
            .adopt_ownerless_sessions(adopter.id, [ownerless, owned, shared])
            .is_empty()
    );
    assert_eq!(backend.access.roster(ownerless).len(), 1);
    assert_eq!(
        backend.access.sessions_of(adopter.id),
        BTreeSet::from([ownerless])
    );
}

#[test]
fn roles_gate_reads_actions_and_access_management() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let outsider = person("Outsider");
    let owner_connection = people.connect(&owner);
    let guest_connection = people.connect(&guest);
    let outsider_connection = people.connect(&outsider);
    let session_id = create_session(&owner_connection);

    // Without a grant, neither the session nor its roster is readable, and
    // the session is absent from listings.
    denied(read(&guest_connection, session_id));
    denied(access(
        &guest_connection,
        AccessRequest::GetSessionRoster { session_id },
    ));
    let workspace_id = match read(&owner_connection, session_id).unwrap() {
        ServerResponse::Session(SessionResponse::AgentSession(session)) => session.workspace_id,
        response => panic!("unexpected session response: {response:?}"),
    };
    let listing = send(
        &guest_connection,
        ClientRequest::Workspace(WorkspaceRequest::ListWorkspaceSessions {
            workspace_id,
            include_archived: true,
        }),
    )
    .unwrap();
    assert!(matches!(
        listing,
        ServerResponse::Session(SessionResponse::AgentSessions { sessions }) if sessions.is_empty()
    ));
    let events = send(
        &guest_connection,
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        }),
    )
    .unwrap();
    assert!(matches!(
        events,
        ServerResponse::Events(EventsResponse::SessionEvents { events, .. })
            if events.iter().all(|event| event.session_id != session_id)
    ));

    // Only an owner manages access, and new grants start as observers.
    denied(access(
        &guest_connection,
        AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    ));
    let AccessResponse::SessionGrant(grant) = access(
        &owner_connection,
        AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    )
    .unwrap() else {
        panic!("expected a grant");
    };
    assert_eq!(grant.role, SessionRole::Observer);
    assert_eq!(grant.granted_by, Some(owner.id));

    // An observer reads but cannot act.
    assert!(read(&guest_connection, session_id).is_ok());
    assert!(
        access(
            &guest_connection,
            AccessRequest::GetSessionRoster { session_id }
        )
        .is_ok()
    );
    denied(start_run(&guest_connection, session_id));
    denied(rename(&guest_connection, session_id));
    denied(access(
        &guest_connection,
        AccessRequest::SetSessionRole {
            session_id,
            participant_id: guest.id,
            role: SessionRole::Owner,
        },
    ));

    // A participant acts inside runs without owner approval, but cannot
    // manage the session.
    access(
        &owner_connection,
        AccessRequest::SetSessionRole {
            session_id,
            participant_id: guest.id,
            role: SessionRole::Participant,
        },
    )
    .unwrap();
    let run_id = match start_run(&guest_connection, session_id).unwrap() {
        ServerResponse::Run(RunResponse::AgentRunStarted(run)) => run.id,
        response => panic!("unexpected run response: {response:?}"),
    };
    assert!(
        send(
            &guest_connection,
            ClientRequest::Run(RunRequest::GetAgentRun { run_id })
        )
        .is_ok()
    );
    denied(rename(&guest_connection, session_id));
    denied(access(
        &guest_connection,
        AccessRequest::RevokeSessionAccess {
            session_id,
            participant_id: owner.id,
        },
    ));
    // The outsider still reads nothing, including the run.
    denied(send(
        &outsider_connection,
        ClientRequest::Run(RunRequest::GetAgentRun { run_id }),
    ));

    // The last owner can be neither demoted nor revoked.
    assert_eq!(
        access(
            &owner_connection,
            AccessRequest::SetSessionRole {
                session_id,
                participant_id: owner.id,
                role: SessionRole::Participant,
            },
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    assert!(rename(&owner_connection, session_id).is_ok());
    await_settled_run(&owner_connection, run_id);
}

#[test]
fn revocation_stops_requests_and_signals_only_the_revoked_person() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let owner_connection = people.connect(&owner);
    let guest_connection = people.connect(&guest);
    let session_id = create_session(&owner_connection);
    access(
        &owner_connection,
        AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    )
    .unwrap();
    assert!(read(&guest_connection, session_id).is_ok());

    let guest_revoked = guest_connection.presence().unwrap().revoked();
    let owner_revoked = owner_connection.presence().unwrap().revoked();
    let AccessResponse::SessionAccessRevoked { participant_id, .. } = access(
        &owner_connection,
        AccessRequest::RevokeSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    )
    .unwrap() else {
        panic!("expected a revocation");
    };
    assert_eq!(participant_id, guest.id);
    denied(read(&guest_connection, session_id));
    assert!(read(&owner_connection, session_id).is_ok());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(1), guest_revoked.notified())
            .await
            .expect("the revoked person's connections are signalled");
        assert!(
            tokio::time::timeout(Duration::from_millis(20), owner_revoked.notified())
                .await
                .is_err()
        );
    });
}

#[test]
fn roster_merges_connections_and_tracks_disconnects() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let owner_connection = people.connect(&owner);
    let session_id = create_session(&owner_connection);
    // Granting needs the person to be known; a token file registers people
    // before their first connection.
    backend
        .register_participants(std::slice::from_ref(&guest))
        .unwrap();
    access(
        &owner_connection,
        AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    )
    .unwrap();
    let roster = |connection: &InProcessConnection| match access(
        connection,
        AccessRequest::GetSessionRoster { session_id },
    )
    .unwrap()
    {
        AccessResponse::SessionRoster { entries, .. } => entries,
        response => panic!("unexpected roster response: {response:?}"),
    };
    let entries = roster(&owner_connection);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].participant, guest);
    assert_eq!(entries[1].presence, PresenceStatus::Offline);

    let first = people.connect(&guest);
    let second = people.connect(&guest);
    let entries = roster(&owner_connection);
    assert_eq!(entries.len(), 2, "one entry per person");
    assert_eq!(entries[1].connections, 2);
    assert_eq!(entries[1].presence, PresenceStatus::Online);

    drop(first);
    // A reconnect does not add an entry.
    let reconnect = people.connect(&guest);
    let entries = roster(&owner_connection);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].connections, 2);
    drop((second, reconnect));
    let entries = roster(&owner_connection);
    assert_eq!(entries[1].connections, 0);
    assert_eq!(entries[1].presence, PresenceStatus::Offline);
    assert!(entries[1].last_active_at.is_some());
}

#[test]
fn grants_survive_a_backend_restart() {
    let directory = std::env::temp_dir().join(format!("loom-access-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("state.db");
    let owner = person("Owner");
    let guest = person("Guest");
    let session_id = {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let people = People::new(backend.clone());
        let owner_connection = people.connect(&owner);
        let _guest_connection = people.connect(&guest);
        let session_id = create_session(&owner_connection);
        access(
            &owner_connection,
            AccessRequest::GrantSessionAccess {
                session_id,
                participant_id: guest.id,
            },
        )
        .unwrap();
        access(
            &owner_connection,
            AccessRequest::SetSessionRole {
                session_id,
                participant_id: guest.id,
                role: SessionRole::Participant,
            },
        )
        .unwrap();
        backend.shutdown().unwrap();
        session_id
    };

    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let people = People::new(backend.clone());
    let guest_connection = people.connect(&guest);
    let AccessResponse::SessionRoster { entries, .. } = access(
        &guest_connection,
        AccessRequest::GetSessionRoster { session_id },
    )
    .unwrap() else {
        panic!("expected a roster");
    };
    let roles = entries
        .iter()
        .map(|entry| (entry.participant.display_name.as_str(), entry.role))
        .collect::<Vec<_>>();
    assert_eq!(
        roles,
        vec![
            ("Owner", SessionRole::Owner),
            ("Guest", SessionRole::Participant)
        ]
    );
    denied(rename(&guest_connection, session_id));
    let outsider = people.connect(&person("Outsider"));
    denied(read(&outsider, session_id));
    backend.shutdown().unwrap();
    let _ = fs::remove_dir_all(directory);
}

/// Simulates a completed device sign-in of `who` on the worker.
fn sign_in(
    backend: &InProcessBackend,
    who: &ParticipantIdentity,
    secret: &str,
) -> loom_core::ProviderCredentialMetadata {
    backend
        .provider_credentials
        .sign_in(
            backend.providers.instance_credentials().unwrap().as_ref(),
            "deterministic",
            who,
            secret.to_owned(),
        )
        .unwrap()
}

fn run_pin(
    connection: &InProcessConnection,
    run_id: loom_core::RunId,
) -> loom_core::RunCredentialPin {
    match access(connection, AccessRequest::GetRunCredential { run_id }).unwrap() {
        AccessResponse::RunCredential { pin: Some(pin), .. } => pin,
        response => panic!("unexpected run credential response: {response:?}"),
    }
}

#[test]
fn active_runs_keep_their_pinned_credential_and_secrets_stay_on_the_worker() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let owner_connection = people.connect(&owner);
    let guest_connection = people.connect(&guest);
    let session_id = create_session(&owner_connection);
    access(
        &owner_connection,
        AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    )
    .unwrap();
    access(
        &owner_connection,
        AccessRequest::SetSessionRole {
            session_id,
            participant_id: guest.id,
            role: SessionRole::Participant,
        },
    )
    .unwrap();

    let credential = sign_in(&backend, &owner, "owner-secret-v1");
    let guest_credential = sign_in(&backend, &guest, "guest-secret-v1");
    // Only the owner selects, and only a credential they hold.
    denied(access(
        &guest_connection,
        AccessRequest::SelectSessionCredential {
            session_id,
            credential_id: guest_credential.id,
        },
    ));
    denied(access(
        &owner_connection,
        AccessRequest::SelectSessionCredential {
            session_id,
            credential_id: guest_credential.id,
        },
    ));
    access(
        &owner_connection,
        AccessRequest::SelectSessionCredential {
            session_id,
            credential_id: credential.id,
        },
    )
    .unwrap();
    // Anyone with access sees whose account runs will use, before a run.
    let AccessResponse::SessionCredential {
        credential: Some(selected),
        ..
    } = access(
        &guest_connection,
        AccessRequest::GetSessionCredential { session_id },
    )
    .unwrap()
    else {
        panic!("expected a selected credential");
    };
    assert_eq!(
        (selected.owner_label.as_str(), selected.version),
        ("Owner", 1)
    );
    // Listings show only the caller's own credentials.
    let AccessResponse::ProviderCredentials { credentials } =
        access(&guest_connection, AccessRequest::ListProviderCredentials).unwrap()
    else {
        panic!("expected credentials");
    };
    assert_eq!(credentials.len(), 1);
    assert_eq!(credentials[0].id, guest_credential.id);

    // A participant starts the run; it pins the owner's selected version.
    let run_id = match start_run(&guest_connection, session_id).unwrap() {
        ServerResponse::Run(RunResponse::AgentRunStarted(run)) => run.id,
        response => panic!("unexpected run response: {response:?}"),
    };
    // Later sign-ins by anyone, and a new owner sign-in, do not move the pin.
    sign_in(&backend, &guest, "guest-secret-v2");
    let newer = sign_in(&backend, &owner, "owner-secret-v2");
    assert_eq!((newer.id, newer.version), (credential.id, 2));
    drop(owner_connection);
    let pin = run_pin(&guest_connection, run_id);
    assert_eq!(pin.credential_id, Some(credential.id));
    assert_eq!(pin.version, Some(1));
    assert_eq!(pin.owner, Some(owner.id));
    assert_eq!(pin.owner_label, "Owner");
    await_settled_run(&guest_connection, run_id);
    assert_eq!(run_pin(&guest_connection, run_id).version, Some(1));

    // No secret appears in responses or session events.
    let events = send(
        &guest_connection,
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(session_id),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        }),
    )
    .unwrap();
    let serialized = format!(
        "{}{}{}",
        serde_json::to_string(&events).unwrap(),
        serde_json::to_string(&pin).unwrap(),
        serde_json::to_string(&selected).unwrap()
    );
    for secret in [
        "owner-secret-v1",
        "owner-secret-v2",
        "guest-secret-v1",
        "guest-secret-v2",
    ] {
        assert!(!serialized.contains(secret), "{secret} leaked");
    }
}

#[test]
fn a_revoked_or_missing_credential_is_an_explicit_authentication_error() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let owner_connection = people.connect(&owner);
    let session_id = create_session(&owner_connection);
    let credential = sign_in(&backend, &owner, "owner-secret");
    access(
        &owner_connection,
        AccessRequest::SelectSessionCredential {
            session_id,
            credential_id: credential.id,
        },
    )
    .unwrap();
    let other = person("Other");
    denied(access(
        &people.connect(&other),
        AccessRequest::RevokeProviderCredential {
            credential_id: credential.id,
        },
    ));
    access(
        &owner_connection,
        AccessRequest::RevokeProviderCredential {
            credential_id: credential.id,
        },
    )
    .unwrap();
    // The run does not fall back to the worker credential.
    let error = start_run(&owner_connection, session_id).unwrap_err();
    assert_eq!(error.code, ErrorCode::ProviderAuthentication);
    assert!(error.message.contains("revoked"), "{}", error.message);
    // A revoked credential cannot be selected again.
    assert_eq!(
        access(
            &owner_connection,
            AccessRequest::SelectSessionCredential {
                session_id,
                credential_id: credential.id,
            },
        )
        .unwrap_err()
        .code,
        ErrorCode::ProviderAuthentication
    );
}

/// A list of sessions reads each session's first source in one answer, and
/// names only the sessions the caller may read.
#[test]
fn a_session_source_list_names_only_readable_sessions() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let owner_connection = people.connect(&owner);
    let guest_connection = people.connect(&guest);
    let granted = create_session(&owner_connection);
    let withheld = create_session(&owner_connection);
    access(
        &owner_connection,
        AccessRequest::GrantSessionAccess {
            session_id: granted,
            participant_id: guest.id,
        },
    )
    .unwrap();

    // A session the caller may not read is left out instead of being named.
    let listed = send(
        &guest_connection,
        ClientRequest::Repository(RepositoryRequest::ListSessionSources {
            session_ids: vec![withheld],
        }),
    )
    .unwrap();
    assert!(
        matches!(
            &listed,
            ServerResponse::Repository(RepositoryResponse::SessionSources { sources })
                if sources.is_empty()
        ),
        "{listed:?}"
    );

    let listed = send(
        &guest_connection,
        ClientRequest::Repository(RepositoryRequest::ListSessionSources {
            session_ids: vec![granted, withheld],
        }),
    );
    let Ok(ServerResponse::Repository(RepositoryResponse::SessionSources { sources })) = listed
    else {
        panic!("expected a source listing: {listed:?}");
    };
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].session_id, granted);
    assert_eq!(sources[0].source, None, "the session has no source yet");

    // The owner reads both its sessions, and one with no source answers so.
    let listed = send(
        &owner_connection,
        ClientRequest::Repository(RepositoryRequest::ListSessionSources {
            session_ids: vec![granted, withheld],
        }),
    );
    let Ok(ServerResponse::Repository(RepositoryResponse::SessionSources { sources })) = listed
    else {
        panic!("expected a source listing: {listed:?}");
    };
    assert_eq!(sources.len(), 2);
    assert!(sources.iter().all(|source| source.source.is_none()));
}

#[test]
fn only_owners_browse_repositories_and_only_operators_configure_providers() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let owner_connection = people.connect(&owner);
    let guest_connection = people.connect(&guest);
    let session_id = create_session(&owner_connection);
    access(
        &owner_connection,
        AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: guest.id,
        },
    )
    .unwrap();
    access(
        &owner_connection,
        AccessRequest::SetSessionRole {
            session_id,
            participant_id: guest.id,
            role: SessionRole::Participant,
        },
    )
    .unwrap();

    for request in [
        RepositoryRequest::SearchGitHubRepositories {
            query: "loom".to_owned(),
            session_id: Some(session_id),
        },
        RepositoryRequest::SearchGitHubRepositories {
            query: "loom".to_owned(),
            session_id: None,
        },
        RepositoryRequest::ListClonedRepositories,
        RepositoryRequest::AttachSessionRepository {
            session_id,
            source: "https://github.com/bearmuckle/loom.git".to_owned(),
            path: "loom".to_owned(),
            revision: None,
            reuse_local: false,
        },
    ] {
        denied(send(&guest_connection, ClientRequest::Repository(request)));
    }
    // A participant still reads the session's attached checkouts.
    assert!(
        send(
            &guest_connection,
            ClientRequest::Repository(RepositoryRequest::ListSessionRepositories { session_id }),
        )
        .is_ok()
    );
    // The owner passes the role check; the search then fails only because no
    // GitHub credential is configured on this worker.
    let owner_search = send(
        &owner_connection,
        ClientRequest::Repository(RepositoryRequest::SearchGitHubRepositories {
            query: "loom".to_owned(),
            session_id: Some(session_id),
        }),
    );
    assert_ne!(
        owner_search.unwrap_err().code,
        ErrorCode::AuthorizationDenied
    );

    // Worker-wide provider configuration is for operators only.
    for request in [
        ProviderRequest::ConfigureGitHubCopilot {
            access_token: "token".to_owned(),
        },
        ProviderRequest::ConfigureGitHubRepository {
            access_token: "token".to_owned(),
        },
        ProviderRequest::ConfigureGitHubWriteAccess { enabled: true },
        ProviderRequest::RemoveApiKeyProvider {
            provider_id: loom_model::ProviderId::new("openai"),
        },
    ] {
        denied(send(&owner_connection, ClientRequest::Provider(request)));
    }

    // A device sign-in's status is visible to its initiator and operators.
    let now = std::time::Instant::now();
    backend
        .credentials
        .begin_pending_for(
            "owner-login".to_owned(),
            now,
            Duration::from_secs(300),
            8,
            now + Duration::from_secs(600),
            Some(owner.id),
        )
        .unwrap();
    let status = |connection: &InProcessConnection| {
        send(
            connection,
            ClientRequest::Provider(ProviderRequest::GetGitHubCopilotLoginStatus {
                login_id: "owner-login".to_owned(),
            }),
        )
    };
    assert!(status(&owner_connection).is_ok());
    assert_eq!(
        status(&guest_connection).unwrap_err().code,
        ErrorCode::NotFound
    );
    let operator = backend.connect();
    negotiate(&operator);
    assert!(status(&operator).is_ok());
}

fn request_access(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
    role: SessionRole,
    note: Option<&str>,
) -> Result<loom_core::SessionAccessRequest> {
    match access(
        connection,
        AccessRequest::RequestSessionAccess {
            session_id,
            requested_role: role,
            note: note.map(str::to_owned),
        },
    )? {
        AccessResponse::SessionAccessRequestPending(request) => Ok(request),
        response => panic!("unexpected request response: {response:?}"),
    }
}

fn pending(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> Result<Vec<loom_core::SessionAccessRequest>> {
    match access(
        connection,
        AccessRequest::ListSessionAccessRequests { session_id },
    )? {
        AccessResponse::SessionAccessRequests { requests, .. } => Ok(requests),
        response => panic!("unexpected list response: {response:?}"),
    }
}

/// Access-request events a connection sees on the cross-session stream. A
/// requester without a grant cannot read the session feed, so the request
/// events filed by them are delivered there.
fn request_events(connection: &InProcessConnection) -> Vec<ServerEvent> {
    match send(
        connection,
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        }),
    )
    .unwrap()
    {
        ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) => events
            .into_iter()
            .map(|event| event.event)
            .filter(|event| {
                matches!(
                    event,
                    ServerEvent::SessionAccessRequested { .. }
                        | ServerEvent::SessionAccessRequestResolved { .. }
                )
            })
            .collect(),
        response => panic!("unexpected events response: {response:?}"),
    }
}

#[test]
fn access_requests_are_filed_listed_and_decided_by_owners() {
    use loom_core::{AccessRequestDecision, Author, CollaborationEntryKind};

    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");
    let other = person("Other");
    let owner_connection = people.connect(&owner);
    let guest_connection = people.connect(&guest);
    let other_connection = people.connect(&other);
    let session_id = create_session(&owner_connection);

    // An operator connection has no identity to request with.
    let operator = backend.connect();
    negotiate(&operator);
    assert_eq!(
        request_access(&operator, session_id, SessionRole::Observer, None)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    // An owner already holds every role.
    assert!(request_access(&owner_connection, session_id, SessionRole::Owner, None).is_err());

    // A person without a grant may ask; asking again replaces the request.
    let first = request_access(
        &guest_connection,
        session_id,
        SessionRole::Observer,
        Some("hi"),
    )
    .unwrap();
    let request = request_access(
        &guest_connection,
        session_id,
        SessionRole::Participant,
        Some("  pairing on #25  "),
    )
    .unwrap();
    assert_eq!(request.id, first.id);
    assert_eq!(request.participant, guest);
    assert_eq!(request.note.as_deref(), Some("pairing on #25"));
    assert_eq!(
        request_access(
            &guest_connection,
            session_id,
            SessionRole::Observer,
            Some(&"x".repeat(loom_core::MAX_ACCESS_REQUEST_NOTE_BYTES + 1)),
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidRequest
    );

    // Only owners list and decide.
    denied(pending(&guest_connection, session_id));
    assert_eq!(
        pending(&owner_connection, session_id).unwrap(),
        vec![request.clone()]
    );
    denied(access(
        &guest_connection,
        AccessRequest::ApproveSessionAccessRequest {
            session_id,
            request_id: request.id,
            role: None,
        },
    ));
    // Someone else cannot withdraw it.
    assert_eq!(
        access(
            &other_connection,
            AccessRequest::WithdrawSessionAccessRequest {
                session_id,
                request_id: request.id,
            },
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );

    // Owners and the requester see the request event; others do not.
    assert!(matches!(
        request_events(&owner_connection).last(),
        Some(ServerEvent::SessionAccessRequested { request: seen }) if *seen == request
    ));
    assert!(!request_events(&guest_connection).is_empty());
    assert!(request_events(&other_connection).is_empty());

    // Approval applies the requested role and is attributed history.
    let AccessResponse::SessionAccessRequestResolved {
        decision, grant, ..
    } = access(
        &owner_connection,
        AccessRequest::ApproveSessionAccessRequest {
            session_id,
            request_id: request.id,
            role: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a resolution");
    };
    assert_eq!(
        decision,
        AccessRequestDecision::Approved {
            role: SessionRole::Participant
        }
    );
    assert_eq!(grant.unwrap().role, SessionRole::Participant);
    assert!(pending(&owner_connection, session_id).unwrap().is_empty());
    assert!(matches!(
        request_events(&guest_connection).last(),
        Some(ServerEvent::SessionAccessRequestResolved { decision, .. })
            if *decision == AccessRequestDecision::Approved { role: SessionRole::Participant }
    ));
    let history = match send(
        &owner_connection,
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(session_id),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        }),
    )
    .unwrap()
    {
        ServerResponse::Events(EventsResponse::SessionEvents { events, .. })
        | ServerResponse::Events(EventsResponse::SessionEventsSnapshot { events, .. }) => events,
        response => panic!("unexpected events response: {response:?}"),
    };
    let decided = history
        .iter()
        .find_map(|event| match &event.event {
            ServerEvent::Collaboration { entry } => match &entry.kind {
                CollaborationEntryKind::AccessRequestDecided { participant, .. } => {
                    Some((entry.author.clone(), participant.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .expect("the approval is recorded");
    assert_eq!(
        decided,
        (
            Author::Participant {
                participant: owner.clone(),
                role: SessionRole::Owner
            },
            guest.clone()
        )
    );

    // A denial leaves access unchanged; a withdrawal removes the request.
    let promotion =
        request_access(&guest_connection, session_id, SessionRole::Owner, None).unwrap();
    let AccessResponse::SessionAccessRequestResolved {
        decision, grant, ..
    } = access(
        &owner_connection,
        AccessRequest::DenySessionAccessRequest {
            session_id,
            request_id: promotion.id,
            reason: Some("not yet".to_owned()),
        },
    )
    .unwrap()
    else {
        panic!("expected a resolution");
    };
    assert_eq!(
        decision,
        AccessRequestDecision::Denied {
            reason: Some("not yet".to_owned())
        }
    );
    assert!(grant.is_none());
    denied(rename(&guest_connection, session_id));
    let again = request_access(&other_connection, session_id, SessionRole::Observer, None).unwrap();
    assert!(matches!(
        access(
            &other_connection,
            AccessRequest::WithdrawSessionAccessRequest {
                session_id,
                request_id: again.id,
            },
        )
        .unwrap(),
        AccessResponse::SessionAccessRequestResolved {
            decision: AccessRequestDecision::Withdrawn,
            ..
        }
    ));
    assert!(pending(&owner_connection, session_id).unwrap().is_empty());
    assert_eq!(
        access(
            &owner_connection,
            AccessRequest::DenySessionAccessRequest {
                session_id,
                request_id: again.id,
                reason: None,
            },
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
}

#[test]
fn pending_access_requests_survive_a_backend_restart() {
    let directory =
        std::env::temp_dir().join(format!("loom-access-request-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("state.db");
    let owner = person("Owner");
    let guest = person("Guest");
    let (session_id, request) = {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let people = People::new(backend.clone());
        let owner_connection = people.connect(&owner);
        let guest_connection = people.connect(&guest);
        let session_id = create_session(&owner_connection);
        let request = request_access(
            &guest_connection,
            session_id,
            SessionRole::Participant,
            Some("note"),
        )
        .unwrap();
        backend.shutdown().unwrap();
        (session_id, request)
    };
    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let people = People::new(backend.clone());
    let owner_connection = people.connect(&owner);
    assert_eq!(
        pending(&owner_connection, session_id).unwrap(),
        vec![request.clone()]
    );
    access(
        &owner_connection,
        AccessRequest::ApproveSessionAccessRequest {
            session_id,
            request_id: request.id,
            role: Some(SessionRole::Observer),
        },
    )
    .unwrap();
    let guest_connection = people.connect(&guest);
    assert!(read(&guest_connection, session_id).is_ok());
    denied(start_run(&guest_connection, session_id));
    backend.shutdown().unwrap();
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn a_named_administrator_configures_the_worker_like_an_operator() {
    let backend = InProcessBackend::new();
    backend.set_github_sign_in_config(
        crate::services::identity::GitHubSignInConfig::default().with_admins(["owner".to_owned()]),
    );
    let people = People::new(backend.clone());
    let admin = people.connect(&person("Owner"));
    let other = people.connect(&person("Guest"));
    let write_access =
        || ClientRequest::Provider(ProviderRequest::ConfigureGitHubWriteAccess { enabled: true });
    // The login is matched case-insensitively and only for the named person.
    assert!(send(&admin, write_access()).is_ok());
    assert_eq!(
        send(&other, write_access()).unwrap_err().code,
        ErrorCode::AuthorizationDenied
    );
    assert!(
        send(
            &admin,
            ClientRequest::Provider(ProviderRequest::GetGitHubWriteAccess)
        )
        .is_ok()
    );
}

#[test]
fn pre_login_sign_in_enforces_session_roles_admin_guards_and_host_fs_isolation() {
    let backend = InProcessBackend::new();
    let people = People::new(backend.clone());
    let owner = person("Owner");
    let guest = person("Guest");

    let owner_conn = people.connect(&owner);
    let owner_session = create_session(&owner_conn);

    // Simulate a remote pre-login socket that completed GitHub sign-in on the
    // same connection (so `auth_session()` is still `None`, only `participant`
    // is bound).
    let pre_login_guest = backend.connect_pre_login();
    negotiate(&pre_login_guest);
    pre_login_guest.bind_participant(guest.clone()).unwrap();
    let guest_session = create_session(&pre_login_guest);

    // 1. Pre-login signed-in guest MUST NOT bypass session-role checks on
    //    another person's session.
    denied(read(&pre_login_guest, owner_session));
    denied(rename(&pre_login_guest, owner_session));
    assert!(read(&pre_login_guest, guest_session).is_ok());

    // 2. Non-admin participants (both pre-login and person-token) cannot mutate
    //    worker-wide providers, archive retention, or workspace settings.
    let workspace_id = backend
        .sessions()
        .unwrap()
        .get(guest_session)
        .unwrap()
        .workspace_id;
    let admin_requests = || {
        vec![
            ClientRequest::Provider(ProviderRequest::ConfigureOpenAiCompatibleProvider {
                provider_id: loom_model::ProviderId::new("custom"),
                endpoint: "https://example.invalid/v1".to_owned(),
                models: vec![ModelId::new("gpt-4.1")],
            }),
            ClientRequest::Provider(ProviderRequest::RemoveProvider {
                provider_id: loom_model::ProviderId::new("custom"),
            }),
            ClientRequest::Control(ControlRequest::SetArchiveRetentionPolicy {
                policy: loom_core::ArchiveRetentionPolicy::default(),
            }),
            ClientRequest::Workspace(WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                workspace_id,
                config: loom_core::WorkspaceConfig::default(),
            }),
            ClientRequest::Workspace(WorkspaceRequest::RenameWorkspace {
                workspace_id,
                name: "Hijacked".to_owned(),
            }),
        ]
    };
    let token_guest = people.connect(&guest);
    for req in admin_requests() {
        denied(send(&pre_login_guest, req));
    }
    for req in admin_requests() {
        denied(send(&token_guest, req));
    }

    // 3. Non-admin participants cannot attach or import arbitrary local paths
    //    from the worker host filesystem even on a session they own.
    let host_dir = std::env::temp_dir().display().to_string();
    for conn in [&pre_login_guest, &token_guest] {
        for req in [
            ClientRequest::Filesystem(FilesystemRequest::AttachSessionDirectory {
                session_id: guest_session,
                source: host_dir.clone(),
                path: "mounted".to_owned(),
            }),
            ClientRequest::Filesystem(FilesystemRequest::ImportSessionDirectory {
                session_id: guest_session,
                source: host_dir.clone(),
                path: "imported".to_owned(),
            }),
            ClientRequest::Repository(RepositoryRequest::AttachSessionRepository {
                session_id: guest_session,
                source: host_dir.clone(),
                path: "local-repo".to_owned(),
                revision: None,
                reuse_local: false,
            }),
        ] {
            let err = send(conn, req).unwrap_err();
            assert_eq!(err.code, ErrorCode::WorkspaceAccessDenied, "{err:?}");
        }
    }
}
