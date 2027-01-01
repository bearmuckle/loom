//! Worker connectivity failures: plain-language classification, the single
//! reconnecting state, its automatic retry schedule, and the controls the
//! status banner offers for it.

use super::*;
use crate::view::connectivity::{
    CONNECTION_LOST_COPY, ConnectivityFailure, Reconnecting, RetrySchedule,
    classify_connectivity_failure, error_details,
};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, px, size};

/// The reason the browser transport reports when the socket closes, which is
/// what a killed worker produces mid-request.
const CLOSE_REASON: &str = "the connection closed (code 1006)";

fn closed_connection() -> LoomError {
    LoomError::new(ErrorCode::RequestCancelled, CLOSE_REASON, true)
}

#[gpui_kit::test]
fn transport_failures_are_classified_apart_from_operation_errors(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|_| {
        assert_eq!(
            classify_connectivity_failure(&closed_connection()),
            Some(ConnectivityFailure::ConnectionLost)
        );
        assert_eq!(
            classify_connectivity_failure(&LoomError::new(
                ErrorCode::RequestCancelled,
                "no worker is connected",
                true,
            )),
            Some(ConnectivityFailure::ConnectionLost)
        );
        assert_eq!(
            classify_connectivity_failure(&LoomError::new(
                ErrorCode::DeadlineExceeded,
                "worker did not answer within 120s; it may be stalled or unreachable",
                true,
            )),
            None,
            "a slow request is not a lost connection"
        );
        assert_eq!(
            classify_connectivity_failure(&LoomError::new(
                ErrorCode::ProviderUnavailable,
                "connection refused",
                true,
            )),
            Some(ConnectivityFailure::Unreachable)
        );

        // A cancellation the user asked for is not a lost worker, and neither
        // is an operation error or a client-side routing error: those keep the
        // coded banner.
        for error in [
            LoomError::new(
                ErrorCode::RequestCancelled,
                "run interrupted by the user",
                false,
            ),
            LoomError::invalid_state("model availability has not been refreshed"),
            LoomError::new(
                ErrorCode::NotFound,
                "worker node test-node is not connected",
                false,
            ),
            LoomError::new(
                ErrorCode::ProviderUnavailable,
                "the provider returned 503",
                true,
            ),
            LoomError::new(ErrorCode::Persistence, "the transcript page failed", false),
        ] {
            assert_eq!(
                classify_connectivity_failure(&error),
                None,
                "{} should stay an operation error",
                error.code
            );
        }
    });
}

#[gpui_kit::test]
fn connectivity_copy_is_plain_language_and_keeps_the_raw_detail(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|_| {
        let error = closed_connection();
        let failure = ConnectivityFailure::ConnectionLost;
        assert_eq!(failure.headline(), "Worker connection lost");
        let detail = failure.detail(&error);
        assert!(detail.starts_with(CONNECTION_LOST_COPY));
        for raw in ["request_cancelled", "1006", "(code", "closed"] {
            assert!(
                !detail.contains(raw),
                "the headline copy still carries {raw}: {detail}"
            );
        }

        // The other shape reuses the worker-connection vocabulary, which is
        // already plain language.
        assert_eq!(
            ConnectivityFailure::Unreachable.headline(),
            "Worker is unreachable"
        );
        assert!(
            ConnectivityFailure::Unreachable
                .detail(&LoomError::new(
                    ErrorCode::ProviderUnavailable,
                    "connection refused",
                    true,
                ))
                .contains("refused the connection")
        );

        // The raw code and message stay available for the details affordance.
        assert_eq!(
            error_details(&error),
            "request_cancelled: the connection closed (code 1006)"
        );
    });
}

#[gpui_kit::test]
fn reconnect_backoff_doubles_to_a_cap_and_never_gives_up(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|_| {
        let mut schedule = RetrySchedule::reconnect();
        let delays = (0..8).map(|_| schedule.take_attempt()).collect::<Vec<_>>();
        assert_eq!(
            delays,
            vec![500, 1000, 2000, 4000, 8000, 15_000, 15_000, 15_000]
        );
        // An hour of outage later it is still trying at the same pace.
        for _ in 0..240 {
            assert_eq!(schedule.take_attempt(), 15_000);
        }

        // A retry the user asked for starts the schedule over.
        schedule.reset();
        assert_eq!(schedule.attempts(), 0);
        assert_eq!(schedule.take_attempt(), 500);
        assert_eq!(schedule.attempts(), 1);
        assert_eq!(schedule.next_delay_millis(), 1_000);
    });
}

