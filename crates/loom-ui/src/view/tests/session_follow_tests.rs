//! Following an open session's event stream.
//!
//! A session's events are journaled by whoever acts on it, so a client that
//! started no run of its own still has to read the stream of a session another
//! person can write to. These tests cover when that poll runs, and that its
//! events reach the transcript.

use gpui_kit::TestAppContext;

use super::*;

/// Only a worker another client can write to is followed while it is idle.
#[gpui_kit::test]
fn only_a_shared_worker_session_is_followed_while_idle(cx: &mut TestAppContext) {
    let _view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.sessions = vec![view.active_session.clone()];
        // A view with no endpoint is not a shared worker.
        assert!(!view.active_worker_is_shared());
        assert!(!view.session_events_should_poll());

        // A `--remote` endpoint is a server somebody else can act on.
        view.backend_endpoint = Some("ws://worker.example:8765".to_owned());
        assert!(view.active_worker_is_shared());
        assert!(view.session_events_should_poll());

        // A connection waiting for a sign-in may not read a session, and the
        // demo workspace has no worker at all.
        let node_id = view.default_backend_node_id.clone();
        view.awaiting_sign_in_nodes.insert(node_id.clone());
        assert!(!view.session_events_should_poll());
        view.awaiting_sign_in_nodes.remove(&node_id);
        assert!(view.session_events_should_poll());
        view.demo_workspace = true;
        assert!(!view.session_events_should_poll());
        view.demo_workspace = false;

        // A session on another worker node is followed when that node was
        // reached at an address.
        view.workers.entries = vec![connection_placeholder(
            1,
            "ws://second.example:8765".to_owned(),
            WorkerConnectionState::Connected,
            None,
        )];
        view.session_node_ids.insert(
            view.active_session.id,
            "ws://second.example:8765".to_owned(),
        );
        view.backend_endpoint = None;
        assert!(
            view.session_events_should_poll(),
            "a worker node is a server"
        );

        // Before the first session is listed the view holds a placeholder with
        // no stream to read, and a run of this client's own is finished.
        view.sessions.clear();
        assert!(!view.session_events_should_poll());
        view
    });
}

/// One cadence with no run of this client's own still asks the worker for the
/// session's events: that request is how a colleague's run arrives.
#[gpui_kit::test]
fn an_idle_shared_session_asks_for_its_events_once_per_cadence(cx: &mut TestAppContext) {
    let (backend, requests) = crate::backend_host::BackendWorker::deferred_for_test();
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.backend = backend.clone();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.backend_endpoint = Some("ws://worker.example:8765".to_owned());
        view.sessions = vec![view.active_session.clone()];
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view.schedule_run_poll(cx);
        assert!(view.run_poll_scheduled);
        assert!(!view.run_should_poll(), "the viewer has no run of its own");
        view
    });
    let session_id = view.read_with(cx, |view, _| view.active_session.id);
    // The cadence has not elapsed, so nothing is asked for yet.
    assert!(requests.try_recv().is_err());

    // The test clock only moves when a test says so, which is what lets a
    // followed session wait on a real cadence without running after the test.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(2_000));
    cx.run_until_parked();
    let poll = requests
        .try_recv()
        .expect("the idle cadence asks for the session events");
    assert!(
        matches!(
            poll.request.request,
            ClientRequest::Events(EventsRequest::GetSessionEvents {
                session_id: Some(polled),
                ..
            }) if polled == session_id
        ),
        "the poll must read the open session"
    );
    // Answering keeps the follow poll scheduled.
    poll.reply
        .send(ResponseEnvelope::success(
            poll.request.request_id,
            ServerResponse::Events(EventsResponse::SessionEvents {
                events: Vec::new(),
                stream_epoch: Some("test".to_owned()),
                next_after_sequence: None,
            }),
        ))
        .unwrap();
    cx.run_until_parked();

    // A worker with no endpoint is not shared, so a session nobody else can
    // write to is not followed.
    view.update(cx, |view, _| {
        view.backend_endpoint = None;
        assert!(!view.session_events_should_poll());
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(2_000));
    cx.run_until_parked();
    assert!(requests.try_recv().is_err());
    view.read_with(cx, |view, _| assert!(!view.run_poll_scheduled));
}

