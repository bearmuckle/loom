//! Following events the worker pushes, in place of polling for them.
//!
//! A push is the answer to the same request a poll sends, so it is applied the
//! same way. When a worker or transport cannot push, or a subscription fails,
//! the timed polls take over; the first poll that answers allows a new attempt.

use super::*;
use crate::backend_host::EventStream;
use futures_channel::mpsc::UnboundedReceiver;
use gpui_kit::Task;
use loom_protocol::ActivityDetail;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SessionKey {
    node_id: String,
    session_id: AgentSessionId,
    detail: ActivityDetail,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct WorkspaceKey {
    node_id: String,
    workspace_id: WorkspaceId,
}

/// A live subscription. Dropping it cancels the task, which ends the
/// subscription with the worker.
pub(crate) struct Follow<K> {
    key: Rc<K>,
    _task: Task<()>,
}

#[derive(Default)]
pub(crate) struct EventPush {
    pub(crate) session: Option<Follow<SessionKey>>,
    pub(crate) workspace: Option<Follow<WorkspaceKey>>,
    pub(crate) session_broken: bool,
    pub(crate) workspace_broken: bool,
}

impl EventPush {
    pub(crate) fn end_all(&mut self) {
        self.session = None;
        self.workspace = None;
    }
}

/// Hands each pushed answer to `apply` until it declines or the stream ends,
/// and reports an end the view did not ask for to `ended`.
fn follow<K: 'static>(
    key: Rc<K>,
    stream: EventStream,
    cx: &mut Context<LoomView>,
    apply: impl Fn(&mut LoomView, &Rc<K>, ResponseEnvelope, &mut Context<LoomView>) -> bool + 'static,
    ended: impl FnOnce(&mut LoomView, &Rc<K>, &mut Context<LoomView>) + 'static,
) -> Follow<K> {
    let followed = key.clone();
    let task = cx.spawn(async move |view, cx| {
        let mut stream = stream;
        while let Some(response) = next_answer(&mut stream.answers).await {
            let more = view.update(cx, |view, cx| {
                let more = apply(view, &followed, response, cx);
                cx.notify();
                more
            });
            if !matches!(more, Ok(true)) {
                return;
            }
        }
        view.update(cx, |view, cx| {
            ended(view, &followed, cx);
            cx.notify();
        })
        .ok();
    });
    Follow { key, _task: task }
}

async fn next_answer(
    answers: &mut UnboundedReceiver<ResponseEnvelope>,
) -> Option<ResponseEnvelope> {
    answers.recv().await.ok()
}

impl LoomView {
    /// Hands both feeds back to the timed polls. A subscription on a socket
    /// that died without reporting it would stay silent; a poll has a deadline
    /// that gives such a connection up.
    pub(crate) fn distrust_event_push(&mut self) {
        self.event_push.end_all();
        self.event_push.session_broken = true;
        self.event_push.workspace_broken = true;
    }

