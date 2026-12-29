use super::*;
use crate::preferences::UiPreferences;

impl LoomView {
    /// The bootstrap constructor threads the negotiated backend metadata into
    /// the view alongside the transport details, so it takes one argument per
    /// startup concern rather than a bag struct.
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn initialize_from_connection(
        options: &UiOptions,
        connection: ClientConnection,
        workspace_root: PathBuf,
        demo_workspace: bool,
        mut remote_cleanup_guard: Option<ConnectionCleanupGuard>,
        focus_handle: FocusHandle,
        discover_models: bool,
        server_protocol_version: Option<ProtocolVersion>,
        backend_endpoint: Option<String>,
        local_worker: bool,
    ) -> Result<Self, LoomError> {
        let node_status = worker_node_status(&connection, None)?;
        let default_backend_node_id = node_status.node_id.clone();
        let mut workspaces = list_workspaces(&connection)?;
        let workspace = match workspaces.first() {
            Some(workspace) => workspace.clone(),
            None => {
                let workspace = create_workspace(&connection, "Default")?;
                workspaces.push(workspace.clone());
                workspace
            }
        };
        let workspace_id = workspace.id;
        let workspace_config = workspace_config(&connection, workspace_id)?;
        let worker_nodes = initial_worker_nodes(
            node_status,
            connection.clone(),
            &workspace_config,
            backend_endpoint.as_deref(),
        );
        let sessions = list_workspace_sessions(&connection, workspace_id)?;
        info!("loaded {} session(s)", sessions.len());
        let had_sessions = !sessions.is_empty();
        // `--session` or a `loom://` link names one session, and it wins over
        // the session the client would have resumed. An id this worker does not
        // list (unknown, archived, or another worker's) is reported and the
        // usual session opens instead of an empty workspace.
        let requested_session = options.session.map(|session| session.to_string());
        let (linked, session_notice) = linked_session(&sessions, requested_session.as_deref());
        let (session, new_session) = match linked {
            Some(session) => {
                info!("opening the linked session {}", session.id);
                (session, false)
            }
            None => match sessions.into_iter().next() {
                Some(session) => {
                    info!("resuming session {}", session.id);
                    (session, false)
                }
                None => {
                    if workspace_root.as_os_str().is_empty() {
                        (empty_session_snapshot(workspace_id), false)
                    } else {
                        info!("creating a session for the requested workspace");
                        (
                            create_session_in_workspace(
                                &connection,
                                workspace_id,
                                session_name_for_path(&workspace_root)
                                    .as_deref()
                                    .unwrap_or("New session"),
                            )?,
                            true,
                        )
                    }
                }
            },
        };
        let has_session = had_sessions || new_session;
        if new_session && !workspace_root.as_os_str().is_empty() {
            if local_worker {
                let response = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
                    FilesystemRequest::AttachSessionDirectory {
                        session_id: session.id,
                        source: workspace_root.display().to_string(),
                        path: "sources/local".to_owned(),
                    },
                )));
                match response.result? {
                    ServerResponse::Filesystem(FilesystemResponse::SessionDirectoryAttached {
                        ..
                    }) => {}
                    response => {
                        return Err(unexpected_response("directory attachment", response));
                    }
                }
            } else if workspace_root.join(".git").exists() {
                attach_session_repository(
                    &connection,
                    session.id,
                    &workspace_root.display().to_string(),
                    "repo",
                )?;
            }
        }
        let model_catalog = list_models(&connection)?;
        let models = model_catalog.models;
        let model_provider_names = model_catalog.provider_names;
        let model = preferred_model_choice(&models, &options.model);
        let node_model_catalogs =
            BTreeMap::from([(default_backend_node_id.clone(), models.clone())]);
        info!(
            "loaded {} model(s); selected '{}'",
            models.len(),
            model.as_str()
        );
        let run = if demo_workspace {
            info!("starting demo agent run");
            Some(start_run(&connection, &session, &model, &options.task)?)
        } else {
            None
        };
        let backend = BackendWorker::spawn(connection.clone());
        let node_backends = BTreeMap::from([(default_backend_node_id.clone(), backend.clone())]);
        let session_node_ids = if has_session {
            BTreeMap::from([(session.id, default_backend_node_id.clone())])
        } else {
            BTreeMap::new()
        };
        let node_names = worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect();
        let preferences = UiPreferences::load();
        let mut view = Self {
            backend,
            connection: connection.clone(),
            #[cfg(not(target_family = "wasm"))]
            setup: None,
            #[cfg(not(target_family = "wasm"))]
            startup: None,
            #[cfg(all(test, not(target_family = "wasm")))]
            owned_backend: None,
            server_protocol_version,
            backend_endpoint,
            remote_options: remote_connection_options(options),
            browser_client: false,
            default_backend_node_id: default_backend_node_id.clone(),
            node_backends,
            node_names,
            session_node_ids,
            workspace_id,
            workspaces,
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: local_worker,
            unsigned_nodes: BTreeSet::new(),
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available: false,
            github_login_node_id: None,
            local_current_directory: (local_worker
                && !demo_workspace
                && !workspace_root.as_os_str().is_empty())
            .then(|| workspace_root.clone()),
            sessions: if has_session {
                vec![session.clone()]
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
            active_session: session.clone(),
            active_run: run.clone(),
            active_run_id: run.as_ref().map(|run| run.id),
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
            archived_sessions: ArchivedSessionsState::default(),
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
            run_state: run.as_ref().map(|run| run.state),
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
            demo_workspace,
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
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            phone_settings_scroll: gpui_kit::ScrollHandle::new(),
            #[cfg(target_family = "wasm")]
            browser_back_guard: None,
            #[cfg(target_family = "wasm")]
            browser_online_guard: None,
            #[cfg(target_family = "wasm")]
            browser_close_watcher_generation: 0,
            #[cfg(target_family = "wasm")]
            browser_reconnect_generation: 0,
            silent_reconnect_in_flight: false,
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        };
        // The link's notice belongs on the workspace it fell back to, not on
        // the setup or startup screen that comes before it.
        view.status_banner = session_notice.map(SystemNote::status);
        if discover_models {
            view.refresh_models();
        }
        view.refresh_sessions()?;
        let active_session = view.active_session.clone();
        if has_session {
            view.load_session(active_session);
        }
        // Cover every project so delegated sub-tasks nest in the sidebar tree
        // from the first frame, not just the active project's.
        view.refresh_project_snapshots();
        info!("initial session state loaded");
        if let Some(guard) = &mut remote_cleanup_guard {
            guard.disarm();
        }
        Ok(view)
    }

    /// Builds the view for a worker that accepted the connection without a
    /// credential.
    ///
    /// Such a connection is pre-login: the worker refuses the workspace,
    /// session, provider, and collaboration reads until a person signs in, so
    /// the view starts with no workspace state and shows the sign-in prompt in
    /// place of the composer. Signing in then runs the same load path a
    /// successful connect uses.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_pre_login(
        connection: ClientConnection,
        node_status: WorkerNodeStatus,
        workspace_config: WorkspaceConfig,
        server_protocol_version: Option<ProtocolVersion>,
        backend_endpoint: Option<String>,
        github_sign_in_available: bool,
        local_directory_sources_available: bool,
        browser_client: bool,
        focus_handle: FocusHandle,
    ) -> Self {
        let default_backend_node_id = node_status.node_id.clone();
        let worker_nodes = initial_worker_nodes(
            node_status,
            connection.clone(),
            &workspace_config,
            backend_endpoint.as_deref(),
        );
        let backend = BackendWorker::spawn(connection.clone());
        let node_backends = BTreeMap::from([(default_backend_node_id.clone(), backend.clone())]);
        let node_names = worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect();
        let workspace_id = WorkspaceId::new();
        let active_session = empty_session_snapshot(workspace_id);
        let model = ModelId::new("default");
        let preferences = UiPreferences::load();
        let mut unsigned_nodes = BTreeSet::new();
        unsigned_nodes.insert(default_backend_node_id.clone());
        let mut awaiting_sign_in_nodes = BTreeSet::new();
        awaiting_sign_in_nodes.insert(default_backend_node_id.clone());
        let mut collaboration = crate::collaboration::CollaborationState::default();
        // The identity answer is known to be "no person": the worker accepted
        // the upgrade without a credential and refuses everything else.
        collaboration.identity_loaded = true;
        collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        Self {
            #[cfg(target_family = "wasm")]
            connected: true,
            #[cfg(target_family = "wasm")]
            browser_demo_mode: false,
            connection: connection.clone(),
            #[cfg(not(target_family = "wasm"))]
            setup: None,
            #[cfg(not(target_family = "wasm"))]
            startup: None,
            #[cfg(all(test, not(target_family = "wasm")))]
            owned_backend: None,
            server_protocol_version,
            backend_endpoint,
            #[cfg(not(target_family = "wasm"))]
            remote_options: RemoteConnectionOptions::default(),
            browser_client,
            backend,
            default_backend_node_id: default_backend_node_id.clone(),
            node_backends,
            node_names,
            session_node_ids: BTreeMap::new(),
            workspace_id,
            workspaces: Vec::new(),
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available,
            local_current_directory: None,
            sessions: Vec::new(),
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
            active_session: active_session.clone(),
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
            model: model.clone(),
            models: vec![model.clone()],
            default_models: vec![model.clone()],
            node_model_catalogs: BTreeMap::from([(default_backend_node_id.clone(), vec![model])]),
            node_model_provider_names: BTreeMap::new(),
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
            archived_sessions: ArchivedSessionsState::default(),
            pending_approval: None,
            pending_input: None,
            collaboration,
            unsigned_nodes,
            awaiting_sign_in_nodes,
            remembered_identities: BTreeMap::new(),
            github_sign_in_available,
            github_login_node_id: None,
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
            session_state: active_session.state,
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
            demo_workspace: false,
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
            #[cfg(target_family = "wasm")]
            browser_failover_urls: Vec::new(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            phone_settings_scroll: gpui_kit::ScrollHandle::new(),
            #[cfg(target_family = "wasm")]
            browser_back_guard: None,
            #[cfg(target_family = "wasm")]
            browser_online_guard: None,
            #[cfg(target_family = "wasm")]
            browser_close_watcher_generation: 0,
            #[cfg(target_family = "wasm")]
            browser_reconnect_generation: 0,
            silent_reconnect_in_flight: false,
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            #[cfg(target_family = "wasm")]
            browser_workspace: None,
            #[cfg(target_family = "wasm")]
            browser_model: None,
            // A page that waits for a sign-in carries no link: the workspace
            // loads after the sign-in and the reload picks its landing session
            // the way it always does.
            #[cfg(target_family = "wasm")]
            browser_session: None,
            #[cfg(target_family = "wasm")]
            browser_window_initialized: false,
            #[cfg(target_family = "wasm")]
            browser_resume_in_flight: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        }
    }
}
