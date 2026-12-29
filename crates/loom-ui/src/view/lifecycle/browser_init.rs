use super::*;
#[cfg(target_family = "wasm")]
use crate::connection::resume_github_identity_async;
#[cfg(target_family = "wasm")]
use crate::preferences::UiPreferences;

impl LoomView {
    /// The canned multi-user state the browser demo shows without a worker.
    ///
    /// A demo page has no backend, so nothing answers the roster request and
    /// nothing records a shared history. This builds the projection a shared
    /// session would have: the person viewing the demo as its owner, one other
    /// person on the roster, a direction the other person gave the agent, and
    /// peer chat between the two of them.
    #[cfg(target_family = "wasm")]
    fn demo_multi_user_state(
        session_id: AgentSessionId,
        timestamp: loom_core::Timestamp,
    ) -> (crate::collaboration::CollaborationState, Vec<TimelineItem>) {
        use loom_core::{
            Author, CollaborationEntry, CollaborationEntryKind, ParticipantIdentity, Recipient,
            RosterEntry, SessionRole, github_participant_id,
        };

        let me = ParticipantIdentity {
            id: github_participant_id(141_030),
            display_name: "mara-voss".to_owned(),
        };
        let sam = ParticipantIdentity {
            id: github_participant_id(141_031),
            display_name: "sam-rivera".to_owned(),
        };
        let direction = "Add cursor pagination to the sessions list.";
        let collaboration = crate::collaboration::CollaborationState {
            identity_loaded: true,
            identity: Some(me.clone()),
            support: crate::collaboration::CollaborationSupport::Supported,
            roster_session: Some(session_id),
            roster: vec![
                RosterEntry {
                    participant: me.clone(),
                    role: SessionRole::Owner,
                    presence: loom_protocol::PresenceStatus::Online,
                    connections: 2,
                    last_active_at: None,
                },
                RosterEntry {
                    participant: sam.clone(),
                    role: SessionRole::Participant,
                    presence: loom_protocol::PresenceStatus::Online,
                    connections: 1,
                    last_active_at: None,
                },
            ],
            // The agent-directed direction below is a `User` row; the author
            // is what names its sender instead of "You".
            message_authors: vec![(
                direction.to_owned(),
                Author::Participant {
                    participant: me.clone(),
                    role: SessionRole::Owner,
                },
            )],
            ..Default::default()
        };
        let timeline = vec![
            TimelineItem::User(direction.to_owned()),
            TimelineItem::Assistant(AssistantTurn::text(
                "Added cursor pagination to the sessions list. The list keeps its place while a \
                 run streams.",
            )),
            TimelineItem::Collaboration(Box::new(CollaborationEntry {
                session_id,
                run_id: None,
                author: Author::Participant {
                    participant: me,
                    role: SessionRole::Owner,
                },
                recipient: Recipient::People,
                kind: CollaborationEntryKind::PeerMessage {
                    text: "@sam-rivera can you take the reconnect test?".to_owned(),
                },
                revision: None,
                created_at: timestamp,
            })),
            TimelineItem::Collaboration(Box::new(CollaborationEntry {
                session_id,
                run_id: None,
                author: Author::Participant {
                    participant: sam,
                    role: SessionRole::Participant,
                },
                recipient: Recipient::People,
                kind: CollaborationEntryKind::PeerMessage {
                    text: "@mara-voss sure, running it on the cursor branch now.".to_owned(),
                },
                revision: None,
                created_at: timestamp,
            })),
        ];
        (collaboration, timeline)
    }

