use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, px, size};

use super::*;

#[gpui_kit::test]
fn older_transcript_pages_prepend_without_discarding_live_turns(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run_id = loom_core::RunId::new();
        view.active_run_id = Some(run_id);
        view.apply_transcript_page(
            run_id,
            None,
            vec![(10, 10, ModelMessage::new(MessageRole::User, "recent"))],
            Some(10),
            true,
        );
        // A live turn appended by an event after the first page was requested.
        view.timeline.push(TimelineItem::User("live".to_owned()));
        view.apply_transcript_page(
            run_id,
            Some(10),
            vec![(1, 1, ModelMessage::new(MessageRole::User, "older"))],
            Some(1),
            true,
        );
        assert!(
            view.timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(text) if text == "older")),
            "the older row is prepended"
        );
        assert!(
            view.timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(text) if text == "live")),
            "content streamed since the request is kept"
        );
        assert!(
            view.timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(text) if text == "recent")),
            "already loaded rows are not dropped"
        );
        assert!(view.session.transcript_prepend_count > 0);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn first_transcript_page_replaces_the_task_row_without_panicking(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run_id = loom_core::RunId::new();
        view.active_run_id = Some(run_id);
        // A selected session starts with the task row and no transcript page, so
        // the first page's retain empties the message portion before the splice.
        let task = "restore the original task".to_owned();
        view.session_task_cache
            .insert(view.active_session.id, task.clone());
        view.timeline = vec![TimelineItem::User(task.clone())];
        view.apply_transcript_page(
            run_id,
            None,
            vec![(0, 0, ModelMessage::new(MessageRole::User, task.clone()))],
            None,
            false,
        );
        assert!(matches!(
            view.timeline.first(),
            Some(TimelineItem::User(text)) if text == &task
        ));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn autoload_older_transcript_respects_loading_and_history_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.active_run_id = Some(loom_core::RunId::new());
        view.session.transcript_has_older = false;
        view.autoload_older_transcript(cx);
        assert!(
            !view.session.transcript_loading,
            "no page loads without older rows"
        );
        view.session.transcript_has_older = true;
        view.session.transcript_loading = true;
        view.autoload_older_transcript(cx);
        assert!(
            view.session.transcript_loading,
            "an in-flight page is not duplicated"
        );
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn transcript_pages_and_messages_update_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let run_id = loom_core::RunId::new();
        view.active_run_id = Some(run_id);
        view.apply_transcript_page(
            run_id,
            None,
            vec![
                (
                    0,
                    1,
                    ModelMessage {
                        role: MessageRole::User,
                        content: "hello".to_owned(),
                        name: None,
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        provider_session: None,
                    },
                ),
                (
                    1,
                    2,
                    ModelMessage {
                        role: MessageRole::Assistant,
                        content: "hi".to_owned(),
                        name: None,
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        provider_session: None,
                    },
                ),
            ],
            Some(0),
            true,
        );
        view.apply_transcript_page(run_id, Some(0), Vec::new(), None, false);
        view.ensure_session_task_message(AgentSessionId::new());
        view.ensure_session_task_message(view.active_session.id);
        view.send_message("follow up".to_owned(), cx);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// Switching away and back to a session whose run is still working must not
/// refetch its newest transcript page when nothing was journaled meanwhile.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn reopening_a_working_session_reuses_its_newest_transcript_page(cx: &mut TestAppContext) {
    use crate::backend_host::BackendWorker;

    cx.update(gpui_kit::init);
    let (backend, jobs) = BackendWorker::deferred_for_test();
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.backend = backend.clone();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.backend_endpoint = Some("ws://worker.example:8765".to_owned());
        view.sessions = vec![view.active_session.clone()];
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view
    });
    let session_id = view.read_with(cx, |view, _| view.active_session.id);
    let run_id = RunId::new();
    let working_run = || AgentRunSnapshot {
        id: run_id,
        attempt_id: loom_core::RunAttemptId::new(),
        control_revision: 1,
        session_id,
        task: "keep the page".to_owned(),
        jev: None,
        model: ModelId::new("deterministic/demo"),
        state: AgentRunState::Executing,
        started_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(2),
        completed_at: None,
        summary: None,
        evidence: Vec::new(),
        approval_policy: None,
    };

    // The first open reads the newest page from the worker.
    view.update(cx, |view, cx| {
        view.active_run_id = Some(run_id);
        view.active_run = Some(working_run());
        view.run_state = Some(AgentRunState::Executing);
        view.after_sequence = Some(EventSequence::new(9));
        view.session.event_stream_epoch = Some("epoch".to_owned());
        view.begin_transcript_page(None, cx);
    });
    cx.run_until_parked();
    let job = jobs
        .try_recv()
        .expect("the first open asks the worker for the page");
    assert!(matches!(
        job.request.request,
        ClientRequest::Run(RunRequest::GetAgentRunTranscriptPage { .. })
    ));
    job.reply
        .send(ResponseEnvelope::success(
            job.request.request_id,
            ServerResponse::Run(RunResponse::AgentRunTranscriptPage {
                run_id,
                messages: vec![loom_protocol::AgentRunTranscriptMessage {
                    ordinal: 7,
                    timeline_ordinal: 7,
                    message: ModelMessage::new(MessageRole::User, "cached question"),
                    content_truncated: false,
                }],
                next_before: None,
                has_older: false,
            }),
        ))
        .ok();
    cx.run_until_parked();
    view.read_with(cx, |view, _| assert!(!view.session.transcript_loading));

    // Opening it again at the same cursor restores the run from the durable
    // initial state and pages the transcript; the page is already held.
    view.update(cx, |view, cx| {
        view.reset_projection();
        view.active_run_id = Some(run_id);
        view.active_run = Some(working_run());
        view.run_state = Some(AgentRunState::Executing);
        view.after_sequence = Some(EventSequence::new(9));
        view.session.event_stream_epoch = Some("epoch".to_owned());
        view.begin_transcript_page(None, cx);
    });
    cx.run_until_parked();
    assert!(
        jobs.try_recv().is_err(),
        "the reopened session fetched a page it already held"
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.transcript_cache.hits(), 1);
        assert!(
            view.timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(text) if text == "cached question")),
            "the restored conversation is on screen: {:?}",
            view.timeline
        );
    });
    // Leave no polling behind.
    view.update(cx, |view, _| {
        view.active_run_id = None;
        view.run_state = None;
        view.active_run = None;
    });
}
