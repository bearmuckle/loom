//! Visual regression tests that rasterize the Loom view through GPUI's
//! cross-platform headless renderer.
//!
//! The state, focus and layout suites drive `TestAppContext`, which mocks
//! rendering and therefore cannot notice a control that paints invisibly or an
//! icon whose asset is missing. These tests render real off-screen frames and
//! inspect the captured pixels, following `gpui-kit`'s own `rendering` target.
//!
//! On Linux the renderer is backed by wgpu, so a Vulkan or GL adapter must be
//! available. CI installs Mesa's lavapipe software driver for this. Platforms
//! without a `PlatformHeadlessRenderer` (Windows, wasm) skip the module
//! entirely.
#![cfg(target_os = "linux")]

use super::*;
use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

use crate::state::{AssistantTurn, TimelineItem};
use gpui_kit::platform::{current_headless_renderer, current_platform};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AssetSource, Bounds, HeadlessAppContext, PlatformTextSystem, SharedString, Size, WindowBounds,
    WindowOptions, px, size,
};

fn view_size() -> Size<Pixels> {
    size(px(1280.), px(800.))
}

/// One real text system for the whole test binary. Building a platform just to
/// take its text system leaks the platform's worker and timer threads on
/// Linux, which `gpui` itself avoids the same way for benchmarks.
fn text_system() -> Arc<dyn PlatformTextSystem> {
    static TEXT_SYSTEM: OnceLock<Arc<dyn PlatformTextSystem>> = OnceLock::new();
    TEXT_SYSTEM
        .get_or_init(|| current_platform(true).text_system())
        .clone()
}

/// All icons replaced with valid but empty SVGs, so the harness can prove it
/// notices a missing icon asset. Everything else delegates to the real bundle.
struct BlankIcons;

impl AssetSource for BlankIcons {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if path.ends_with(".svg") {
            Ok(Some(Cow::Borrowed(
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"/>"#,
            )))
        } else {
            gpui_kit::assets::Assets.load(path)
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// A captured frame as raw RGBA bytes.
struct Frame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Frame {
    /// The number of distinct RGBA colors; a flat fill yields one.
    fn distinct_colors(&self) -> usize {
        self.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| u32::from_be_bytes(*pixel))
            .collect::<HashSet<_>>()
            .len()
    }

    /// A cheap digest for comparisons, so a failure does not print the whole
    /// frame to the test log.
    fn fingerprint(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.width.hash(&mut hasher);
        self.height.hash(&mut hasher);
        self.rgba.hash(&mut hasher);
        hasher.finish()
    }

    /// The horizontal span of the light pixels that differ from `base`, used
    /// to measure how wide a message's text is laid out against the same view
    /// without it. Dark dividers and fills do not count.
    fn changed_text_span_from(&self, base: &Frame) -> u32 {
        let (mut left, mut right) = (u32::MAX, 0);
        for y in 0..self.height {
            for x in 0..self.width {
                let offset = ((y * self.width + x) * 4) as usize;
                let pixel = &self.rgba[offset..offset + 3];
                let light = pixel.iter().map(|channel| u32::from(*channel)).sum::<u32>() > 300;
                if light && pixel != &base.rgba[offset..offset + 3] {
                    left = left.min(x);
                    right = right.max(x);
                }
            }
        }
        right.saturating_sub(left)
    }

    /// GPUI renders at the platform scale factor, so only the aspect ratio of
    /// the logical window is fixed.
    fn has_aspect_ratio(&self, logical_width: u32, logical_height: u32) -> bool {
        self.width * logical_height == self.height * logical_width
    }
}

/// The output of a task the headless executor has already run to completion.
fn resolved<T>(task: impl std::future::Future<Output = T>) -> T {
    let mut task = std::pin::pin!(task);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match task.as_mut().poll(&mut context) {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the window request did not complete"),
    }
}

/// Opens the Loom view in a headless window, renders one frame and returns its
/// pixels. `configure` mutates the view before the first frame, matching the
/// `render_scenario` helper the interaction suites use.
fn capture_with(
    window_size: Size<Pixels>,
    assets: Arc<dyn AssetSource>,
    configure: impl FnOnce(&mut LoomView),
) -> Frame {
    let mut cx =
        HeadlessAppContext::with_platform(text_system(), assets, current_headless_renderer);
    cx.update(gpui_kit::init);

    let opening = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: window_size,
                })),
                focus: false,
                show: false,
                ..Default::default()
            },
            cx,
            |_window, cx| cx.new(|cx| LoomView::new_for_test(cx.focus_handle())),
        )
    });
    cx.run_until_parked();
    let (handle, view) = resolved(opening).expect("open headless window");
    // Configured before the first frame, which is drawn below.
    cx.update(|cx| {
        view.update(cx, |view, _| configure(view));
    });

    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("render frame");

    let image = cx
        .capture_screenshot(handle)
        .expect("GPUI headless renderer must be available");
    Frame {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    }
}

