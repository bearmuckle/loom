use super::*;
use crate::view::pairing::{
    PhonePairing, PhonePairingOutcome, pairable_worker_url, pairing_outcome, phone_link, qr_runs,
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
fn the_phone_link_carries_the_worker_and_token_encoded() {
    assert_eq!(
        phone_link("wss://host.ts.net/ws", "loom-abc"),
        "https://loom-ai.org/client/?remote=wss%3A%2F%2Fhost.ts.net%2Fws&token=loom-abc"
    );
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
fn pairing_needs_a_reachable_worker_and_a_token() {
    let code = pairing_outcome(Some("wss://host.ts.net/ws"), Some(" loom-abc ".to_owned()));
    let PhonePairingOutcome::Code { link, .. } = code else {
        panic!("expected a code");
    };
    assert!(link.ends_with("token=loom-abc"));
    for outcome in [
        pairing_outcome(Some("ws://127.0.0.1:8765/ws"), Some("loom-abc".to_owned())),
        pairing_outcome(None, Some("loom-abc".to_owned())),
        pairing_outcome(Some("wss://host.ts.net/ws"), None),
        pairing_outcome(Some("wss://host.ts.net/ws"), Some("  ".to_owned())),
    ] {
        assert!(matches!(outcome, PhonePairingOutcome::Unavailable(_)));
    }
}

#[gpui_kit::test]
fn the_pairing_dialog_opens_closes_and_explains_an_unreachable_worker(cx: &mut TestAppContext) {
    let view = cx.new(|cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.worker_nodes = vec![connection_placeholder(
            7,
            "ws://127.0.0.1:8765/ws".to_owned(),
            WorkerConnectionState::Connected,
            None,
        )];
        view
    });
    let id = view.read_with(cx, |view, _| view.worker_nodes[0].id);
    view.update(cx, |view, cx| view.open_phone_pairing(id, cx));
    assert!(view.read_with(cx, |view, _| matches!(
        view.phone_pairing.as_ref().map(|dialog| &dialog.outcome),
        Some(PhonePairingOutcome::Unavailable(_))
    )));
    view.update(cx, |view, cx| view.copy_phone_pairing_link(cx));
    view.update(cx, |view, cx| view.close_phone_pairing(cx));
    assert!(view.read_with(cx, |view, _| view.phone_pairing.is_none()));
}

#[gpui_kit::test]
fn the_pairing_dialog_draws_the_code_and_closes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let rendered = std::rc::Rc::new(std::cell::RefCell::new(None));
    let rendered_for_window = rendered.clone();
    let handle = cx.open_window(size(px(900.), px(700.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.phone_pairing = Some(PhonePairing {
                worker_name: "lenovo".to_owned(),
                outcome: pairing_outcome(Some("wss://host.ts.net/ws"), Some("loom-abc".to_owned())),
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
    assert!(view.read_with(cx, |view, _| view.phone_pairing.is_none()));
}

#[gpui_kit::test]
fn the_pairing_dialog_shows_why_a_worker_cannot_be_paired(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(900.), px(700.)), move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.phone_pairing = Some(PhonePairing {
                worker_name: "local".to_owned(),
                outcome: pairing_outcome(Some("ws://127.0.0.1:8765/ws"), None),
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
