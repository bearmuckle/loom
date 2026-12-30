use super::*;

impl LoomView {
    pub(crate) fn submit_composer(&mut self, cx: &mut Context<Self>) {
        let text = self
            .composer_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default()
            .trim()
            .to_owned();
        if text.is_empty() {
            return;
        }
        self.clear_composer_on_render = true;
        #[cfg(target_family = "wasm")]
        if self.browser_demo_mode {
            self.send_message(text, cx);
            return;
        }
        if text.starts_with('/') {
            self.run_slash_command(&text, cx);
            return;
        }
        if self.is_offline() || self.connectivity.silent_reconnect_in_flight {
            if !self.queue_offline_prompt(text) {
                // The queue is full, so the draft stays for a later send.
                self.clear_composer_on_render = false;
            }
            cx.notify();
            return;
        }
        if !self.send_composer_text(text.clone(), cx) {
            // Nothing was sent, so the draft stays in the composer.
            self.clear_composer_on_render = false;
        }
    }

    /// Starts editing the composer from a tap anywhere in the field.
    ///
    /// The composer field's wrapper calls this so a tap on the padding around
    /// the text element also focuses the input. Touch taps in GPUI resolve into
    /// a synthesized `MouseDown`/`MouseUp` synchronously inside the browser's
    /// `pointerup` user gesture, and `track_focus` calls `prevent_default()`,
    /// which skips the web platform's fallback `pointerup` keyboard heuristic.
    /// Requesting the keyboard explicitly here keeps padding taps and direct
    /// focus actions (such as "Answer in your own words") raising the software
    /// keyboard inside the gesture.
    pub(crate) fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session_permissions().can_act {
            return;
        }
        let Some(input) = self.composer_input.clone() else {
            return;
        };
        input.update(cx, |state, cx| state.focus(window, cx));
        window.request_virtual_keyboard();
    }

    /// Focuses the composer from a pointer or touch tap on the field wrapper.
    ///
    /// When the tap landed inside the inner `Textarea`, `gpui-base` already
    /// focused the input, placed the caret, marked default prevented via
    /// `track_focus`, and (for touch) requested the virtual keyboard; skipping
    /// a second request avoids duplicate `blur()`/`focus()` cycles on mobile
    /// browsers. Taps on the wrapper's padding bypass the inner text element,
    /// so this focuses the composer and requests the keyboard explicitly.
    pub(crate) fn focus_composer_on_tap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::Focusable as _;

        if !self.session_permissions().can_act {
            return;
        }
        let Some(input) = self.composer_input.clone() else {
            return;
        };
        if !input.read(cx).focus_handle(cx).is_focused(window) {
            self.focus_composer(window, cx);
        } else if !window.default_prevented() {
            window.request_virtual_keyboard();
        }
    }

    pub(crate) fn run_slash_command(&mut self, text: &str, cx: &mut Context<Self>) {
        // Split only the command name from its argument: a goal is free text,
        // so everything after the command is the argument.
        let mut parts = text.splitn(2, char::is_whitespace);
        let command = parts.next().unwrap_or_default();
        let name = command.trim_start_matches('/');
        let argument = parts.next().map(str::trim).filter(|rest| !rest.is_empty());
        self.run_command(name, argument, cx);
    }

    /// Runs a command by name, shared by slash commands and the palette.
    pub(crate) fn run_command(
        &mut self,
        name: &str,
        argument: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        match name {
            "" | "help" => self.record_status(
                "Commands: /new, /repo, /review, /stop, /archived, /goal, /providers, /settings, /about, /help",
            ),
            "new" => self.begin_source_dialog(SessionSourceDialogPurpose::StartSession, cx),
            "repo" | "repository" => {
                self.begin_source_dialog(SessionSourceDialogPurpose::AddToSession, cx)
            }
            "review" => self.toggle_review_pane(cx),
            "stop" => {
                if self.run_can_interrupt() {
                    self.interrupt_active_run(cx);
                } else {
                    self.record_status("No active run to stop.");
                }
            }
            "providers" => self.open_providers_from_menu(cx),
            "archived" => self.open_archived_sessions(cx),
            "settings" => self.open_settings_from_menu(cx),
            "about" => self.open_about_from_menu(cx),
            "model" => match argument {
                Some(model) => {
                    self.record_status(format!("Use the model picker to switch to '{model}'."))
                }
                None => self.record_status(format!("Current model: {}", self.model.as_str())),
            },
            "goal" => match argument {
                // `/goal clear` clears the durable goal; any other argument
                // states or replaces it.
                Some("clear") => self.set_session_goal(None, cx),
                Some(goal) => match loom_core::normalize_session_goal(goal) {
                    Ok(goal) => self.set_session_goal(Some(goal), cx),
                    Err(error) => self.record_backend_error("set session goal", error),
                },
                None => match self.active_session.goal.as_deref() {
                    Some(goal) => self.record_status(format!("Goal: {goal}")),
                    None => self.record_status(
                        "No goal set. Use /goal <text> to set one, or /goal clear to clear it.",
                    ),
                },
            },
            command => self.record_status(format!("Unknown command '{command}'. Try /help.")),
        }
        cx.notify();
    }

    /// Sends the session's new goal, or `None` to clear it.
    fn set_session_goal(&mut self, goal: Option<String>, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        self.record_status(if goal.is_some() {
            "Setting goal..."
        } else {
            "Clearing goal..."
        });
        self.dispatch(
            cx,
            ClientRequest::Session(SessionRequest::SetAgentSessionGoal { session_id, goal }),
            move |view, response, cx| match response.result {
                Ok(ServerResponse::Session(SessionResponse::AgentSessionGoalChanged(snapshot))) => {
                    let cleared = snapshot.goal.is_none();
                    view.active_session = snapshot;
                    view.update_session_list();
                    view.record_status(if cleared {
                        "Goal cleared."
                    } else {
                        "Goal updated."
                    });
                    // A goal set while idle starts work on it; an active run
                    // picks the new goal up on its next turn.
                    if let Some(goal) = view.active_session.goal.clone()
                        && !view.run_is_active()
                    {
                        view.send_composer_text(format!("Work toward the goal: {goal}"), cx);
                    }
                }
                Err(error) => view.record_backend_error("set session goal", error),
                Ok(response) => view.record_backend_error(
                    "set session goal",
                    unexpected_response("session goal", response),
                ),
            },
        );
    }

    /// Handles the escape key: dismisses the innermost open dialog or pane, and
    /// otherwise interrupts the active run when it can still be interrupted.
    ///
    /// Escape is advertised as the "Stop run" shortcut, so an open surface wins
    /// only because dismissing it is the smaller, reversible action. Returns
    /// whether the keystroke was consumed, so a caller can stop propagation
    /// only when something actually changed.
    pub(crate) fn handle_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dismiss_open_surface(cx) {
            return true;
        }
        if !self.run_can_interrupt() {
            return false;
        }
        self.interrupt_active_run(cx);
        true
    }

    /// Dismisses the innermost open dialog or pane, returning whether one was
    /// open.
    ///
    /// The covering surface is one value, so Escape closes whatever that value
    /// names, including the archived-session surface, instead of walking a
    /// second list that can fall behind the openers.
    ///
    /// Split out of the escape handler so the dismissal decision is testable
    /// without sending a run-control request.
    /// Whether any dismissible overlay or mobile drawer/panel is currently open.
    #[cfg(any(target_family = "wasm", test))]
    pub(crate) fn has_dismissible_surface(&self, layout: ResponsiveLayout) -> bool {
        self.command_palette_open
            || self.dialogs.archive_confirm.is_some()
            || self.dialogs.project_delete.is_some()
            || self.dialogs.phone_pairing.is_some()
            || self.covering_surface().is_some()
            || self.session_drawer_open
            || (layout.phone && self.review.open)
    }

    pub(crate) fn dismiss_open_surface(&mut self, cx: &mut Context<Self>) -> bool {
        if self.command_palette_open {
            self.close_command_palette(cx);
            return true;
        }
        if self.dialogs.archive_confirm.take().is_some() {
            cx.notify();
            return true;
        }
        if self.dialogs.project_delete.is_some() {
            self.cancel_project_delete(cx);
            return true;
        }
        if self.dialogs.phone_pairing.is_some() {
            self.close_phone_pairing(cx);
            return true;
        }
        if self.close_covering_surface() {
            cx.notify();
            return true;
        }
        if self.session_drawer_open {
            self.session_drawer_open = false;
            cx.notify();
            return true;
        }
        if self.review.open {
            self.review.open = false;
            self.project_child_review = None;
            cx.notify();
            return true;
        }
        false
    }

    /// Recomputes the composer's inline completion from the current text.
    ///
    /// An `@` token offers the session's people before file paths: a mention
    /// the roster answers to is what the user means, and offering files there
    /// would let Enter replace a name with a path.
    pub(crate) fn refresh_composer_completion(&mut self, cx: &mut Context<Self>) {
        if self.suppress_completion_once {
            self.suppress_completion_once = false;
            self.session.composer_completion = None;
            return;
        }
        let value = self
            .composer_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        self.session.composer_completion = completion_for_value(&value).map(|completion| {
            if completion.kind == CompletionKind::File
                && !self
                    .people_completion_candidates(&completion.query)
                    .is_empty()
            {
                ComposerCompletion {
                    kind: CompletionKind::Person,
                    ..completion
                }
            } else {
                completion
            }
        });
        cx.notify();
    }

    /// Roster people offered for `@` completion, as (mention name, detail).
    /// The caller is left out because mentioning yourself addresses nobody
    /// else.
    pub(crate) fn people_completion_candidates(&self, query: &str) -> Vec<(String, String)> {
        let query = query.to_lowercase();
        let me = self
            .collaboration
            .identity
            .as_ref()
            .map(|identity| identity.id);
        self.collaboration
            .roster
            .iter()
            .filter(|entry| Some(entry.participant.id) != me)
            .filter_map(|entry| {
                let name = entry.participant.display_name.split_whitespace().next()?;
                let matches = query.is_empty()
                    || entry
                        .participant
                        .display_name
                        .to_lowercase()
                        .starts_with(&query)
                    || name.to_lowercase().starts_with(&query);
                matches.then(|| {
                    (
                        name.to_owned(),
                        format!(
                            "{} · messages people",
                            crate::collaboration::role_label(entry.role)
                        ),
                    )
                })
            })
            .collect()
    }

    /// Applies the highlighted completion to the composer text.
    pub(crate) fn accept_composer_completion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(completion) = self.session.composer_completion.take() else {
            return;
        };
        let Some(input) = self.composer_input.clone() else {
            return;
        };
        let value = input.read(cx).value().to_string();
        let replacement = match completion.kind {
            CompletionKind::Command => {
                let matches = commands_matching(&completion.query);
                let Some(command) = matches.get(completion.selected).copied() else {
                    return;
                };
                replace_command_token(&value, command.name)
            }
            CompletionKind::Person => {
                let candidates = self.people_completion_candidates(&completion.query);
                let Some((name, _)) = candidates.get(completion.selected) else {
                    return;
                };
                replace_last_token(&value, &format!("@{name} "))
            }
            CompletionKind::File => {
                let matches = self.file_completion_candidates();
                let filtered = matches
                    .iter()
                    .filter(|path| path.contains(&completion.query))
                    .collect::<Vec<_>>();
                let Some(path) = filtered.get(completion.selected) else {
                    return;
                };
                replace_last_token(&value, &format!("@{path} "))
            }
        };
        self.suppress_completion_once = true;
        input.update(cx, |state, cx| state.set_value(replacement, window, cx));
        input.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Paths offered for `@` completion: changed files and attached sources.
    pub(crate) fn file_completion_candidates(&self) -> Vec<String> {
        let mut candidates = self
            .review
            .vcs
            .as_ref()
            .map(|status| {
                status
                    .files
                    .iter()
                    .map(|file| file.path.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        candidates.extend(self.review.changes.iter().map(|change| change.path.clone()));
        candidates.extend(
            self.session_directories
                .iter()
                .map(|directory| directory.path.clone()),
        );
        candidates.sort();
        candidates.dedup();
        candidates
    }

    pub(crate) fn toggle_command_palette(&mut self, cx: &mut Context<Self>) {
        self.command_palette_open = !self.command_palette_open;
        self.command_palette_selection = 0;
        cx.notify();
    }

    pub(crate) fn close_command_palette(&mut self, cx: &mut Context<Self>) {
        self.command_palette_open = false;
        self.command_palette_selection = 0;
        cx.notify();
    }

    /// Runs the highlighted palette command and closes the palette.
    pub(crate) fn confirm_command_palette(&mut self, cx: &mut Context<Self>) {
        let query = self
            .command_palette_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let matches = commands_matching(&query);
        let name = matches
            .get(self.command_palette_selection)
            .or_else(|| matches.first())
            .map(|command| command.name);
        self.command_palette_open = false;
        self.command_palette_selection = 0;
        if let Some(name) = name {
            self.run_command(name, None, cx);
        }
        cx.notify();
    }
}