#[gpui_kit::test]
fn reconnecting_state_keeps_one_message_with_a_moving_attempt_indicator(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|_| {
        let mut state =
            Reconnecting::new(ConnectivityFailure::ConnectionLost, &closed_connection());
        assert_eq!(state.failure(), ConnectivityFailure::ConnectionLost);
        assert_eq!(state.progress(), "Attempt 1 · next attempt in about 1s");
        assert_eq!(state.retry_label(), "Retry now");
        assert!(state.text().starts_with(CONNECTION_LOST_COPY));
        assert_eq!(
            state.details(),
            "request_cancelled: the connection closed (code 1006)"
        );

        assert_eq!(state.take_attempt(), 500);
        assert!(state.progress().contains("Attempt 2 ·"));

        // A later failure of the same kind keeps the state and its counter: one
        // state, not a stream of coded errors.
        state.update(
            ConnectivityFailure::ConnectionLost,
            &LoomError::new(
                ErrorCode::RequestCancelled,
                "the browser connection closed before answering",
                true,
            ),
        );
        assert!(state.progress().contains("Attempt 2 ·"));
        assert!(
            state
                .details()
                .contains("the browser connection closed before answering")
        );

        for _ in 0..20 {
            state.take_attempt();
        }
        assert_eq!(state.progress(), "Attempt 22 · next attempt in about 15s");
        assert_eq!(state.retry_label(), "Retry now");
        state.reset_schedule();
        assert_eq!(state.schedule().attempts(), 0);
    });
}

