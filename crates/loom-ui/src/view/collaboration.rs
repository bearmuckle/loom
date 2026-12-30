//! Multi-user requests: identity, roster and access, peer chat, ordered agent
//! directions, and the session's provider credential.

use loom_protocol::{
    AccessRequest, AccessRequestId, AccessResponse, CollaborationRequest, CollaborationResponse,
    CredentialId, ParticipantId, RunActionOutcome, SessionRole,
};

use super::*;
use crate::collaboration::{
    CollaborationSupport, ComposerRoute, ControlRoute, SessionPermissions, addressing_for,
    is_unsupported_error, route_composer, route_control,
};
use loom_core::{GitHubSignInStatus, ParticipantIdentity, RunControlAction};

/// A direction the worker is holding for a busy run until the agent's next
/// safe step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueuedDirection {
    pub(crate) session_id: AgentSessionId,
    pub(crate) text: String,
    /// Number of matching user rows already present in the timeline (plus
    /// earlier queued copies) when this direction was queued, so settling
    /// against a rebuilt transcript does not mistake an older identical prompt
    /// for delivery of this direction.
    pub(crate) prior_timeline_matches: usize,
}

impl LoomView {
    /// The worker node the active session lives on.
    pub(crate) fn active_node_id(&self) -> &str {
        self.session_node_ids
            .get(&self.active_session.id)
            .map(String::as_str)
            .unwrap_or(&self.default_backend_node_id)
    }

    /// Whether `node_id` is a connection opened without a credential that has
    /// not signed in yet.
    pub(crate) fn node_awaits_sign_in(&self, node_id: &str) -> bool {
        self.awaiting_sign_in_nodes.contains(node_id)
    }

    /// Whether the connection to `node_id` was opened with an access token.
    ///
    /// A token connection is an operator: it is not subject to session roles,
    /// and a GitHub sign-in on top of it only attributes actions to a person.
    /// Only connections opened without a credential are governed by the roles
    /// the worker reports.
    pub(crate) fn node_uses_operator_token(&self, node_id: &str) -> bool {
        !self.unsigned_nodes.contains(node_id)
    }

    /// Whether the active connection waits for a GitHub sign-in.
    ///
    /// A pre-login connection is neither an operator nor a person: it holds no
    /// identity and no grants, so nothing that needs either may be used until
    /// someone signs in.
    pub(crate) fn awaits_sign_in(&self) -> bool {
        self.node_awaits_sign_in(self.active_node_id()) && self.collaboration.identity.is_none()
    }

    /// What the active connection may do. A connection waiting for sign-in is
    /// locked rather than unrestricted, because `UNRESTRICTED` is what an
    /// operator token earns. A token connection keeps that authority even after
    /// signing in, so its identity never narrows the token.
    pub(crate) fn session_permissions(&self) -> SessionPermissions {
        if self.awaits_sign_in() {
            SessionPermissions::LOCKED
        } else if self.node_uses_operator_token(self.active_node_id()) {
            SessionPermissions::UNRESTRICTED
        } else {
            self.collaboration.permissions()
        }
    }

    /// Whether the sign-in on `node_id` is kept on this device.
    ///
    /// The client stores the person's own credential so the next connection
    /// signs in as them, but only over a transport that is secure for secrets:
    /// the credential is a bearer secret, so anything else would put it on the
    /// wire in the clear.
    pub(crate) fn sign_in_is_remembered(&self, node_id: &str) -> bool {
        self.node_backends
            .get(node_id)
            .is_some_and(BackendWorker::secure_for_secrets)
    }

    /// What the sign-in prompts say about how long a sign-in lasts.
    pub(crate) fn sign_in_retention_note(&self, node_id: &str) -> &'static str {
        if self.sign_in_is_remembered(node_id) {
            KEPT_SIGN_IN_NOTE
        } else {
            UNSAVED_SIGN_IN_NOTE
        }
    }

    /// Whether the connected worker advertises `git_hub_sign_in`.
    pub(crate) fn offers_github_sign_in(&self) -> bool {
        self.github.sign_in_available
    }
}

/// The sign-in prompts' note when the client keeps the sign-in for the worker.
///
/// Signing out revokes the person's credential, so the note names both halves:
/// the sign-in outlives the connection, and signing out ends it.
pub(crate) const KEPT_SIGN_IN_NOTE: &str = "This sign-in is remembered on this device, and signing out forgets it and revokes the \
     credential.";

/// The note when the transport is not secure for secrets, so nothing is kept.
pub(crate) const UNSAVED_SIGN_IN_NOTE: &str =
    "A sign-in lasts for this connection, so a reload asks again.";

impl LoomView {
    /// Loads who this connection is, then the active session's roster and
    /// credential. Called on session selection.
    pub(crate) fn refresh_collaboration(&mut self, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        if self.node_awaits_sign_in(self.active_node_id()) {
            // A pre-login connection may read only its identity, worker status,
            // and capabilities. The roster and credential reads are refused
            // until it signs in, so asking for them would only report errors.
            self.collaboration.identity_loaded = true;
            self.collaboration.identity = None;
            self.collaboration.support = CollaborationSupport::Supported;
            cx.notify();
            return;
        }
        if !self.collaboration.identity_loaded {
            // An access request carries no session id of its own, so it is
            // routed to the worker the active session lives on: the answer
            // describes that connection, and the person is remembered under that
            // worker's durable identity rather than its instance id.
            let identity_key = self.identity_key_for_node(self.active_node_id());
            let apply =
                move |view: &mut Self, response: ResponseEnvelope, cx: &mut Context<Self>| {
                    match response.result {
                        Ok(ServerResponse::Access(AccessResponse::CurrentParticipant {
                            participant,
                        })) => {
                            if let Some(participant) = &participant {
                                crate::identity_store::save(&identity_key, participant);
                            }
                            view.collaboration.identity_loaded = true;
                            view.collaboration.identity = participant;
                            view.collaboration.support = CollaborationSupport::Supported;
                        }
                        // An older worker without multi-user support: an operator
                        // connection with every control, using the legacy run
                        // requests.
                        Ok(_) | Err(_) => {
                            view.collaboration.identity_loaded = true;
                            view.collaboration.support = CollaborationSupport::Legacy;
                        }
                    }
                    cx.notify();
                };
            self.dispatch(
                cx,
                ClientRequest::Access(AccessRequest::GetCurrentParticipant),
                apply,
            );
        }
        self.refresh_roster(session_id, cx);
        self.refresh_session_credential(cx);
    }