fn capture(configure: impl FnOnce(&mut LoomView)) -> Frame {
    capture_with(view_size(), Arc::new(gpui_kit::assets::Assets), configure)
}

#[test]
fn headless_renderer_captures_the_empty_view() {
    let frame = capture(|_| {});
    assert!(
        frame.width > 0 && frame.height > 0,
        "the captured frame must not be empty"
    );
    assert!(
        frame.has_aspect_ratio(1280, 800),
        "the captured frame should keep the 1280x800 window aspect ratio"
    );
    assert!(
        frame.distinct_colors() > 8,
        "the empty view should paint chrome and text, not a flat fill"
    );
}

#[test]
fn headless_rendering_is_deterministic_across_contexts() {
    let first = capture(|_| {});
    let second = capture(|_| {});
    assert_eq!(
        first.fingerprint(),
        second.fingerprint(),
        "identical views must render identical frames"
    );
}

#[test]
fn headless_renderer_detects_a_visual_state_change() {
    let baseline = capture(|_| {});
    let settings =
        capture(|view| view.show_surface(CoveringSurface::Settings(SettingsSection::Agents)));
    assert_ne!(
        baseline.fingerprint(),
        settings.fingerprint(),
        "opening settings should change the rendered frame"
    );
}

#[test]
fn every_settings_section_paints_over_the_empty_view() {
    let empty = capture(|_| {});
    for section in [
        SettingsSection::Agents,
        SettingsSection::Providers,
        SettingsSection::Workers,
        SettingsSection::Appearance,
        SettingsSection::About,
    ] {
        let frame = capture(move |view| {
            view.show_surface(CoveringSurface::Settings(section));
        });
        assert_ne!(
            frame.fingerprint(),
            empty.fingerprint(),
            "settings section {section:?} did not paint over the empty view"
        );
    }
}

#[test]
fn transcript_messages_change_the_rendered_frame() {
    let empty = capture(|_| {});
    let short = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::User("Run the tests".to_owned())];
    });
    let long = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![
            TimelineItem::User("Run the tests".to_owned()),
            TimelineItem::Assistant(AssistantTurn::text(
                "The parser test fails because the fixture omits a required field.",
            )),
        ];
    });
    assert_ne!(
        short.fingerprint(),
        empty.fingerprint(),
        "a user message did not paint"
    );
    assert_ne!(
        long.fingerprint(),
        short.fingerprint(),
        "an assistant reply did not paint"
    );
}

#[test]
fn review_drawer_and_command_palette_change_the_frame() {
    let empty = capture(|_| {});
    let session = capture(|view| view.sessions = vec![view.active_session.clone()]);
    let review = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.review.open = true;
    });
    let palette = capture(|view| view.command_palette_open = true);
    assert_ne!(
        session.fingerprint(),
        empty.fingerprint(),
        "selecting a session did not paint"
    );
    assert_ne!(
        review.fingerprint(),
        session.fingerprint(),
        "the review drawer did not paint"
    );
    assert_ne!(
        palette.fingerprint(),
        empty.fingerprint(),
        "the command palette did not paint"
    );
}

#[test]
fn missing_icon_assets_change_the_frame() {
    let real = capture(|_| {});
    let blank = capture_with(view_size(), Arc::new(BlankIcons), |_| {});
    assert_ne!(
        real.fingerprint(),
        blank.fingerprint(),
        "replacing every icon with an empty SVG must change the frame"
    );
}

#[test]
fn numbered_list_user_message_does_not_collapse() {
    let empty = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
    });
    let plain = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::User("Run the tests".to_owned())];
    });
    let list = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.timeline = vec![TimelineItem::User(
            "1. First item that is reasonably long\n2. Second item that is also reasonably long to wrap"
                .to_owned(),
        )];
    });
    let list_width = list.changed_text_span_from(&empty);
    let plain_width = plain.changed_text_span_from(&empty);
    assert!(
        list_width > list.width / 6,
        "the numbered-list message collapsed to {list_width}px"
    );
    assert!(
        plain_width < list_width,
        "a short message ({plain_width}px) paints narrower than a list ({list_width}px)"
    );
}

#[test]
fn phone_layout_renders_a_distinct_frame() {
    let desktop = capture(|_| {});
    let phone = capture_with(
        size(px(420.), px(800.)),
        Arc::new(gpui_kit::assets::Assets),
        |_| {},
    );
    assert!(
        phone.has_aspect_ratio(420, 800),
        "the phone frame should keep the 420x800 aspect ratio"
    );
    assert_ne!(
        desktop.fingerprint(),
        phone.fingerprint(),
        "the phone layout should differ from the desktop layout"
    );
}

