//! What the client is doing while a conversation opens.
//!
//! Opening reads the session, catches up on the events since, and then reads
//! the transcript page by page. Any of those can be slow on a long session or a
//! slow link, so the placeholder names the step, counts what has arrived, and
//! says how long it has taken.

use gpui_kit::component::spinner::Spinner;

use super::*;
use crate::theme;

/// The steps of an open, in the order they run.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum OpeningStage {
    #[default]
    Session,
    Events,
    Transcript,
}

impl OpeningStage {
    const ALL: [Self; 3] = [Self::Session, Self::Events, Self::Transcript];

    fn label(self) -> &'static str {
        match self {
            Self::Session => "Reading the session",
            Self::Events => "Catching up on recent activity",
            Self::Transcript => "Loading the transcript",
        }
    }
}

/// Progress of the open that is on screen.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Opening {
    pub(crate) stage: OpeningStage,
    pub(crate) started_at_ms: u64,
    /// Further pages of events read, when the backlog did not fit in one.
    pub(crate) event_pages: u32,
}

/// After this long the elapsed time is shown.
const SHOW_ELAPSED_SECS: u64 = 3;
/// After this long the wait is called out as unusual.
const SLOW_SECS: u64 = 10;

/// The line under the steps, if there is anything to say about the wait.
fn wait_note(elapsed_secs: u64, reconnecting: bool) -> Option<String> {
    if reconnecting {
        Some("Waiting for the connection to the worker to come back.".to_owned())
    } else if elapsed_secs >= SLOW_SECS {
        Some(format!(
            "The worker is taking longer than usual · {elapsed_secs}s"
        ))
    } else if elapsed_secs >= SHOW_ELAPSED_SECS {
        Some(format!("{elapsed_secs}s"))
    } else {
        None
    }
}

impl LoomView {
    /// Starts reporting a new open, and redraws once a second until it ends so
    /// the elapsed time moves.
    pub(crate) fn start_opening(&mut self, cx: &mut Context<Self>) {
        let started_at_ms = Timestamp::now().as_unix_millis();
        self.opening = Opening {
            started_at_ms,
            ..Opening::default()
        };
        cx.spawn(async move |view, cx| {
            loop {
                #[cfg(target_family = "wasm")]
                {
                    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                        if let Some(window) = web_sys::window() {
                            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                                &resolve, 1_000,
                            );
                        }
                    });
                    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
                }
                #[cfg(not(target_family = "wasm"))]
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let open = view.update(cx, |view, cx| {
                    let open =
                        view.conversation_opening && view.opening.started_at_ms == started_at_ms;
                    if open {
                        cx.notify();
                    }
                    open
                });
                if !matches!(open, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Moves the open of `session_id` on to `stage`. A step never goes back,
    /// and an answer for a session no longer on screen changes nothing.
    pub(crate) fn opening_reached(
        &mut self,
        session_id: AgentSessionId,
        stage: OpeningStage,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_opening
            && self.active_session.id == session_id
            && stage > self.opening.stage
        {
            self.opening.stage = stage;
            cx.notify();
        }
    }

    /// Counts one more page of events for the open of `session_id`.
    pub(crate) fn opening_read_events_page(
        &mut self,
        session_id: AgentSessionId,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_opening && self.active_session.id == session_id {
            self.opening.event_pages += 1;
            cx.notify();
        }
    }

    /// What has arrived for the step in progress.
    fn opening_count(&self) -> Option<String> {
        match self.opening.stage {
            OpeningStage::Session => None,
            OpeningStage::Events => (self.opening.event_pages > 0)
                .then(|| format!("page {}", self.opening.event_pages + 1)),
            OpeningStage::Transcript => {
                let messages = self.session.transcript_messages.len();
                (messages > 0).then(|| format!("{messages} messages so far"))
            }
        }
    }

    /// The steps of the open, with the current one spinning.
    pub(crate) fn render_opening_progress(&self) -> gpui_kit::AnyElement {
        let current = self.opening.stage;
        let elapsed_secs = Timestamp::now()
            .as_unix_millis()
            .saturating_sub(self.opening.started_at_ms)
            / 1_000;
        let count = self.opening_count();
        let steps = OpeningStage::ALL
            .into_iter()
            .enumerate()
            .map(|(index, stage)| {
                let (state, color, mark) = if stage < current {
                    (
                        "done",
                        theme::muted(),
                        div()
                            .text_color(theme::success())
                            .child("✓")
                            .into_any_element(),
                    )
                } else if stage == current {
                    (
                        "in progress",
                        theme::foreground(),
                        Spinner::new().into_any_element(),
                    )
                } else {
                    (
                        "waiting",
                        theme::muted(),
                        div()
                            .text_color(theme::muted())
                            .child("○")
                            .into_any_element(),
                    )
                };
                let detail = count.clone().filter(|_| stage == current);
                let mut spoken = format!("{}: {state}", stage.label());
                if let Some(detail) = &detail {
                    spoken = format!("{spoken}, {detail}");
                }
                div()
                    .id(("opening-step", index))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(spoken)
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(16.)).flex().justify_center().child(mark))
                    .child(div().text_color(color).child(stage.label()))
                    .when_some(detail, |row, detail| {
                        row.child(div().text_color(theme::muted()).child(detail))
                    })
            })
            .collect::<Vec<_>>();
        div()
            .mt_2()
            .flex()
            .flex_col()
            .gap_1()
            .children(steps)
            .when_some(
                wait_note(elapsed_secs, self.connectivity.reconnecting.is_some()),
                |column, note| {
                    column.child(
                        div()
                            .id("opening-note")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(note.clone())
                            .mt_1()
                            .text_color(theme::muted())
                            .child(note),
                    )
                },
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_mentioned_only_once_it_is_noticeable() {
        assert_eq!(wait_note(0, false), None);
        assert_eq!(wait_note(2, false), None);
        assert_eq!(wait_note(3, false).as_deref(), Some("3s"));
        assert!(wait_note(12, false).unwrap().contains("longer than usual"));
        // A lost connection explains the wait however short it has been.
        assert!(wait_note(0, true).unwrap().contains("connection"));
    }
}
