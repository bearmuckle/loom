use super::*;
use crate::view::pairing::{
    PhonePairing, PhonePairingOutcome, fleet_pairing_link, fleet_pairing_outcome,
    pairable_worker_url, qr_runs,
};
use gpui_kit::component::Root;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext, TestAppContext, px, size};

#[test]
fn only_a_worker_a_phone_can_reach_is_pairable() {
    assert!(pairable_worker_url("wss://host.ts.net/ws"));
    assert!(pairable_worker_url("ws://192.168.1.4:8765/ws"));
    assert!(pairable_worker_url("wss://[fd7a::1]/ws"));
    assert!(!pairable_worker_url("ws://127.0.0.1:8765/ws"));
    assert!(!pairable_worker_url("ws://localhost:8765/ws"));
    assert!(!pairable_worker_url("ws://[::1]:8765/ws"));
    assert!(!pairable_worker_url("ws://0.0.0.0:8765/ws"));
    assert!(!pairable_worker_url("ssh://me@host"));
    assert!(!pairable_worker_url("wss:///ws"));
}

#[test]
fn the_fleet_pairing_link_uses_url_fragment_and_never_query_token() {
    let link = fleet_pairing_link(
        &[
            "wss://alpha.ts.net/ws".to_owned(),
            "wss://beta.ts.net/ws".to_owned(),
        ],
        "loom_pair_abc",
    );
    assert!(link.starts_with("https://loom-ai.org/client/#join="));
    assert!(!link.contains("?token="));
    assert!(link.contains("enroll=loom_pair_abc"));
    let parsed = loom_core::FleetPairingLink::parse(&link).expect("valid fleet pairing link");
    assert_eq!(parsed.seed_urls.len(), 2);
    assert_eq!(parsed.enroll_code, "loom_pair_abc");
}

#[test]
fn a_qr_code_is_a_square_of_dark_runs() {
    let (size, rows) = qr_runs("https://loom-ai.org/client/").unwrap();
    assert!(size >= 21);
    assert_eq!(rows.len(), size);
    assert!(
        rows.iter()
            .flatten()
            .all(|(start, length)| start + length <= size)
    );
    // The finder pattern fills the top-left corner of the first row.
    assert_eq!(rows[0][0], (0, 7));
    assert!(qr_runs(&"x".repeat(8000)).is_none());
}

#[test]
fn pairing_needs_a_reachable_worker_and_a_code() {
    let code = fleet_pairing_outcome(&["wss://host.ts.net/ws".to_owned()], "loom_pair_abc");
    let PhonePairingOutcome::Code { link, .. } = code else {
        panic!("expected a code");
    };
    assert!(link.contains("#join="));
    assert!(link.contains("enroll=loom_pair_abc"));
    assert!(!link.contains("?token="));
    for outcome in [
        fleet_pairing_outcome(&["ws://127.0.0.1:8765/ws".to_owned()], "loom_pair_abc"),
        fleet_pairing_outcome(&[], "loom_pair_abc"),
        fleet_pairing_outcome(&["wss://host.ts.net/ws".to_owned()], "  "),
    ] {
        assert!(matches!(outcome, PhonePairingOutcome::Unavailable(_)));
    }
}

#[gpui_kit::test]
fn the_pairing_dialog_opens_closes_and_explains_an_unreachable_worker(cx: &mut TestAppContext) {
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.workers.entries = vec![connection_placeholder(
            7,
            "ws://127.0.0.1:8765/ws".to_owned(),
            WorkerConnectionState::Connected,
            None,
        )];
        view
    });
    let id = view.read_with(cx, |view, _| view.workers.entries[0].id);
    view.update(cx, |view, cx| view.open_phone_pairing(id, cx));
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| matches!(
        view.dialogs.phone_pairing.as_ref().map(|dialog| &dialog.outcome),
        Some(PhonePairingOutcome::Unavailable(_))
    )));
    view.update(cx, |view, cx| view.copy_phone_pairing_link(cx));
    view.update(cx, |view, cx| view.close_phone_pairing(cx));
    assert!(view.read_with(cx, |view, _| view.dialogs.phone_pairing.is_none()));
}

