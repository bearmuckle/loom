//! Accessibility, scrolling, and form-behavior tests for Settings (#450) and
//! adding remote workers in first-run setup and Settings -> Workers (#455).

use super::*;
use gpui_kit::test::{TestQueryExt, TestWindowExt};
use gpui_kit::{Role, TestAppContext, px, size};

fn sample_worker(id: u64, name: &str, url: &str) -> WorkerNodeEntry {
    WorkerNodeEntry {
        id,
        status: WorkerNodeStatus {
            node_id: format!("node-{id}"),
            name: name.to_owned(),
            online: true,
            capabilities: CapabilitySet::default(),
            resources: WorkerNodeResources {
                cpu_count: 4,
                cpu_usage_percent: Some(12),
                memory_usage_percent: Some(34),
                memory_total_bytes: Some(16 << 30),
                memory_available_bytes: Some(10 << 30),
                disk_total_bytes: Some(256 << 30),
                disk_available_bytes: Some(120 << 30),
            },
        },
        is_local: id == 0,
        remote_startup: false,
        url: (id != 0).then(|| url.to_owned()),
        connection: None,
        connection_state: WorkerConnectionState::Connected,
        connection_detail: None,
        severe_load_streak: 0,
    }
}

#[gpui_kit::test]
fn settings_overlay_exposes_dialog_semantics_and_lists_its_pages_at_1280x800(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Dialog root, heading, close button, and section navigation all appear
        // with proper AccessKit roles and labels.
        let dialog = window.find("settings-dialog");
        assert_eq!(dialog.role(), Some(Role::Dialog));
        assert_eq!(dialog.label(), Some("Settings"));

        let title = window
            .within("settings-dialog")
            .find("settings-dialog-title");
        assert_eq!(title.role(), Some(Role::Heading));
        assert_eq!(title.label(), Some("Settings"));

        let close = window.within("settings-dialog").find("close-settings");
        assert_eq!(close.role(), Some(Role::Button));
        assert_eq!(close.label(), Some("Close settings"));

        // The page list names every section.
        for (_, label) in SETTINGS_SECTIONS {
            assert!(
                window
                    .within("settings-dialog")
                    .try_find_by_label(label)
                    .is_some(),
                "the settings page list must name {label}"
            );
        }
    })
    .unwrap();

    // Selecting a page in the list shows its section, and the rows of a page
    // sit inside the settings content.
    let view = cx
        .update_window(handle.into(), |_, window, _| {
            window.root::<LoomView>().unwrap().unwrap()
        })
        .unwrap();
    let transcript = settings_page_index(SettingsSection::Transcript);
    cx.update(|cx| select_settings_page(&view, transcript, cx));
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            view.read(cx).settings_section(),
            Some(SettingsSection::Transcript)
        );
        let content_bounds = window
            .within("settings-dialog")
            .find("settings-content")
            .bounds();
        let choice = window
            .within("settings-dialog")
            .find(("output-detail", 0usize));
        assert!(choice.visible());
        assert!(
            choice.bounds().bottom() <= content_bounds.bottom(),
            "a settings row must sit inside the settings content: {:?} vs {:?}",
            choice.bounds(),
            content_bounds
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn settings_workers_uses_separate_masked_token_and_exposes_inline_validation_errors(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Separate URL and masked token fields, both named in the a11y tree.
        let url_field = window.within("settings-dialog").find_by_label("Worker URL");
        assert!(url_field.visible());
        let token_field = window
            .within("settings-dialog")
            .find_by_label("Access token (optional)");
        assert!(token_field.visible());
        assert_eq!(token_field.role(), Some(Role::PasswordInput));

        let view = window.root::<LoomView>().unwrap().unwrap();
        let url_state = view
            .read(cx)
            .node_input_state
            .clone()
            .expect("URL input initialized");
        let token_state = view
            .read(cx)
            .node_token_input_state
            .clone()
            .expect("token input initialized");
        assert!(
            token_state.read(cx).presentation().is_masked(),
            "Settings -> Workers token field must mask input"
        );
        // Entering a secret token must never expose its value in the a11y tree.
        token_state.update(cx, |state, cx| {
            state.set_value("dummy-secret-token", window, cx);
        });
        window.render_frame(cx);
        let token_field = window
            .within("settings-dialog")
            .find_by_label("Access token (optional)");
        assert_eq!(token_field.role(), Some(Role::PasswordInput));
        assert_eq!(
            token_field.value(),
            None,
            "masked token input must not expose its value to accessibility"
        );

        // Empty Connect shows an inline error exposed as Role::Alert.
        window
            .within("settings-dialog")
            .click("connect-worker-node", cx);
        window.render_frame(cx);
        let error = window
            .within("settings-dialog")
            .find("worker-connect-error");
        assert!(error.visible());
        assert_eq!(error.role(), Some(Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.contains("Enter the worker URL"))
        );

        // Credentials embedded in URL are rejected inline without adding a row.
        url_state.update(cx, |state, cx| {
            state.set_value("ws://user:dummy@127.0.0.1:9999/ws", window, cx);
        });
        window
            .within("settings-dialog")
            .click("connect-worker-node", cx);
        window.render_frame(cx);
        assert!(view.read(cx).workers.entries.is_empty());
        let error = window
            .within("settings-dialog")
            .find("worker-connect-error");
        assert_eq!(error.role(), Some(Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.contains("Do not include credentials"))
        );

        // Invalid non-URL text is also rejected inline as Role::Alert.
        url_state.update(cx, |state, cx| {
            state.set_value("not-a-url", window, cx);
        });
        window
            .within("settings-dialog")
            .click("connect-worker-node", cx);
        window.render_frame(cx);
        assert!(view.read(cx).workers.entries.is_empty());
        let error = window
            .within("settings-dialog")
            .find("worker-connect-error");
        assert_eq!(error.role(), Some(Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.contains("Invalid worker URL"))
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn failed_worker_connect_stays_on_screen_with_remove_control_at_1280x800(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        // Seed enough existing workers to overflow the 1280x800 Settings body.
        for id in 0..7u64 {
            view.workers.entries.push(sample_worker(
                id,
                &format!("worker-{id}"),
                &format!("ws://127.0.0.1:{}/ws", 8765 + id),
            ));
        }
        view.workers.next_id = 7;
        view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let view = window.root::<LoomView>().unwrap().unwrap();
        let url_state = view
            .read(cx)
            .node_input_state
            .clone()
            .expect("URL input initialized");
        let token_state = view
            .read(cx)
            .node_token_input_state
            .clone()
            .expect("token input initialized");
        url_state.update(cx, |state, cx| {
            state.set_value("ws://127.0.0.1:9999/ws", window, cx);
        });
        token_state.update(cx, |state, cx| {
            state.set_value("dummy-token-not-real", window, cx);
        });
        view.update(cx, |view, cx| {
            let id = view
                .begin_worker_node_connection("ws://127.0.0.1:9999/ws")
                .expect("new worker row created");
            let error = LoomError::new(ErrorCode::Internal, "connection refused", true);
            view.fail_worker_node_connection(
                id,
                "ws://127.0.0.1:9999/ws",
                WorkerConnectionStage::Transport,
                &error,
                Some("dummy-token-not-real"),
                false,
            );
            view.reveal_worker_connect_form(cx);
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let content_bounds = window
            .within("settings-dialog")
            .find("settings-content")
            .bounds();
        let row = window.within("settings-dialog").find("worker-node-row-7");
        let detail = window
            .within("settings-dialog")
            .find("worker-node-detail-7");
        let remove = window
            .within("settings-dialog")
            .find("remove-worker-node-7");

        assert!(row.visible());
        assert!(detail.visible());
        assert!(remove.visible());
        assert_eq!(detail.role(), Some(Role::Alert));
        assert!(
            detail
                .label()
                .is_some_and(|label| label.contains("refused the connection"))
        );
        assert!(
            row.bounds().top() >= content_bounds.top()
                && row.bounds().bottom() <= content_bounds.bottom(),
            "the failed worker row must stay fully inside the 1280x800 Settings viewport: {:?} vs {:?}",
            row.bounds(),
            content_bounds
        );
        assert!(
            remove.bounds().bottom() <= content_bounds.bottom(),
            "the failed row's Remove control must stay reachable at 1280x800: {:?} vs {:?}",
            remove.bounds(),
            content_bounds
        );

        // Removing the failed row works directly without resizing the window.
        window
            .within("settings-dialog")
            .click("remove-worker-node-7", cx);
        window.render_frame(cx);
        assert!(
            view.read(cx)
                .workers.entries
                .iter()
                .all(|node| node.id != 7)
        );
    })
    .unwrap();
}

#[cfg(not(target_family = "wasm"))]
struct FirstRunSetupHost {
    view: Entity<LoomView>,
}

#[cfg(not(target_family = "wasm"))]
impl Render for FirstRunSetupHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.view
            .update(cx, |view, cx| view.render_worker_setup(window, cx))
    }
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn first_run_setup_prioritizes_connect_and_exposes_copy_and_errors_to_accessibility(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let mut created = None;
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let options = UiOptions {
            project: None,
            task: "setup".to_owned(),
            model: ModelId::new("deterministic/demo"),
            remote: None,
            token: None,
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        let view = cx.new(|cx| LoomView::new_setup(&options, None, None, cx.focus_handle()));
        created = Some(view.clone());
        FirstRunSetupHost { view }
    });
    let view = created.expect("setup view created");

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Heading, description, and fields are exposed in the a11y tree.
        let card = window.find("worker-setup-card");
        assert_eq!(card.role(), Some(Role::Region));
        assert_eq!(window.find("worker-setup-heading").role(), Some(Role::Heading));
        assert_eq!(
            window.find("worker-setup-description").role(),
            Some(Role::Label)
        );
        let url_field = window.find_by_label("Worker URL");
        let token_field = window.find_by_label("Access token (optional)");
        assert!(url_field.visible());
        assert_eq!(token_field.role(), Some(Role::PasswordInput));

        // Connect comes above the secondary local-service install control.
        let connect_bounds = window.find("worker-setup-connect").bounds();
        let install_bounds = window.find("worker-setup-install").bounds();
        assert!(
            connect_bounds.bottom() < install_bounds.top(),
            "Connect must appear above the secondary Install action: connect={connect_bounds:?}, install={install_bounds:?}"
        );

        // Empty Connect exposes the validation error as Role::Alert.
        window.click("worker-setup-connect", cx);
        window.render_frame(cx);
        let error = window.find("worker-setup-error");
        assert!(error.visible());
        assert_eq!(error.role(), Some(Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.contains("Enter the worker URL"))
        );

        // Credentials in URL are rejected and exposed as Role::Alert.
        let url_input = view
            .read(cx)
            .setup
            .as_ref()
            .and_then(|setup| setup.url_input.clone())
            .expect("setup URL input");
        url_input.update(cx, |state, cx| {
            state.set_value("ws://user:dummy@127.0.0.1:9999/ws", window, cx);
        });
        window.click("worker-setup-connect", cx);
        window.render_frame(cx);
        let error = window.find("worker-setup-error");
        assert_eq!(error.role(), Some(Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.contains("Do not include credentials"))
        );

        // Invalid non-URL text is rejected and exposed as Role::Alert.
        url_input.update(cx, |state, cx| {
            state.set_value("not-a-url", window, cx);
        });
        window.click("worker-setup-connect", cx);
        window.render_frame(cx);
        let error = window.find("worker-setup-error");
        assert_eq!(error.role(), Some(Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.contains("Invalid worker URL"))
        );
    })
    .unwrap();
}