/// A run another person starts is journaled for everyone, so an idle viewer has
/// to see it: the poll applies the events and the transcript advances without
/// this client acting.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn an_idle_viewer_sees_a_run_another_person_started(cx: &mut TestAppContext) {
    const TASK: &str = "the task another person started";
    cx.update(gpui_kit::init);

    // One worker, two clients: the person running the agent, and the viewer
    // this test drives.
    let backend = crate::local_backend::OwnedBackend::new();
    let peer = ClientConnection::InProcess(Box::new(backend.connect()));
    let viewer = ClientConnection::InProcess(Box::new(backend.connect()));
    crate::connection::negotiate(&peer).unwrap();
    let negotiation = crate::connection::negotiate(&viewer).unwrap();
    let workspace = crate::connection::create_workspace(&viewer, "Shared").unwrap();
    let session =
        crate::connection::create_session_in_workspace(&viewer, workspace.id, "Shared session")
            .unwrap();

    let view = cx.new(|cx| {
        let options = UiOptions {
            project: None,
            task: String::new(),
            model: ModelId::new("deterministic/demo"),
            remote: None,
            token: None,
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        let mut view = LoomView::initialize_from_connection(
            &options,
            viewer.clone(),
            cx.focus_handle(),
            crate::view::lifecycle::init::ConnectionInitOptions {
                workspace_root: PathBuf::new(),
                demo_workspace: false,
                remote_cleanup_guard: None,
                discover_models: false,
                server_protocol_version: Some(negotiation.protocol_version),
                // The viewer reached this worker at an address, so another person
                // can write to the session it is about to open.
                backend_endpoint: Some("ws://worker.example:8765".to_owned()),
                local_worker: true,
            },
        )
        .unwrap();
        // The delayed worker-status poll is not part of this test.
        view.workers.entries.clear();
        view
    });
    cx.run_until_parked();
    view.update(cx, |view, _| {
        assert_eq!(view.active_session.id, session.id);
        assert!(
            view.timeline.is_empty(),
            "the viewer opened an empty conversation: {:?}",
            view.timeline
        );
        assert!(
            !view.run_should_poll(),
            "the viewer has no run of its own: {:?}",
            view.run_state
        );
        assert!(
            view.session_events_should_poll(),
            "a shared session is followed while it is idle"
        );
    });

    // The colleague's run streams into the journal while the viewer does
    // nothing at all.
    start_task(&peer, session.id, TASK);
    wait_for_next_run_to_settle(&peer, session.id, None);

    view.update(cx, |view, cx| view.poll_run_once(cx));
    cx.run_until_parked();

    view.update(cx, |view, _| {
        assert!(
            view.timeline
                .iter()
                .any(|item| matches!(item, TimelineItem::User(text) if text == TASK)),
            "the transcript did not advance for a run this client did not start: {:?}",
            view.timeline
        );
        assert!(
            view.timeline.iter().any(
                |item| matches!(item, TimelineItem::Assistant(turn) if !turn.parts.is_empty())
            ),
            "the colleague's answer is missing: {:?}",
            view.timeline
        );
        // Stop the follow cadence, so nothing is left polling after the test.
        view.backend_endpoint = None;
        assert!(!view.session_events_should_poll());
    });
}