#[gpui_kit::test]
fn a_connectivity_failure_shows_one_plain_language_reconnecting_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());

        // What a killed worker produces mid-request: a closed transport.
        view.record_backend_error("session list refresh", closed_connection());
        let banner = view
            .status_banner
            .as_ref()
            .expect("a reconnecting notice is shown");
        assert_eq!(banner.tone, SystemTone::Error);
        assert_eq!(banner.heading.as_deref(), Some("Worker connection lost"));
        assert!(banner.text.starts_with(CONNECTION_LOST_COPY));
        assert!(
            !banner.text.contains("1006") && !banner.text.contains("request_cancelled"),
            "the notice must not show the raw transport text: {}",
            banner.text
        );
        assert_eq!(
            banner.details.as_deref(),
            Some("request_cancelled: the connection closed (code 1006)")
        );
        assert!(
            banner
                .progress
                .as_deref()
                .is_some_and(|progress| progress.contains("Attempt 1 ·"))
        );
        // The manual path is a control, not a sentence.
        assert!(banner.retryable);
        assert!(
            view.reconnect_progress()
                .is_some_and(|progress| progress.contains("Attempt 1 ·"))
        );

        // A later transport failure updates the same state and its counter.
        view.record_backend_error(
            "session event stream",
            LoomError::new(ErrorCode::ProviderUnavailable, "connection refused", true),
        );
        let banner = view
            .status_banner
            .as_ref()
            .expect("the notice is still shown");
        assert_eq!(banner.heading.as_deref(), Some("Worker is unreachable"));
        let note_count = view
            .timeline
            .iter()
            .filter(|item| matches!(item, TimelineItem::System(_)))
            .count();
        assert_eq!(note_count, 0, "the notice stays out of the timeline");
        assert_eq!(
            view.connectivity
                .reconnecting
                .as_ref()
                .map(Reconnecting::schedule)
                .map(|schedule| schedule.attempts()),
            Some(0),
            "a repeat failure does not restart the attempt counter"
        );

        // The automatic schedule advances one attempt at a time.
        view.schedule_connectivity_retry(cx);
        assert_eq!(
            view.connectivity
                .reconnecting
                .as_ref()
                .map(Reconnecting::schedule)
                .map(|schedule| schedule.attempts()),
            Some(1)
        );
        // A second call while one attempt is waiting on its timer does not
        // stack a second attempt.
        view.schedule_connectivity_retry(cx);
        assert_eq!(
            view.connectivity
                .reconnecting
                .as_ref()
                .map(Reconnecting::schedule)
                .map(|schedule| schedule.attempts()),
            Some(1)
        );

        // A retry the user asks for runs an attempt immediately and restarts
        // the schedule, so a spent one can run again.
        if let Some(state) = view.connectivity.reconnecting.as_mut() {
            state.reset_schedule();
        }
        view.retry_status_action(cx);
        assert_eq!(
            view.connectivity
                .reconnecting
                .as_ref()
                .map(Reconnecting::schedule)
                .map(|schedule| schedule.attempts()),
            Some(1)
        );

        // An answer from the worker ends the state and says so.
        view.note_worker_answered(cx);
        assert!(view.connectivity.reconnecting.is_none());
        assert!(view.reconnect_progress().is_none());
        assert!(
            view.status_banner
                .as_ref()
                .is_some_and(|note| note.text == "Worker connection restored")
        );
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn an_operation_error_keeps_the_coded_banner_and_promises_no_retry(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.record_backend_error(
            "session rename",
            LoomError::invalid_state("the session name is empty"),
        );
        let banner = view.status_banner.as_ref().expect("the error is shown");
        assert_eq!(
            banner.heading.as_deref(),
            Some("session rename · invalid_state")
        );
        assert_eq!(banner.text, "the session name is empty");
        assert_eq!(
            banner.details.as_deref(),
            Some("invalid_state: the session name is empty")
        );
        assert!(!banner.retryable);
        assert!(banner.progress.is_none());
        assert!(view.connectivity.reconnecting.is_none());
        assert_eq!(view.poll_delay_millis(250), 250);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn polls_back_off_while_the_worker_is_unreachable(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.record_backend_error("session event stream", closed_connection());
        // A transient failure keeps the poll's own cadence until the backoff
        // passes it, and then the poll waits the reconnect delay.
        assert_eq!(view.poll_delay_millis(250), 500);
        assert_eq!(view.poll_delay_millis(1_000), 1_000);

        // Each attempt the schedule consumes pushes the next poll's wait out,
        // and a second call while one attempt is waiting on its timer adds
        // nothing.
        view.schedule_connectivity_retry(cx);
        view.schedule_connectivity_retry(cx);
        assert_eq!(view.poll_delay_millis(250), 1_000);
        view.connectivity.attempt_in_flight = false;
        view.schedule_connectivity_retry(cx);
        assert_eq!(view.poll_delay_millis(250), 2_000);

        // Dismissing the notice stops the automatic attempts.
        view.dismiss_status_banner(cx);
        assert!(view.status_banner.is_none());
        assert!(view.connectivity.reconnecting.is_none());
        assert_eq!(view.poll_delay_millis(250), 250);
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn the_reconnecting_banner_offers_working_details_and_retry_controls(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        // The empty-session overlay would cover the composer.
        view.sessions = vec![view.active_session.clone()];
        view.record_backend_error("session list refresh", closed_connection());
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        let banner = window.find("status-banner");
        assert!(banner.visible(), "the reconnecting notice is on screen");
        assert!(window.find("status-banner-details").visible());
        assert!(window.find("status-banner-copy-details").visible());
        assert!(
            window.find("status-banner-retry").visible(),
            "the notice must offer a real retry control"
        );
        assert_eq!(
            window.find("status-banner-details").label(),
            Some("Details")
        );
        assert_eq!(
            window.find("status-banner-retry").label(),
            Some("Retry now")
        );

        // The control behind the sentence that used to be there.
        window.click("status-banner-details", cx);
        window.click("status-banner-retry", cx);
    })
    .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let view = window
            .root::<LoomView>()
            .flatten()
            .expect("the view is mounted");
        view.read(cx)
            .status_banner
            .as_ref()
            .expect("the notice is still shown")
            .details
            .as_deref()
            .expect("the raw detail is kept");
        assert!(
            view.read(cx).status_details_open,
            "the details control expands the raw text"
        );
        assert_eq!(
            window.find("status-banner-details").label(),
            Some("Hide details")
        );
        // Leave no automatic attempt running behind the test.
        view.update(cx, |view, cx| view.dismiss_status_banner(cx));
    })
    .unwrap()
}

