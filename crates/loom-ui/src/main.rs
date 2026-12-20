#![cfg_attr(target_family = "wasm", no_main)]

//! Native Loom client.
//!
//! The client is split into a protocol client (`connection`), client-side
//! projections (`state`), the GPUI view (`view`), window chrome (`theme`), and native platform adapters
//! (`platform`).

// GPUI's derive macros emit `::gpui::…` paths; alias the Kit as `gpui` so they
// resolve through it (see gpui-kit's `lib.rs`).
extern crate gpui_kit as gpui;

#[cfg(any(target_family = "wasm", test))]
mod assets;
mod backend_host;
#[cfg(target_family = "wasm")]
mod browser;
mod collaboration;
mod connection;
mod credential_store;
#[cfg(target_os = "linux")]
mod desktop_integration;
#[cfg(any(target_family = "wasm", test))]
mod fleet_profile;
mod identity_store;
#[cfg(all(not(target_family = "wasm"), test))]
mod local_backend;
mod preferences;
#[cfg(any(target_family = "wasm", test))]
mod request_gate;
mod session_reference;
#[cfg(not(target_family = "wasm"))]
mod ssh_worker;
mod state;
mod syntax;
mod theme;
mod view;
#[cfg(not(target_family = "wasm"))]
mod worker_setup;

#[cfg(target_family = "wasm")]
use crate::{browser::BrowserOptions, view::LoomView};
use gpui_kit::{App, prelude::*};
#[cfg(not(target_family = "wasm"))]
use gpui_kit::{
    Bounds, Pixels, TitlebarOptions, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions, point, px, size,
};
#[cfg(not(target_family = "wasm"))]
use log::{error, info};

#[cfg(not(target_family = "wasm"))]
use crate::connection::describe_startup_connection_error;
#[cfg(not(target_family = "wasm"))]
use crate::view::LoomView;
#[cfg(not(target_family = "wasm"))]
use loom_local::UiOptions;

#[cfg(not(target_family = "wasm"))]
fn init_logging() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("loom_ui=info,loom_server=info"),
    )
    .format_timestamp_millis()
    .init();
}

#[cfg(target_family = "wasm")]
fn init_logging() {
    console_log::init_with_level(log::Level::Info).expect("could not initialize browser logger");
}

pub(crate) const MAX_TIMELINE_OUTPUT: usize = 32 * 1024;
pub(crate) const MAX_REVIEW_CHANGES: usize = 80;
pub(crate) const MAX_REVIEW_DIFF: usize = 48 * 1024;

/// Wayland `app_id` and X11 `WM_CLASS` published by the native window.
///
/// Matches `StartupWMClass=loom-ui` in `packaging/loom.desktop` so compositors,
/// window rules, and taskbars identify the running client reliably.
#[cfg(not(target_family = "wasm"))]
pub(crate) const NATIVE_APP_ID: &str = "loom-ui";

#[cfg(not(target_family = "wasm"))]
fn native_window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        app_id: Some(NATIVE_APP_ID.to_owned()),
        focus: true,
        titlebar: Some(TitlebarOptions {
            title: None,
            appears_transparent: true,
            traffic_light_position: Some(point(px(9.), px(9.))),
        }),
        app_owns_titlebar_drag: true,
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        window_min_size: Some(size(px(720.), px(480.))),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    }
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    init_logging();
    let options = match UiOptions::parse(std::env::args()) {
        Ok(Some(options)) => options,
        // `--help` and `--version` printed what was asked for; exit 0.
        Ok(None) => return,
        Err(error) => {
            error!("could not parse Loom UI arguments: {error}");
            std::process::exit(1);
        }
    };
    info!(
        "starting with {} backend, model '{}'",
        if options.remote.is_some() {
            "configured remote"
        } else {
            "worker setup"
        },
        options.model.as_str()
    );
    #[cfg(target_os = "linux")]
    desktop_integration::integrate_current();
    gpui_kit::platform::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            info!("initializing GPUI components");
            gpui_kit::init(cx);
            cx.set_app_identity(NATIVE_APP_ID, "Loom");
            crate::theme::apply_theme(WindowAppearance::Dark, cx);
            let view = match LoomView::try_new(&options, cx.focus_handle()) {
                Ok(view) => view,
                Err(error) => {
                    error!(
                        "could not initialize Loom UI: {}",
                        describe_startup_connection_error(
                            &error,
                            options.token.as_deref().unwrap_or_default()
                        )
                    );
                    cx.quit();
                    return;
                }
            };
            info!("Loom view initialized");

            let bounds = Bounds::centered(None, size(px(1200.), px(780.)), cx);
            // Opening a window is a request the platform answers, so startup
            // continues once the window exists.
            let opening = cx.open_window(
                native_window_options(bounds),
                // The component `Root` hosts the per-window `WindowState` that
                // dialogs and inputs require. gpui-component's `window_border` is
                // solely responsible for client-side window chrome, so Loom does
                // not draw its own window frame.
                |window, cx| {
                    let view = cx.new(|_| view);
                    cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
                },
            );
            cx.spawn(async move |cx| {
                let window = match opening.await {
                    Ok(window) => window,
                    Err(error) => {
                        error!("failed to open Loom window: {error}");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                };
                info!("Loom window opened");
                cx.update(|cx| {
                    if let Err(error) = window.update(cx, |root, window, cx| {
                        let view = root
                            .view()
                            .clone()
                            .downcast::<LoomView>()
                            .expect("Loom window root should contain LoomView");
                        view.update(cx, |view, cx| {
                            view.refresh_fleet_state(cx);
                            view.reconnect_configured_worker_nodes(cx);
                            view.watch_for_client_updates(cx);
                            view.watch_transcript_cache(cx);
                            view.observe_system_appearance(window, cx);
                            let theme = view.theme_choice;
                            view.select_theme(theme, window, cx);
                            view.composer_focus_handle.focus(window, cx);
                        });
                        cx.activate(true);
                    }) {
                        error!("failed to focus Loom composer: {error}");
                        cx.quit();
                    } else {
                        info!("startup complete");
                    }
                });
            })
            .detach();
        });
}