/// Starts one deterministic run of `task` in `session_id` on `connection`.
#[cfg(not(target_family = "wasm"))]
fn start_task(connection: &ClientConnection, session_id: AgentSessionId, task: &str) -> RunId {
    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id,
            task: task.to_owned(),
            model: ModelId::new("deterministic/demo"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    match started.result {
        Ok(ServerResponse::Run(RunResponse::AgentRunStarted(snapshot))) => snapshot.id,
        other => panic!("unexpected run start response: {other:?}"),
    }
}

/// Waits until the session reports a settled run other than `previous`, and
/// returns that run.
#[cfg(not(target_family = "wasm"))]
fn wait_for_next_run_to_settle(
    connection: &ClientConnection,
    session_id: AgentSessionId,
    previous: Option<RunId>,
) -> RunId {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let response = connection.request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSessionSnapshot {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id,
            },
        )));
        if let Ok(ServerResponse::Session(SessionResponse::AgentSessionSnapshot(projection))) =
            response.result
            && let Some(run) = projection.active_run.as_ref()
            && Some(run.run.id) != previous
            && matches!(
                run.run.state,
                AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
            )
        {
            return run.run.id;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the deterministic demo run did not settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_quiet_poll_slows_down_to_its_cap_and_news_restores_the_base_cadence() {
    let mut pace = crate::view::lifecycle::poll::PollPace::default();
    let mut delays = Vec::new();
    for _ in 0..8 {
        delays.push(pace.delay_millis(2_000, 10_000));
        pace.answered(false);
    }
    assert_eq!(
        delays,
        [2_000, 2_000, 2_000, 2_000, 4_000, 8_000, 10_000, 10_000]
    );
    // A cap below the base never speeds a poll up.
    assert_eq!(pace.delay_millis(2_000, 1_000), 2_000);
    pace.answered(true);
    assert_eq!(pace.delay_millis(2_000, 10_000), 2_000);
}

/// Without notifications a hidden window asks for nothing, and showing it
/// again resumes the poll.
#[gpui_kit::test]
fn a_hidden_window_stops_polling_until_it_is_shown(cx: &mut TestAppContext) {
    let (backend, requests) = crate::backend_host::BackendWorker::deferred_for_test();
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.backend = backend.clone();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.backend_endpoint = Some("ws://worker.example:8765".to_owned());
        view.sessions = vec![view.active_session.clone()];
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view.schedule_run_poll(cx);
        view.schedule_workspace_feed_poll(cx);
        view
    });
    view.update(cx, |view, cx| {
        view.notifications = false;
        view.set_page_hidden(true, cx);
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();
    assert!(
        requests.try_recv().is_err(),
        "a hidden window must not poll"
    );
    view.update(cx, |view, cx| {
        assert!(!view.run_poll_scheduled);
        view.schedule_run_poll(cx);
        view.schedule_workspace_feed_poll(cx);
        view.schedule_worker_node_poll(cx);
        assert!(!view.run_poll_scheduled);

        view.set_page_hidden(false, cx);
        view.schedule_run_poll(cx);
        assert!(view.run_poll_scheduled);
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(2_000));
    cx.run_until_parked();
    assert!(requests.try_recv().is_ok(), "a shown window polls again");
}

/// Waking a poll that waits on a timer replaces that timer instead of adding a
/// second chain beside it.
#[gpui_kit::test]
fn a_woken_poll_ignores_the_timer_it_replaced(cx: &mut TestAppContext) {
    let (backend, requests) = crate::backend_host::BackendWorker::deferred_for_test();
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.backend = backend.clone();
        view.node_backends
            .insert(view.default_backend_node_id.clone(), backend);
        view.backend_endpoint = Some("ws://worker.example:8765".to_owned());
        view.sessions = vec![view.active_session.clone()];
        view.session_node_ids
            .insert(view.active_session.id, view.default_backend_node_id.clone());
        view.schedule_run_poll(cx);
        view
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    view.update(cx, |view, cx| {
        view.wake_session_poll();
        assert!(!view.run_poll_scheduled);
        view.schedule_run_poll(cx);
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    cx.run_until_parked();
    assert!(
        requests.try_recv().is_err(),
        "the replaced timer is ignored"
    );
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    cx.run_until_parked();
    assert!(requests.try_recv().is_ok());
    assert!(requests.try_recv().is_err(), "only one poll is dispatched");
}

fn pushing_view(
    cx: &mut TestAppContext,
) -> (
    gpui_kit::Entity<LoomView>,
    std::sync::mpsc::Receiver<crate::backend_host::Job>,
    std::sync::mpsc::Receiver<crate::backend_host::TestSubscription>,
) {
    let (backend, requests, subscriptions) = crate::backend_host::BackendWorker::pushing_for_test();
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
    (view, requests, subscriptions)
}

fn session_push(next: Option<u64>) -> ServerResponse {
    ServerResponse::Events(EventsResponse::SessionEvents {
        events: Vec::new(),
        stream_epoch: Some("pushed-epoch".to_owned()),
        next_after_sequence: next.map(loom_core::EventSequence::new),
    })
}

/// A worker that pushes is subscribed to once and then asked for nothing.
#[gpui_kit::test]
fn a_pushing_worker_replaces_the_timed_polls(cx: &mut TestAppContext) {
    let (view, requests, subscriptions) = pushing_view(cx);
    view.update(cx, |view, cx| {
        view.schedule_run_poll(cx);
        view.schedule_workspace_feed_poll(cx);
        view.schedule_run_poll(cx);
        view.schedule_workspace_feed_poll(cx);
        assert!(!view.run_poll_scheduled);
    });
    let session = subscriptions.try_recv().expect("session subscription");
    let workspace = subscriptions.try_recv().expect("workspace subscription");
    assert!(subscriptions.try_recv().is_err(), "one subscription each");
    assert!(matches!(
        session.request.request,
        ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
    ));

    session
        .answers
        .unbounded_send(ResponseEnvelope::success(
            session.request.request_id,
            session_push(Some(7)),
        ))
        .unwrap();
    workspace
        .answers
        .unbounded_send(ResponseEnvelope::success(
            workspace.request.request_id,
            ServerResponse::Events(EventsResponse::WorkspaceSessionEvents {
                workspace_id: view.read_with(cx, |view, _| view.active_session.workspace_id),
                events: Vec::new(),
                sessions: None,
                latest_sequence: loom_core::EventSequence::new(9),
                next_after_sequence: None,
                stream_epoch: Some("pushed-epoch".to_owned()),
            }),
        ))
        .unwrap();
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.session.event_stream_epoch.as_deref(),
            Some("pushed-epoch")
        );
        assert_eq!(view.after_sequence, Some(loom_core::EventSequence::new(7)));
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();
    assert!(requests.try_recv().is_err(), "nothing is polled");

    // A hidden window ends the session subscription but keeps the workspace
    // feed, which notifications come from.
    view.update(cx, |view, cx| view.set_page_hidden(true, cx));
    cx.run_until_parked();
    assert!(session.answers.is_closed());
    assert!(!workspace.answers.is_closed());

    // With notifications off, hiding ends that one too.
    view.update(cx, |view, cx| {
        view.notifications = false;
        view.set_page_hidden(true, cx);
    });
    cx.run_until_parked();
    assert!(workspace.answers.is_closed());
}

/// A subscription that fails or ends falls back to polling, and an answered
/// poll allows another subscription.
#[gpui_kit::test]
fn a_failed_subscription_falls_back_to_polling(cx: &mut TestAppContext) {
    for ends_with_error in [true, false] {
        let (view, requests, subscriptions) = pushing_view(cx);
        view.update(cx, |view, cx| {
            view.schedule_run_poll(cx);
            view.schedule_workspace_feed_poll(cx);
        });
        for _ in 0..2 {
            let subscription = subscriptions.try_recv().expect("subscription");
            if ends_with_error {
                subscription
                    .answers
                    .unbounded_send(ResponseEnvelope::failure(
                        subscription.request.request_id,
                        loom_core::LoomError::invalid_request("refused"),
                    ))
                    .unwrap();
            }
        }
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(view.run_poll_scheduled, "the timed poll takes over");
            assert!(view.event_push.session.is_none());
        });
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        let polls = std::iter::from_fn(|| requests.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(polls.len(), 2);
        let workspace_id = view.read_with(cx, |view, _| view.active_session.workspace_id);
        for poll in polls {
            let answer = match poll.request.request {
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. }) => session_push(None),
                _ => ServerResponse::Events(EventsResponse::WorkspaceSessionEvents {
                    workspace_id,
                    events: Vec::new(),
                    sessions: None,
                    latest_sequence: loom_core::EventSequence::new(1),
                    next_after_sequence: None,
                    stream_epoch: None,
                }),
            };
            poll.reply
                .send(ResponseEnvelope::success(poll.request.request_id, answer))
                .unwrap();
        }
        cx.run_until_parked();
        assert!(subscriptions.try_recv().is_ok(), "subscribed again");
    }
}