    /// Keeps a subscription to the open session's events. `false` means the
    /// caller has to poll.
    pub(crate) fn follow_session_events(&mut self, cx: &mut Context<Self>) -> bool {
        // A transcript rebuild would discard events applied in the meantime,
        // and resets the cursor a subscription has to start from.
        // An opening session has no cursor yet; its load starts the
        // subscription once it has one.
        if self.event_push.session_broken
            || self.connectivity.reconnecting.is_some()
            || self.session.transcript_loading
            || self.conversation_opening
        {
            self.event_push.session = None;
            return false;
        }
        let key = SessionKey {
            node_id: self.active_node_id().to_owned(),
            session_id: self.active_session.id,
            detail: self.output_detail.activity_detail(self.show_reasoning),
        };
        if self
            .event_push
            .session
            .as_ref()
            .is_some_and(|follow| *follow.key == key)
        {
            return true;
        }
        self.event_push.session = None;
        let request =
            RequestEnvelope::new(ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail: key.detail,
                session_id: Some(key.session_id),
                workspace_id: None,
                after_sequence: self.after_sequence,
                stream_epoch: self.session.event_stream_epoch.clone(),
            }));
        let Some(stream) = self
            .backend_for_session(key.session_id)
            .ok()
            .and_then(|backend| backend.subscribe(request))
        else {
            return false;
        };
        self.wake_session_poll();
        self.event_push.session = Some(follow(
            Rc::new(key),
            stream,
            cx,
            Self::apply_pushed_session_events,
            |view, key, cx| {
                if view.follows_session_key(key) {
                    view.event_push.session = None;
                    view.event_push.session_broken = true;
                    #[cfg(target_family = "wasm")]
                    view.detect_browser_connection_loss(cx);
                    #[cfg(not(target_family = "wasm"))]
                    if view.maybe_silent_native_reconnect(cx) {
                        return;
                    }
                    view.schedule_run_poll(cx);
                }
            },
        ));
        true
    }

    fn follows_session_key(&self, key: &Rc<SessionKey>) -> bool {
        self.event_push
            .session
            .as_ref()
            .is_some_and(|follow| Rc::ptr_eq(&follow.key, key))
    }

    fn apply_pushed_session_events(
        &mut self,
        key: &Rc<SessionKey>,
        response: ResponseEnvelope,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.follows_session_key(key) {
            return false;
        }
        if self.session.transcript_loading || self.active_session.id != key.session_id {
            self.event_push.session = None;
            return false;
        }
        if let Err(error) = &response.result {
            log::debug!("[loom-ui] the session event subscription ended: {error}");
            self.event_push.session = None;
            self.event_push.session_broken = true;
            #[cfg(target_family = "wasm")]
            self.detect_browser_connection_loss(cx);
            #[cfg(not(target_family = "wasm"))]
            if self.maybe_silent_native_reconnect(cx) {
                return false;
            }
            self.schedule_run_poll(cx);
            return false;
        }
        // A snapshot resets the projection, which drops this subscription.
        if let Some((next, _)) =
            self.apply_session_events_response(self.after_sequence, response, cx)
        {
            self.after_sequence = self.after_sequence.max(Some(next));
        }
        self.note_worker_answered(cx);
        self.follows_session_key(key)
    }

    /// Keeps a subscription to the workspace session lifecycle feed. `false`
    /// means the caller has to poll.
    pub(crate) fn follow_workspace_feed(&mut self, cx: &mut Context<Self>) -> bool {
        if self.event_push.workspace_broken || self.connectivity.reconnecting.is_some() {
            self.event_push.workspace = None;
            return false;
        }
        let key = WorkspaceKey {
            node_id: self.active_node_id().to_owned(),
            workspace_id: self.active_session.workspace_id,
        };
        if self
            .event_push
            .workspace
            .as_ref()
            .is_some_and(|follow| *follow.key == key)
        {
            return true;
        }
        self.event_push.workspace = None;
        let request = RequestEnvelope::new(ClientRequest::Events(
            EventsRequest::GetWorkspaceSessionEvents {
                workspace_id: key.workspace_id,
                after_sequence: self.workspace_feed_after_sequence,
                stream_epoch: self.workspace_feed_epoch.clone(),
            },
        ));
        let Some(stream) = self
            .node_backends
            .get(&key.node_id)
            .and_then(|backend| backend.subscribe(request))
        else {
            return false;
        };
        self.wake_workspace_feed_poll();
        self.event_push.workspace = Some(follow(
            Rc::new(key),
            stream,
            cx,
            Self::apply_pushed_workspace_feed,
            |view, key, cx| {
                if view.follows_workspace_key(key) {
                    view.event_push.workspace = None;
                    view.event_push.workspace_broken = true;
                    #[cfg(target_family = "wasm")]
                    view.detect_browser_connection_loss(cx);
                    #[cfg(not(target_family = "wasm"))]
                    if view.maybe_silent_native_reconnect(cx) {
                        return;
                    }
                    view.schedule_workspace_feed_poll(cx);
                }
            },
        ));
        true
    }

    fn follows_workspace_key(&self, key: &Rc<WorkspaceKey>) -> bool {
        self.event_push
            .workspace
            .as_ref()
            .is_some_and(|follow| Rc::ptr_eq(&follow.key, key))
    }

    fn apply_pushed_workspace_feed(
        &mut self,
        key: &Rc<WorkspaceKey>,
        response: ResponseEnvelope,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.follows_workspace_key(key) {
            return false;
        }
        if self.active_session.workspace_id != key.workspace_id {
            self.event_push.workspace = None;
            return false;
        }
        if let Err(error) = &response.result {
            log::debug!("[loom-ui] the workspace feed subscription ended: {error}");
            self.event_push.workspace = None;
            self.event_push.workspace_broken = true;
            #[cfg(target_family = "wasm")]
            self.detect_browser_connection_loss(cx);
            #[cfg(not(target_family = "wasm"))]
            if self.maybe_silent_native_reconnect(cx) {
                return false;
            }
            self.schedule_workspace_feed_poll(cx);
            return false;
        }
        self.apply_workspace_feed_response(
            &key.node_id,
            key.workspace_id,
            self.workspace_feed_after_sequence,
            response,
            cx,
        );
        self.note_worker_answered(cx);
        self.follows_workspace_key(key)
    }
}
