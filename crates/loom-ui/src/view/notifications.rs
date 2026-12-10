//! System notifications when an agent finishes or needs the person.
//!
//! They come from the workspace feed, so they cover every session of the open
//! workspace, not only the one on screen. Nothing is posted for history the
//! feed replays when it is first read, for the session the person is looking
//! at, or when a delegated sub-agent finishes (its project reports that).
//!
//! The native client posts through the desktop's notification service; the
//! browser client uses the web Notification API, which needs the person's
//! permission.

use std::collections::BTreeMap;

use super::*;

/// Prefix of a notification tag; the session id follows. One tag per session
/// means a newer notification replaces the older one.
const TAG_PREFIX: &str = "loom-session-";

/// What a session state asks the person to know, if anything.
fn message_for(state: AgentSessionState) -> Option<&'static str> {
    match state {
        AgentSessionState::Completed => Some("Agent finished"),
        AgentSessionState::Failed => Some("Agent failed"),
        AgentSessionState::NeedsInput => Some("Agent has a question"),
        AgentSessionState::AwaitingApproval => Some("Agent is waiting for approval"),
        _ => None,
    }
}

impl LoomView {
    /// Posts notifications for the sessions whose state the feed just moved.
    /// `changes` holds the latest state of each, so a question that was
    /// already answered within the same read says nothing.
    pub(crate) fn notify_session_changes(
        &mut self,
        changes: BTreeMap<AgentSessionId, AgentSessionState>,
        cx: &mut Context<Self>,
    ) {
        if !self.notifications {
            return;
        }
        let looking = self.window_active && !self.page_hidden;
        for (session_id, state) in changes {
            let Some(message) = message_for(state) else {
                continue;
            };
            if looking && session_id == self.active_session.id {
                continue;
            }
            let finished = matches!(
                state,
                AgentSessionState::Completed | AgentSessionState::Failed
            );
            if finished && self.is_delegated_agent(session_id) {
                continue;
            }
            let Some(name) = self
                .sessions
                .iter()
                .find(|session| session.id == session_id)
                .map(|session| session.name.clone())
            else {
                continue;
            };
            post(format!("{TAG_PREFIX}{session_id}"), name, message, cx);
        }
    }

    fn is_delegated_agent(&self, session_id: AgentSessionId) -> bool {
        self.project_tree_snapshots
            .iter()
            .chain(self.project_snapshot.iter())
            .flat_map(|project| &project.agents)
            .any(|agent| agent.session_id == session_id && agent.depth > 1)
    }

    /// Opens the session a clicked notification is about.
    pub(crate) fn open_notified_session(&mut self, tag: &str, cx: &mut Context<Self>) {
        let session = self
            .sessions
            .iter()
            .find(|session| tag == format!("{TAG_PREFIX}{}", session.id))
            .cloned();
        if let Some(session) = session
            && session.id != self.active_session.id
        {
            self.select_session(session, cx);
        }
        cx.notify();
    }

    /// Tracks whether the window has focus and routes notification clicks.
    pub(crate) fn observe_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_active = window.is_window_active();
        self.activation_subscription =
            Some(cx.observe_window_activation(window, |view, window, _| {
                view.window_active = window.is_window_active();
            }));
        let view = cx.entity().downgrade();
        #[cfg(not(target_family = "wasm"))]
        cx.on_system_notification_response(move |response, cx| {
            cx.activate(true);
            let _ = view.update(cx, |view, cx| {
                view.open_notified_session(&response.tag, cx);
            });
        });
        #[cfg(target_family = "wasm")]
        {
            let mut clicks = browser::clicks();
            cx.spawn(async move |_, cx| {
                while let Ok(tag) = clicks.recv().await {
                    let _ = view.update(cx, |view, cx| view.open_notified_session(&tag, cx));
                }
            })
            .detach();
        }
    }

    /// Turns notifications on or off. In the browser, turning them on asks for
    /// permission, and a refusal turns them off again.
    pub(crate) fn set_notifications(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.notifications = enabled;
        self.persist_ui_preferences();
        #[cfg(target_family = "wasm")]
        if enabled {
            let permission = browser::request_permission();
            cx.spawn(async move |view, cx| {
                if !permission.await {
                    let _ = view.update(cx, |view, cx| {
                        view.notifications = false;
                        view.persist_ui_preferences();
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }
}

#[cfg(not(target_family = "wasm"))]
fn post(tag: String, title: String, body: &str, cx: &mut Context<LoomView>) {
    cx.show_system_notification(gpui_kit::SystemNotification {
        tag: tag.into(),
        title: title.into(),
        body: body.to_owned().into(),
        actions: Vec::new(),
    });
}

#[cfg(target_family = "wasm")]
fn post(tag: String, title: String, body: &str, _: &mut Context<LoomView>) {
    browser::post(tag, &title, body);
}

#[cfg(target_family = "wasm")]
mod browser {
    use std::cell::RefCell;

    use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
    use wasm_bindgen::{JsCast, closure::Closure};
    use web_sys::{Notification, NotificationOptions, NotificationPermission};

    thread_local! {
        static CLICKS: RefCell<Option<UnboundedSender<String>>> = const { RefCell::new(None) };
    }

    /// The tags of the notifications the person clicks from now on.
    pub(super) fn clicks() -> UnboundedReceiver<String> {
        let (sender, receiver) = unbounded();
        CLICKS.with(|clicks| *clicks.borrow_mut() = Some(sender));
        receiver
    }

    /// Asks for permission now, while still inside the click that enabled
    /// notifications, and resolves to whether it was granted.
    pub(super) fn request_permission() -> impl Future<Output = bool> {
        let request = Notification::request_permission();
        async move {
            let Ok(promise) = request else {
                return false;
            };
            wasm_bindgen_futures::JsFuture::from(promise)
                .await
                .is_ok_and(|answer| answer.as_string().as_deref() == Some("granted"))
        }
    }

    pub(super) fn post(tag: String, title: &str, body: &str) {
        if Notification::permission() != NotificationPermission::Granted {
            return;
        }
        let options = NotificationOptions::new();
        options.set_body(body);
        options.set_tag(&tag);
        options.set_icon("icon-192.png");
        // Some mobile browsers only allow notifications from a service worker
        // and throw here.
        let Ok(notification) = Notification::new_with_options(title, &options) else {
            log::debug!("[loom-ui] this browser refused the notification");
            return;
        };
        let clicked = Closure::once_into_js(move || {
            if let Some(window) = web_sys::window() {
                let _ = window.focus();
            }
            CLICKS.with(|clicks| {
                if let Some(sender) = clicks.borrow().as_ref() {
                    let _ = sender.unbounded_send(tag);
                }
            });
        });
        notification.set_onclick(Some(clicked.unchecked_ref()));
    }
}