/// A real worker goes away for longer than the client used to keep trying,
/// then comes back on the same address.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn a_client_reconnects_after_its_worker_was_away_for_a_long_time(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let backend = loom_server::InProcessBackend::new();
    let auth = std::sync::Arc::new(loom_server::AuthTokenStore::new());
    let token = auth
        .insert("reconnect-test", loom_server::AuthorizationScope::all())
        .unwrap()
        .token;
    let start = |config: loom_server::RemoteServerConfig| {
        runtime
            .block_on(loom_server::RemoteServer::new(backend.clone(), auth.clone(), config).bind())
            .unwrap()
    };
    let server = start(loom_server::RemoteServerConfig::local_ephemeral());
    let address = server.local_addr();
    let url = server.websocket_url().to_owned();

    let options = UiOptions {
        project: None,
        task: String::new(),
        model: ModelId::new("deterministic/demo"),
        remote: Some(url.clone()),
        token: Some(token.clone()),
        session: None,
        reset_state: false,
        server_binary: None,
        ca: None,
        allow_insecure_remote: false,
    };
    let view =
        cx.new(|cx| LoomView::bootstrap(&options, &url, &token, false, cx.focus_handle()).unwrap());
    cx.run_until_parked();
    runtime.block_on(server.stop()).unwrap();

    view.update(cx, |view, _| {
        view.record_backend_error(
            "session poll",
            LoomError::new(
                ErrorCode::RequestCancelled,
                "remote server disconnected",
                true,
            ),
        );
        assert!(
            view.connectivity.reconnecting.is_some(),
            "the loss is recognised"
        );
    });
    for _ in 0..12 {
        view.update(cx, |view, cx| view.run_connectivity_attempt(cx));
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(15));
        cx.run_until_parked();
    }
    view.read_with(cx, |view, _| {
        assert!(view.connectivity.reconnecting.is_some(), "still trying");
    });

    let mut config = loom_server::RemoteServerConfig::local_ephemeral();
    config.bind_addr = address;
    let server = start(config);
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(15));
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert!(
            view.connectivity.reconnecting.is_none(),
            "reconnected on its own"
        );
        assert!(view.is_connected());
    });
    runtime.block_on(server.stop()).unwrap();
}

#[test]
fn jittered_reconnect_delay_stays_within_expected_bounds() {
    assert_eq!(
        crate::view::lifecycle::status::jittered_reconnect_delay_millis(0, 0),
        0
    );
    for (base, attempt) in [(500, 1), (1_000, 2), (4_000, 4), (15_000, 10)] {
        let jittered =
            crate::view::lifecycle::status::jittered_reconnect_delay_millis(base, attempt);
        let spread = (base * 15) / 100;
        let low = base.saturating_sub(spread).max(100);
        let high = base
            .saturating_add(spread)
            .min(crate::view::connectivity::RECONNECT_MAX_MILLIS);
        assert!(
            (low..=high).contains(&jittered),
            "jittered delay {jittered} for base {base} fell outside [{low}, {high}]"
        );
    }
}