struct DisconnectedStartupHost {
    view: Entity<LoomView>,
}

impl Render for DisconnectedStartupHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.view
            .update(cx, |view, cx| view.render_startup_screen(window, cx))
    }
}

#[gpui_kit::test]
fn disconnected_startup_open_settings_opens_workers_section(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut created = None;
    let handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let view = cx.new(|cx| LoomView::new_for_test(cx.focus_handle()));
        created = Some(view.clone());
        DisconnectedStartupHost { view }
    });
    let view = created.expect("view created");

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("workspace-status-primary", cx);
        window.render_frame(cx);
        assert_eq!(
            view.read(cx).settings_section(),
            Some(SettingsSection::Workers)
        );
        assert!(
            window
                .within("settings-dialog")
                .find("settings-content")
                .visible()
        );
    })
    .unwrap();
}

/// A worker that is offline or failed can always be removed, also on a phone:
/// its Remove button stays inside the Settings pane and clickable however long
/// the status text is, and whatever else the row offers.
#[gpui_kit::test]
fn an_offline_worker_can_be_removed_on_a_phone(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let long_address = format!(
        "wss://a-very-long-machine-name.tail1234.ts.net/ws?{}",
        "x".repeat(120)
    );
    let cases = [
        (390., WorkerConnectionState::Disconnected, "short"),
        (390., WorkerConnectionState::Failed, "words"),
        (320., WorkerConnectionState::Failed, "words"),
        (390., WorkerConnectionState::Failed, "unbroken"),
        (320., WorkerConnectionState::Failed, "unbroken"),
        // Reached once, since gone: the row also offers Providers.
        (390., WorkerConnectionState::Connected, "unbroken"),
        (320., WorkerConnectionState::Connected, "words"),
    ];
    for (width, state, text) in cases {
        let long_address = long_address.clone();
        let handle = cx.open_window(size(px(width), px(800.)), move |_, cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            let mut worker = sample_worker(7, "dev-box", "wss://dev-box.tail1234.ts.net/ws");
            worker.status.online = false;
            worker.connection_state = state;
            worker.connection_detail = Some(match text {
                "short" => "Could not connect.".to_owned(),
                "words" => "Could not reach the worker: it did not answer within the deadline; \
                            check that the machine is on and that Tailscale is running"
                    .to_owned(),
                _ => format!("Could not reach {long_address}"),
            });
            let node_id = worker.status.node_id.clone();
            view.workers.entries.push(worker);
            if state == WorkerConnectionState::Connected {
                let backend = crate::backend_host::BackendWorker::deferred_for_test().0;
                view.node_backends.insert(node_id, backend);
            }
            view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
            view
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            let view = window.root::<LoomView>().unwrap().unwrap();
            let content = window
                .within("settings-dialog")
                .find("settings-content")
                .bounds();
            let remove = window
                .within("settings-dialog")
                .find("remove-worker-node-7")
                .bounds();
            assert!(
                remove.left() >= content.left() && remove.right() <= content.right(),
                "{width}px {state:?} {text}: Remove is outside the pane horizontally: \
                 {remove:?} vs {content:?}"
            );
            // It may need a scroll, which the pane offers, but not an
            // impossible one.
            view.update(cx, |view, cx| view.reveal_worker_connect_form(cx));
            window.render_frame(cx);
            window.render_frame(cx);
            let remove = window
                .within("settings-dialog")
                .find("remove-worker-node-7")
                .bounds();
            assert!(
                remove.top() >= content.top() && remove.bottom() <= content.bottom(),
                "{width}px {state:?} {text}: Remove cannot be scrolled into view: \
                 {remove:?} vs {content:?}"
            );
            window
                .within("settings-dialog")
                .click("remove-worker-node-7", cx);
            window.render_frame(cx);
            assert!(
                view.read(cx)
                    .workers
                    .entries
                    .iter()
                    .all(|node| node.id != 7),
                "{width}px {state:?} {text}: clicking Remove did not remove the worker"
            );
        })
        .unwrap();
    }
}