#[test]
fn run_states_render_distinct_consistent_frames() {
    let now_ms = Timestamp::now().as_unix_millis();
    let started_at = Timestamp::from_unix_millis(now_ms.saturating_sub(41 * 60 * 1_000));
    let settled_at = Timestamp::from_unix_millis(started_at.as_unix_millis() + 103_000);

    let run_model = ModelId::for_provider(
        &loom_model::ProviderId::new("anthropic"),
        &ModelId::new("claude-sonnet-4"),
    );

    let finished_after_tools = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.models.clear();
        let run = loom_protocol::AgentRunSnapshot {
            id: RunId::new(),
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 1,
            session_id: view.active_session.id,
            task: "Harden loom-mcp against review findings".to_owned(),
            jev: None,
            model: run_model.clone(),
            state: AgentRunState::Completed,
            started_at,
            updated_at: settled_at,
            completed_at: Some(settled_at),
            summary: None,
            evidence: Vec::new(),
            approval_policy: None,
        };
        view.adopt_active_run(run);
        view.timeline = vec![
            TimelineItem::User("Harden loom-mcp against review findings".to_owned()),
            TimelineItem::Assistant(AssistantTurn {
                parts: vec![AssistantPart::Tool(Box::new(ToolPart {
                    id: ToolCallId::new(),
                    name: "run_command".to_owned(),
                    title: "cargo test".to_owned(),
                    status: ToolPartStatus::Completed,
                    detail: Some("cargo test".to_owned()),
                    output: Some("ok".to_owned()),
                    elapsed_ms: Some(103_000),
                    approval_pending: false,
                    policy: None,
                }))],
                streaming: false,
            }),
        ];
    });

    let running = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        let run = loom_protocol::AgentRunSnapshot {
            id: RunId::new(),
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 1,
            session_id: view.active_session.id,
            task: "Harden loom-mcp against review findings".to_owned(),
            jev: None,
            model: run_model.clone(),
            state: AgentRunState::Evaluating,
            started_at: Timestamp::from_unix_millis(now_ms.saturating_sub(15_000)),
            updated_at: Timestamp::from_unix_millis(now_ms),
            completed_at: None,
            summary: None,
            evidence: Vec::new(),
            approval_policy: None,
        };
        view.adopt_active_run(run);
    });

    let paused = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.models.clear();
        let run = loom_protocol::AgentRunSnapshot {
            id: RunId::new(),
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 1,
            session_id: view.active_session.id,
            task: "Harden loom-mcp against review findings".to_owned(),
            jev: None,
            model: run_model.clone(),
            state: AgentRunState::Paused,
            started_at,
            updated_at: settled_at,
            completed_at: None,
            summary: None,
            evidence: Vec::new(),
            approval_policy: None,
        };
        view.adopt_active_run(run);
    });

    let no_model = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.models.clear();
        view.default_models.clear();
        view.model = ModelId::new("default");
        view.default_model = ModelId::new("default");
    });

    let configured_idle_model = capture(|view| {
        view.sessions = vec![view.active_session.clone()];
        view.models = vec![run_model.clone()];
        view.default_models = vec![run_model.clone()];
        view.model = run_model.clone();
        view.default_model = run_model.clone();
    });

    for (name, frame) in [
        ("finished_after_tools", &finished_after_tools),
        ("running", &running),
        ("paused", &paused),
        ("no_model", &no_model),
        ("configured_idle_model", &configured_idle_model),
    ] {
        assert!(
            frame.has_aspect_ratio(1280, 800),
            "{name} should keep the 1280x800 aspect ratio"
        );
        assert!(
            frame.distinct_colors() > 8,
            "{name} should paint visible chrome and text"
        );
    }

    assert_ne!(finished_after_tools.fingerprint(), running.fingerprint());
    assert_ne!(finished_after_tools.fingerprint(), paused.fingerprint());
    assert_ne!(finished_after_tools.fingerprint(), no_model.fingerprint());
    assert_ne!(running.fingerprint(), paused.fingerprint());
    assert_ne!(paused.fingerprint(), no_model.fingerprint());
    assert_ne!(
        configured_idle_model.fingerprint(),
        no_model.fingerprint(),
        "an idle session with a configured model should differ visually from the no-model state"
    );
}

#[test]
fn settings_pages_paint_different_frames_at_1280x800() {
    let agents = capture(|view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Agents));
    });
    let transcript = capture(|view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Transcript));
    });
    assert!(agents.distinct_colors() > 8, "Settings must paint its rows");
    assert_ne!(
        agents.fingerprint(),
        transcript.fingerprint(),
        "each settings page must paint its own rows at 1280x800"
    );
}

