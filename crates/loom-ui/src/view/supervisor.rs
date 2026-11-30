//! Controller actions for the Supervisor settings section, inspector panel,
//! and bot-mode surface.

use loom_core::{
    AgentSessionSnapshot, ErrorCode, EventSequence, ProjectId, SupervisorPresetId,
    SupervisorProposalId, Timestamp, WorkspaceId, normalize_child_model_kind,
};
use loom_protocol::{
    ActivityDetail, ClientRequest, EventsRequest, EventsResponse, MAX_MODEL_PREFERENCE_FALLBACKS,
    MAX_MODEL_PREFERENCE_KINDS, ModelPreference, ServerResponse, SupervisorAction,
    SupervisorPolicy, SupervisorPolicyField, SupervisorPreset, SupervisorProposalResolutionOutcome,
    SupervisorProposalStatus, SupervisorRequest, SupervisorResponse, SupervisorScope,
    ThinkingLevel, WorkspaceEvent, WorkspaceFeedEvent, format_preference_model_id,
    matches_forbidden_extra_command,
};

use crate::state::{
    SupervisorChatEntry, SupervisorPresetEditorDraft, SupervisorScopeChoice,
    policy_adjust_deny_after_secs, policy_adjust_hung_threshold_secs, policy_adjust_usage_warn_pct,
    policy_cycle_question_strategy,
};

use super::*;

const MAX_UI_EXTRA_ALLOWLIST_ENTRIES: usize = 64;
const MAX_UI_ALLOWLIST_NAME_BYTES: usize = 128;

/// Human-readable summary text for a [`SupervisorAction`], shared between the
/// bot-mode main view and the inspector Supervisor tab.
pub(crate) fn supervisor_action_summary(action: &SupervisorAction) -> String {
    match action {
        SupervisorAction::Approve { reason, .. }
        | SupervisorAction::Reject { reason, .. }
        | SupervisorAction::Answer { reason, .. }
        | SupervisorAction::Direct { reason, .. }
        | SupervisorAction::ApplyModel { reason, .. }
        | SupervisorAction::ProposeArchive { reason, .. }
        | SupervisorAction::ProposeModel { reason, .. }
        | SupervisorAction::ProposeReview { reason, .. } => reason.clone(),
        SupervisorAction::Notify { text, .. } => text.clone(),
    }
}

fn is_valid_extra_command_name_client(command: &str) -> bool {
    let mut chars = command.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-'))
}

impl LoomView {
    pub(crate) fn supervisor_inputs(
        &self,
        surface: SupervisorSettingsSurface,
    ) -> &SupervisorPolicyInputs {
        match surface {
            SupervisorSettingsSurface::Settings => &self.supervisor_settings_inputs,
            SupervisorSettingsSurface::BotMode => &self.bot_mode_policy_inputs,
        }
    }

    pub(crate) fn supervisor_inputs_mut(
        &mut self,
        surface: SupervisorSettingsSurface,
    ) -> &mut SupervisorPolicyInputs {
        match surface {
            SupervisorSettingsSurface::Settings => &mut self.supervisor_settings_inputs,
            SupervisorSettingsSurface::BotMode => &mut self.bot_mode_policy_inputs,
        }
    }