#[gpui_kit::test]
fn in_place_reconnect_preserves_state_remaps_restarted_node_and_respects_silent_mode(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let fresh_connection = view.connection.clone();
        crate::connection::negotiate(&fresh_connection).unwrap();
        let workspace = crate::connection::create_workspace(&fresh_connection, "Default").unwrap();
        let session = crate::connection::create_session_in_workspace(
            &fresh_connection,
            workspace.id,
            "Active session",
        )
        .unwrap();
        let old_node_id = "worker-node-before-restart".to_owned();
        let new_node_id = "worker-node-after-restart".to_owned();

        // Populate live workspace state that must survive a reconnect untouched.
        view.workspace_id = workspace.id;
        view.workspaces = vec![workspace];
        view.active_session = session.clone();
        view.sessions = vec![session.clone()];
        view.default_backend_node_id = old_node_id.clone();
        view.node_backends
            .insert(old_node_id.clone(), view.backend.clone());
        view.session_node_ids
            .insert(session.id, old_node_id.clone());
        view.node_model_catalogs.insert(
            old_node_id.clone(),
            vec![ModelId::new("deterministic/demo")],
        );
        view.model_catalog_node_id = Some(old_node_id.clone());
        view.providers_node_id = Some(old_node_id.clone());
        if let Some(node) = view
            .workers
            .entries
            .iter_mut()
            .find(|node| node.id == ACTIVE_BACKEND_NODE_ENTRY_ID)
        {
            node.status.node_id = old_node_id.clone();
        }
        view.timeline
            .push(TimelineItem::User("keep this conversation".to_owned()));
        view.review.open = true;
        view.dialogs.covering_surface = Some(CoveringSurface::Settings(SettingsSection::Workers));
        let input = cx.new(|cx| TextareaState::new(window, cx));
        input.update(cx, |state, cx| {
            state.set_value("unsent draft text", window, cx)
        });
        view.composer_input = Some(input);

        // While a silent first reconnect attempt is in flight, redundant
        // transport failures do not flash the red error banner.
        view.connectivity.silent_reconnect_in_flight = true;
        view.record_backend_error("background poll", closed_connection());
        assert!(view.connectivity.reconnecting.is_none());
        assert!(view.status_banner.is_none());

        // Apply a silent in-place reconnect with a new process node_id.
        let empty_resources = loom_protocol::WorkerNodeResources {
            cpu_count: 4,
            cpu_usage_percent: None,
            memory_usage_percent: None,
            memory_total_bytes: None,
            memory_available_bytes: None,
            disk_total_bytes: None,
            disk_available_bytes: None,
        };
        let fresh_status = loom_protocol::WorkerNodeStatus {
            node_id: new_node_id.clone(),
            name: "tailscale-worker".to_owned(),
            online: true,
            capabilities: loom_core::CapabilitySet::default(),
            resources: empty_resources.clone(),
        };
        view.apply_reconnected_startup_transport(
            crate::view::lifecycle::status::ReconnectedStartupTransport {
                connection: fresh_connection,
                node_status: fresh_status,
                protocol_version: loom_protocol::CURRENT_PROTOCOL_VERSION,
                endpoint_url: Some("wss://worker.ts.net/ws".to_owned()),
                offers_sign_in: true,
                unsigned: false,
                remembered: None,
                silent: true,
            },
            cx,
        );

        assert!(!view.connectivity.silent_reconnect_in_flight);
        assert!(view.connectivity.reconnecting.is_none());
        assert!(
            view.status_banner.is_none(),
            "a silent recovery must not flash a banner"
        );
        assert_eq!(view.default_backend_node_id, new_node_id);
        assert_eq!(
            view.session_node_ids.get(&session.id).map(String::as_str),
            Some(new_node_id.as_str())
        );
        assert!(view.node_backends.contains_key(&new_node_id));
        assert!(!view.node_backends.contains_key(&old_node_id));
        assert!(view.node_model_catalogs.contains_key(&new_node_id));
        assert_eq!(
            view.model_catalog_node_id.as_deref(),
            Some(new_node_id.as_str())
        );
        assert_eq!(
            view.providers_node_id.as_deref(),
            Some(new_node_id.as_str())
        );
        assert!(
            matches!(
                view.timeline.as_slice(),
                [TimelineItem::User(text)] if text == "keep this conversation"
            ),
            "in-place reconnect must keep the timeline intact"
        );
        assert!(view.review.open);
        assert_eq!(
            view.dialogs.covering_surface,
            Some(CoveringSurface::Settings(SettingsSection::Workers))
        );
        assert_eq!(
            view.composer_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .as_deref(),
            Some("unsent draft text"),
            "in-place reconnect must keep the composer draft"
        );

        // A visible outage that later recovers in place shows the restored
        // confirmation banner and clears it after the auto-dismiss window.
        view.record_backend_error("session poll", closed_connection());
        assert!(view.connectivity.reconnecting.is_some());
        let second_connection = view.connection.clone();
        let second_status = loom_protocol::WorkerNodeStatus {
            node_id: new_node_id.clone(),
            name: "tailscale-worker".to_owned(),
            online: true,
            capabilities: loom_core::CapabilitySet::default(),
            resources: empty_resources,
        };
        view.apply_reconnected_startup_transport(
            crate::view::lifecycle::status::ReconnectedStartupTransport {
                connection: second_connection,
                node_status: second_status,
                protocol_version: loom_protocol::CURRENT_PROTOCOL_VERSION,
                endpoint_url: Some("wss://worker.ts.net/ws".to_owned()),
                offers_sign_in: true,
                unsigned: false,
                remembered: None,
                silent: false,
            },
            cx,
        );
        assert!(view.connectivity.reconnecting.is_none());
        assert_eq!(
            view.status_banner.as_ref().map(|note| note.text.as_str()),
            Some("Worker connection restored")
        );
        view
    });
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        let view = window
            .root::<LoomView>()
            .flatten()
            .expect("the view is mounted");
        let remaining_banner = view.read(cx).status_banner.clone();
        assert!(
            remaining_banner.is_none(),
            "the restored banner auto-dismisses after the quiet interval, got {remaining_banner:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn reconnect_attempt_timeout_keeps_automatic_retries_running(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        // A connect/negotiate timeout during reconnect must stay in the
        // reconnecting state instead of dropping into a non-retryable banner.
        view.record_reconnect_attempt_failure(LoomError::new(
            ErrorCode::DeadlineExceeded,
            "worker did not answer handshake within 15s",
            true,
        ));
        let reconnecting = view
            .connectivity
            .reconnecting
            .as_ref()
            .expect("a reconnect timeout keeps reconnecting active");
        assert_eq!(reconnecting.failure(), ConnectivityFailure::Unreachable);
        let banner = view
            .status_banner
            .as_ref()
            .expect("reconnecting banner is shown");
        assert!(banner.retryable);
        assert_eq!(banner.heading.as_deref(), Some("Worker is unreachable"));
        view
    });
}