// The browser has no native event loop for `Platform::run` to block on, so
// `Application::run` returns immediately after launching and would drop the
// app (and everything it owns) before any frame is ever painted. We keep the
// app alive for the lifetime of the page by stashing the `ApplicationHandle`
// returned by `run_embedded` in a thread-local; dropping it is unnecessary
// since the wasm module lives as long as the page does.
#[cfg(target_family = "wasm")]
thread_local! {
    static APPLICATION: std::cell::RefCell<Option<gpui_kit::ApplicationHandle>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_family = "wasm")]
fn log_error(context: &str, error: impl std::fmt::Display) {
    log::error!("{context}: {error}");
}

/// Opens the browser workspace before any worker is connected. Initial
/// connection settings are submitted through the app's regular Settings UI.
#[cfg(target_family = "wasm")]
fn start_browser_client(cx: &mut App) {
    let (options, startup_error) = match BrowserOptions::from_location() {
        Ok(options) => (options, None),
        Err(error) => {
            log_error("could not read saved worker settings", &error);
            (BrowserOptions::empty(), Some(error.to_string()))
        }
    };
    let focus_handle = cx.focus_handle();
    let pairing = options.pairing().cloned();
    let auto_connect = pairing.is_none() && options.is_configured() && !options.demo();
    let view = LoomView::new_browser_disconnected(&options, startup_error, focus_handle);
    let opening = cx.open_window(Default::default(), |window, cx| {
        let view = cx.new(|_| view);
        cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
    });
    cx.spawn(async move |cx| {
        let window = match opening.await {
            Ok(window) => window,
            Err(error) => return log_error("failed to open Loom window", error),
        };
        cx.update(|cx| {
            if let Err(error) = window.update(cx, |root, window, cx| {
                root.view()
                    .clone()
                    .downcast::<LoomView>()
                    .unwrap()
                    .update(cx, |view, cx| {
                        view.observe_system_appearance(window, cx);
                        view.observe_page_visibility(window, cx);
                        view.watch_transcript_cache(cx);
                        view.composer_focus_handle.focus(window, cx);
                        let theme = view.theme_choice;
                        view.select_theme(theme, window, cx);
                        if let Some(pairing) = pairing.clone() {
                            view.redeem_browser_fleet_pairing(pairing, cx);
                        } else if auto_connect {
                            view.connect_worker_node(cx);
                        }
                    });
                cx.activate(true);
            }) {
                log_error("failed to finish initializing the Loom window", error);
            }
        });
    })
    .detach();
}