#[gpui_kit::test]
fn the_pairing_dialog_draws_the_code_and_closes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let rendered = std::rc::Rc::new(std::cell::RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(900.), px(700.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.dialogs.phone_pairing = Some(PhonePairing {
                worker_name: "Fleet".to_owned(),
                outcome: fleet_pairing_outcome(
                    &["wss://host.ts.net/ws".to_owned()],
                    "loom_pair_abc",
                ),
            });
            view
        });
        *rendered_for_window.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = rendered
        .borrow_mut()
        .take()
        .expect("the window built the view");
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("phone-pairing-code").visible());
        assert!(window.try_find("phone-pairing-unavailable").is_none());
        window.click("phone-pairing-copy", cx);
        window.click("phone-pairing-close", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.dialogs.phone_pairing.is_none()));
}

#[gpui_kit::test]
fn the_pairing_dialog_shows_why_a_worker_cannot_be_paired(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(900.), px(700.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.dialogs.phone_pairing = Some(PhonePairing {
                worker_name: "Fleet".to_owned(),
                outcome: fleet_pairing_outcome(
                    &["ws://127.0.0.1:8765/ws".to_owned()],
                    "loom_pair_abc",
                ),
            });
            view
        });
        Root::new(view, window, cx)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("phone-pairing-unavailable").visible());
        assert!(window.try_find("phone-pairing-code").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn apply_fleet_state_tracks_active_workers_retired_workers_and_devices(cx: &mut TestAppContext) {
    use loom_core::{
        DeviceId, DeviceRecord, DeviceRole, FLEET_STATE_SCHEMA_VERSION, FleetDefaults, FleetId,
        FleetState, SignedEntry, Timestamp, WorkerConfigOverrides, WorkerEndpoint, WorkerId,
        WorkerRecord,
    };
    use std::collections::BTreeMap;

    let view = cx.new(|cx| LoomView::new_for_test(cx.focus_handle()));
    let fleet_id = FleetId::from_sha256_bytes([7u8; 32]);
    let local_id = WorkerId::new();
    let peer_id = WorkerId::new();
    let now = Timestamp::now();
    let make_worker =
        |id: WorkerId, name: &str, url: &str, retired: Option<Timestamp>| SignedEntry {
            value: WorkerRecord {
                worker_id: id,
                name: name.to_owned(),
                endpoints: vec![WorkerEndpoint {
                    url: url.to_owned(),
                    loopback_host: None,
                }],
                signing_pubkey: [1u8; 32],
                encryption_pubkey: [2u8; 32],
                overrides: WorkerConfigOverrides::default(),
                joined_at: now,
                retired_at: retired,
            },
            clock: 1,
            author_worker_id: local_id,
            signature: vec![0u8; 64],
        };
    let device_id = DeviceId::new();
    let state = FleetState {
        fleet_id,
        schema_version: FLEET_STATE_SCHEMA_VERSION,
        state_clock: 2,
        fleet_signing_pubkey: [7u8; 32],
        defaults: SignedEntry {
            value: FleetDefaults::default(),
            clock: 1,
            author_worker_id: local_id,
            signature: vec![0u8; 64],
        },
        workers: BTreeMap::from([
            (
                local_id,
                make_worker(local_id, "home", "wss://home.ts.net/ws", None),
            ),
            (
                peer_id,
                make_worker(peer_id, "gpu-box", "wss://gpu-box.ts.net/ws", None),
            ),
        ]),
        devices: BTreeMap::from([(
            device_id,
            SignedEntry {
                value: DeviceRecord {
                    device_id,
                    name: "Phone".to_owned(),
                    token_sha256: [9u8; 32],
                    role: DeviceRole::Operator,
                    created_at: now,
                    last_seen: None,
                    revoked_at: None,
                },
                clock: 2,
                author_worker_id: local_id,
                signature: vec![0u8; 64],
            },
        )]),
        vault: BTreeMap::new(),
    };

    view.update(cx, |view, cx| {
        view.apply_fleet_state(state.clone(), Vec::new(), local_id, cx);
    });
    assert!(view.read_with(cx, |view, _| {
        view.workers
            .entries
            .iter()
            .any(|node| node.url.as_deref() == Some("wss://gpu-box.ts.net/ws"))
            && view.fleet.devices.len() == 1
            && view.fleet.devices[0].name == "Phone"
    }));

    // Retiring the peer removes its row from `worker_nodes`.
    let mut retired_state = state;
    retired_state.workers.insert(
        peer_id,
        make_worker(peer_id, "gpu-box", "wss://gpu-box.ts.net/ws", Some(now)),
    );
    view.update(cx, |view, cx| {
        view.apply_fleet_state(retired_state, Vec::new(), local_id, cx);
    });
    assert!(view.read_with(cx, |view, _| {
        view.workers
            .entries
            .iter()
            .all(|node| node.url.as_deref() != Some("wss://gpu-box.ts.net/ws"))
    }));
}