#[gpui_kit::test]
fn status_messages_and_session_switches_do_not_cancel_reconnecting(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let first = view.active_session.clone();
        let mut second = first.clone();
        second.id = AgentSessionId::new();
        second.name = "Second session".to_owned();
        let node_id = view.default_backend_node_id.clone();
        view.session_node_ids.insert(second.id, node_id);
        view.sessions = vec![first, second.clone()];

        view.record_backend_error("session poll", closed_connection());
        assert!(view.connectivity.reconnecting.is_some());

        // Incidental status updates while offline must not clear `reconnecting`
        // or replace the reconnecting banner.
        view.record_status("Worker node primary is unavailable");
        assert!(view.connectivity.reconnecting.is_some());
        assert_eq!(
            view.status_banner
                .as_ref()
                .and_then(|banner| banner.heading.as_deref()),
            Some("Worker connection lost")
        );

        // Switching sessions while offline keeps the reconnecting state and banner.
        view.select_session(second, cx);
        assert!(view.connectivity.reconnecting.is_some());
        assert_eq!(
            view.status_banner
                .as_ref()
                .and_then(|banner| banner.heading.as_deref()),
            Some("Worker connection lost")
        );

        // Once the worker actually answers, reconnecting clears and the
        // restored banner is displayed.
        view.note_worker_answered(cx);
        assert!(view.connectivity.reconnecting.is_none());
        assert_eq!(
            view.status_banner
                .as_ref()
                .map(|banner| banner.text.as_str()),
            Some("Worker connection restored")
        );
        view
    });
}

#[gpui_kit::test]
fn non_connectivity_reconnect_failure_stops_retrying(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.record_backend_error("session poll", closed_connection());
        assert!(view.connectivity.reconnecting.is_some());

        view.record_reconnect_attempt_failure(LoomError::new(
            ErrorCode::AuthenticationRequired,
            "invalid access token",
            false,
        ));

        assert!(
            view.connectivity.reconnecting.is_none(),
            "a non-connectivity failure must stop the automatic retry loop"
        );
        assert!(!view.connectivity.attempt_in_flight);
        assert_eq!(
            view.status_banner
                .as_ref()
                .and_then(|note| note.heading.as_deref()),
            Some("Reconnect · authentication_required")
        );
        assert_eq!(
            view.status_banner.as_ref().map(|note| note.text.as_str()),
            Some("invalid access token")
        );
        view
    });
}

#[gpui_kit::test]
fn retry_generation_invalidates_stale_scheduled_timers(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.record_backend_error("session poll", closed_connection());
        let initial_gen = view.connectivity.retry_generation;
        view.schedule_connectivity_retry(cx);
        assert!(view.connectivity.attempt_in_flight);
        assert_eq!(
            view.connectivity.retry_generation,
            initial_gen.wrapping_add(1)
        );

        // Cancelling or answering bumps retry_generation so the sleeping timer
        // cannot re-arm or clear a newer attempt.
        view.note_worker_answered(cx);
        assert!(!view.connectivity.attempt_in_flight);
        assert_eq!(
            view.connectivity.retry_generation,
            initial_gen.wrapping_add(2)
        );
        view
    });
    cx.run_until_parked();
    handle
        .update(cx, |view, _, _| {
            assert!(view.connectivity.reconnecting.is_none());
            assert!(!view.connectivity.attempt_in_flight);
        })
        .expect("window");
}