/// A browser page can remove the worker it started with, which is not offered
/// anywhere else; without that, a page whose worker is gone cannot forget it.
#[gpui_kit::test]
fn a_browser_page_can_remove_its_starting_worker(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for (browser, offered) in [(true, true), (false, false)] {
        let handle = cx.open_window(size(px(390.), px(800.)), move |_, cx| {
            let mut view = LoomView::new_for_test(cx.focus_handle());
            view.browser_client = browser;
            let mut home = sample_worker(0, "home", "wss://home.example/ws");
            home.status.online = false;
            home.connection_state = WorkerConnectionState::Connected;
            view.workers.entries = vec![home];
            view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
            view
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            assert_eq!(
                window
                    .within("settings-dialog")
                    .try_find("remove-worker-node-0")
                    .is_some(),
                offered,
                "browser={browser}"
            );
            if offered {
                let view = window.root::<LoomView>().unwrap().unwrap();
                window
                    .within("settings-dialog")
                    .click("remove-worker-node-0", cx);
                window.render_frame(cx);
                assert!(view.read(cx).workers.entries.is_empty());
            }
        })
        .unwrap();
    }
}

/// The desktop client can forget the worker it was set up with, and shows its
/// setup screen next.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn the_desktop_client_can_remove_the_worker_it_was_set_up_with(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    crate::worker_setup::save_initial_worker(&crate::worker_setup::InitialWorker {
        url: "wss://home.example/ws".to_owned(),
        local: false,
    });
    let handle = cx.open_window(size(px(390.), px(800.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        let options = UiOptions {
            project: None,
            task: String::new(),
            model: ModelId::new("default"),
            remote: None,
            token: None,
            session: None,
            reset_state: false,
            server_binary: None,
            ca: None,
            allow_insecure_remote: false,
        };
        view.startup = Some(crate::worker_setup::StartupConnection {
            url: "wss://home.example/ws".to_owned(),
            token: "t".to_owned(),
            local: false,
            options,
        });
        let mut home = sample_worker(0, "home", "wss://home.example/ws");
        home.status.online = false;
        view.workers.entries = vec![home];
        view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let view = window.root::<LoomView>().unwrap().unwrap();
        window
            .within("settings-dialog")
            .click("remove-worker-node-0", cx);
        assert!(
            view.read(cx).setup.is_some(),
            "the setup screen is shown next"
        );
        assert!(crate::worker_setup::load_initial_worker().is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn phone_settings_uses_single_column_layout_and_finger_sized_close_button(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(390.), px(844.)), |_, cx| {
        let mut view = LoomView::new_for_test(cx.focus_handle());
        view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
        view
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.viewport_size();
        let sections = window
            .within("settings-dialog")
            .find("settings-phone-sections")
            .bounds();
        let page = window
            .within("settings-dialog")
            .find("settings-phone-page")
            .bounds();
        // Single-column layout gives the Settings page the full phone width
        // instead of losing 148px to a permanent sidebar rail.
        assert_eq!(page.size.width, viewport.width);
        assert!(sections.bottom() <= page.top() + px(1.));

        let close = window
            .within("settings-dialog")
            .find("close-settings")
            .bounds();
        assert_eq!(close.size.width, px(44.));
        assert_eq!(close.size.height, px(44.));

        // Tapping a section button switches pages directly.
        window
            .within("settings-dialog")
            .click(("settings-phone-section", 3usize), cx);
        window.render_frame(cx);
        let view = window.root::<LoomView>().unwrap().unwrap();
        assert_eq!(
            view.read(cx).settings_section(),
            Some(SettingsSection::Workers)
        );
    })
    .unwrap();
}