/// The font faces embedded in the browser build.
///
/// The web platform starts with an empty font database, and gpui only hands
/// emoji and CJK to the browser canvas fallback. Every other glyph must come
/// from these faces: Noto Sans for the UI text and Noto Sans Symbols 2 for the
/// geometric marks gpui-base renders as markdown list bullets. Native builds
/// use the system font fallback instead.
#[cfg(any(target_family = "wasm", test))]
const BUNDLED_FONTS: [&[u8]; 5] = [
    include_bytes!("../assets/fonts/NotoSans-Regular.ttf"),
    include_bytes!("../assets/fonts/NotoSans-Bold.ttf"),
    include_bytes!("../assets/fonts/NotoSans-Italic.ttf"),
    include_bytes!("../assets/fonts/NotoSans-BoldItalic.ttf"),
    include_bytes!("../assets/fonts/NotoSansSymbols2-Regular.ttf"),
];

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    init_logging();
    gpui_kit::platform::web_init();
    let application = gpui_kit::platform::application_with_web_backend(
        gpui_kit::platform::WebBackendPreference::WebGl,
    )
    .with_assets(crate::assets::LoomAssets)
    .run_embedded(|cx: &mut App| {
        // The web platform starts with an empty font database. Bundle the Noto
        // Sans faces used by the native Linux system-font fallback so browser
        // text has the same family and weight variants.
        cx.text_system()
            .add_fonts(
                BUNDLED_FONTS
                    .iter()
                    .map(|bytes| std::borrow::Cow::Borrowed(*bytes))
                    .collect(),
            )
            .expect("failed to load embedded font");
        gpui_kit::init(cx);
        crate::theme::apply_theme(gpui_kit::WindowAppearance::Dark, cx);
        start_browser_client(cx);
    });
    APPLICATION.with(|slot| *slot.borrow_mut() = Some(application));
}

#[cfg(test)]
mod tests {
    use super::BUNDLED_FONTS;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    /// The glyphs gpui-base's markdown renderer emits for list items
    /// (`gpui_base::text::utils`). The wasm text system cannot fall back to a
    /// browser font for these, so at least one bundled face must cover them.
    const MARKDOWN_BULLETS: [char; 5] = ['•', '◦', '▪', '‣', '⁃'];

    #[test]
    fn bundled_fonts_cover_rendered_markdown_bullets() {
        for bullet in MARKDOWN_BULLETS {
            assert!(
                BUNDLED_FONTS.iter().any(|bytes| covers(bytes, bullet)),
                "no bundled font covers the markdown bullet {bullet:?}, \
                 so it renders blank in wasm"
            );
        }
    }

    /// Every non-emoji glyph the client renders must be covered by a bundled
    /// face.
    ///
    /// The browser build adds only the fonts in `BUNDLED_FONTS` and hands just
    /// emoji and CJK to the browser canvas; every other glyph has to shape from
    /// an embedded face or it renders blank. Native, by contrast, falls back to
    /// the system fonts, so a glyph only the native client can find looks fine
    /// locally and disappears in the browser. Scanning the crate source catches
    /// those before they ship.
    #[test]
    fn bundled_fonts_cover_every_glyph_the_client_draws() {
        let mut glyphs = BTreeSet::new();
        source_glyphs(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut glyphs,
        );
        for character in glyphs {
            if uses_browser_fallback(character) {
                continue;
            }
            assert!(
                BUNDLED_FONTS.iter().any(|bytes| covers(bytes, character)),
                "no bundled font covers {character:?} (U+{:04X}), so it renders \
                 blank in the browser",
                character as u32
            );
        }
    }

    /// Collects every non-ASCII character in every Rust source file under
    /// `root`, recursively.
    fn source_glyphs(root: &Path, glyphs: &mut BTreeSet<char>) {
        for entry in fs::read_dir(root).expect("read client source directory") {
            let path = entry.expect("read client source entry").path();
            if path.is_dir() {
                source_glyphs(&path, glyphs);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                let source = fs::read_to_string(&path).expect("read client source");
                glyphs.extend(source.chars().filter(|character| !character.is_ascii()));
            }
        }
    }

    /// Whether gpui hands the character to the browser canvas instead of the
    /// embedded text system, so an embedded face need not cover it.
    fn uses_browser_fallback(character: char) -> bool {
        let codepoint = character as u32;
        (0x1F000..=0x1FAFF).contains(&codepoint)
            || codepoint == 0x200D
            || codepoint == 0x20E3
            || (0xFE00..=0xFE0F).contains(&codepoint)
    }

    fn covers(bytes: &[u8], character: char) -> bool {
        use skrifa::MetadataProvider as _;

        skrifa::FontRef::from_index(bytes, 0)
            .ok()
            .and_then(|font| font.charmap().map(character))
            .is_some()
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn native_window_options_carry_desktop_app_id() {
        let bounds = super::Bounds {
            origin: super::point(super::px(0.), super::px(0.)),
            size: super::size(super::px(1200.), super::px(780.)),
        };
        let options = super::native_window_options(bounds);
        assert_eq!(options.app_id.as_deref(), Some(super::NATIVE_APP_ID));
        assert_eq!(super::NATIVE_APP_ID, "loom-ui");

        let desktop_entry = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/loom.desktop"),
        )
        .expect("read shipped desktop entry");
        let startup_wm_class = desktop_entry
            .lines()
            .find_map(|line| line.strip_prefix("StartupWMClass="));
        assert_eq!(
            startup_wm_class,
            options.app_id.as_deref(),
            "native WindowOptions.app_id must match StartupWMClass in packaging/loom.desktop"
        );
    }
}