    pub(crate) fn refresh_roster(&mut self, session_id: AgentSessionId, cx: &mut Context<Self>) {
        self.dispatch(
            cx,
            ClientRequest::Access(AccessRequest::GetSessionRoster { session_id }),
            move |view, response, cx| {
                if view.active_session.id != session_id {
                    return;
                }
                if let Ok(ServerResponse::Access(AccessResponse::SessionRoster {
                    entries, ..
                })) = response.result
                {
                    view.collaboration.replace_roster(session_id, entries);
                    view.schedule_run_poll(cx);
                    // Owners see pending requests on session load.
                    if !view.collaboration.access.pending_loaded {
                        view.refresh_access_requests(cx);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Loads the people directory an owner grants access from.
    pub(crate) fn refresh_participant_directory(&mut self, cx: &mut Context<Self>) {
        if !self.session_permissions().can_manage {
            return;
        }
        self.dispatch(
            cx,
            ClientRequest::Access(AccessRequest::ListParticipants),
            |view, response, cx| {
                if let Ok(ServerResponse::Access(AccessResponse::Participants { participants })) =
                    response.result
                {
                    view.collaboration.directory = participants;
                }
                cx.notify();
            },
        );
    }

    pub(crate) fn grant_session_access(
        &mut self,
        participant_id: ParticipantId,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.send_access_change(
            "grant access",
            AccessRequest::GrantSessionAccess {
                session_id,
                participant_id,
            },
            cx,
        );
    }

    pub(crate) fn set_session_role(
        &mut self,
        participant_id: ParticipantId,
        role: SessionRole,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.send_access_change(
            "change role",
            AccessRequest::SetSessionRole {
                session_id,
                participant_id,
                role,
            },
            cx,
        );
    }

    pub(crate) fn revoke_session_access(
        &mut self,
        participant_id: ParticipantId,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.send_access_change(
            "revoke access",
            AccessRequest::RevokeSessionAccess {
                session_id,
                participant_id,
            },
            cx,
        );
    }

    fn send_access_change(
        &mut self,
        operation: &'static str,
        request: AccessRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.session_permissions().can_manage {
            return;
        }
        let session_id = self.active_session.id;
        self.dispatch(
            cx,
            ClientRequest::Access(request),
            move |view, response, cx| {
                match response.result {
                    Ok(ServerResponse::Access(
                        AccessResponse::SessionGrant(_)
                        | AccessResponse::SessionAccessRevoked { .. },
                    )) => {}
                    Err(error) => view.record_backend_error(operation, error),
                    Ok(response) => view
                        .record_backend_error(operation, unexpected_response(operation, response)),
                }
                // The roster event follows too; reading it here keeps the panel
                // current on workers that do not push one to this connection.
                if view.active_session.id == session_id {
                    view.refresh_roster(session_id, cx);
                }
                cx.notify();
            },
        );
    }

    /// Reads the session's selected credential, the credentials an owner may
    /// pick, and the active run's pinned credential.
    pub(crate) fn refresh_session_credential(&mut self, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        self.dispatch(
            cx,
            ClientRequest::Access(AccessRequest::GetSessionCredential { session_id }),
            move |view, response, cx| {
                if view.active_session.id != session_id {
                    return;
                }
                if let Ok(ServerResponse::Access(AccessResponse::SessionCredential {
                    credential,
                    ..
                })) = response.result
                {
                    view.collaboration.session_credential = credential;
                    view.collaboration.credential_loaded = true;
                }
                cx.notify();
            },
        );
        if let Some(run_id) = self.active_run_id {
            self.dispatch(
                cx,
                ClientRequest::Access(AccessRequest::GetRunCredential { run_id }),
                move |view, response, cx| {
                    if let Ok(ServerResponse::Access(AccessResponse::RunCredential {
                        run_id,
                        pin,
                    })) = response.result
                        && view.active_run_id == Some(run_id)
                    {
                        view.collaboration.run_pin = Some((run_id, pin));
                    }
                    cx.notify();
                },
            );
        }
        if self.session_permissions().can_manage {
            self.dispatch(
                cx,
                ClientRequest::Access(AccessRequest::ListProviderCredentials),
                |view, response, cx| {
                    if let Ok(ServerResponse::Access(AccessResponse::ProviderCredentials {
                        credentials,
                    })) = response.result
                    {
                        view.collaboration.credentials = credentials;
                    }
                    cx.notify();
                },
            );
        }
    }

    pub(crate) fn select_session_credential(
        &mut self,
        credential_id: CredentialId,
        cx: &mut Context<Self>,
    ) {
        if !self.session_permissions().can_manage {
            return;
        }
        let session_id = self.active_session.id;
        self.dispatch(
            cx,
            ClientRequest::Access(AccessRequest::SelectSessionCredential {
                session_id,
                credential_id,
            }),
            move |view, response, cx| {
                match response.result {
                    Ok(ServerResponse::Access(AccessResponse::SessionCredential {
                        credential,
                        ..
                    })) if view.active_session.id == session_id => {
                        view.collaboration.session_credential = credential;
                        view.collaboration.credential_loaded = true;
                    }
                    Ok(_) => {}
                    Err(error) => view.record_backend_error("select credential", error),
                }
                cx.notify();
            },
        );
    }

    /// Resolves the composer route against the single derived run-state
    /// presentation so archived/restored sessions never route follow-up text
    /// against stale pre-archive run state.
    pub(crate) fn composer_route_for(&self, text: &str) -> ComposerRoute {
        let permissions = self.session_permissions();
        let addressing = addressing_for(text, &self.collaboration.roster);
        let presentation = self.session_run_presentation();
        let projected_run = presentation.run_state.and_then(|run_state| {
            self.matched_active_run().cloned().map(|mut run| {
                run.state = run_state;
                run
            })
        });
        let revision = projected_run
            .as_ref()
            .and_then(|run| self.collaboration.revision_for(run));
        route_composer(
            permissions,
            addressing.to_people,
            projected_run.as_ref(),
            presentation.has_pending_input,
            revision,
        )
    }

    /// Sends composer text along the route its leading mention, role, and run
    /// state select. Returns `false` when nothing was sent, so the caller keeps
    /// the draft.
    pub(crate) fn send_composer_text(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        self.send_composer_text_inner(text, false, cx)
    }

    fn send_composer_text_inner(
        &mut self,
        text: String,
        already_in_queued_strip: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let addressing = addressing_for(&text, &self.collaboration.roster);
        let route = self.composer_route_for(&text);
        // The mention itself is not part of an agent direction: only the text
        // after `@agent` is sent, while a people mention stays in the stored
        // peer message because it addresses it.
        let text = addressing.text;
        // Every connection that can act takes the ordered path when the worker
        // supports it, so operators are ordered against people too. Older
        // workers keep the existing run requests.
        let ordered = self.collaboration.uses_ordered_path();
        let session_id = self.active_session.id;
        match route {
            ComposerRoute::ReadOnly => {
                if already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                if self.awaits_sign_in() {
                    self.record_status("Sign in to this worker to send messages and start runs.");
                } else {
                    self.record_status("Observers can read this session but not send messages.");
                }
                false
            }
            ComposerRoute::PeerMessage => {
                if already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                self.send_peer_message(text, cx);
                true
            }
            _ if !already_in_queued_strip && self.session.sending_message => {
                // Serialize rapid back-to-back agent directions so the second
                // send waits for the updated run revision instead of colliding
                // with the first request in flight.
                let queued_in_strip = ordered && self.run_can_interrupt();
                if queued_in_strip {
                    self.push_queued_direction(session_id, text.clone());
                }
                self.session
                    .pending_sends
                    .push_back(crate::view::active_session::PendingSend {
                        text,
                        queued_in_strip,
                    });
                cx.notify();
                true
            }
            ComposerRoute::StartRun => {
                if already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                self.send_message(text, cx);
                true
            }
            _ if !ordered => {
                if already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                self.send_message(text, cx);
                true
            }
            ComposerRoute::NeedRevision { run_id } => {
                if already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                self.fetch_revision_then_send(run_id, text, cx);
                true
            }
            ComposerRoute::DirectAgent { run_id, expected } => {
                // A live run takes the direction at its next safe step, not now.
                let queued = self.run_can_interrupt();
                if !queued && already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                self.send_ordered(
                    CollaborationRequest::DirectAgent {
                        run_id,
                        expected,
                        text: text.clone(),
                    },
                    text,
                    queued,
                    already_in_queued_strip && queued,
                    cx,
                );
                true
            }
            ComposerRoute::AnswerAgentQuestion { run_id, expected } => {
                if already_in_queued_strip {
                    self.remove_queued_direction_occurrence(session_id, &text);
                }
                self.send_ordered(
                    CollaborationRequest::AnswerAgentQuestion {
                        run_id,
                        expected,
                        text: text.clone(),
                    },
                    text,
                    false,
                    false,
                    cx,
                );
                true
            }
        }
    }

    /// Dispatches the next buffered rapid-fire send for the active session once
    /// the preceding send has settled with a fresh run revision.
    pub(crate) fn drain_pending_sends(&mut self, cx: &mut Context<Self>) {
        if self.session.sending_message
            || self.is_offline()
            || self.connectivity.silent_reconnect_in_flight
        {
            return;
        }
        let Some(pending) = self.session.pending_sends.pop_front() else {
            return;
        };
        if !self.send_composer_text_inner(pending.text.clone(), pending.queued_in_strip, cx) {
            self.restore_unsent_draft(pending.text);
        }
    }

    /// Moves any unsent buffered rapid-fire sends for the active session back
    /// into the composer draft (after a send failure) and drops their
    /// pre-shown queued-strip entries so nothing is silently stranded.
    pub(crate) fn restore_pending_sends_to_draft(&mut self) {
        let session_id = self.active_session.id;
        let unsent = self.take_pending_sends_for_session(session_id);
        if !unsent.is_empty() {
            self.restore_unsent_draft(unsent.join("\n\n"));
        }
    }

    /// Drains `self.session.pending_sends`, removing any pre-shown entries in
    /// `self.queued_directions` for `session_id` and returning their texts in
    /// order.
    pub(crate) fn take_pending_sends_for_session(
        &mut self,
        session_id: AgentSessionId,
    ) -> Vec<String> {
        let mut texts = Vec::new();
        while let Some(pending) = self.session.pending_sends.pop_front() {
            if pending.queued_in_strip {
                self.remove_queued_direction_occurrence(session_id, &pending.text);
            }
            texts.push(pending.text);
        }
        texts
    }

    fn restore_unsent_draft(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        match self.collaboration.restore_draft.as_mut() {
            Some(existing) if !existing.is_empty() => {
                existing.push_str("\n\n");
                existing.push_str(&text);
            }
            _ => self.collaboration.restore_draft = Some(text),
        }
    }

    pub(crate) fn push_queued_direction(&mut self, session_id: AgentSessionId, text: String) {
        let timeline_matches = if self.active_session.id == session_id {
            self.timeline
                .iter()
                .filter(|item| matches!(item, TimelineItem::User(existing) if existing == &text))
                .count()
        } else {
            0
        };
        let queued_matches = self
            .queued_directions
            .iter()
            .filter(|queued| queued.session_id == session_id && queued.text == text)
            .count();
        self.queued_directions.push(QueuedDirection {
            session_id,
            text,
            prior_timeline_matches: timeline_matches + queued_matches,
        });
    }

    fn remove_queued_direction_occurrence(&mut self, session_id: AgentSessionId, text: &str) {
        if let Some(index) = self
            .queued_directions
            .iter()
            .rposition(|queued| queued.session_id == session_id && queued.text == text)
        {
            self.queued_directions.remove(index);
        }
    }

    pub(crate) fn send_peer_message(&mut self, text: String, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        self.collaboration.request_in_flight = true;
        let draft = text.clone();
        self.dispatch(
            cx,
            ClientRequest::Collaboration(CollaborationRequest::SendPeerMessage {
                session_id,
                text,
            }),
            move |view, response, cx| {
                view.collaboration.request_in_flight = false;
                match response.result {
                    Ok(ServerResponse::Collaboration(CollaborationResponse::PeerMessageSent {
                        entry,
                    })) => {
                        if view.active_session.id == session_id {
                            view.consume_collaboration_entry(&entry);
                        }
                    }
                    Err(error) => {
                        if view.active_session.id == session_id {
                            view.collaboration.restore_draft = Some(draft);
                        } else {
                            view.session_composer_drafts
                                .entry(session_id)
                                .or_insert(draft);
                        }
                        view.record_backend_error("send to people", error);
                    }
                    Ok(response) => view.record_backend_error(
                        "send to people",
                        unexpected_response("send to people", response),
                    ),
                }
                cx.notify();
            },
        );
    }

    fn fetch_revision_then_send(&mut self, run_id: RunId, text: String, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        self.collaboration.request_in_flight = true;
        self.dispatch(
            cx,
            ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id }),
            move |view, response, cx| {
                view.collaboration.request_in_flight = false;
                if view.active_session.id != session_id {
                    // The user switched sessions before the revision returned;
                    // keep the draft with the session it was written for
                    // instead of sending or restoring it into the new session.
                    view.session_composer_drafts
                        .entry(session_id)
                        .or_insert(text);
                    cx.notify();
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Collaboration(CollaborationResponse::RunRevision {
                        run_id: response_run_id,
                        revision,
                    })) => {
                        view.collaboration
                            .observe_revision(response_run_id, revision);
                        let has_revision = view
                            .active_run
                            .as_ref()
                            .filter(|run| run.id == run_id)
                            .and_then(|run| view.collaboration.revision_for(run))
                            .is_some();
                        if has_revision {
                            view.send_composer_text(text, cx);
                        } else {
                            view.collaboration.restore_draft = Some(text);
                        }
                    }
                    Err(error) => {
                        view.collaboration.restore_draft = Some(text);
                        view.record_backend_error("read run revision", error);
                    }
                    Ok(response) => {
                        view.collaboration.restore_draft = Some(text);
                        view.record_backend_error(
                            "read run revision",
                            unexpected_response("read run revision", response),
                        );
                    }
                }
                cx.notify();
            },
        );
    }

    fn send_ordered(
        &mut self,
        request: CollaborationRequest,
        draft: String,
        queued: bool,
        already_in_queued_strip: bool,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.session.sending_message = true;
        self.collaboration.conflict = None;
        if queued {
            if !already_in_queued_strip {
                self.push_queued_direction(session_id, draft.clone());
            }
        } else {
            self.optimistic_messages.push(draft.clone());
            self.timeline.push(TimelineItem::User(draft.clone()));
        }
        self.dispatch(
            cx,
            ClientRequest::Collaboration(request),
            move |view, response, cx| {
                view.finish_ordered_send_for_session(session_id, response, draft, cx)
            },
        );
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn finish_ordered_send(
        &mut self,
        response: ResponseEnvelope,
        draft: String,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.finish_ordered_send_for_session(session_id, response, draft, cx);
    }

    pub(crate) fn finish_ordered_send_for_session(
        &mut self,
        session_id: AgentSessionId,
        response: ResponseEnvelope,
        draft: String,
        cx: &mut Context<Self>,
    ) {
        let same_session = self.active_session.id == session_id;
        if same_session {
            self.session.sending_message = false;
        }
        match response.result {
            Ok(ServerResponse::Collaboration(CollaborationResponse::RunAction(outcome))) => {
                match *outcome {
                    RunActionOutcome::Accepted {
                        entry,
                        revision,
                        run,
                    } => {
                        if same_session {
                            self.collaboration.observe_revision(run.id, revision);
                            self.consume_collaboration_entry(&entry);
                            self.adopt_run(*run);
                            self.pending_input = None;
                            self.settle_queued_directions_against_timeline(session_id);
                            self.start_run_polling(cx);
                            self.drain_pending_sends(cx);
                            self.flush_offline_queue(cx);
                        }
                    }
                    RunActionOutcome::Conflict {
                        expected,
                        current,
                        run,
                    } => {
                        self.withdraw_optimistic_for_session(session_id, &draft);
                        if same_session {
                            self.collaboration
                                .record_conflict(run.id, expected, current, draft);
                            self.adopt_run(*run);
                        } else {
                            self.session_composer_drafts
                                .entry(session_id)
                                .or_insert(draft);
                        }
                    }
                }
            }
            Err(error) => {
                self.withdraw_optimistic_for_session(session_id, &draft);
                if same_session {
                    self.restore_unsent_draft(draft);
                    self.restore_pending_sends_to_draft();
                    self.record_backend_error("send to agent", error);
                } else {
                    self.session_composer_drafts
                        .entry(session_id)
                        .or_insert(draft);
                    if let Some(failure) = classify_connectivity_failure(&error) {
                        self.record_connectivity_failure("send to agent", failure, &error);
                    }
                }
            }
            Ok(response) => {
                self.withdraw_optimistic_for_session(session_id, &draft);
                if same_session {
                    self.restore_unsent_draft(draft);
                    self.restore_pending_sends_to_draft();
                    self.record_backend_error(
                        "send to agent",
                        unexpected_response("send to agent", response),
                    );
                } else {
                    self.session_composer_drafts
                        .entry(session_id)
                        .or_insert(draft);
                }
            }
        }
        cx.notify();
    }

    /// The directions held for the active session, oldest first.
    pub(crate) fn queued_for_active_session(&self) -> Vec<&QueuedDirection> {
        self.queued_directions
            .iter()
            .filter(|queued| queued.session_id == self.active_session.id)
            .collect()
    }

    /// Drops a queued direction the agent has now received, so it is shown once,
    /// in the transcript, where the agent read it.
    pub(crate) fn settle_queued_direction(&mut self, session_id: AgentSessionId, text: &str) {
        if let Some(index) = self
            .queued_directions
            .iter()
            .position(|queued| queued.session_id == session_id && queued.text == text)
        {
            self.queued_directions.remove(index);
        }
    }

    /// Settles queued directions for `session_id` that already landed in the
    /// loaded transcript (for example while viewing another session, across a
    /// reconnect/snapshot rebuild, or when the worker delivered immediately).
    pub(crate) fn settle_queued_directions_against_timeline(&mut self, session_id: AgentSessionId) {
        if self.active_session.id != session_id
            || !self
                .queued_directions
                .iter()
                .any(|queued| queued.session_id == session_id)
        {
            return;
        }
        let timeline = &self.timeline;
        self.queued_directions.retain(|queued| {
            if queued.session_id != session_id {
                return true;
            }
            let timeline_matches = timeline
                .iter()
                .filter(|item| matches!(item, TimelineItem::User(text) if text == &queued.text))
                .count();
            timeline_matches <= queued.prior_timeline_matches
        });
    }

    /// Withdraws the queued directions: the worker drops what the agent has not
    /// read, and the text returns to the composer so nothing the person wrote
    /// is lost.
    pub(crate) fn cancel_queued_directions(&mut self, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        let locally_cancelled = self.take_pending_sends_for_session(session_id);
        let has_server_queued = self
            .queued_directions
            .iter()
            .any(|queued| queued.session_id == session_id);
        if !has_server_queued {
            if !locally_cancelled.is_empty() {
                self.restore_unsent_draft(locally_cancelled.join("\n\n"));
                cx.notify();
            }
            return;
        }
        let Some(run_id) = self.active_run_id else {
            if !locally_cancelled.is_empty() {
                self.restore_unsent_draft(locally_cancelled.join("\n\n"));
                cx.notify();
            }
            return;
        };
        self.dispatch(
            cx,
            ClientRequest::Collaboration(CollaborationRequest::DiscardQueuedDirections { run_id }),
            move |view, response, cx| {
                view.finish_cancel_queued_directions(session_id, locally_cancelled, response, cx);
            },
        );
    }

    pub(crate) fn finish_cancel_queued_directions(
        &mut self,
        session_id: AgentSessionId,
        locally_cancelled: Vec<String>,
        response: ResponseEnvelope,
        cx: &mut Context<Self>,
    ) {
        let restore_local = |view: &mut Self, items: Vec<String>| {
            if !items.is_empty() {
                let restored = items.join("\n\n");
                if view.active_session.id == session_id {
                    view.restore_unsent_draft(restored);
                } else {
                    view.session_composer_drafts
                        .entry(session_id)
                        .or_insert(restored);
                }
            }
        };
        match response.result {
            Ok(ServerResponse::Collaboration(
                CollaborationResponse::QueuedDirectionsDiscarded { count, .. },
            )) => {
                // The server delivers queued directions oldest-first, so `count`
                // discarded directions correspond to the tail of what the client
                // still believes is queued. Never restore messages the agent
                // already read (`count == 0`).
                let mut remaining = self
                    .queued_directions
                    .iter()
                    .filter(|queued| queued.session_id == session_id)
                    .map(|queued| queued.text.clone())
                    .collect::<Vec<_>>();
                self.queued_directions
                    .retain(|queued| queued.session_id != session_id);
                let discarded_on_server = usize::try_from(count)
                    .unwrap_or(usize::MAX)
                    .min(remaining.len());
                let split_at = remaining.len().saturating_sub(discarded_on_server);
                let mut restored_items = remaining.split_off(split_at);
                restored_items.extend(locally_cancelled);
                restore_local(self, restored_items);
            }
            Err(error) if is_unsupported_error(&error) => {
                restore_local(self, locally_cancelled);
                self.record_status("This worker is too old to cancel queued messages; update it.");
            }
            Err(error) => {
                restore_local(self, locally_cancelled);
                self.record_backend_error("cancel queued messages", error);
            }
            Ok(response) => {
                restore_local(self, locally_cancelled);
                self.record_backend_error(
                    "cancel queued messages",
                    unexpected_response("cancel queued messages", response),
                );
            }
        }
        cx.notify();
    }

    /// Makes the agent read the queued directions now. The run is interrupted
    /// so the step it is in does not delay them, which also discards the
    /// worker's held copies, and they are sent as one message once it stops.
    pub(crate) fn force_queued_directions(&mut self, cx: &mut Context<Self>) {
        let session_id = self.active_session.id;
        let mut texts = self
            .queued_for_active_session()
            .into_iter()
            .map(|queued| queued.text.clone())
            .collect::<Vec<_>>();
        while let Some(pending) = self.session.pending_sends.pop_front() {
            if !pending.queued_in_strip {
                texts.push(pending.text);
            }
        }
        if texts.is_empty() || !self.run_can_interrupt() {
            return;
        }
        self.queued_directions
            .retain(|queued| queued.session_id != session_id);
        self.forced_directions = Some((session_id, texts.join("\n\n")));
        self.interrupt_active_run(cx);
        cx.notify();
    }

    /// Sends the forced directions once the interrupt has landed. Nothing is
    /// lost when the send cannot go out: the text returns to the composer.
    pub(crate) fn send_forced_directions(&mut self, cx: &mut Context<Self>) {
        let Some((session_id, text)) = self.forced_directions.take() else {
            return;
        };
        if self.active_session.id != session_id {
            self.session_composer_drafts
                .entry(session_id)
                .or_insert(text);
            cx.notify();
            return;
        }
        if !self.send_composer_text(text.clone(), cx) {
            self.collaboration.restore_draft = Some(text);
        }
        cx.notify();
    }

    /// The interrupt did not land, so the directions stay with the person.
    pub(crate) fn abandon_forced_directions(&mut self, cx: &mut Context<Self>) {
        if let Some((session_id, text)) = self.forced_directions.take() {
            if self.active_session.id == session_id {
                self.collaboration.restore_draft = Some(text);
            } else {
                self.session_composer_drafts
                    .entry(session_id)
                    .or_insert(text);
            }
            cx.notify();
        }
    }

    /// Removes the optimistic row for a send the server did not apply.
    fn withdraw_optimistic_for_session(&mut self, session_id: AgentSessionId, draft: &str) {
        if let Some(index) = self
            .queued_directions
            .iter()
            .rposition(|queued| queued.session_id == session_id && queued.text == draft)
        {
            self.queued_directions.remove(index);
            return;
        }
        if self.active_session.id != session_id {
            return;
        }
        if let Some(index) = self
            .optimistic_messages
            .iter()
            .rposition(|pending| pending == draft)
        {
            self.optimistic_messages.remove(index);
        }
        if let Some(index) = self
            .timeline
            .iter()
            .rposition(|item| matches!(item, TimelineItem::User(text) if text == draft))
        {
            self.timeline.remove(index);
        }
    }

    fn adopt_run(&mut self, run: AgentRunSnapshot) {
        if self.active_run_id.is_some_and(|id| id != run.id) {
            return;
        }
        self.adopt_active_run(run);
    }

    /// Applies one attributed history entry: agent-directed messages
    /// attribute the matching user row, everything else becomes its own row.
    pub(crate) fn consume_collaboration_entry(&mut self, entry: &loom_core::CollaborationEntry) {
        if entry.session_id != self.active_session.id {
            return;
        }
        if !self.collaboration.observe_entry(entry) {
            return;
        }
        match &entry.kind {
            loom_core::CollaborationEntryKind::AgentDirection { .. }
            | loom_core::CollaborationEntryKind::AgentAnswer { .. } => {}
            _ => {
                let duplicate = self.timeline.iter().any(|item| {
                    matches!(item, TimelineItem::Collaboration(existing) if **existing == *entry)
                });
                if !duplicate {
                    self.timeline
                        .push(TimelineItem::Collaboration(Box::new(entry.clone())));
                }
            }
        }
    }

    /// Approves, rejects, pauses, resumes, interrupts, or retries the active
    /// run. Uses the ordered `ControlRun` request against the last revision
    /// seen (read first when unknown); older workers get the legacy request.
    pub(crate) fn control_run(&mut self, action: RunControlAction, cx: &mut Context<Self>) {
        if !self.session_permissions().can_act {
            self.clear_control_in_flight(&action);
            return;
        }
        let Some(run) = self
            .active_run
            .as_ref()
            .filter(|run| Some(run.id) == self.active_run_id)
            .cloned()
        else {
            self.clear_control_in_flight(&action);
            return;
        };
        let revision = self.collaboration.revision_for(&run);
        match route_control(
            self.collaboration.uses_ordered_path(),
            &run,
            revision,
            action.clone(),
        ) {
            ControlRoute::Legacy(request) => self.send_legacy_control(request, action, cx),
            ControlRoute::NeedRevision { run_id } => {
                self.fetch_revision_then_control(run_id, action, cx)
            }
            ControlRoute::Ordered(request) => {
                let session_id = self.active_session.id;
                self.collaboration.conflict = None;
                let run = run.clone();
                self.dispatch(
                    cx,
                    ClientRequest::Collaboration(request),
                    move |view, response, cx| {
                        view.finish_ordered_control_for_session(
                            session_id, response, &run, action, cx,
                        )
                    },
                );
            }
        }
    }

    fn send_legacy_control(
        &mut self,
        request: RunRequest,
        action: RunControlAction,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        let approval = is_approval(&action);
        self.dispatch(
            cx,
            ClientRequest::Run(request),
            move |view, response, cx| {
                if approval {
                    view.finish_approval_response_for_session(session_id, response, cx);
                } else {
                    view.finish_legacy_control_response_for_session(
                        session_id,
                        crate::collaboration::control_label(&action),
                        response,
                        cx,
                    );
                }
            },
        );
    }

    fn fetch_revision_then_control(
        &mut self,
        run_id: RunId,
        action: RunControlAction,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.dispatch(
            cx,
            ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id }),
            move |view, response, cx| {
                if view.active_session.id != session_id {
                    view.clear_control_in_flight_for_session(session_id, &action);
                    cx.notify();
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Collaboration(CollaborationResponse::RunRevision {
                        run_id: response_run_id,
                        revision,
                    })) => {
                        view.collaboration
                            .observe_revision(response_run_id, revision);
                        let known = view
                            .active_run
                            .as_ref()
                            .filter(|run| run.id == run_id)
                            .and_then(|run| view.collaboration.revision_for(run))
                            .is_some();
                        if known {
                            view.control_run(action, cx);
                        } else {
                            // The run moved to another attempt meanwhile; let
                            // the person decide again.
                            view.clear_control_in_flight_for_session(session_id, &action);
                        }
                    }
                    Err(error) if is_unsupported_error(&error) => {
                        view.collaboration.support = CollaborationSupport::Legacy;
                        view.control_run(action, cx);
                    }
                    Err(error) => {
                        view.clear_control_in_flight_for_session(session_id, &action);
                        view.record_backend_error("read run revision", error);
                    }
                    Ok(response) => {
                        view.clear_control_in_flight_for_session(session_id, &action);
                        view.record_backend_error(
                            "read run revision",
                            unexpected_response("read run revision", response),
                        );
                    }
                }
                cx.notify();
            },
        );
    }