#[test]
fn settings_workers_inline_error_and_failed_row_paint_at_1280x800() {
    let baseline = capture(|view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
    });
    let with_error = capture(|view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
        view.worker_connect_error =
            Some("Enter the worker URL, for example ws://127.0.0.1:8765/ws.".to_owned());
    });
    let with_failed_worker = capture(|view| {
        view.show_surface(CoveringSurface::Settings(SettingsSection::Workers));
        let id = view
            .begin_worker_node_connection("ws://127.0.0.1:9999/ws")
            .expect("placeholder created");
        view.set_worker_node_connection_failure(
            id,
            "ws://127.0.0.1:9999/ws",
            "The worker refused the connection. Check that its server is running and the URL and \
             port are correct."
                .to_owned(),
        );
    });
    assert_ne!(
        baseline.fingerprint(),
        with_error.fingerprint(),
        "Settings -> Workers inline validation error must paint visibly"
    );
    assert_ne!(
        baseline.fingerprint(),
        with_failed_worker.fingerprint(),
        "Settings -> Workers failed remote worker row must paint visibly at 1280x800"
    );
}

#[test]
fn first_run_worker_setup_paints_cleanly_at_1280x800() {
    let mut cx = HeadlessAppContext::with_platform(
        text_system(),
        Arc::new(gpui_kit::assets::Assets),
        current_headless_renderer,
    );
    cx.update(gpui_kit::init);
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
    let opening = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: view_size(),
                })),
                focus: false,
                show: false,
                ..Default::default()
            },
            cx,
            move |_window, cx| {
                cx.new(|cx| LoomView::new_setup(&options, None, None, cx.focus_handle()))
            },
        )
    });
    cx.run_until_parked();
    let (handle, _view) = resolved(opening).expect("open headless setup window");

    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("render first-run setup frame");
    let image = cx
        .capture_screenshot(handle)
        .expect("capture first-run setup screenshot");
    let frame = Frame {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    };
    assert!(frame.has_aspect_ratio(1280, 800));
    assert!(frame.distinct_colors() > 8);
}

#[test]
fn header_toolbars_paint_separated_archive_action_on_active_project() {
    use loom_core::{
        AgentSessionId, AgentSessionState, EventSequence, ProjectAgentRecord, ProjectId,
        ProjectSnapshot, Timestamp,
    };

    let root_id = AgentSessionId::new();
    let child_id = AgentSessionId::new();
    let project_id = ProjectId::from_uuid(*root_id.as_uuid());
    let timestamp = Timestamp::from_unix_millis(1);
    let snapshot = ProjectSnapshot {
        project_id,
        root_session_id: root_id,
        parent_project_id: None,
        agents: vec![
            ProjectAgentRecord {
                session_id: root_id,
                project_id,
                parent_session_id: None,
                depth: 1,
                state: AgentSessionState::Idle,
                task_summary: None,
                output_cursor: EventSequence::default(),
                updated_at: timestamp,
            },
            ProjectAgentRecord {
                session_id: child_id,
                project_id,
                parent_session_id: Some(root_id),
                depth: 2,
                state: AgentSessionState::Idle,
                task_summary: None,
                output_cursor: EventSequence::default(),
                updated_at: timestamp,
            },
        ],
        tasks: Vec::new(),
        worktrees: Vec::new(),
    };

    // Build two otherwise identical project frames: selecting the root enables
    // `has_header_archive()` (painting the separated archive button and its
    // vertical dividers), while selecting a same-named delegated child hides
    // only the archive button and dividers while keeping the rest of the header
    // and sidebar row identical.
    let configure = |select_root: bool| {
        let snapshot = snapshot.clone();
        move |view: &mut LoomView| {
            let mut root = view.active_session.clone();
            root.id = root_id;
            root.name = "Refactor toolbars".to_owned();
            root.created_at = timestamp;
            root.updated_at = timestamp;

            let mut child = root.clone();
            child.id = child_id;

            let node_id = view.default_backend_node_id.clone();
            view.session_node_ids.insert(root.id, node_id.clone());
            view.session_node_ids.insert(child.id, node_id);
            view.sessions = vec![root.clone(), child.clone()];
            view.project_snapshot = Some(snapshot.clone());
            view.project_tree_snapshots = vec![snapshot];
            view.active_session = if select_root { root } else { child };
            assert_eq!(view.has_header_archive(), select_root);
        }
    };

    let with_archive = capture(configure(true));
    let without_archive = capture(configure(false));
    assert!(
        with_archive.has_aspect_ratio(1280, 800),
        "project view should keep the 1280x800 aspect ratio"
    );
    assert_ne!(
        with_archive.fingerprint(),
        without_archive.fingerprint(),
        "the separated header archive action and dividers must paint pixels when has_header_archive() is true"
    );
}