/// A projection reset clears the cursor, so the subscription is replaced.
#[gpui_kit::test]
fn resetting_the_projection_replaces_the_subscription(cx: &mut TestAppContext) {
    let (view, _requests, subscriptions) = pushing_view(cx);
    view.update(cx, |view, cx| view.schedule_run_poll(cx));
    let first = subscriptions.try_recv().expect("subscription");
    view.update(cx, |view, cx| {
        view.reset_projection();
        view.schedule_run_poll(cx);
    });
    cx.run_until_parked();
    assert!(first.answers.is_closed());
    let second = subscriptions.try_recv().expect("subscription");

    // A worker that stops answering its status is polled again.
    view.update(cx, |view, cx| {
        view.distrust_event_push();
        view.schedule_run_poll(cx);
        assert!(view.run_poll_scheduled);
    });
    cx.run_until_parked();
    assert!(second.answers.is_closed());
    assert!(subscriptions.try_recv().is_err());
}

#[gpui_kit::test]
fn idle_and_unfocused_windows_back_off_polls_and_pause_worker_node_polls_while_offline(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.open_window(gpui::size(px(1280.), px(800.)), |_window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.window_active = true;
        view.run_state = Some(AgentRunState::Executing);
        assert_eq!(view.worker_node_poll_delay_millis(), 10_000);
        assert_eq!(view.poll_delay_millis(2_000), 2_000);

        // Idle or unfocused slows worker node status polls to 30s and doubles
        // idle fallback poll cadence.
        view.run_state = Some(AgentRunState::Completed);
        assert_eq!(view.worker_node_poll_delay_millis(), 30_000);
        view.window_active = false;
        assert_eq!(view.poll_delay_millis(2_000), 4_000);
        assert_eq!(view.poll_delay_millis(20_000), 30_000);

        // Silent reconnect suppresses new worker-node poll scheduling.
        view.connectivity.silent_reconnect_in_flight = true;
        view.schedule_worker_node_poll(cx);
        assert!(view.workers.polls_scheduled.is_empty());
        view
    });
}