    /// Applies the outcome of an ordered run control. A conflict adopts the
    /// current revision and run and shows the notice; the action is not
    /// applied or retried.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn finish_ordered_control(
        &mut self,
        response: ResponseEnvelope,
        run: &AgentRunSnapshot,
        action: RunControlAction,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.active_session.id;
        self.finish_ordered_control_for_session(session_id, response, run, action, cx);
    }

    pub(crate) fn finish_ordered_control_for_session(
        &mut self,
        session_id: AgentSessionId,
        response: ResponseEnvelope,
        run: &AgentRunSnapshot,
        action: RunControlAction,
        cx: &mut Context<Self>,
    ) {
        let same_session = self.active_session.id == session_id;
        let operation = crate::collaboration::control_label(&action);
        match response.result {
            Ok(ServerResponse::Collaboration(CollaborationResponse::RunAction(outcome))) => {
                if !same_session {
                    self.clear_control_in_flight_for_session(session_id, &action);
                    cx.notify();
                    return;
                }
                match *outcome {
                    RunActionOutcome::Accepted {
                        entry,
                        revision,
                        run,
                    } => {
                        self.collaboration.observe_revision(run.id, revision);
                        self.consume_collaboration_entry(&entry);
                        self.adopt_run(*run);
                        self.start_run_polling(cx);
                        if self
                            .forced_directions
                            .as_ref()
                            .is_some_and(|(sid, _)| *sid == session_id)
                            && !self.run_can_interrupt()
                        {
                            self.send_forced_directions(cx);
                        }
                    }
                    RunActionOutcome::Conflict {
                        expected,
                        current,
                        run,
                    } => {
                        self.clear_control_in_flight_for_session(session_id, &action);
                        self.collaboration
                            .record_control_conflict(run.id, expected, current, action);
                        self.adopt_run(*run);
                    }
                }
            }
            Err(error) if is_unsupported_error(&error) && same_session => {
                // The worker does not know the ordered request after all.
                self.collaboration.support = CollaborationSupport::Legacy;
                let request = crate::collaboration::legacy_control_request(run, action.clone());
                self.send_legacy_control(request, action, cx);
            }
            Err(error) => {
                self.clear_control_in_flight_for_session(session_id, &action);
                if same_session {
                    self.record_backend_error(operation, error);
                } else if let Some(failure) = classify_connectivity_failure(&error) {
                    self.record_connectivity_failure(operation, failure, &error);
                }
            }
            Ok(response) => {
                self.clear_control_in_flight_for_session(session_id, &action);
                if same_session {
                    self.record_backend_error(operation, unexpected_response(operation, response));
                }
            }
        }
        cx.notify();
    }

    fn clear_control_in_flight(&mut self, action: &RunControlAction) {
        let session_id = self.active_session.id;
        self.clear_control_in_flight_for_session(session_id, action);
    }

    fn clear_control_in_flight_for_session(
        &mut self,
        session_id: AgentSessionId,
        action: &RunControlAction,
    ) {
        // The interrupt a forced send waited on failed, so the directions go
        // back to the person instead of being lost.
        if matches!(action, RunControlAction::Interrupt)
            && self
                .forced_directions
                .as_ref()
                .is_some_and(|(sid, _)| *sid == session_id)
            && let Some((forced_session, text)) = self.forced_directions.take()
        {
            if self.active_session.id == forced_session {
                self.collaboration.restore_draft = Some(text);
            } else {
                self.session_composer_drafts
                    .entry(forced_session)
                    .or_insert(text);
            }
        }
        if is_approval(action) && self.active_session.id == session_id {
            self.approval_request_in_flight = false;
        }
    }

    /// Reads the session's retained attributed history and applies it, so
    /// peer chat and attribution survive a reload or reconnect. Entries
    /// already applied from live events are skipped.
    pub(crate) fn load_collaboration_history(&mut self, cx: &mut Context<Self>) {
        if self.collaboration.support == CollaborationSupport::Legacy {
            return;
        }
        let session_id = self.active_session.id;
        let generation = self.session.transcript_generation;
        self.load_collaboration_page(session_id, generation, None, cx);
    }

    fn load_collaboration_page(
        &mut self,
        session_id: AgentSessionId,
        generation: u64,
        after_sequence: Option<loom_core::EventSequence>,
        cx: &mut Context<Self>,
    ) {
        self.dispatch(
            cx,
            ClientRequest::Collaboration(CollaborationRequest::ListSessionCollaboration {
                session_id,
                after_sequence,
                limit: loom_protocol::MAX_SESSION_COLLABORATION_PAGE_SIZE,
            }),
            move |view, response, cx| {
                if view.active_session.id != session_id
                    || view.session.transcript_generation != generation
                {
                    return;
                }
                // An older worker has no history read; live events still apply.
                if let Ok(ServerResponse::Collaboration(
                    CollaborationResponse::SessionCollaboration {
                        entries,
                        next_after_sequence,
                        ..
                    },
                )) = response.result
                {
                    view.apply_collaboration_history(entries.into_iter().map(|(_, entry)| entry));
                    if let Some(next) = next_after_sequence
                        && Some(next) != after_sequence
                    {
                        view.load_collaboration_page(session_id, generation, Some(next), cx);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Applies attributed entries read from history, oldest first.
    pub(crate) fn apply_collaboration_history(
        &mut self,
        entries: impl IntoIterator<Item = loom_core::CollaborationEntry>,
    ) {
        for entry in entries {
            self.consume_collaboration_entry(&entry);
        }
    }

    /// Refreshes everything the People tab shows.
    pub(crate) fn refresh_people(&mut self, cx: &mut Context<Self>) {
        if self.awaits_sign_in() {
            // The tab shows the sign-in action in place of the roster, and the
            // pre-login worker refuses every read it would issue.
            cx.notify();
            return;
        }
        let session_id = self.active_session.id;
        self.refresh_roster(session_id, cx);
        self.refresh_participant_directory(cx);
        self.refresh_session_credential(cx);
        self.refresh_access_requests(cx);
    }

    /// Reads the pending access requests an owner decides on.
    pub(crate) fn refresh_access_requests(&mut self, cx: &mut Context<Self>) {
        if !self.collaboration.manages_access_requests() {
            return;
        }
        let session_id = self.active_session.id;
        self.dispatch(
            cx,
            ClientRequest::Access(AccessRequest::ListSessionAccessRequests { session_id }),
            move |view, response, cx| {
                if view.active_session.id != session_id {
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Access(AccessResponse::SessionAccessRequests {
                        requests,
                        ..
                    })) => {
                        view.collaboration.access.pending_loaded = true;
                        view.collaboration.access.replace_pending(requests);
                    }
                    // An older worker: hide the access request controls.
                    Err(error) if is_unsupported_error(&error) => {
                        view.collaboration.access.unsupported = true;
                    }
                    Err(error) => view.record_backend_error("list access requests", error),
                    Ok(response) => view.record_backend_error(
                        "list access requests",
                        unexpected_response("list access requests", response),
                    ),
                }
                cx.notify();
            },
        );
    }

    pub(crate) fn set_access_request_role(&mut self, role: SessionRole, cx: &mut Context<Self>) {
        self.collaboration.access.draft_role = Some(role);
        cx.notify();
    }

    /// Asks the session's owners for the chosen role, with an optional note.
    pub(crate) fn request_session_access(&mut self, note: &str, cx: &mut Context<Self>) {
        if !self.collaboration.can_request_access() || self.collaboration.access.in_flight {
            return;
        }
        let note = match crate::collaboration::access_request_note(note) {
            Ok(note) => note,
            Err(message) => {
                self.record_backend_error(
                    "request access",
                    loom_core::LoomError::invalid_request(message),
                );
                cx.notify();
                return;
            }
        };
        let session_id = self.active_session.id;
        self.collaboration.access.in_flight = true;
        self.dispatch(
            cx,
            ClientRequest::Access(AccessRequest::RequestSessionAccess {
                session_id,
                requested_role: self.collaboration.access.draft_role(),
                note,
            }),
            move |view, response, cx| {
                view.collaboration.access.in_flight = false;
                match response.result {
                    Ok(ServerResponse::Access(AccessResponse::SessionAccessRequestPending(
                        request,
                    ))) => {
                        if view.active_session.id == session_id {
                            view.collaboration.access.record_own(request);
                            view.clear_access_note = true;
                        }
                    }
                    Err(error) if is_unsupported_error(&error) => {
                        view.collaboration.access.unsupported = true;
                    }
                    Err(error) => view.record_backend_error("request access", error),
                    Ok(response) => view.record_backend_error(
                        "request access",
                        unexpected_response("request access", response),
                    ),
                }
                cx.notify();
            },
        );
    }

    /// Withdraws the caller's pending request.
    pub(crate) fn withdraw_session_access_request(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.collaboration.access.own.clone() else {
            return;
        };
        self.send_access_decision(
            "withdraw request",
            AccessRequest::WithdrawSessionAccessRequest {
                session_id: request.session_id,
                request_id: request.id,
            },
            cx,
        );
    }

    /// Approves a pending request with the role the owner picked.
    pub(crate) fn approve_session_access_request(
        &mut self,
        request_id: AccessRequestId,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.pending_access_request(request_id) else {
            return;
        };
        let role = self.collaboration.access.approve_role(&request);
        self.send_access_decision(
            "approve request",
            AccessRequest::ApproveSessionAccessRequest {
                session_id: request.session_id,
                request_id,
                role: Some(role),
            },
            cx,
        );
    }

    /// Denies a pending request with an optional reason.
    pub(crate) fn deny_session_access_request(
        &mut self,
        request_id: AccessRequestId,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.pending_access_request(request_id) else {
            return;
        };
        let reason = reason.trim();
        self.send_access_decision(
            "deny request",
            AccessRequest::DenySessionAccessRequest {
                session_id: request.session_id,
                request_id,
                reason: (!reason.is_empty()).then(|| reason.to_owned()),
            },
            cx,
        );
    }

    fn pending_access_request(
        &self,
        request_id: AccessRequestId,
    ) -> Option<loom_protocol::SessionAccessRequest> {
        if !self.collaboration.manages_access_requests() {
            return None;
        }
        self.collaboration
            .access
            .pending
            .iter()
            .find(|request| request.id == request_id)
            .cloned()
    }

    fn send_access_decision(
        &mut self,
        operation: &'static str,
        request: AccessRequest,
        cx: &mut Context<Self>,
    ) {
        if self.collaboration.access.in_flight {
            return;
        }
        self.collaboration.access.in_flight = true;
        let session_id = self.active_session.id;
        self.dispatch(
            cx,
            ClientRequest::Access(request),
            move |view, response, cx| {
                view.collaboration.access.in_flight = false;
                view.finish_access_decision(operation, session_id, response, cx);
            },
        );
    }

    /// Applies the answer to an approve, deny, or withdraw request.
    pub(crate) fn finish_access_decision(
        &mut self,
        operation: &'static str,
        session_id: AgentSessionId,
        response: ResponseEnvelope,
        cx: &mut Context<Self>,
    ) {
        match response.result {
            Ok(ServerResponse::Access(AccessResponse::SessionAccessRequestResolved {
                request,
                decision,
                ..
            })) => {
                self.collaboration.apply_access_resolved(
                    self.active_session.id,
                    &request,
                    &decision,
                );
                self.clear_access_deny_reason = Some(request.id);
                if self.active_session.id == session_id
                    && matches!(
                        decision,
                        loom_protocol::AccessRequestDecision::Approved { .. }
                    )
                {
                    self.refresh_roster(session_id, cx);
                }
            }
            Err(error) => {
                // The request may have been decided elsewhere; re-read the list.
                if self.active_session.id == session_id {
                    self.refresh_access_requests(cx);
                }
                self.record_backend_error(operation, error);
            }
            Ok(response) => {
                self.record_backend_error(operation, unexpected_response(operation, response))
            }
        }
        cx.notify();
    }

    /// Whether a repository may be searched or attached from this connection.
    pub(crate) fn can_manage_sources(&self) -> bool {
        self.session_permissions().can_manage
    }

    /// Applies a sign-in status the worker reported for `node_id`.
    ///
    /// The status is read from `Access/GetGitHubSignInStatus` while the pane
    /// polls; a `SignedIn` binds the person and ends the wait, and a `Failed`
    /// keeps the pane open with the worker's reason.
    pub(crate) fn apply_github_sign_in_status(
        &mut self,
        node_id: &str,
        status: GitHubSignInStatus,
        resume_token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match status {
            GitHubSignInStatus::Pending => {}
            GitHubSignInStatus::SignedIn { participant } => {
                self.complete_identity_sign_in(node_id.to_owned(), participant, resume_token, cx);
            }
            GitHubSignInStatus::Failed { message } => {
                self.github.login = Some(GitHubLoginState::Error(message));
                cx.notify();
            }
        }
    }

    /// Binds the identity the worker reported and reloads what the pre-login
    /// connection was refused.
    ///
    /// The worker refused the workspace, session, and collaboration reads
    /// while this connection was pre-login, so they run again through the same
    /// load path a successful connect uses.
    pub(crate) fn complete_identity_sign_in(
        &mut self,
        node_id: String,
        participant: ParticipantIdentity,
        resume_token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // Remember the person per worker so a reload can resume them on the
        // operator connection instead of leaving them offline. The key is the
        // worker's durable identity, not the node id its process reported.
        let identity_key = self.identity_key_for_node(&node_id);
        crate::identity_store::save(&identity_key, &participant);
        // The worker mints the person their own revocable credential and
        // returns it once, on the poll that reports the sign-in. Keeping it is
        // what signs the next connection in as them instead of asking for a
        // device flow again, so it is stored next to the remembered identity,
        // but only over a transport that is secure for secrets: it is a bearer
        // credential, and nothing may put it on the wire in the clear.
        if let Some(credential) = resume_token.filter(|token| !token.trim().is_empty()) {
            if self.sign_in_is_remembered(&node_id) {
                crate::credential_store::save(&identity_key, &credential);
            } else {
                log::debug!(
                    "[loom-ui] not keeping the GitHub sign-in for worker '{}': the connection is \
                     not secure for secrets",
                    identity_key
                );
            }
        }
        self.remember_identity(node_id.clone(), participant.clone());
        self.awaiting_sign_in_nodes.remove(&node_id);
        let signed_in_the_active_node = self.active_node_id() == node_id;
        if signed_in_the_active_node {
            self.collaboration.identity = Some(participant.clone());
            self.collaboration.identity_loaded = true;
            self.collaboration.support = CollaborationSupport::Supported;
        }
        self.record_status(format!("Signed in as {}", participant.display_name));
        // The pane was opened for this flow and has nothing left to show. A
        // surface the user opened meanwhile is left alone.
        if self.github_login_open() {
            self.close_covering_surface();
        } else {
            self.github.login = None;
        }
        self.reload_after_sign_in(node_id, cx);
        if signed_in_the_active_node {
            // The roster, credential, and attributed history were refused while
            // the connection was pre-login, so they are read again now.
            self.refresh_people(cx);
            self.load_collaboration_history(cx);
        }
        cx.notify();
    }

    /// Signs the active connection out of GitHub.
    pub(crate) fn sign_out_github(&mut self, cx: &mut Context<Self>) {
        let node_id = self.active_node_id().to_owned();
        self.sign_out_github_for_node(node_id, cx);
    }

    /// Signs `node_id` out of GitHub without changing which worker is active.
    pub(crate) fn sign_out_github_for_node(&mut self, node_id: String, cx: &mut Context<Self>) {
        let Some(backend) = self.node_backends.get(&node_id).cloned() else {
            self.record_status("The selected worker is not connected.");
            cx.notify();
            return;
        };
        let pending = backend.submit(RequestEnvelope::new(ClientRequest::Access(
            AccessRequest::SignOutGitHub,
        )));
        cx.spawn(async move |view, cx| {
            let response = pending.wait().await;
            view.update(cx, |view, cx| {
                view.finish_sign_out_github(&node_id, response, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Signs out and starts a fresh GitHub sign-in, so an expired or wrong
    /// identity can be replaced without leaving the worker settings first.
    ///
    /// The worker refuses a second sign-in while an identity is bound, so
    /// re-authentication is an explicit sign-out followed by a new device
    /// flow. A connection with no identity starts the flow immediately.
    pub(crate) fn reauthenticate_github(&mut self, node_id: String, cx: &mut Context<Self>) {
        if self.collaboration.identity.is_none() {
            self.begin_identity_sign_in(node_id, cx);
            return;
        }
        let Some(backend) = self.node_backends.get(&node_id).cloned() else {
            self.record_status("The selected worker is not connected.");
            cx.notify();
            return;
        };
        let pending = backend.submit(RequestEnvelope::new(ClientRequest::Access(
            AccessRequest::SignOutGitHub,
        )));
        cx.spawn(async move |view, cx| {
            let response = pending.wait().await;
            view.update(cx, |view, cx| {
                if view.finish_sign_out_github(&node_id, response, cx) {
                    view.begin_identity_sign_in(node_id.clone(), cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Applies the answer to `Access/SignOutGitHub`, reporting whether the
    /// connection is now signed out.
    pub(crate) fn finish_sign_out_github(
        &mut self,
        node_id: &str,
        response: ResponseEnvelope,
        cx: &mut Context<Self>,
    ) -> bool {
        let signed_out = match response.result {
            Ok(ServerResponse::Access(AccessResponse::SignedOutGitHub)) => {
                let identity_key = self.identity_key_for_node(node_id);
                crate::identity_store::clear(&identity_key);
                // Signing out revokes the person's credential on the worker, so
                // the client must not present it again on the next connection.
                crate::credential_store::clear(&identity_key);
                self.remembered_identities.remove(node_id);
                self.collaboration.reset_after_sign_out();
                // Kept sessions hold what the signed-out person could see.
                self.session_cache.clear();
                if self.unsigned_nodes.contains(node_id) {
                    // The connection was accepted without a credential, so
                    // signing out returns it to the pre-login state and to the
                    // sign-in prompt. An operator token keeps its authority.
                    self.awaiting_sign_in_nodes.insert(node_id.to_owned());
                }
                self.record_status("Signed out of GitHub");
                if !self.awaits_sign_in() {
                    self.refresh_people(cx);
                }
                true
            }
            Err(error) => {
                self.record_backend_error("sign out of GitHub", error);
                false
            }
            Ok(response) => {
                self.record_backend_error(
                    "sign out of GitHub",
                    unexpected_response("sign out of GitHub", response),
                );
                false
            }
        };
        cx.notify();
        signed_out
    }
}

/// Whether a control answers a pending approval, which has its own in-flight
/// flag.
fn is_approval(action: &RunControlAction) -> bool {
    matches!(
        action,
        RunControlAction::Approve { .. } | RunControlAction::Reject { .. }
    )
}