    /// The worker section the browser demo shows in the sidebar.
    ///
    /// A session with no worker reads as one whose worker was removed, which is
    /// what a demo page would otherwise look like. This gives the canned
    /// session a worker to belong to, named for what it is. It carries no
    /// connection, so nothing polls it and nothing can fail on it.
    #[cfg(target_family = "wasm")]
    fn demo_worker_node() -> WorkerNodeEntry {
        WorkerNodeEntry {
            id: 0,
            status: loom_protocol::WorkerNodeStatus {
                node_id: String::new(),
                name: "loom-demo".to_owned(),
                online: true,
                capabilities: loom_core::CapabilitySet::default(),
                resources: loom_protocol::WorkerNodeResources {
                    cpu_count: 12,
                    cpu_usage_percent: Some(23),
                    memory_usage_percent: Some(41),
                    memory_total_bytes: Some(32 * 1024 * 1024 * 1024),
                    memory_available_bytes: Some(19 * 1024 * 1024 * 1024),
                    disk_total_bytes: Some(512 * 1024 * 1024 * 1024),
                    disk_available_bytes: Some(128 * 1024 * 1024 * 1024),
                },
            },
            is_local: false,
            remote_startup: false,
            url: None,
            connection: None,
            connection_state: WorkerConnectionState::Connected,
            connection_detail: None,
            severe_load_streak: 0,
        }
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn new_browser_disconnected(
        options: &BrowserOptions,
        startup_error: Option<String>,
        focus_handle: FocusHandle,
    ) -> Self {
        let connection = ClientConnection::Disconnected;
        let backend = BackendWorker::spawn(connection.clone());
        let workspace_id = WorkspaceId::new();
        let timestamp = loom_core::Timestamp::from_unix_millis(0);
        let demo_mode = options.demo();
        // A demo session is not a worker's session, so it has no history to age
        // from. These ages read as a session that was opened a few minutes ago
        // and touched since, instead of the epoch a placeholder carries.
        let demo_age = |millis: u64| {
            loom_core::Timestamp::from_unix_millis(
                loom_core::Timestamp::now()
                    .as_unix_millis()
                    .saturating_sub(millis),
            )
        };
        let active_session = AgentSessionSnapshot {
            id: AgentSessionId::new(),
            workspace_id,
            name: if demo_mode {
                "Demo conversation"
            } else {
                "No worker connected"
            }
            .to_owned(),
            goal: None,
            state: AgentSessionState::Idle,
            created_at: if demo_mode {
                demo_age(9 * 60_000)
            } else {
                timestamp
            },
            updated_at: if demo_mode {
                demo_age(2 * 60_000)
            } else {
                timestamp
            },
            // The placeholder is not a worker's session, so nothing chose its
            // name; it reads like any session written before titles existed.
            title_source: loom_core::SessionTitleSource::Auto,
            backend: None,
        };
        let node_input_initial = options.remote().trim().to_owned();
        let node_token_initial = options.token().trim().to_owned();
        let preferences = UiPreferences::load();
        let demo_session =
            demo_mode.then(|| Self::demo_multi_user_state(active_session.id, timestamp));
        // The demo's timeline is set below with the session fields; its
        // collaboration state is assigned after the literal so the shared
        // defaults stay in one place.
        let (demo_collaboration, demo_timeline) = demo_session.unzip();

        let mut view = Self {
            connected: demo_mode,
            unsigned_nodes: BTreeSet::new(),
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available: false,
            github_login_node_id: None,
            browser_demo_mode: demo_mode,
            backend,
            connection,
            server_protocol_version: None,
            backend_endpoint: (!options.remote().is_empty()).then(|| options.remote().to_owned()),
            browser_client: true,
            default_backend_node_id: String::new(),
            node_backends: BTreeMap::new(),
            node_names: if demo_mode {
                BTreeMap::from([(String::new(), "loom-demo".to_owned())])
            } else {
                BTreeMap::new()
            },
            session_node_ids: BTreeMap::new(),
            workspace_id,
            workspaces: Vec::new(),
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: false,
            local_current_directory: None,
            sessions: if demo_mode {
                vec![active_session.clone()]
            } else {
                Vec::new()
            },
            project_snapshot: None,
            project_tree_snapshots: Vec::new(),
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: preferences.notifications,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources: BTreeMap::new(),
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session,
            active_run: None,
            active_run_id: None,
            context_inspection: None,
            default_model: if demo_mode {
                ModelId::new("deterministic/demo")
            } else {
                ModelId::new("default")
            },
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            session_composer_drafts: BTreeMap::new(),
            sync_composer_draft_on_render: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: Default::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model: if demo_mode {
                ModelId::new("deterministic/demo")
            } else {
                ModelId::new("default")
            },
            models: if demo_mode {
                vec![ModelId::new("deterministic/demo")]
            } else {
                Vec::new()
            },
            default_models: if demo_mode {
                vec![ModelId::new("deterministic/demo")]
            } else {
                Vec::new()
            },
            node_model_catalogs: BTreeMap::new(),
            node_model_provider_names: BTreeMap::new(),
            model_catalog_node_id: None,
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            // A configured page bootstraps at once and shows only the startup
            // screen; an unconfigured page is onboarded by the welcome dialog,
            // whose button opens Settings. Neither first frame starts on the
            // settings dialog, which would cover the startup screen.
            covering_surface: browser_startup_covering_surface(),
            archived_sessions: ArchivedSessionsState::default(),
            provider_add_form: ProviderAddForm::default(),
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            theme_choice: preferences.theme_choice,
            font_scale_percent: preferences.font_scale_percent,
            show_reasoning: preferences.show_reasoning,
            output_detail: preferences.output_detail,
            show_issue_references: preferences.show_issue_references,
            show_pull_request_references: preferences.show_pull_request_references,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: demo_timeline.unwrap_or_default(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            pending_approval: None,
            pending_input: None,
            collaboration: crate::collaboration::CollaborationState::default(),
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: AgentSessionState::Idle,
            run_state: None,
            review: ReviewState::default(),
            session_repositories: Vec::new(),
            session_directories: Vec::new(),
            selected_repository_id: None,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            archive_confirm_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace: demo_mode,
            login_enabled: false,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: 0,
            worker_nodes: demo_mode.then(Self::demo_worker_node).into_iter().collect(),
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config: WorkspaceConfig::default(),
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            browser_failover_urls: options.failover_urls().to_vec(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            phone_settings_scroll: gpui_kit::ScrollHandle::new(),
            browser_back_guard: None,
            browser_online_guard: None,
            browser_close_watcher_generation: 0,
            browser_reconnect_generation: 0,
            silent_reconnect_in_flight: false,
            node_input_initial,
            node_token_initial,
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_workspace: options.workspace().map(str::to_owned),
            browser_model: options.model().cloned(),
            browser_session: options.session().map(str::to_owned),
            browser_window_initialized: true,
            browser_resume_in_flight: false,
            browser_startup_error: startup_error,
            browser_starting: options.is_configured() && !options.demo(),
            browser_connection_lost: None,
        };
        view.collaboration = demo_collaboration.unwrap_or_default();
        view
    }

    /// Builds the view for the browser client: connects to a remote backend
    /// over the in-page WebSocket transport and resolves the same project /
    /// session / model state that native's remote-mode bootstrap resolves,
    /// using the `_async` request helpers since nothing may block the page's
    /// single JS thread.
    ///
    /// Everything the first workspace frame shows is resolved here, including
    /// every workspace's sessions, the project snapshots that group them, and
    /// the sources of the project the client lands on. The caller still opens
    /// that session once the view is mounted, because the conversation load
    /// needs a `Context`, but the view it mounts already describes the
    /// workspace it is about to show.
    #[cfg(target_family = "wasm")]
    pub(crate) async fn try_new_browser(
        options: &BrowserOptions,
        focus_handle: FocusHandle,
    ) -> Result<Self, LoomError> {
        if worker_url_embeds_credential(options.remote()) {
            return Err(LoomError::invalid_request(
                "remote URL must not contain credentials; provide the access token separately",
            ));
        }
        let remote = options.remote().trim();
        // The durable key of the worker this page reaches: the kept sign-in and
        // the remembered identity are stored under it.
        let identity_key =
            crate::identity_store::worker_key((!remote.is_empty()).then_some(remote));
        // A page with no operator token replays the GitHub sign-in the client
        // kept for this worker. The browser reports a refused credential only as
        // a closed socket, so the connect itself retries once without it.
        let (connection, negotiation) =
            connect_browser(options.remote(), options.token(), &identity_key)
                .await
                .map_err(BrowserConnectFailure::into_error)?;
        let mut cleanup_guard = ConnectionCleanupGuard::new(connection.clone());
        let node_status = worker_node_status_async(&connection, None).await?;
        let github_sign_in_available = negotiation
            .capabilities
            .contains(loom_core::Capability::GitHubSignIn);
        // A page that names a worker but no token connects unsigned: the worker
        // accepts it as pre-login, so there is no workspace to load until the
        // person signs in.
        let unsigned = options.token().trim().is_empty();
        let participant = current_participant_async(&connection).await?;
        // A connection accepted without a credential cannot resume a person, so
        // the stored participant is kept as a hint for the sign-in prompt
        // instead; a signed connection resumes it as before.
        let mut remembered = None;
        if participant.is_none()
            && let Some(saved) = crate::identity_store::load(&identity_key)
        {
            if unsigned {
                remembered = Some(saved);
            } else {
                match resume_github_identity_async(&connection, saved.id).await {
                    Ok(Some(_)) => {}
                    Ok(None) => crate::identity_store::clear(&identity_key),
                    Err(error) => log::debug!(
                        "[loom-ui] could not resume the GitHub identity for worker '{}': {}",
                        identity_key,
                        error.message
                    ),
                }
            }
        }
        let default_backend_node_id = node_status.node_id.clone();
        let pre_login = unsigned && participant.is_none();
        if pre_login {
            if let Err(error) = options.persist_connection() {
                log::warn!("[loom-ui] could not save the bootstrap worker config: {error}");
            }
            cleanup_guard.disarm();
            let mut view = Self::new_pre_login(
                connection,
                node_status,
                WorkspaceConfig::default(),
                Some(negotiation.protocol_version),
                (!options.remote().is_empty()).then(|| options.remote().to_owned()),
                github_sign_in_available,
                false,
                true,
                focus_handle,
            );
            if let Some(identity) = remembered {
                view.remember_identity(default_backend_node_id, identity);
            }
            return Ok(view);
        }
        let mut workspaces = list_workspaces_async(&connection).await?;
        let workspace = match active_workspace(&workspaces) {
            Some(workspace) => workspace.clone(),
            None => {
                let workspace = create_workspace_async(&connection, "Default").await?;
                workspaces.push(workspace.clone());
                workspace
            }
        };
        let workspace_id = workspace.id;
        let workspace_config = workspace_config_async(&connection, workspace_id).await?;
        let mut worker_nodes = initial_worker_nodes(
            node_status,
            connection.clone(),
            &workspace_config,
            Some(options.remote()),
        );
        if let Err(error) = options.persist_connection() {
            worker_nodes[0].connection_detail = Some(worker_connection_failure_detail(
                WorkerConnectionStage::BootstrapSave,
                &error,
                Some(options.token()),
            ));
        }
        // A worker keeps its projects under its own workspaces, so the list is
        // read from all of them: reading only the home workspace made the rest
        // of the sidebar appear a moment after the workspace did.
        let mut sessions = Vec::new();
        for workspace in &workspaces {
            sessions.extend(list_workspace_sessions_async(&connection, workspace.id).await?);
        }
        // Newest activity first, which is the order the landing project is
        // chosen from; the sidebar orders its own rows.
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let workspace_root = options.workspace().map(PathBuf::from).unwrap_or_default();
        // A project is created only for a page that named a source, and only
        // when the worker has none at all; otherwise the client opens what is
        // already there.
        if sessions.is_empty() && options.workspace().is_some() {
            let created = create_session_in_workspace_async(
                &connection,
                workspace_id,
                session_name_for_path(&workspace_root)
                    .as_deref()
                    .unwrap_or("New session"),
            )
            .await?;
            if !workspace_root.as_os_str().is_empty() {
                attach_session_repository_async(
                    &connection,
                    created.id,
                    &workspace_root.display().to_string(),
                    "repo",
                )
                .await?;
            }
            sessions.push(created);
        }
        // One request per project covers its root and every delegated agent, so
        // loading these before the first frame keeps a sub-agent session from
        // painting as a project of its own and then moving under its project.
        let projects = load_project_snapshots(&connection, &sessions).await;
        // A link names one session and wins over the landing choice, including
        // a delegated sub-agent's transcript. An id the worker does not list
        // (unknown, archived, or another worker's) leaves the landing session
        // in place and is reported instead of opening an empty workspace.
        let (linked, session_notice) = linked_session(&sessions, options.session());
        // The most recently active session is often a delegated sub-agent, so
        // the client opens the project that owns it rather than its transcript.
        let session = linked
            .or_else(|| landing_session(&sessions, &projects))
            .unwrap_or_else(|| empty_session_snapshot(workspace_id));
        let project_snapshot = projects
            .iter()
            .find(|project| {
                project.root_session_id == session.id
                    || project
                        .agents
                        .iter()
                        .any(|agent| agent.session_id == session.id)
            })
            .cloned();
        // The header and the landing project's row show the session's sources,
        // so they are read with the rest of the startup state instead of
        // appearing after the first frame.
        let (session_repositories, session_directories) =
            load_session_sources(&connection, session.id).await;
        let selected_repository_id = session_repositories.first().map(|repository| repository.id);
        let session_sources = session_source_label(&session_repositories, &session_directories)
            .map(|label| BTreeMap::from([(session.id, label)]))
            .unwrap_or_default();
        let model_catalog = list_models_async(&connection).await?;
        let models = model_catalog.models;
        let model_provider_names = model_catalog.provider_names;
        let model = options
            .model()
            .map(|model| preferred_model_choice(&models, model))
            .or_else(|| models.first().cloned())
            .unwrap_or_else(|| ModelId::new("default"));
        let node_model_catalogs =
            BTreeMap::from([(default_backend_node_id.clone(), models.clone())]);
        let backend = BackendWorker::spawn(connection.clone());
        let node_backends = BTreeMap::from([(default_backend_node_id.clone(), backend.clone())]);
        let session_node_ids = sessions
            .iter()
            .map(|session| (session.id, default_backend_node_id.clone()))
            .collect();
        let node_names = worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect();

        let preferences = UiPreferences::load();
        // A page opened without an operator token stays unsigned even when a
        // replayed sign-in already bound a person: it is governed by the
        // worker's session roles, never by operator authority.
        let unsigned_nodes = if unsigned {
            BTreeSet::from([default_backend_node_id.clone()])
        } else {
            BTreeSet::new()
        };
        let mut view = Self {
            connected: true,
            unsigned_nodes,
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available,
            github_login_node_id: None,
            browser_demo_mode: false,
            backend,
            connection: connection.clone(),
            server_protocol_version: Some(negotiation.protocol_version),
            backend_endpoint: (!options.remote().is_empty()).then(|| options.remote().to_owned()),
            browser_client: true,
            default_backend_node_id: default_backend_node_id.clone(),
            node_backends,
            node_names,
            session_node_ids,
            workspace_id,
            workspaces,
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: false,
            local_current_directory: None,
            sessions,
            project_snapshot,
            project_tree_snapshots: projects,
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: preferences.notifications,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources,
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session: session.clone(),
            active_run: None,
            active_run_id: None,
            context_inspection: None,
            provider_add_form: ProviderAddForm::default(),
            default_model: model.clone(),
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            session_composer_drafts: BTreeMap::new(),
            sync_composer_draft_on_render: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: Default::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model,
            models: models.clone(),
            default_models: models,
            node_model_catalogs,
            node_model_provider_names: BTreeMap::from([(
                default_backend_node_id.clone(),
                model_provider_names,
            )]),
            model_catalog_node_id: Some(default_backend_node_id.clone()),
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            covering_surface: None,
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            theme_choice: preferences.theme_choice,
            font_scale_percent: preferences.font_scale_percent,
            show_reasoning: preferences.show_reasoning,
            output_detail: preferences.output_detail,
            show_issue_references: preferences.show_issue_references,
            show_pull_request_references: preferences.show_pull_request_references,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: Vec::new(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            pending_approval: None,
            pending_input: None,
            collaboration: crate::collaboration::CollaborationState::default(),
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: session.state,
            run_state: None,
            review: ReviewState::default(),
            session_repositories,
            session_directories,
            selected_repository_id,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            archive_confirm_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace: false,
            archived_sessions: ArchivedSessionsState::default(),
            login_enabled: true,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: worker_nodes.len() as u64,
            worker_nodes,
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config,
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            browser_failover_urls: Vec::new(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            phone_settings_scroll: gpui_kit::ScrollHandle::new(),
            browser_back_guard: None,
            browser_online_guard: None,
            browser_close_watcher_generation: 0,
            browser_reconnect_generation: 0,
            silent_reconnect_in_flight: false,
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_workspace: options.workspace().map(str::to_owned),
            browser_model: options.model().cloned(),
            browser_session: options.session().map(str::to_owned),
            browser_window_initialized: false,
            browser_resume_in_flight: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        };
        // The link's notice belongs on the workspace it fell back to, not on the
        // startup screen that comes before it.
        view.status_banner = session_notice.map(SystemNote::status);
        cleanup_guard.disarm();
        Ok(view)
    }
}

/// Loads the project snapshots no loaded one covers in one read.
///
/// A returned snapshot covers its root and every delegated agent, and the
/// worker answers one entry per project, so the whole page costs one request
/// however many sessions it lists.
#[cfg(target_family = "wasm")]
async fn load_project_snapshots(
    connection: &ClientConnection,
    sessions: &[AgentSessionSnapshot],
) -> Vec<loom_core::ProjectSnapshot> {
    let uncovered = uncovered_session_ids(sessions, &[]);
    if uncovered.is_empty() {
        return Vec::new();
    }
    let response = connection
        .request(RequestEnvelope::new(ClientRequest::Project(
            ProjectRequest::GetProjectSnapshotsForSessions {
                session_ids: uncovered,
            },
        )))
        .await;
    match response.result {
        Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshots { snapshots })) => snapshots,
        _ => Vec::new(),
    }
}

/// The landing session's repositories and directories, read with the rest of
/// the startup state so the header and the project row are complete on the
/// first frame.
#[cfg(target_family = "wasm")]
async fn load_session_sources(
    connection: &ClientConnection,
    session_id: AgentSessionId,
) -> (Vec<SessionRepository>, Vec<SessionDirectory>) {
    let repositories = connection
        .request(RequestEnvelope::new(ClientRequest::Repository(
            RepositoryRequest::ListSessionRepositories { session_id },
        )))
        .await;
    let repositories = match repositories.result {
        Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositories {
            repositories,
        })) => repositories,
        Err(error) => {
            log::warn!("[loom-ui] could not load the landing session repositories: {error}");
            Vec::new()
        }
        Ok(response) => {
            log::warn!("[loom-ui] unexpected landing session repository response: {response:?}");
            Vec::new()
        }
    };
    let directories = connection
        .request(RequestEnvelope::new(ClientRequest::Filesystem(
            FilesystemRequest::ListSessionDirectories { session_id },
        )))
        .await;
    let directories = match directories.result {
        Ok(ServerResponse::Filesystem(FilesystemResponse::SessionDirectories { directories })) => {
            directories
        }
        Err(error) => {
            log::warn!("[loom-ui] could not load the landing session directories: {error}");
            Vec::new()
        }
        Ok(response) => {
            log::warn!("[loom-ui] unexpected landing session directory response: {response:?}");
            Vec::new()
        }
    };
    (repositories, directories)
}

/// The project row's source label from a session's repositories or, when it has
/// none, its folders. A repository outranks a folder, matching the interactive
/// source discovery.
#[cfg(any(target_family = "wasm", test))]
fn session_source_label(
    repositories: &[SessionRepository],
    directories: &[SessionDirectory],
) -> Option<String> {
    repositories
        .first()
        .map(|repository| source_context_label(&repository.source))
        .or_else(|| {
            directories
                .first()
                .map(|directory| source_context_label(&directory.source))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The landing project's row reads a repository when it has one, because a
    /// checkout outranks the folder that holds it.
    #[test]
    fn the_session_source_label_prefers_a_repository_over_a_folder() {
        let repository = SessionRepository {
            id: RepositoryId::new(),
            source: "https://github.com/bearmuckle/loom.git".to_owned(),
            path: "sources/repo".to_owned(),
            revision: None,
            attached_at: Timestamp::from_unix_millis(1),
        };
        let directory = SessionDirectory {
            source: "/home/user/project".to_owned(),
            path: "sources/project".to_owned(),
        };

        assert_eq!(
            session_source_label(
                std::slice::from_ref(&repository),
                std::slice::from_ref(&directory),
            ),
            Some("bearmuckle/loom".to_owned())
        );
        assert_eq!(
            session_source_label(&[], std::slice::from_ref(&directory)),
            Some("user/project".to_owned())
        );
        assert_eq!(session_source_label(&[], &[]), None);
    }
}