    /// Lazily creates and synchronizes the text inputs for carry-on message and
    /// allowlist editing on the active Supervisor surface.
    pub(crate) fn sync_supervisor_policy_inputs(
        &mut self,
        surface: SupervisorSettingsSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let policy_carry_on = self.supervisor.policy.afk.carry_on_message.clone();
        let needs_carry_on = self.supervisor_inputs(surface).carry_on_message.is_none();
        if needs_carry_on {
            let initial = policy_carry_on.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(initial)
                    .placeholder("Message sent when AFK rejects a write approval")
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, state, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let next = state.read(cx).value().to_string();
                        view.supervisor.policy.afk.carry_on_message = next.clone();
                        view.supervisor_inputs_mut(surface).synced_carry_on = Some(next);
                        cx.notify();
                    }
                },
            ));
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.carry_on_message = Some(input);
            inputs.synced_carry_on = Some(policy_carry_on.clone());
        } else if self.supervisor_inputs(surface).synced_carry_on.as_deref()
            != Some(policy_carry_on.as_str())
        {
            if let Some(input) = self.supervisor_inputs(surface).carry_on_message.clone() {
                input.update(cx, |state, cx| {
                    state.set_value(policy_carry_on.clone(), window, cx);
                });
            }
            self.supervisor_inputs_mut(surface).synced_carry_on = Some(policy_carry_on);
        }

        if self.supervisor_inputs(surface).extra_tool.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Add read-only tool name…"));
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.add_supervisor_extra_tool(surface, cx);
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).extra_tool = Some(input);
        } else if self.supervisor_inputs(surface).pending_clear_tool {
            self.supervisor_inputs_mut(surface).pending_clear_tool = false;
            if let Some(input) = self.supervisor_inputs(surface).extra_tool.clone() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
        }

        let policy_instructions = self.supervisor.policy.instructions.clone();
        if self.supervisor_inputs(surface).instructions.is_none() {
            let initial = policy_instructions.clone();
            let input = cx.new(|cx| {
                let mut state = TextareaState::new(window, cx);
                state.set_value(initial, window, cx);
                state.set_placeholder(
                    "Behavior instructions feeding bot mode, AFK replies, and lead prompts…",
                    window,
                    cx,
                );
                state
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, state, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let next = state.read(cx).value().to_string();
                        view.supervisor.policy.instructions = next.clone();
                        view.supervisor_inputs_mut(surface).synced_instructions = Some(next);
                        cx.notify();
                    }
                },
            ));
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.instructions = Some(input);
            inputs.synced_instructions = Some(policy_instructions);
        } else if self
            .supervisor_inputs(surface)
            .synced_instructions
            .as_deref()
            != Some(policy_instructions.as_str())
        {
            if let Some(input) = self.supervisor_inputs(surface).instructions.clone() {
                input.update(cx, |state, cx| {
                    state.set_value(policy_instructions.clone(), window, cx);
                });
            }
            self.supervisor_inputs_mut(surface).synced_instructions = Some(policy_instructions);
        }

        if surface == SupervisorSettingsSurface::BotMode {
            if self.supervisor_inputs(surface).bot_chat_input.is_none() {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("Ask the supervisor bot about status, blockers, or policy…")
                });
                self.input_subscriptions.push(cx.subscribe(
                    &input,
                    |view, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            view.send_bot_mode_chat(cx);
                        }
                    },
                ));
                self.supervisor_inputs_mut(surface).bot_chat_input = Some(input);
            } else if self.supervisor_inputs(surface).pending_clear_bot_chat {
                self.supervisor_inputs_mut(surface).pending_clear_bot_chat = false;
                if let Some(input) = self.supervisor_inputs(surface).bot_chat_input.clone() {
                    input.update(cx, |state, cx| state.set_value("", window, cx));
                }
            }
        }

        self.sync_supervisor_preset_editor_inputs(surface, window, cx);

        if self.supervisor_inputs(surface).extra_command.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Add safe-shell program (e.g. jq)…")
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.add_supervisor_extra_command(surface, cx);
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).extra_command = Some(input);
        } else if self.supervisor_inputs(surface).pending_clear_command {
            self.supervisor_inputs_mut(surface).pending_clear_command = false;
            if let Some(input) = self.supervisor_inputs(surface).extra_command.clone() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
        }

        // Model-preference kind input and live-catalog model/fallback selects.
        if self.supervisor_inputs(surface).model_pref_kind.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Kind (e.g. plan, build, review, cheap, default)")
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.save_supervisor_model_preference(surface, cx);
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).model_pref_kind = Some(input);
        }

        let active_node = self
            .session_node_ids
            .get(&self.active_session.id)
            .map(String::as_str)
            .unwrap_or(&self.default_backend_node_id);
        let provider_names = self.node_model_provider_names.get(active_node).cloned();
        let model_choices = model_choice_labels(&self.models, provider_names.as_ref());
        let model_items: Vec<String> = model_choices.keys().cloned().collect();
        let mut fallback_items = Vec::with_capacity(model_items.len() + 1);
        fallback_items.push("No fallback".to_owned());
        fallback_items.extend(model_items.iter().cloned());

        let pending_clear_model_pref = self.supervisor_inputs(surface).pending_clear_model_pref;
        if pending_clear_model_pref {
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.pending_clear_model_pref = false;
            inputs.model_pref_selected_fallback = None;
            inputs.model_pref_fallbacks.clear();
            inputs.model_pref_thinking = None;
            if let Some(kind_input) = inputs.model_pref_kind.clone() {
                kind_input.update(cx, |state, cx| state.set_value("", window, cx));
            }
        }

        let model_items_changed =
            self.supervisor_inputs(surface).model_pref_model_items != model_items;
        let selected_model_label = self
            .supervisor_inputs(surface)
            .model_pref_selected_model
            .as_ref()
            .map(|model| model_choice_label(model, provider_names.as_ref()));

        if let Some(select) = self
            .supervisor_inputs(surface)
            .model_pref_model_select
            .clone()
        {
            if model_items_changed {
                select.update(cx, |state, cx| {
                    state.set_items(SearchableVec::new(model_items.clone()), window, cx);
                    if let Some(label) = selected_model_label.as_ref() {
                        state.set_selected_value(label, window, cx);
                    }
                });
            }
        } else {
            let selected_index = selected_model_label.as_ref().and_then(|label| {
                model_items
                    .iter()
                    .position(|item| item == label)
                    .map(|row| IndexPath::default().row(row))
            });
            let select = cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(model_items.clone()),
                    selected_index,
                    window,
                    cx,
                )
                .searchable(true)
            });
            self.input_subscriptions.push(cx.subscribe(
                &select,
                move |view, _, event: &SelectEvent<SearchableVec<String>>, cx| {
                    if let SelectEvent::Confirm(Some(label)) = event {
                        let chosen = view
                            .supervisor_inputs(surface)
                            .model_pref_model_choices
                            .get(label)
                            .cloned();
                        view.select_supervisor_model_pref_preferred(surface, chosen, cx);
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).model_pref_model_select = Some(select);
        }
        {
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.model_pref_model_choices = model_choices.clone();
            inputs.model_pref_model_items = model_items;
        }

        let pending_reset_fallback_select = self
            .supervisor_inputs(surface)
            .pending_reset_fallback_select;
        if pending_reset_fallback_select {
            self.supervisor_inputs_mut(surface)
                .pending_reset_fallback_select = false;
        }
        let fallback_items_changed =
            self.supervisor_inputs(surface).model_pref_fallback_items != fallback_items;
        let selected_fallback_label = self
            .supervisor_inputs(surface)
            .model_pref_selected_fallback
            .as_ref()
            .map(|model| model_choice_label(model, provider_names.as_ref()))
            .unwrap_or_else(|| "No fallback".to_owned());

        if let Some(select) = self
            .supervisor_inputs(surface)
            .model_pref_fallback_select
            .clone()
        {
            if fallback_items_changed || pending_clear_model_pref || pending_reset_fallback_select {
                select.update(cx, |state, cx| {
                    state.set_items(SearchableVec::new(fallback_items.clone()), window, cx);
                    state.set_selected_value(&selected_fallback_label, window, cx);
                });
            }
        } else {
            let selected_index = fallback_items
                .iter()
                .position(|item| item == &selected_fallback_label)
                .map(|row| IndexPath::default().row(row));
            let select = cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(fallback_items.clone()),
                    selected_index,
                    window,
                    cx,
                )
                .searchable(true)
            });
            self.input_subscriptions.push(cx.subscribe(
                &select,
                move |view, _, event: &SelectEvent<SearchableVec<String>>, cx| {
                    if let SelectEvent::Confirm(Some(label)) = event {
                        let chosen = if label == "No fallback" {
                            None
                        } else {
                            view.supervisor_inputs(surface)
                                .model_pref_fallback_choices
                                .get(label)
                                .cloned()
                        };
                        view.supervisor_inputs_mut(surface)
                            .model_pref_selected_fallback = chosen;
                        view.supervisor.model_pref_error = None;
                        cx.notify();
                    }
                },
            ));
            self.supervisor_inputs_mut(surface)
                .model_pref_fallback_select = Some(select);
        }
        {
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.model_pref_fallback_choices = model_choices;
            inputs.model_pref_fallback_items = fallback_items;
        }
    }

    /// Drops a surface's supervisor text inputs when that surface is not shown.
    pub(crate) fn clear_supervisor_policy_inputs(&mut self, surface: SupervisorSettingsSurface) {
        *self.supervisor_inputs_mut(surface) = SupervisorPolicyInputs::default();
    }

    fn invalidate_carry_on_sync(&mut self) {
        self.supervisor_settings_inputs.synced_carry_on = None;
        self.supervisor_settings_inputs.synced_instructions = None;
        self.bot_mode_policy_inputs.synced_carry_on = None;
        self.bot_mode_policy_inputs.synced_instructions = None;
    }

    /// Whether any supervisor view (the bot-mode main surface, Settings ->
    /// Supervisor, or the inspector Supervisor tab) is currently visible and
    /// should receive live updates.
    pub(crate) fn supervisor_surface_visible(&self) -> bool {
        self.bot_mode
            || (self.review.open && self.review.tab == InspectorTab::Supervisor)
            || self.settings_section() == Some(SettingsSection::Supervisor)
    }

    /// Switches between the session-centric layout and bot mode.
    pub(crate) fn toggle_bot_mode(&mut self, cx: &mut Context<Self>) {
        self.set_bot_mode(!self.bot_mode, cx);
    }

    /// Sets bot mode on or off, persisting the preference and loading the
    /// supervisor policy, global presets, and on-return overview when entering
    /// bot mode.
    pub(crate) fn set_bot_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.bot_mode == enabled {
            return;
        }
        self.bot_mode = enabled;
        self.persist_ui_preferences();
        if enabled {
            self.dismiss_surfaces();
            self.session_drawer_open = false;
            if self.review.open && self.review.tab == InspectorTab::Supervisor {
                self.review.open = false;
            }
            self.refresh_supervisor_policy(cx);
            self.refresh_supervisor_presets(cx);
            self.refresh_supervisor_decisions_on_return(cx);
            if self.models.is_empty() {
                self.refresh_models_on_demand(cx);
            }
        }
        cx.notify();
    }

    /// Expands or collapses the folded sessions disclosure inside the bot-mode
    /// sidebar.
    pub(crate) fn toggle_bot_mode_sessions_expanded(&mut self, cx: &mut Context<Self>) {
        self.bot_mode_sessions_expanded = !self.bot_mode_sessions_expanded;
        cx.notify();
    }

    /// Focuses the primary bot-mode supervisor view from the bot-mode sidebar,
    /// dismissing any covering surface or mobile drawer.
    pub(crate) fn focus_bot_mode_main(&mut self, cx: &mut Context<Self>) {
        let had_surface = self.covering_surface().is_some();
        self.dismiss_surfaces();
        self.session_drawer_open = false;
        if had_surface {
            self.refresh_supervisor_decisions_on_return(cx);
        }
        cx.notify();
    }

    /// Drills into a session from the folded sessions list in the bot-mode
    /// sidebar, returning to the session-centric view for that session.
    pub(crate) fn open_session_from_bot_mode(
        &mut self,
        session: AgentSessionSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.bot_mode = false;
        self.persist_ui_preferences();
        self.navigate_to_session(session, cx);
    }

    /// Resolves the [`SupervisorScope`] currently targeted by the Supervisor
    /// settings section.
    pub(crate) fn active_supervisor_scope(&self) -> SupervisorScope {
        match self.supervisor.scope_choice {
            SupervisorScopeChoice::Workspace => {
                SupervisorScope::Workspace(self.active_session.workspace_id)
            }
            SupervisorScopeChoice::Project => {
                let root_id = self
                    .project_snapshot
                    .as_ref()
                    .map(|project| project.project_id)
                    .unwrap_or_else(|| ProjectId::from_uuid(*self.active_session.id.as_uuid()));
                SupervisorScope::Project(root_id)
            }
        }
    }

    /// Switches between workspace and project supervisor policy scope.
    pub(crate) fn select_supervisor_scope_choice(
        &mut self,
        choice: SupervisorScopeChoice,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.scope_choice != choice {
            self.supervisor.scope_choice = choice;
            self.supervisor.allowlist_error = None;
            self.supervisor.model_pref_error = None;
            self.refresh_supervisor_policy(cx);
        }
        cx.notify();
    }

    /// Loads the stored (or dormant default) supervisor policy for the selected
    /// workspace or project scope.
    pub(crate) fn refresh_supervisor_policy(&mut self, cx: &mut Context<Self>) {
        self.refresh_supervisor_policy_inner(true, cx);
    }

    fn refresh_supervisor_policy_inner(
        &mut self,
        clear_allowlist_error: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() {
            return;
        }
        let scope = self.active_supervisor_scope();
        self.supervisor.loading_policy = true;
        self.supervisor.error = None;
        if clear_allowlist_error {
            self.supervisor.allowlist_error = None;
            self.supervisor.model_pref_error = None;
        }
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope }),
            move |view, response, _| {
                view.supervisor.loading_policy = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        if view.active_supervisor_scope() == returned_scope {
                            view.supervisor.apply_policy_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                            view.invalidate_carry_on_sync();
                        }
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("load supervisor policy", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "load supervisor policy",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Persists policy edits from `surface` (syncing its carry-on message and
    /// instructions inputs first) with optimistic concurrency.
    pub(crate) fn save_supervisor_policy_from(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = self.supervisor_inputs(surface).carry_on_message.clone() {
            self.supervisor.policy.afk.carry_on_message = input.read(cx).value().to_string();
        }
        if let Some(input) = self.supervisor_inputs(surface).instructions.clone() {
            self.supervisor.policy.instructions = input.read(cx).value().to_string();
        }
        if self.supervisor.policy_busy() {
            self.supervisor.error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 saving."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        if !self.is_connected() {
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        let policy = self.supervisor.policy.clone();
        self.supervisor.saving_policy = true;
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope,
                expected_version,
                policy,
            }),
            move |view, response, cx| {
                view.supervisor.saving_policy = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        view.supervisor.apply_policy_with_meta(
                            returned_scope,
                            version,
                            stored,
                            policy,
                            *catalog,
                            *meta,
                        );
                        view.supervisor.allowlist_error = None;
                        view.invalidate_carry_on_sync();
                        view.record_status(format!(
                            "Saved supervisor policy (v{version}) for {returned_scope}"
                        ));
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("save supervisor policy", error);
                        view.refresh_supervisor_policy(cx);
                    }
                    Ok(other) => view.record_backend_error(
                        "save supervisor policy",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Validates and merges one extra read-only tool via the server-side merge
    /// API (`SupervisorRequest::AllowExtraTool`).
    pub(crate) fn add_supervisor_extra_tool(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.allowlist_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing allowlists."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        let raw = self
            .supervisor_inputs(surface)
            .extra_tool
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let trimmed = raw.trim().to_owned();
        if let Err(message) = self.validate_extra_tool_client(&trimmed) {
            self.supervisor.allowlist_error = Some(message);
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.allowlist_error =
                Some("Connect to a worker before updating allowlists.".to_owned());
            cx.notify();
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        self.supervisor.updating_allowlist = true;
        self.supervisor.allowlist_error = None;
        let tool_for_status = trimmed.clone();
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
                scope,
                expected_version,
                tool: trimmed,
            }),
            move |view, response, cx| {
                view.supervisor.updating_allowlist = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        let preserved_local =
                            view.supervisor.apply_merged_policy_fragments_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                        view.supervisor.allowlist_error = None;
                        view.supervisor_inputs_mut(surface).pending_clear_tool = true;
                        if !preserved_local {
                            view.invalidate_carry_on_sync();
                        }
                        view.record_status(format!(
                            "Added extra read-only tool '{tool_for_status}' (v{version})"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.allowlist_error = Some(error.message.clone());
                        view.record_backend_error("add extra read-only tool", error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        "add extra read-only tool",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Removes one extra read-only tool via the server-side merge API
    /// (`SupervisorRequest::RemoveExtraTool`).
    pub(crate) fn remove_supervisor_extra_tool(&mut self, tool: String, cx: &mut Context<Self>) {
        if self.supervisor.policy_busy() {
            self.supervisor.allowlist_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing allowlists."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.allowlist_error =
                Some("Connect to a worker before updating allowlists.".to_owned());
            cx.notify();
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        self.supervisor.updating_allowlist = true;
        self.supervisor.allowlist_error = None;
        let tool_for_status = tool.clone();
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::RemoveExtraTool {
                scope,
                expected_version,
                tool,
            }),
            move |view, response, cx| {
                view.supervisor.updating_allowlist = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        let preserved_local =
                            view.supervisor.apply_merged_policy_fragments_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                        view.supervisor.allowlist_error = None;
                        if !preserved_local {
                            view.invalidate_carry_on_sync();
                        }
                        view.record_status(format!(
                            "Removed extra read-only tool '{tool_for_status}' (v{version})"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.allowlist_error = Some(error.message.clone());
                        view.record_backend_error("remove extra read-only tool", error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        "remove extra read-only tool",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Validates and merges one extra safe-shell program via the server-side
    /// merge API (`SupervisorRequest::AllowExtraCommand`).
    pub(crate) fn add_supervisor_extra_command(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.allowlist_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing allowlists."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        let raw = self
            .supervisor_inputs(surface)
            .extra_command
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let trimmed = raw.trim().to_owned();
        if let Err(message) = self.validate_extra_command_client(&trimmed) {
            self.supervisor.allowlist_error = Some(message);
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.allowlist_error =
                Some("Connect to a worker before updating allowlists.".to_owned());
            cx.notify();
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        self.supervisor.updating_allowlist = true;
        self.supervisor.allowlist_error = None;
        let cmd_for_status = trimmed.clone();
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
                scope,
                expected_version,
                command: trimmed,
            }),
            move |view, response, cx| {
                view.supervisor.updating_allowlist = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        let preserved_local =
                            view.supervisor.apply_merged_policy_fragments_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                        view.supervisor.allowlist_error = None;
                        view.supervisor_inputs_mut(surface).pending_clear_command = true;
                        if !preserved_local {
                            view.invalidate_carry_on_sync();
                        }
                        view.record_status(format!(
                            "Added extra safe-shell program '{cmd_for_status}' (v{version})"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.allowlist_error = Some(error.message.clone());
                        view.record_backend_error("add extra safe-shell program", error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        "add extra safe-shell program",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Removes one extra safe-shell program via the server-side merge API
    /// (`SupervisorRequest::RemoveExtraCommand`).
    pub(crate) fn remove_supervisor_extra_command(
        &mut self,
        command: String,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.allowlist_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing allowlists."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.allowlist_error =
                Some("Connect to a worker before updating allowlists.".to_owned());
            cx.notify();
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        self.supervisor.updating_allowlist = true;
        self.supervisor.allowlist_error = None;
        let cmd_for_status = command.clone();
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::RemoveExtraCommand {
                scope,
                expected_version,
                command,
            }),
            move |view, response, cx| {
                view.supervisor.updating_allowlist = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        let preserved_local =
                            view.supervisor.apply_merged_policy_fragments_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                        view.supervisor.allowlist_error = None;
                        if !preserved_local {
                            view.invalidate_carry_on_sync();
                        }
                        view.record_status(format!(
                            "Removed extra safe-shell program '{cmd_for_status}' (v{version})"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.allowlist_error = Some(error.message.clone());
                        view.record_backend_error("remove extra safe-shell program", error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        "remove extra safe-shell program",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Cycles the optional thinking level in the model-preferences add form.
    pub(crate) fn cycle_supervisor_model_pref_thinking(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        let next = next_thinking_level(self.supervisor_inputs(surface).model_pref_thinking);
        self.supervisor_inputs_mut(surface).model_pref_thinking = next;
        cx.notify();
    }

    /// Applies a confirmed preferred-model selection in the model-preferences
    /// form and immediately flags a duplicate when the chosen model matches any
    /// staged fallback or the pending fallback selection.
    pub(crate) fn select_supervisor_model_pref_preferred(
        &mut self,
        surface: SupervisorSettingsSurface,
        chosen: Option<ModelId>,
        cx: &mut Context<Self>,
    ) {
        self.supervisor_inputs_mut(surface)
            .model_pref_selected_model = chosen.clone();
        let inputs = self.supervisor_inputs(surface);
        self.supervisor.model_pref_error = chosen.as_ref().and_then(|selected| {
            let duplicates_fallback = inputs
                .model_pref_fallbacks
                .iter()
                .any(|existing| existing == selected)
                || inputs.model_pref_selected_fallback.as_ref() == Some(selected);
            duplicates_fallback.then(|| {
                format!(
                    "Fallback model '{}' duplicates the preferred model.",
                    format_preference_model_id(selected.as_str())
                )
            })
        });
        cx.notify();
    }

    /// Appends the currently selected fallback model to the staged fallback
    /// list (up to [`MAX_MODEL_PREFERENCE_FALLBACKS`]), rejecting unknown or
    /// duplicate models.
    pub(crate) fn add_supervisor_model_pref_fallback(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.model_pref_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing model preferences."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        let Some(fallback_model) = self
            .supervisor_inputs(surface)
            .model_pref_selected_fallback
            .clone()
        else {
            self.supervisor.model_pref_error =
                Some("Select a fallback model from the live model list to add.".to_owned());
            cx.notify();
            return;
        };
        let inputs = self.supervisor_inputs(surface);
        let preferred_canonical = inputs.model_pref_selected_model.as_ref().map(|selected| {
            loom_protocol::normalize_preference_model_id(selected.as_str())
                .unwrap_or_else(|_| selected.as_str().to_owned())
        });
        if let Err(error) = validate_staged_model_fallback(
            &self.models,
            &fallback_model,
            preferred_canonical.as_deref(),
            &inputs.model_pref_fallbacks,
        ) {
            self.supervisor.model_pref_error = Some(error);
            cx.notify();
            return;
        }
        let inputs = self.supervisor_inputs_mut(surface);
        inputs.model_pref_fallbacks.push(fallback_model);
        inputs.model_pref_selected_fallback = None;
        inputs.pending_reset_fallback_select = true;
        self.supervisor.model_pref_error = None;
        cx.notify();
    }

    /// Removes one staged fallback model by index before saving the preference.
    pub(crate) fn remove_supervisor_model_pref_fallback(
        &mut self,
        surface: SupervisorSettingsSurface,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.model_pref_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing model preferences."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        let inputs = self.supervisor_inputs_mut(surface);
        if index < inputs.model_pref_fallbacks.len() {
            inputs.model_pref_fallbacks.remove(index);
            self.supervisor.model_pref_error = None;
            cx.notify();
        }
    }

    /// Validates and merges one per-kind model preference via the server-side
    /// merge API (`SupervisorRequest::SetModelPreference`).
    pub(crate) fn save_supervisor_model_preference(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.model_pref_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing model preferences."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        let raw_kind = self
            .supervisor_inputs(surface)
            .model_pref_kind
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let kind = match normalize_child_model_kind(&raw_kind) {
            Ok(kind) => kind,
            Err(error) => {
                self.supervisor.model_pref_error = Some(error.message);
                cx.notify();
                return;
            }
        };
        let Some(selected_model) = self
            .supervisor_inputs(surface)
            .model_pref_selected_model
            .clone()
        else {
            self.supervisor.model_pref_error =
                Some("Select a preferred model from the live model list.".to_owned());
            cx.notify();
            return;
        };
        if !self.models.iter().any(|live| live == &selected_model) {
            self.supervisor.model_pref_error = Some(format!(
                "Model '{}' is not in the worker's live model catalog; pick an available model.",
                format_preference_model_id(selected_model.as_str())
            ));
            cx.notify();
            return;
        }
        let preferred_canonical =
            loom_protocol::normalize_preference_model_id(selected_model.as_str())
                .unwrap_or_else(|_| selected_model.as_str().to_owned());
        let fallbacks = {
            let inputs = self.supervisor_inputs(surface);
            match validate_model_pref_fallbacks(
                &self.models,
                &preferred_canonical,
                &inputs.model_pref_fallbacks,
                inputs.model_pref_selected_fallback.as_ref(),
            ) {
                Ok(fallbacks) => fallbacks,
                Err(error) => {
                    self.supervisor.model_pref_error = Some(error);
                    cx.notify();
                    return;
                }
            }
        };
        if !self.supervisor.policy.model_preferences.contains_key(&kind)
            && self.supervisor.policy.model_preferences.len() >= MAX_MODEL_PREFERENCE_KINDS
        {
            self.supervisor.model_pref_error = Some(format!(
                "Model preferences may contain at most {MAX_MODEL_PREFERENCE_KINDS} kinds."
            ));
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.model_pref_error =
                Some("Connect to a worker before updating model preferences.".to_owned());
            cx.notify();
            return;
        }
        let thinking = self.supervisor_inputs(surface).model_pref_thinking;
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        self.supervisor.updating_model_preferences = true;
        self.supervisor.model_pref_error = None;
        let kind_for_status = kind.clone();
        let model_display = format_preference_model_id(selected_model.as_str());
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
                scope,
                expected_version,
                kind,
                model: selected_model.as_str().to_owned(),
                thinking,
                fallbacks,
            }),
            move |view, response, cx| {
                view.supervisor.updating_model_preferences = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        let preserved_local =
                            view.supervisor.apply_merged_policy_fragments_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                        view.supervisor.model_pref_error = None;
                        view.supervisor_inputs_mut(surface).pending_clear_model_pref = true;
                        if !preserved_local {
                            view.invalidate_carry_on_sync();
                        }
                        view.record_status(format!(
                            "Set model preference '{kind_for_status}' -> {model_display} \
                             (v{version})"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.model_pref_error = Some(error.message.clone());
                        view.record_backend_error("set supervisor model preference", error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        "set supervisor model preference",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Removes one per-kind model preference via the server-side merge API
    /// (`SupervisorRequest::UnsetModelPreference`).
    pub(crate) fn remove_supervisor_model_preference(
        &mut self,
        kind: String,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.model_pref_error = Some(
                "A supervisor policy update is already in progress; wait for it to finish before \
                 editing model preferences."
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.model_pref_error =
                Some("Connect to a worker before updating model preferences.".to_owned());
            cx.notify();
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        self.supervisor.updating_model_preferences = true;
        self.supervisor.model_pref_error = None;
        let kind_for_status = kind.clone();
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
                scope,
                expected_version,
                kind,
            }),
            move |view, response, cx| {
                view.supervisor.updating_model_preferences = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        let preserved_local =
                            view.supervisor.apply_merged_policy_fragments_with_meta(
                                returned_scope,
                                version,
                                stored,
                                policy,
                                *catalog,
                                *meta,
                            );
                        view.supervisor.model_pref_error = None;
                        if !preserved_local {
                            view.invalidate_carry_on_sync();
                        }
                        view.record_status(format!(
                            "Removed model preference '{kind_for_status}' (v{version})"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.model_pref_error = Some(error.message.clone());
                        view.record_backend_error("unset supervisor model preference", error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        "unset supervisor model preference",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    fn validate_extra_tool_client(&self, trimmed: &str) -> Result<(), String> {
        self.validate_extra_tool_in(trimmed, &self.supervisor.policy.afk.extra_read_only_tools)
    }

    fn validate_extra_tool_in(
        &self,
        trimmed: &str,
        existing_list: &[String],
    ) -> Result<(), String> {
        if trimmed.is_empty() {
            return Err("Enter a tool name to add.".to_owned());
        }
        if trimmed.len() > MAX_UI_ALLOWLIST_NAME_BYTES || trimmed.chars().any(char::is_control) {
            return Err(format!("Invalid extra read-only tool name '{trimmed}'."));
        }
        let lower = trimmed.to_ascii_lowercase();
        if self
            .supervisor
            .catalog
            .forbidden_tools
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&lower))
        {
            return Err(format!(
                "Tool '{trimmed}' cannot be added to extra_read_only_tools; it is never allowed."
            ));
        }
        let already_present = existing_list.iter().any(|existing| existing == trimmed);
        if !already_present && existing_list.len() >= MAX_UI_EXTRA_ALLOWLIST_ENTRIES {
            return Err(format!(
                "Extra read-only tools may contain at most {MAX_UI_EXTRA_ALLOWLIST_ENTRIES} entries."
            ));
        }
        Ok(())
    }

    fn validate_extra_command_client(&self, trimmed: &str) -> Result<(), String> {
        self.validate_extra_command_in(
            trimmed,
            &self.supervisor.policy.afk.extra_read_only_commands,
        )
    }

    fn validate_extra_command_in(
        &self,
        trimmed: &str,
        existing_list: &[String],
    ) -> Result<(), String> {
        if trimmed.is_empty() {
            return Err("Enter a safe-shell program name to add.".to_owned());
        }
        if trimmed.len() > MAX_UI_ALLOWLIST_NAME_BYTES
            || trimmed.chars().any(char::is_control)
            || !is_valid_extra_command_name_client(trimmed)
        {
            return Err(format!(
                "Invalid extra safe-shell program name '{trimmed}'; use a bare program name \
                 without paths or shell metacharacters."
            ));
        }
        if self
            .supervisor
            .catalog
            .forbidden_commands
            .iter()
            .any(|name| matches_forbidden_extra_command(trimmed, name))
        {
            return Err(format!(
                "Command '{trimmed}' cannot be added to extra_read_only_commands; it is never \
                 allowed."
            ));
        }
        if self
            .supervisor
            .catalog
            .builtin_read_only_commands
            .iter()
            .any(|name| loom_core::command_matches_stem(trimmed, name))
        {
            return Err(format!(
                "Command '{trimmed}' is already in the built-in safe-shell allowlist and cannot \
                 be widened."
            ));
        }
        let already_present = existing_list.iter().any(|existing| existing == trimmed);
        if !already_present && existing_list.len() >= MAX_UI_EXTRA_ALLOWLIST_ENTRIES {
            return Err(format!(
                "Extra safe-shell programs may contain at most {MAX_UI_EXTRA_ALLOWLIST_ENTRIES} \
                 entries."
            ));
        }
        Ok(())
    }

    /// Queries the workspace event journal for supervisor decisions and
    /// proposals since the user last viewed the tab (the on-return overview),
    /// then advances `last_viewed_at`.
    pub(crate) fn refresh_supervisor_decisions(&mut self, cx: &mut Context<Self>) {
        self.refresh_supervisor_decisions_on_return(cx);
    }

    /// Queries the on-return overview using `since = last_viewed_at` (when
    /// viewing the same workspace) and advances `last_viewed_at` on receipt.
    pub(crate) fn refresh_supervisor_decisions_on_return(&mut self, cx: &mut Context<Self>) {
        let workspace_id = self.active_session.workspace_id;
        let since = if self.supervisor.decisions_workspace_id == Some(workspace_id) {
            self.supervisor.last_viewed_at
        } else {
            None
        };
        self.fetch_supervisor_decisions(workspace_id, since, true, cx);
    }

    /// Refreshes the currently displayed overview window without advancing the
    /// `since` cutoff (used for live updates and the manual Refresh button).
    pub(crate) fn refresh_supervisor_decisions_live(&mut self, cx: &mut Context<Self>) {
        let workspace_id = self.active_session.workspace_id;
        let since = if self.supervisor.decisions_workspace_id == Some(workspace_id) {
            self.supervisor.overview_since
        } else {
            None
        };
        self.fetch_supervisor_decisions(workspace_id, since, false, cx);
    }

    /// Clears the `since` cutoff and loads all recorded decisions for the
    /// active workspace.
    pub(crate) fn refresh_supervisor_decisions_all(&mut self, cx: &mut Context<Self>) {
        let workspace_id = self.active_session.workspace_id;
        self.fetch_supervisor_decisions(workspace_id, None, true, cx);
    }

    fn fetch_supervisor_decisions(
        &mut self,
        workspace_id: WorkspaceId,
        since: Option<Timestamp>,
        advance_last_viewed: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() {
            return;
        }
        let scope = SupervisorScope::Workspace(workspace_id);
        self.supervisor.loading_decisions = true;
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
                scope: Some(scope),
                since,
                limit: Some(100),
            }),
            move |view, response, _| {
                view.supervisor.loading_decisions = false;
                if view.active_session.workspace_id != workspace_id {
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Decisions {
                        decisions,
                        proposals,
                    })) => {
                        if advance_last_viewed || view.supervisor.last_viewed_at.is_none() {
                            view.supervisor.apply_decisions_for(
                                workspace_id,
                                since,
                                decisions,
                                proposals,
                                Timestamp::now(),
                            );
                        } else {
                            view.supervisor.decisions_workspace_id = Some(workspace_id);
                            view.supervisor.overview_since = since;
                            view.supervisor.apply_decisions(decisions, proposals);
                        }
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("load supervisor decisions", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "load supervisor decisions",
                        unexpected_response("supervisor decisions", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Applies one live [`WorkspaceEvent`] to the Supervisor projection and
    /// refreshes the active Supervisor surface when it is visible.
    pub(crate) fn handle_supervisor_workspace_event(
        &mut self,
        event: &WorkspaceEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.supervisor.apply_workspace_event(event);
        if changed && self.supervisor_surface_visible() && !self.supervisor.loading_decisions {
            self.refresh_supervisor_decisions_live(cx);
        }
        let policy_or_preset_changed = match event {
            WorkspaceEvent::SupervisorPresetChanged { preset_id, .. } => {
                self.refresh_supervisor_presets(cx);
                if self.supervisor.applied_preset_id == Some(*preset_id) {
                    self.refresh_supervisor_policy(cx);
                }
                true
            }
            WorkspaceEvent::SupervisorEffectivePolicyChanged { scope, .. } => {
                if self.active_supervisor_scope() == *scope {
                    self.refresh_supervisor_policy(cx);
                }
                true
            }
            _ => false,
        };
        if changed || policy_or_preset_changed {
            cx.notify();
        }
        changed || policy_or_preset_changed
    }

    /// Pulls newly journaled workspace events after `after_sequence` when a
    /// Supervisor surface is visible so live `SupervisorDecision` and
    /// `SupervisorProposalResolved` events update immediately.
    pub(crate) fn poll_supervisor_workspace_events(
        &mut self,
        workspace_id: WorkspaceId,
        after_sequence: Option<EventSequence>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() {
            return;
        }
        self.dispatch(
            cx,
            ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail: ActivityDetail::Replies,
                session_id: None,
                workspace_id: Some(workspace_id),
                after_sequence,
                stream_epoch: None,
            }),
            move |view, response, cx| {
                if view.active_session.workspace_id != workspace_id {
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Events(EventsResponse::WorkspaceEvents {
                        events, ..
                    })) => {
                        for entry in events {
                            if let WorkspaceFeedEvent::Workspace(envelope) = entry {
                                view.handle_supervisor_workspace_event(&envelope.event, cx);
                            }
                        }
                    }
                    Ok(ServerResponse::Events(EventsResponse::WorkspaceEventsSnapshot {
                        ..
                    })) => {
                        if view.supervisor_surface_visible() && !view.supervisor.loading_decisions {
                            view.refresh_supervisor_decisions_live(cx);
                        }
                    }
                    Err(_) | Ok(_) => {
                        // Non-operator connections without cross-workspace event
                        // stream access still refresh cleanly via ListDecisions.
                        if view.supervisor_surface_visible() && !view.supervisor.loading_decisions {
                            view.refresh_supervisor_decisions_live(cx);
                        }
                    }
                }
            },
        );
    }

    /// Accepts or rejects an open supervisor proposal from the Decisions panel.
    pub(crate) fn resolve_supervisor_proposal(
        &mut self,
        proposal_id: SupervisorProposalId,
        accept: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() || self.supervisor.resolving_proposal.is_some() {
            return;
        }
        self.supervisor.resolving_proposal = Some(proposal_id);
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id,
                accept,
            }),
            move |view, response, cx| {
                view.supervisor.resolving_proposal = None;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                        proposal,
                    })) => {
                        let status_message = match &proposal.resolution_outcome {
                            Some(SupervisorProposalResolutionOutcome::Applied {
                                detail, ..
                            })
                            | Some(SupervisorProposalResolutionOutcome::RecordedNoActiveRun {
                                detail,
                                ..
                            })
                            | Some(SupervisorProposalResolutionOutcome::Deferred { detail }) => {
                                detail.clone()
                            }
                            Some(SupervisorProposalResolutionOutcome::Rejected) => {
                                "Rejected supervisor proposal".to_owned()
                            }
                            None => {
                                if accept {
                                    "Accepted supervisor proposal".to_owned()
                                } else {
                                    "Rejected supervisor proposal".to_owned()
                                }
                            }
                        };
                        if accept
                            && proposal.status == SupervisorProposalStatus::Accepted
                            && let SupervisorAction::ProposeModel {
                                session_id,
                                model_id,
                                thinking,
                                ..
                            } = &proposal.action
                        {
                            let target_session = proposal.session_id.unwrap_or(*session_id);
                            match &proposal.resolution_outcome {
                                Some(
                                    SupervisorProposalResolutionOutcome::RecordedNoActiveRun {
                                        ..
                                    },
                                )
                                | None => {
                                    view.apply_session_intended_model(
                                        target_session,
                                        Some(model_id.clone()),
                                        *thinking,
                                    );
                                }
                                Some(SupervisorProposalResolutionOutcome::Applied {
                                    run_id,
                                    ..
                                }) => {
                                    view.apply_accepted_run_model_proposal(
                                        target_session,
                                        *run_id,
                                        model_id,
                                        *thinking,
                                    );
                                }
                                Some(SupervisorProposalResolutionOutcome::Deferred { .. })
                                | Some(SupervisorProposalResolutionOutcome::Rejected) => {}
                            }
                        }
                        view.supervisor.apply_proposal_resolved(*proposal);
                        view.record_status(status_message);
                        view.refresh_supervisor_decisions_live(cx);
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("resolve supervisor proposal", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "resolve supervisor proposal",
                        unexpected_response("supervisor proposal", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    fn sync_supervisor_preset_editor_inputs(
        &mut self,
        surface: SupervisorSettingsSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.supervisor.preset_editor.clone() else {
            self.supervisor_inputs_mut(surface).synced_preset_editor_rev = None;
            return;
        };
        let rev = self.supervisor.preset_editor_revision;
        let needs_sync = self.supervisor_inputs(surface).synced_preset_editor_rev != Some(rev);

        if self.supervisor_inputs(surface).preset_name.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(draft.name.clone())
                    .placeholder("Preset name (e.g. Strict reviewer)")
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, state, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(draft) = view.supervisor.preset_editor.as_mut()
                    {
                        draft.name = state.read(cx).value().to_string();
                        cx.notify();
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).preset_name = Some(input);
        } else if needs_sync
            && let Some(input) = self.supervisor_inputs(surface).preset_name.clone()
        {
            input.update(cx, |state, cx| {
                state.set_value(draft.name.clone(), window, cx)
            });
        }

        if self
            .supervisor_inputs(surface)
            .preset_instructions
            .is_none()
        {
            let initial = draft.bundle.instructions.clone();
            let input = cx.new(|cx| {
                let mut state = TextareaState::new(window, cx);
                state.set_value(initial, window, cx);
                state.set_placeholder("Behavior instructions for this preset bundle…", window, cx);
                state
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, state, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(draft) = view.supervisor.preset_editor.as_mut()
                    {
                        draft.bundle.instructions = state.read(cx).value().to_string();
                        cx.notify();
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).preset_instructions = Some(input);
        } else if needs_sync
            && let Some(input) = self.supervisor_inputs(surface).preset_instructions.clone()
        {
            let value = draft.bundle.instructions.clone();
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }

        if self.supervisor_inputs(surface).preset_carry_on.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(draft.bundle.afk.carry_on_message.clone())
                    .placeholder("AFK carry-on message")
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                move |view, state, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(draft) = view.supervisor.preset_editor.as_mut()
                    {
                        draft.bundle.afk.carry_on_message = state.read(cx).value().to_string();
                        cx.notify();
                    }
                },
            ));
            self.supervisor_inputs_mut(surface).preset_carry_on = Some(input);
        } else if needs_sync
            && let Some(input) = self.supervisor_inputs(surface).preset_carry_on.clone()
        {
            let value = draft.bundle.afk.carry_on_message.clone();
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }

        let pending_clear_tool = self.supervisor_inputs(surface).pending_clear_preset_tool;
        if pending_clear_tool {
            self.supervisor_inputs_mut(surface)
                .pending_clear_preset_tool = false;
        }
        if self.supervisor_inputs(surface).preset_extra_tool.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Tool name…"));
            self.supervisor_inputs_mut(surface).preset_extra_tool = Some(input);
        } else if (needs_sync || pending_clear_tool)
            && let Some(input) = self.supervisor_inputs(surface).preset_extra_tool.clone()
        {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }

        let pending_clear_command = self.supervisor_inputs(surface).pending_clear_preset_command;
        if pending_clear_command {
            self.supervisor_inputs_mut(surface)
                .pending_clear_preset_command = false;
        }
        if self
            .supervisor_inputs(surface)
            .preset_extra_command
            .is_none()
        {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Command name…"));
            self.supervisor_inputs_mut(surface).preset_extra_command = Some(input);
        } else if (needs_sync || pending_clear_command)
            && let Some(input) = self.supervisor_inputs(surface).preset_extra_command.clone()
        {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }

        let pending_clear_model_pref = self
            .supervisor_inputs(surface)
            .pending_clear_preset_model_pref;
        if pending_clear_model_pref {
            self.supervisor_inputs_mut(surface)
                .pending_clear_preset_model_pref = false;
        }
        if self.supervisor_inputs(surface).preset_model_kind.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Kind (e.g. supervisor)"));
            self.supervisor_inputs_mut(surface).preset_model_kind = Some(input);
        } else if (needs_sync || pending_clear_model_pref)
            && let Some(input) = self.supervisor_inputs(surface).preset_model_kind.clone()
        {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }

        if self.supervisor_inputs(surface).preset_model_id.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("provider/model"));
            self.supervisor_inputs_mut(surface).preset_model_id = Some(input);
        } else if (needs_sync || pending_clear_model_pref)
            && let Some(input) = self.supervisor_inputs(surface).preset_model_id.clone()
        {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }

        if needs_sync {
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.preset_model_thinking = None;
            inputs.preset_model_fallbacks.clear();
            inputs.preset_model_selected_fallback = None;
            inputs.pending_reset_preset_fallback_select = true;
            inputs.synced_preset_editor_rev = Some(rev);
        }

        let active_node = self
            .session_node_ids
            .get(&self.active_session.id)
            .map(String::as_str)
            .unwrap_or(&self.default_backend_node_id);
        let provider_names = self.node_model_provider_names.get(active_node).cloned();
        let model_choices = model_choice_labels(&self.models, provider_names.as_ref());
        let mut fallback_items = Vec::with_capacity(model_choices.len() + 1);
        fallback_items.push("No fallback".to_owned());
        fallback_items.extend(model_choices.keys().cloned());

        let pending_reset_fallback_select = self
            .supervisor_inputs(surface)
            .pending_reset_preset_fallback_select;
        if pending_reset_fallback_select {
            self.supervisor_inputs_mut(surface)
                .pending_reset_preset_fallback_select = false;
        }
        let fallback_items_changed =
            self.supervisor_inputs(surface).preset_model_fallback_items != fallback_items;
        let selected_fallback_label = self
            .supervisor_inputs(surface)
            .preset_model_selected_fallback
            .as_ref()
            .map(|model| model_choice_label(model, provider_names.as_ref()))
            .unwrap_or_else(|| "No fallback".to_owned());

        if let Some(select) = self
            .supervisor_inputs(surface)
            .preset_model_fallback_select
            .clone()
        {
            if fallback_items_changed
                || needs_sync
                || pending_clear_model_pref
                || pending_reset_fallback_select
            {
                select.update(cx, |state, cx| {
                    state.set_items(SearchableVec::new(fallback_items.clone()), window, cx);
                    state.set_selected_value(&selected_fallback_label, window, cx);
                });
            }
        } else {
            let selected_index = fallback_items
                .iter()
                .position(|item| item == &selected_fallback_label)
                .map(|row| IndexPath::default().row(row));
            let select = cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(fallback_items.clone()),
                    selected_index,
                    window,
                    cx,
                )
                .searchable(true)
            });
            self.input_subscriptions.push(cx.subscribe(
                &select,
                move |view, _, event: &SelectEvent<SearchableVec<String>>, cx| {
                    if let SelectEvent::Confirm(Some(label)) = event {
                        let chosen = if label == "No fallback" {
                            None
                        } else {
                            view.supervisor_inputs(surface)
                                .preset_model_fallback_choices
                                .get(label)
                                .cloned()
                        };
                        view.supervisor_inputs_mut(surface)
                            .preset_model_selected_fallback = chosen;
                        view.supervisor.preset_error = None;
                        cx.notify();
                    }
                },
            ));
            self.supervisor_inputs_mut(surface)
                .preset_model_fallback_select = Some(select);
        }
        {
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.preset_model_fallback_choices = model_choices;
            inputs.preset_model_fallback_items = fallback_items;
        }
    }

    /// Fetches the global supervisor preset library from the server.
    pub(crate) fn refresh_supervisor_presets(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected() {
            return;
        }
        self.supervisor.loading_presets = true;
        self.supervisor.preset_error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::ListPresets),
            |view, response, _| {
                view.supervisor.loading_presets = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Presets { presets })) => {
                        view.supervisor.apply_presets(presets);
                    }
                    Err(error) => {
                        view.supervisor.preset_error = Some(error.message.clone());
                        view.record_backend_error("load supervisor presets", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "load supervisor presets",
                        unexpected_response("supervisor presets", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    pub(crate) fn open_new_preset_editor(&mut self, cx: &mut Context<Self>) {
        self.supervisor.preset_error = None;
        self.supervisor.preset_editor = Some(SupervisorPresetEditorDraft {
            preset_id: None,
            expected_version: 0,
            builtin: false,
            name: String::new(),
            bundle: SupervisorPolicy::default(),
        });
        self.supervisor.preset_editor_revision =
            self.supervisor.preset_editor_revision.saturating_add(1);
        cx.notify();
    }

    pub(crate) fn open_edit_preset_editor(
        &mut self,
        preset: SupervisorPreset,
        cx: &mut Context<Self>,
    ) {
        self.supervisor.preset_error = None;
        self.supervisor.preset_editor = Some(SupervisorPresetEditorDraft {
            preset_id: Some(preset.id),
            expected_version: preset.version,
            builtin: preset.builtin,
            name: preset.name,
            bundle: preset.bundle,
        });
        self.supervisor.preset_editor_revision =
            self.supervisor.preset_editor_revision.saturating_add(1);
        cx.notify();
    }

    pub(crate) fn close_preset_editor(&mut self, cx: &mut Context<Self>) {
        self.supervisor.preset_error = None;
        self.supervisor.preset_editor = None;
        self.supervisor.preset_editor_revision =
            self.supervisor.preset_editor_revision.saturating_add(1);
        cx.notify();
    }

    pub(crate) fn with_preset_editor_bundle(
        &mut self,
        update: impl FnOnce(&mut SupervisorPolicy),
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.supervisor.preset_editor.as_mut() {
            update(&mut draft.bundle);
            cx.notify();
        }
    }

    pub(crate) fn toggle_preset_editor_afk(&mut self, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(|b| b.afk.enabled = !b.afk.enabled, cx);
    }

    pub(crate) fn toggle_preset_editor_ro_auto_approve(&mut self, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(
            |b| b.afk.read_only_auto_approve = !b.afk.read_only_auto_approve,
            cx,
        );
    }

    pub(crate) fn cycle_preset_editor_strategy(&mut self, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(policy_cycle_question_strategy, cx);
    }

    pub(crate) fn adjust_preset_editor_deny_after(&mut self, delta: i64, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(|b| policy_adjust_deny_after_secs(b, delta), cx);
    }

    pub(crate) fn toggle_preset_editor_hung_watch(&mut self, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(|b| b.hung_watch.enabled = !b.hung_watch.enabled, cx);
    }

    pub(crate) fn adjust_preset_editor_hung_threshold(
        &mut self,
        delta: i64,
        cx: &mut Context<Self>,
    ) {
        self.with_preset_editor_bundle(|b| policy_adjust_hung_threshold_secs(b, delta), cx);
    }

    pub(crate) fn toggle_preset_editor_usage_guard(&mut self, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(|b| b.usage_guard.enabled = !b.usage_guard.enabled, cx);
    }

    pub(crate) fn adjust_preset_editor_usage_warn(&mut self, delta: i16, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(|b| policy_adjust_usage_warn_pct(b, delta), cx);
    }

    pub(crate) fn add_preset_editor_extra_tool(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        let trimmed = self
            .supervisor_inputs(surface)
            .preset_extra_tool
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let existing = self
            .supervisor
            .preset_editor
            .as_ref()
            .map(|d| d.bundle.afk.extra_read_only_tools.clone())
            .unwrap_or_default();
        if let Err(err) = self.validate_extra_tool_in(&trimmed, &existing) {
            self.supervisor.preset_error = Some(err);
            cx.notify();
            return;
        }
        if let Some(draft) = self.supervisor.preset_editor.as_mut() {
            if !draft
                .bundle
                .afk
                .extra_read_only_tools
                .iter()
                .any(|item| item == &trimmed)
            {
                draft.bundle.afk.extra_read_only_tools.push(trimmed);
            }
            self.supervisor.preset_error = None;
            self.supervisor_inputs_mut(surface)
                .pending_clear_preset_tool = true;
        }
        cx.notify();
    }

    pub(crate) fn remove_preset_editor_extra_tool(&mut self, tool: &str, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(
            |b| b.afk.extra_read_only_tools.retain(|item| item != tool),
            cx,
        );
    }

    pub(crate) fn add_preset_editor_extra_command(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        let trimmed = self
            .supervisor_inputs(surface)
            .preset_extra_command
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let existing = self
            .supervisor
            .preset_editor
            .as_ref()
            .map(|d| d.bundle.afk.extra_read_only_commands.clone())
            .unwrap_or_default();
        if let Err(err) = self.validate_extra_command_in(&trimmed, &existing) {
            self.supervisor.preset_error = Some(err);
            cx.notify();
            return;
        }
        if let Some(draft) = self.supervisor.preset_editor.as_mut() {
            if !draft
                .bundle
                .afk
                .extra_read_only_commands
                .iter()
                .any(|item| item == &trimmed)
            {
                draft.bundle.afk.extra_read_only_commands.push(trimmed);
            }
            self.supervisor.preset_error = None;
            self.supervisor_inputs_mut(surface)
                .pending_clear_preset_command = true;
        }
        cx.notify();
    }

    pub(crate) fn remove_preset_editor_extra_command(
        &mut self,
        command: &str,
        cx: &mut Context<Self>,
    ) {
        self.with_preset_editor_bundle(
            |b| {
                b.afk
                    .extra_read_only_commands
                    .retain(|item| item != command)
            },
            cx,
        );
    }

    pub(crate) fn cycle_preset_editor_model_thinking(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        let next = next_thinking_level(self.supervisor_inputs(surface).preset_model_thinking);
        self.supervisor_inputs_mut(surface).preset_model_thinking = next;
        cx.notify();
    }

    /// Stages the selected live fallback model in the preset editor's model
    /// preference form, reusing the same catalog/duplicate/cap validation as
    /// policy model preferences.
    pub(crate) fn add_preset_editor_model_pref_fallback(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        let Some(fallback_model) = self
            .supervisor_inputs(surface)
            .preset_model_selected_fallback
            .clone()
        else {
            self.supervisor.preset_error =
                Some("Select a fallback model from the live model list to add.".to_owned());
            cx.notify();
            return;
        };
        let raw_preferred = self
            .supervisor_inputs(surface)
            .preset_model_id
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let preferred_canonical = (!raw_preferred.is_empty()).then(|| {
            loom_protocol::normalize_preference_model_id(&raw_preferred)
                .unwrap_or_else(|_| raw_preferred.clone())
        });
        let inputs = self.supervisor_inputs(surface);
        if let Err(error) = validate_staged_model_fallback(
            &self.models,
            &fallback_model,
            preferred_canonical.as_deref(),
            &inputs.preset_model_fallbacks,
        ) {
            self.supervisor.preset_error = Some(error);
            cx.notify();
            return;
        }
        let inputs = self.supervisor_inputs_mut(surface);
        inputs.preset_model_fallbacks.push(fallback_model);
        inputs.preset_model_selected_fallback = None;
        inputs.pending_reset_preset_fallback_select = true;
        self.supervisor.preset_error = None;
        cx.notify();
    }

    /// Removes one staged fallback model by index from the preset editor form.
    pub(crate) fn remove_preset_editor_model_pref_fallback(
        &mut self,
        surface: SupervisorSettingsSurface,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let inputs = self.supervisor_inputs_mut(surface);
        if index < inputs.preset_model_fallbacks.len() {
            inputs.preset_model_fallbacks.remove(index);
            self.supervisor.preset_error = None;
            cx.notify();
        }
    }

    pub(crate) fn add_preset_editor_model_pref(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        let raw_kind = self
            .supervisor_inputs(surface)
            .preset_model_kind
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let kind = match normalize_child_model_kind(&raw_kind) {
            Ok(normalized) => normalized,
            Err(error) => {
                self.supervisor.preset_error = Some(error.message);
                cx.notify();
                return;
            }
        };
        let raw_model = self
            .supervisor_inputs(surface)
            .preset_model_id
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if raw_model.is_empty() {
            self.supervisor.preset_error =
                Some("Enter a '<provider>/<model>' preference model ID.".to_owned());
            cx.notify();
            return;
        }
        let normalized_model = match loom_protocol::normalize_preference_model_id(&raw_model) {
            Ok(normalized) => normalized,
            Err(error) => {
                self.supervisor.preset_error = Some(error.message);
                cx.notify();
                return;
            }
        };
        let fallbacks = {
            let inputs = self.supervisor_inputs(surface);
            match validate_model_pref_fallbacks(
                &self.models,
                &normalized_model,
                &inputs.preset_model_fallbacks,
                inputs.preset_model_selected_fallback.as_ref(),
            ) {
                Ok(fallbacks) => fallbacks,
                Err(error) => {
                    self.supervisor.preset_error = Some(error);
                    cx.notify();
                    return;
                }
            }
        };
        let thinking = self.supervisor_inputs(surface).preset_model_thinking;
        let succeeded = if let Some(draft) = self.supervisor.preset_editor.as_mut() {
            if let Err(error) = draft.bundle.set_model_preference(
                &kind,
                ModelPreference {
                    model: normalized_model,
                    thinking,
                    fallbacks,
                },
            ) {
                self.supervisor.preset_error = Some(error.message);
                false
            } else {
                self.supervisor.preset_error = None;
                true
            }
        } else {
            false
        };
        if succeeded {
            let inputs = self.supervisor_inputs_mut(surface);
            inputs.preset_model_thinking = None;
            inputs.preset_model_fallbacks.clear();
            inputs.preset_model_selected_fallback = None;
            inputs.pending_clear_preset_model_pref = true;
            inputs.pending_reset_preset_fallback_select = true;
        }
        cx.notify();
    }

    pub(crate) fn remove_preset_editor_model_pref(&mut self, kind: &str, cx: &mut Context<Self>) {
        self.with_preset_editor_bundle(
            |b| {
                b.model_preferences.remove(kind);
            },
            cx,
        );
    }

    /// Saves the active preset draft to the global preset library via
    /// `SupervisorRequest::SavePreset`.
    pub(crate) fn save_preset_editor(
        &mut self,
        surface: SupervisorSettingsSurface,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() {
            self.supervisor.preset_error =
                Some("Wait for the current supervisor operation to finish.".to_owned());
            cx.notify();
            return;
        }
        if !self.is_connected() {
            self.supervisor.preset_error =
                Some("Connect to a worker before saving supervisor presets.".to_owned());
            cx.notify();
            return;
        }
        let inputs = self.supervisor_inputs(surface);
        let name_val = inputs
            .preset_name
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let instr_val = inputs
            .preset_instructions
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let carry_val = inputs
            .preset_carry_on
            .as_ref()
            .map(|input| input.read(cx).value().to_string());

        let Some(draft) = self.supervisor.preset_editor.as_mut() else {
            return;
        };
        if let Some(name) = name_val {
            draft.name = name;
        }
        if let Some(instr) = instr_val {
            draft.bundle.instructions = instr;
        }
        if let Some(carry) = carry_val {
            draft.bundle.afk.carry_on_message = carry;
        }
        let preset_id = draft.preset_id;
        let expected_version = draft.expected_version;
        let name = draft.name.clone();
        let bundle = draft.bundle.clone();

        self.supervisor.saving_preset = true;
        self.supervisor.preset_error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::SavePreset {
                preset_id,
                expected_version,
                name,
                bundle: Box::new(bundle),
            }),
            |view, response, cx| {
                view.supervisor.saving_preset = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Preset { preset })) => {
                        let saved_id = preset.id;
                        let saved_name = preset.name.clone();
                        let saved_version = preset.version;
                        view.supervisor.apply_saved_preset(*preset);
                        view.record_status(format!(
                            "Saved supervisor preset '{saved_name}' (v{saved_version})"
                        ));
                        if view.supervisor.applied_preset_id == Some(saved_id) {
                            view.refresh_supervisor_policy(cx);
                        }
                    }
                    Err(error) => {
                        view.supervisor.preset_error = Some(error.message.clone());
                        view.record_backend_error("save supervisor preset", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "save supervisor preset",
                        unexpected_response("supervisor preset", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    pub(crate) fn delete_supervisor_preset(
        &mut self,
        preset_id: SupervisorPresetId,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() || !self.is_connected() {
            return;
        }
        self.supervisor.saving_preset = true;
        self.supervisor.preset_error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::DeletePreset { preset_id }),
            |view, response, _| {
                view.supervisor.saving_preset = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::PresetDeleted {
                        preset_id,
                    })) => {
                        view.supervisor.apply_deleted_preset(preset_id);
                        view.record_status(format!("Deleted supervisor preset {preset_id}"));
                    }
                    Err(error) => {
                        view.supervisor.preset_error = Some(error.message.clone());
                        view.record_backend_error("delete supervisor preset", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "delete supervisor preset",
                        unexpected_response("supervisor preset deleted", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    fn apply_scope_policy_mutation(
        &mut self,
        action_label: &'static str,
        request: SupervisorRequest,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.policy_busy() || !self.is_connected() {
            return;
        }
        self.supervisor.saving_policy = true;
        self.supervisor.error = None;
        self.supervisor.preset_error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(request),
            move |view, response, cx| {
                view.supervisor.saving_policy = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        catalog,
                        meta,
                        ..
                    })) => {
                        view.supervisor.apply_policy_with_meta(
                            returned_scope,
                            version,
                            stored,
                            policy,
                            *catalog,
                            *meta,
                        );
                        view.supervisor.allowlist_error = None;
                        view.supervisor.model_pref_error = None;
                        view.invalidate_carry_on_sync();
                        view.record_status(format!(
                            "Updated supervisor policy (v{version}) for {returned_scope}"
                        ));
                    }
                    Err(error) => {
                        let is_conflict = error.code == ErrorCode::Conflict;
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error(action_label, error);
                        if is_conflict {
                            view.refresh_supervisor_policy_inner(false, cx);
                        }
                    }
                    Ok(other) => view.record_backend_error(
                        action_label,
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    fn current_expected_version(&self, scope: SupervisorScope) -> u64 {
        if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        }
    }

    /// Live-links a global preset to the active scope (pre-filling overrides
    /// for existing differing local fields).
    pub(crate) fn apply_supervisor_preset(
        &mut self,
        preset_id: SupervisorPresetId,
        cx: &mut Context<Self>,
    ) {
        let scope = self.active_supervisor_scope();
        let expected_version = self.current_expected_version(scope);
        self.apply_scope_policy_mutation(
            "apply supervisor preset",
            SupervisorRequest::ApplyPreset {
                scope,
                expected_version,
                preset_id,
            },
            cx,
        );
    }

    /// Materializes the current effective policy locally and breaks the preset link.
    pub(crate) fn detach_supervisor_preset(&mut self, cx: &mut Context<Self>) {
        let scope = self.active_supervisor_scope();
        let expected_version = self.current_expected_version(scope);
        self.apply_scope_policy_mutation(
            "detach supervisor preset",
            SupervisorRequest::DetachPreset {
                scope,
                expected_version,
            },
            cx,
        );
    }

    /// Clears a single override on a live-linked policy, restoring the linked
    /// preset's value for `field`.
    pub(crate) fn clear_supervisor_override(
        &mut self,
        field: SupervisorPolicyField,
        cx: &mut Context<Self>,
    ) {
        let scope = self.active_supervisor_scope();
        let expected_version = self.current_expected_version(scope);
        self.apply_scope_policy_mutation(
            "reset supervisor override",
            SupervisorRequest::ClearOverride {
                scope,
                expected_version,
                field,
            },
            cx,
        );
    }

    /// Sends one interactive prompt from the bot-mode composer to the
    /// supervisor bot (`SupervisorRequest::Chat`).
    pub(crate) fn send_bot_mode_chat(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected() || self.supervisor.sending_chat {
            return;
        }
        let message = self
            .bot_mode_policy_inputs
            .bot_chat_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if message.is_empty() {
            return;
        }
        let scope = self.active_supervisor_scope();
        let user_prompt = message.clone();
        self.supervisor.sending_chat = true;
        self.supervisor.chat_error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::Chat { scope, message }),
            move |view, response, _| {
                view.supervisor.sending_chat = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::ChatReply {
                        reply,
                        model_id,
                        used_fallback,
                        fallback_reason,
                        ..
                    })) => {
                        view.supervisor.chat_error = None;
                        view.supervisor.chat_messages.push(SupervisorChatEntry {
                            user: user_prompt,
                            reply,
                            model_id,
                            used_fallback,
                            fallback_reason,
                        });
                        view.bot_mode_policy_inputs.pending_clear_bot_chat = true;
                    }
                    Err(error) => {
                        view.supervisor.chat_error = Some(error.message.clone());
                        view.record_backend_error("send supervisor chat message", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "send supervisor chat message",
                        unexpected_response("supervisor chat reply", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    pub(crate) fn supervisor_simplest_uses_model_path(&self, policy: &SupervisorPolicy) -> bool {
        !policy.instructions.trim().is_empty()
            || policy
                .model_preferences
                .contains_key(loom_protocol::SUPERVISOR_MODEL_PREFERENCE_KIND)
            || policy.model_preferences.contains_key("default")
            || self.models.iter().any(is_live_supervisor_model)
    }

    pub(crate) fn supervisor_question_strategy_label(
        &self,
        policy: &SupervisorPolicy,
    ) -> &'static str {
        match policy.afk.question_strategy {
            loom_protocol::QuestionStrategy::Escalate => "Escalate",
            loom_protocol::QuestionStrategy::Simplest => {
                if self.supervisor_simplest_uses_model_path(policy) {
                    "Simplest (model, rules floor)"
                } else {
                    "Simplest (rules-only)"
                }
            }
        }
    }
}

fn validate_staged_model_fallback(
    live_models: &[ModelId],
    fallback_model: &ModelId,
    preferred_canonical: Option<&str>,
    existing_fallbacks: &[ModelId],
) -> std::result::Result<(), String> {
    if !live_models.iter().any(|live| live == fallback_model) {
        return Err(format!(
            "Fallback model '{}' is not in the worker's live model catalog.",
            format_preference_model_id(fallback_model.as_str())
        ));
    }
    let fallback_canonical = loom_protocol::normalize_preference_model_id(fallback_model.as_str())
        .unwrap_or_else(|_| fallback_model.as_str().to_owned());
    if preferred_canonical == Some(fallback_canonical.as_str()) {
        return Err(format!(
            "Fallback model '{}' duplicates the preferred model.",
            format_preference_model_id(fallback_model.as_str())
        ));
    }
    if existing_fallbacks.iter().any(|existing| {
        existing == fallback_model
            || loom_protocol::normalize_preference_model_id(existing.as_str())
                .ok()
                .as_deref()
                == Some(fallback_canonical.as_str())
    }) {
        return Err(format!(
            "Fallback model '{}' is already in the fallback list.",
            format_preference_model_id(fallback_model.as_str())
        ));
    }
    if existing_fallbacks.len() >= MAX_MODEL_PREFERENCE_FALLBACKS {
        return Err(format!(
            "Model preferences may contain at most {MAX_MODEL_PREFERENCE_FALLBACKS} fallback \
             models."
        ));
    }
    Ok(())
}

fn validate_model_pref_fallbacks(
    live_models: &[ModelId],
    preferred_canonical: &str,
    staged_fallbacks: &[ModelId],
    pending_fallback: Option<&ModelId>,
) -> std::result::Result<Vec<String>, String> {
    let total = staged_fallbacks.len() + usize::from(pending_fallback.is_some());
    let mut accepted_models: Vec<ModelId> = Vec::with_capacity(total);
    let mut fallbacks: Vec<String> = Vec::with_capacity(total);
    for fallback_model in staged_fallbacks.iter().chain(pending_fallback) {
        validate_staged_model_fallback(
            live_models,
            fallback_model,
            Some(preferred_canonical),
            &accepted_models,
        )?;
        accepted_models.push(fallback_model.clone());
        fallbacks.push(fallback_model.as_str().to_owned());
    }
    Ok(fallbacks)
}

fn is_live_supervisor_model(model: &ModelId) -> bool {
    let display = format_preference_model_id(model.as_str());
    display != "deterministic/demo"
        && !display.starts_with("deterministic/")
        && !display.starts_with("decider/")
}

fn next_thinking_level(current: Option<ThinkingLevel>) -> Option<ThinkingLevel> {
    match current {
        None => Some(ThinkingLevel::Off),
        Some(ThinkingLevel::Off) => Some(ThinkingLevel::Low),
        Some(ThinkingLevel::Low) => Some(ThinkingLevel::Medium),
        Some(ThinkingLevel::Medium) => Some(ThinkingLevel::High),
        Some(ThinkingLevel::High) => Some(ThinkingLevel::Max),
        Some(ThinkingLevel::Max) => None,
    }
}
