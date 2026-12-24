//! Theme integration and window decoration helpers.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::component::{Theme, ThemeConfig, ThemeConfigColors, ThemeMode, window_corner_radii};
use gpui_kit::{App, Corners, Pixels, Rgba, SharedString, Styled, Window, WindowAppearance};

pub(crate) const ERROR_CARD_SURFACE: u32 = 0x171c25;
pub(crate) const ERROR_CARD_FOREGROUND: u32 = 0xe5e7eb;
pub(crate) const ERROR_CARD_ACCENT: u32 = 0xfca5a5;

/// The window rem base. GPUI's text, spacing, and sizing utilities are all
/// rem-based, so this single value sets the UI's density. It stays close to
/// Zed's compact feel while leaving room for the user's font-scale setting.
///
/// The effective default is 5% larger than the compact base of 14, so the
/// Appearance control's 100% renders what previously was 105%.
pub(crate) const BASE_FONT_SIZE: f32 = 14.7;

/// The monospace size used for code, diffs, and commands.
pub(crate) const MONO_FONT_SIZE: f32 = 12.6;

/// Corner radius of the application window.
const WINDOW_RADIUS: usize = 10;

/// The body size for conversation text in the timeline. The transcript is
/// the page the app is read through, so it sits a step above the chrome.
pub(crate) const CONVERSATION_FONT_SIZE: f32 = 14.7;

/// Alpha-blends `tint` over `base`, used to derive tinted status surfaces from
/// the active palette instead of hardcoding a second set of colors.
fn blend(base: Rgba, tint: Rgba, amount: f32) -> Rgba {
    Rgba {
        r: base.r + (tint.r - base.r) * amount,
        g: base.g + (tint.g - base.g) * amount,
        b: base.b + (tint.b - base.b) * amount,
        a: base.a,
    }
}

#[derive(Clone, Copy)]
struct ThemePalette {
    background: Rgba,
    /// A card lifted off the page: white on paper, a step lighter on ink.
    raised: Rgba,
    surface: Rgba,
    control: Rgba,
    control_hover: Rgba,
    active: Rgba,
    border: Rgba,
    border_strong: Rgba,
    foreground: Rgba,
    muted_foreground: Rgba,
    accent: Rgba,
    accent_foreground: Rgba,
    accent_hover: Rgba,
    success: Rgba,
    danger: Rgba,
    warning: Rgba,
    info: Rgba,
    success_surface: Rgba,
    danger_surface: Rgba,
    warning_surface: Rgba,
    info_surface: Rgba,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ColorRole {
    Background,
    Raised,
    Surface,
    Control,
    ControlHover,
    Active,
    Border,
    BorderStrong,
    Foreground,
    AccentForeground,
    MutedForeground,
    Accent,
    AccentHover,
    Success,
    SuccessSurface,
    Danger,
    DangerSurface,
    Warning,
    WarningSurface,
    Info,
    InfoSurface,
}

impl ColorRole {
    /// Representative fallback color when rendered in headless unit tests
    /// before a component theme has been synchronized.
    const fn default_hex(self) -> u32 {
        match self {
            Self::Background => 0x111318,
            Self::Raised => 0x1a1d23,
            Self::Surface => 0x171c25,
            Self::Control => 0x1b1d24,
            Self::ControlHover => 0x293b56,
            Self::Active => 0x202b3b,
            Self::Border => 0x242833,
            Self::BorderStrong => 0x3b4555,
            Self::Foreground => 0xf3f4f6,
            Self::AccentForeground => 0xffffff,
            Self::MutedForeground => 0x8f98a6,
            Self::Accent => 0x93c5fd,
            Self::AccentHover => 0x1d4ed8,
            Self::Success => 0x4ade80,
            Self::SuccessSurface => 0x10291f,
            Self::Danger => 0xfca5a5,
            Self::DangerSurface => 0x3a1f24,
            Self::Warning => 0xfcd34d,
            Self::WarningSurface => 0x493b1a,
            Self::Info => 0xc4b5fd,
            Self::InfoSurface => 0x241f3b,
        }
    }
}

/// Maps a legacy dark-palette literal to the semantic role it represents.
///
/// A table rather than an inline match so a test can assert that every literal
/// used by the view resolves to a role instead of falling through to a dark
/// color that would break the light theme.
const fn legacy_color_role(value: u32) -> Option<ColorRole> {
    match value {
        0x111318 | 0x10141b | 0x0f1115 => Some(ColorRole::Background),
        0x1a1d23 => Some(ColorRole::Raised),
        0x14161a | 0x17191f | 0x171c25 | 0x181c26 => Some(ColorRole::Surface),
        0x191c22 | 0x1b1d24 | 0x20242c => Some(ColorRole::Control),
        0x202b3b | 0x25334a | 0x263b58 | 0x293244 => Some(ColorRole::Active),
        0x293b56 => Some(ColorRole::ControlHover),
        0x242833 | 0x30343f | 0x232c39 => Some(ColorRole::Border),
        0x3b4555 | 0x3b5d85 => Some(ColorRole::BorderStrong),
        0xe5e7eb | 0xf3f4f6 | 0xcbd5e1 | 0xdbeafe => Some(ColorRole::Foreground),
        0xffffff => Some(ColorRole::AccentForeground),
        0x5c6572 | 0x64748b | 0x7f8b9c | 0x8f98a6 | 0x94a3b8 | 0xb7c0d0 => {
            Some(ColorRole::MutedForeground)
        }
        0x93c5fd | 0xbfdbfe | 0x60a5fa | 0x2563eb => Some(ColorRole::Accent),
        0x1d4ed8 => Some(ColorRole::AccentHover),
        0x34d399 | 0x86efac | 0x9ad7bd | 0xd1fae5 | 0xbbf7d0 | 0x4ade80 => Some(ColorRole::Success),
        0x1f6b4d => Some(ColorRole::Success),
        0x064e3b | 0x24543d | 0x10291f => Some(ColorRole::SuccessSurface),
        0xef4444 | 0xfca5a5 | 0xfda4af | 0xfecaca | 0xfecdd3 => Some(ColorRole::Danger),
        0x3a1f24 | 0x542936 | 0x7f1d1d => Some(ColorRole::DangerSurface),
        0xfbbf24 | 0xfcd34d | 0xfef3c7 => Some(ColorRole::Warning),
        0x493b1a => Some(ColorRole::WarningSurface),
        0xc4b5fd | 0xcba6f7 | 0xe9d5ff => Some(ColorRole::Info),
        0x241f3b | 0x3b2f66 => Some(ColorRole::InfoSurface),
        _ => None,
    }
}

impl ThemePalette {
    fn from_theme(theme: &Theme) -> Self {
        let colors = &theme.colors;
        let background: Rgba = colors.background.into();
        let success: Rgba = colors.success.into();
        let danger: Rgba = colors.danger.into();
        let warning: Rgba = colors.warning.into();
        let info: Rgba = colors.info.into();
        let tint = if theme.is_dark() { 0.18 } else { 0.12 };
        let foreground: Rgba = colors.foreground.into();
        let raised = if theme.is_dark() {
            blend(background, foreground, 0.04)
        } else {
            blend(background, gpui_kit::rgb(0xffffff), 0.75)
        };
        Self {
            background,
            raised,
            surface: colors.sidebar.into(),
            control: colors.secondary.into(),
            control_hover: colors.secondary_hover.into(),
            active: colors.list_active.into(),
            border: colors.border.into(),
            border_strong: colors.input.into(),
            foreground,
            muted_foreground: colors.muted_foreground.into(),
            accent: colors.primary.into(),
            accent_foreground: colors.primary_foreground.into(),
            accent_hover: colors.primary_hover.into(),
            success,
            danger,
            warning,
            info,
            success_surface: blend(background, success, tint),
            danger_surface: blend(background, danger, tint),
            warning_surface: blend(background, warning, tint),
            info_surface: blend(background, info, tint),
        }
    }

    fn role(self, role: ColorRole) -> Rgba {
        match role {
            ColorRole::Background => self.background,
            ColorRole::Raised => self.raised,
            ColorRole::Surface => self.surface,
            ColorRole::Control => self.control,
            ColorRole::ControlHover => self.control_hover,
            ColorRole::Active => self.active,
            ColorRole::Border => self.border,
            ColorRole::BorderStrong => self.border_strong,
            ColorRole::Foreground => self.foreground,
            ColorRole::AccentForeground => self.accent_foreground,
            ColorRole::MutedForeground => self.muted_foreground,
            ColorRole::Accent => self.accent,
            ColorRole::AccentHover => self.accent_hover,
            ColorRole::Success => self.success,
            ColorRole::SuccessSurface => self.success_surface,
            ColorRole::Danger => self.danger,
            ColorRole::DangerSurface => self.danger_surface,
            ColorRole::Warning => self.warning,
            ColorRole::WarningSurface => self.warning_surface,
            ColorRole::Info => self.info,
            ColorRole::InfoSurface => self.info_surface,
        }
    }

    fn color(self, value: u32) -> Rgba {
        match legacy_color_role(value) {
            Some(role) => self.role(role),
            None => gpui_kit::rgb(value),
        }
    }
}

/// A Loom palette: named tones from the page ground to the strongest text,
/// plus the hues used for actions and status, and the foreground used on
/// filled accent surfaces.
///
/// Both modes share one calm, low-chroma ground (paper or ink) with a single
/// indigo action color, so the conversation reads like a document and color is
/// reserved for what needs attention.
#[derive(Clone, Copy)]
struct Palette {
    base: u32,
    mantle: u32,
    crust: u32,
    surface0: u32,
    surface1: u32,
    surface2: u32,
    overlay0: u32,
    overlay1: u32,
    text: u32,
    subtext1: u32,
    subtext0: u32,
    lavender: u32,
    blue: u32,
    sapphire: u32,
    sky: u32,
    teal: u32,
    green: u32,
    yellow: u32,
    peach: u32,
    maroon: u32,
    red: u32,
    mauve: u32,
    pink: u32,
    flamingo: u32,
    rosewater: u32,
    /// The foreground for filled accent buttons, which must contrast with the
    /// saturated accent colors rather than the page background.
    on_accent: u32,
}

/// Ink (dark): a warm near-black ground with an indigo action color.
const INK: Palette = Palette {
    base: 0x161615,
    mantle: 0x1b1b19,
    crust: 0x0f0f0e,
    surface0: 0x2a2926,
    surface1: 0x383631,
    surface2: 0x4a4843,
    overlay0: 0x6f6c65,
    overlay1: 0x8a877f,
    text: 0xecebe6,
    subtext1: 0xcfcdc6,
    subtext0: 0xa8a69e,
    lavender: 0xa3adff,
    blue: 0x8c99ff,
    sapphire: 0x7483f0,
    sky: 0xb3bcff,
    teal: 0x6cc4b4,
    green: 0x7cc79a,
    yellow: 0xe0b85c,
    peach: 0xe8a070,
    maroon: 0xe0796a,
    red: 0xf08a7a,
    mauve: 0xb9a2f0,
    pink: 0xe8a0cc,
    flamingo: 0xf4a595,
    rosewater: 0xf4f2ec,
    on_accent: 0x161615,
};

/// Paper (light): a warm off-white ground with ink text and an indigo action
/// color. Status hues are darkened so they keep 4.5:1 as text on the page.
const PAPER: Palette = Palette {
    base: 0xf6f5f1,
    mantle: 0xefede7,
    crust: 0xe2dfd6,
    surface0: 0xe4e1d8,
    surface1: 0xd8d4c9,
    surface2: 0xc4bfb2,
    overlay0: 0x9a968c,
    overlay1: 0x85817a,
    text: 0x1d1d1b,
    subtext1: 0x3a3935,
    subtext0: 0x5f5e58,
    lavender: 0x4a5bd6,
    blue: 0x3346c9,
    sapphire: 0x2a3aa8,
    sky: 0x4d61e0,
    teal: 0x23756b,
    green: 0x2f7a4c,
    yellow: 0x8a5d0c,
    peach: 0xa94e1b,
    maroon: 0x9e3526,
    red: 0xb3402f,
    mauve: 0x6b4fbf,
    pink: 0xa8467f,
    flamingo: 0xc25a47,
    rosewater: 0xffffff,
    on_accent: 0xffffff,
};

fn hex(value: u32) -> SharedString {
    format!("#{value:06x}").into()
}

/// Builds a complete component theme from a palette so both modes stay in
/// sync and every role resolves to a named palette tone.
fn palette_theme(name: &str, mode: ThemeMode, p: Palette) -> Rc<ThemeConfig> {
    let mut c = ThemeConfigColors::default();
    // `accent` is gpui-component's neutral highlight fill (ghost-button hover,
    // menu/list selection). The blue action color lives in `primary`/`ring`/
    // `link`, so `accent` stays a surface color instead of painted blue.
    c.accent = Some(hex(p.surface0));
    c.accent_foreground = Some(hex(p.text));
    c.accordion = Some(hex(p.surface0));
    c.background = Some(hex(p.base));
    c.border = Some(hex(p.surface0));
    c.button = Some(hex(p.surface0));
    c.button_active = Some(hex(p.surface1));
    c.button_foreground = Some(hex(p.text));
    c.button_hover = Some(hex(p.surface1));
    c.button_danger = Some(hex(p.red));
    c.button_danger_active = Some(hex(p.maroon));
    c.button_danger_foreground = Some(hex(p.on_accent));
    c.button_danger_hover = Some(hex(p.flamingo));
    c.button_info = Some(hex(p.mauve));
    c.button_info_active = Some(hex(p.lavender));
    c.button_info_foreground = Some(hex(p.on_accent));
    c.button_info_hover = Some(hex(p.pink));
    c.button_primary = Some(hex(p.blue));
    c.button_primary_active = Some(hex(p.sapphire));
    c.button_primary_foreground = Some(hex(p.on_accent));
    c.button_primary_hover = Some(hex(p.lavender));
    c.button_secondary = Some(hex(p.surface0));
    c.button_secondary_active = Some(hex(p.surface1));
    c.button_secondary_foreground = Some(hex(p.text));
    c.button_secondary_hover = Some(hex(p.surface1));
    c.button_success = Some(hex(p.green));
    c.button_success_active = Some(hex(p.teal));
    c.button_success_foreground = Some(hex(p.on_accent));
    c.button_success_hover = Some(hex(p.teal));
    c.button_warning = Some(hex(p.yellow));
    c.button_warning_active = Some(hex(p.peach));
    c.button_warning_foreground = Some(hex(p.on_accent));
    c.button_warning_hover = Some(hex(p.peach));
    c.caret = Some(hex(p.blue));
    c.chart_bullish = Some(hex(p.green));
    c.chart_bearish = Some(hex(p.red));
    c.chart_grid = Some(hex(p.surface1));
    c.danger = Some(hex(p.red));
    c.danger_active = Some(hex(p.maroon));
    c.danger_foreground = Some(hex(p.on_accent));
    c.danger_hover = Some(hex(p.flamingo));
    c.description_list_label = Some(hex(p.subtext1));
    c.description_list_label_foreground = Some(hex(p.text));
    c.drag_border = Some(hex(p.blue));
    c.drop_target = Some(hex(p.surface2));
    c.foreground = Some(hex(p.text));
    c.group_box = Some(hex(p.surface0));
    c.group_box_foreground = Some(hex(p.text));
    c.group_box_title_foreground = Some(hex(p.text));
    c.info = Some(hex(p.mauve));
    c.info_active = Some(hex(p.lavender));
    c.info_foreground = Some(hex(p.on_accent));
    c.info_hover = Some(hex(p.pink));
    // A restrained input/border tone keeps fields and composer outlines subtle
    // instead of drawing a second, stronger border color across the window.
    c.input = Some(hex(p.surface0));
    c.link = Some(hex(p.blue));
    c.link_active = Some(hex(p.sapphire));
    c.link_hover = Some(hex(p.sky));
    c.list = Some(hex(p.base));
    // `list_active` is stronger than `list_hover` so the selected row reads
    // clearly against the sidebar instead of matching a hovered row.
    c.list_active = Some(hex(p.surface1));
    c.list_active_border = Some(hex(p.blue));
    c.list_even = Some(hex(p.mantle));
    c.list_head = Some(hex(p.mantle));
    c.list_hover = Some(hex(p.surface0));
    c.muted = Some(hex(p.surface0));
    c.muted_foreground = Some(hex(p.subtext0));
    c.overlay = Some(hex(p.crust));
    c.popover = Some(hex(p.mantle));
    c.popover_foreground = Some(hex(p.text));
    c.primary = Some(hex(p.blue));
    c.primary_active = Some(hex(p.sapphire));
    c.primary_foreground = Some(hex(p.on_accent));
    c.primary_hover = Some(hex(p.lavender));
    c.progress_bar = Some(hex(p.blue));
    c.ring = Some(hex(p.blue));
    c.scrollbar = Some(hex(p.mantle));
    c.scrollbar_thumb = Some(hex(p.overlay0));
    c.scrollbar_thumb_hover = Some(hex(p.overlay1));
    c.secondary = Some(hex(p.surface0));
    c.secondary_active = Some(hex(p.surface1));
    c.secondary_foreground = Some(hex(p.text));
    c.secondary_hover = Some(hex(p.surface1));
    c.selection = Some(hex(p.surface1));
    c.sidebar = Some(hex(p.mantle));
    c.sidebar_accent = Some(hex(p.surface0));
    c.sidebar_accent_foreground = Some(hex(p.text));
    c.sidebar_border = Some(hex(p.surface0));
    c.sidebar_foreground = Some(hex(p.text));
    c.sidebar_primary = Some(hex(p.blue));
    c.sidebar_primary_foreground = Some(hex(p.on_accent));
    c.skeleton = Some(hex(p.surface0));
    c.slider_bar = Some(hex(p.blue));
    c.slider_thumb = Some(hex(p.rosewater));
    c.status_bar = Some(hex(p.mantle));
    c.status_bar_border = Some(hex(p.surface0));
    c.success = Some(hex(p.green));
    c.success_active = Some(hex(p.teal));
    c.success_foreground = Some(hex(p.on_accent));
    c.success_hover = Some(hex(p.teal));
    c.switch = Some(hex(p.surface1));
    c.switch_thumb = Some(hex(p.rosewater));
    c.tab = Some(hex(p.mantle));
    c.tab_active = Some(hex(p.surface0));
    c.tab_active_foreground = Some(hex(p.text));
    c.tab_bar = Some(hex(p.mantle));
    c.tab_bar_segmented = Some(hex(p.surface0));
    c.tab_foreground = Some(hex(p.subtext1));
    c.table = Some(hex(p.base));
    c.table_active = Some(hex(p.surface0));
    c.table_active_border = Some(hex(p.blue));
    c.table_even = Some(hex(p.mantle));
    c.table_foot = Some(hex(p.mantle));
    c.table_foot_foreground = Some(hex(p.text));
    c.table_head = Some(hex(p.mantle));
    c.table_head_foreground = Some(hex(p.text));
    c.table_hover = Some(hex(p.surface0));
    c.table_row_border = Some(hex(p.surface0));
    c.title_bar = Some(hex(p.mantle));
    c.title_bar_border = Some(hex(p.surface0));
    c.warning = Some(hex(p.yellow));
    c.warning_active = Some(hex(p.peach));
    c.warning_foreground = Some(hex(p.on_accent));
    c.warning_hover = Some(hex(p.peach));
    c.window_border = Some(hex(p.surface0));
    // `ThemeConfig` is non-exhaustive, so it is filled in field by field.
    let mut theme = ThemeConfig::default();
    theme.name = name.into();
    theme.mode = mode;
    // Compact, Zed-like density: a smaller base and monospace size, a
    // tight corner radius, and no drop shadows on controls. The view sets
    // the window rem size from `BASE_FONT_SIZE`, so these sizes keep the
    // component library and the hand-rolled chrome in step.
    theme.font_size = Some(BASE_FONT_SIZE);
    theme.mono_font_size = Some(MONO_FONT_SIZE);
    theme.radius = Some(6);
    theme.radius_lg = Some(10);
    theme.window_radius = Some(WINDOW_RADIUS);
    theme.shadow = Some(false);
    theme.colors = c;
    Rc::new(theme)
}

/// Records the window's corner radii for the frame being rendered. They are
/// zero for server-side decorations and next to tiled edges.
pub(crate) fn sync_window_corners(window: &Window, cx: &App) {
    WINDOW_CORNERS.set(window_corner_radii(window, cx));
}

/// Records which bottom window corners the conversation pane reaches: the left
/// one without a sidebar beside it, the right one without a side panel.
pub(crate) fn sync_conversation_corners(left: bool, right: bool) {
    CONVERSATION_CORNERS.set((left, right));
}

/// Rounds the corners of a surface that paints into the window's corners. GPUI
/// clips children to a rectangle, so the frame's radius does not apply to them.
pub(crate) trait WindowCorners: Styled + Sized {
    fn window_rounded_top(self) -> Self {
        let radii = WINDOW_CORNERS.get();
        self.rounded_tl(radii.top_left).rounded_tr(radii.top_right)
    }

    fn window_rounded_bottom_left(self) -> Self {
        self.rounded_bl(WINDOW_CORNERS.get().bottom_left)
    }

    fn window_rounded_bottom_right(self) -> Self {
        self.rounded_br(WINDOW_CORNERS.get().bottom_right)
    }

    fn window_rounded_bottom(self) -> Self {
        self.window_rounded_bottom_left()
            .window_rounded_bottom_right()
    }

    /// For surfaces that reach the bottom of the conversation pane.
    fn window_rounded_conversation(mut self) -> Self {
        let (left, right) = CONVERSATION_CORNERS.get();
        if left {
            self = self.window_rounded_bottom_left();
        }
        if right {
            self = self.window_rounded_bottom_right();
        }
        self
    }

    fn window_rounded(self) -> Self {
        self.window_rounded_top().window_rounded_bottom()
    }
}

impl<T: Styled> WindowCorners for T {}

fn ink_theme() -> Rc<ThemeConfig> {
    palette_theme("Loom Ink", ThemeMode::Dark, INK)
}

fn paper_theme() -> Rc<ThemeConfig> {
    palette_theme("Loom Paper", ThemeMode::Light, PAPER)
}

thread_local! {
    static ACTIVE_THEME: RefCell<Option<ThemePalette>> = const { RefCell::new(None) };
    static MONO_FONT: RefCell<Option<SharedString>> = const { RefCell::new(None) };
    static MONO_SIZE: std::cell::Cell<f32> = const { std::cell::Cell::new(13.) };
    static WINDOW_CORNERS: std::cell::Cell<Corners<Pixels>> = std::cell::Cell::default();
    static CONVERSATION_CORNERS: std::cell::Cell<(bool, bool)> = std::cell::Cell::default();
}

/// Synchronizes the app-local color helper with gpui-component's active theme.
pub(crate) fn sync_palette(cx: &App) {
    let theme = Theme::global(cx);
    let palette = ThemePalette::from_theme(theme);
    ACTIVE_THEME.with(|active| *active.borrow_mut() = Some(palette));
    MONO_FONT.with(|font| *font.borrow_mut() = Some(theme.mono_font_family.clone()));
    MONO_SIZE.with(|size| size.set(f32::from(theme.mono_font_size)));
}

/// The active theme's monospace family, used for code, diffs, and commands.
pub(crate) fn mono_font() -> SharedString {
    MONO_FONT.with(|font| {
        font.borrow()
            .clone()
            .unwrap_or_else(|| SharedString::from("monospace"))
    })
}

/// The active theme's monospace size in pixels.
pub(crate) fn mono_size() -> f32 {
    MONO_SIZE.with(std::cell::Cell::get)
}

/// Resolves a semantic [`ColorRole`] through the active component theme.
pub(crate) fn color(role: ColorRole) -> Rgba {
    ACTIVE_THEME.with(|active| {
        active.borrow().map_or_else(
            || gpui_kit::rgb(role.default_hex()),
            |palette| palette.role(role),
        )
    })
}

pub(crate) fn surface() -> Rgba {
    color(ColorRole::Surface)
}

pub(crate) fn control() -> Rgba {
    color(ColorRole::Control)
}

pub(crate) fn border() -> Rgba {
    color(ColorRole::Border)
}

pub(crate) fn border_strong() -> Rgba {
    color(ColorRole::BorderStrong)
}

pub(crate) fn foreground() -> Rgba {
    color(ColorRole::Foreground)
}

pub(crate) fn muted() -> Rgba {
    color(ColorRole::MutedForeground)
}

pub(crate) fn accent() -> Rgba {
    color(ColorRole::Accent)
}

pub(crate) fn success() -> Rgba {
    color(ColorRole::Success)
}

pub(crate) fn danger() -> Rgba {
    color(ColorRole::Danger)
}

pub(crate) fn danger_surface() -> Rgba {
    color(ColorRole::DangerSurface)
}

pub(crate) fn warning() -> Rgba {
    color(ColorRole::Warning)
}

pub(crate) fn warning_surface() -> Rgba {
    color(ColorRole::WarningSurface)
}

/// Resolves a legacy color role through the active component theme.
///
/// New views should prefer the semantic helpers above (`theme::foreground()`,
/// `theme::muted()`, `theme::danger_surface()`, etc.). The legacy numeric
/// aliases are retained for existing call sites and verified by test so none
/// can fall through unmapped in light mode.
pub(crate) fn rgb(value: u32) -> Rgba {
    ACTIVE_THEME.with(|active| {
        active
            .borrow()
            .map_or_else(|| gpui_kit::rgb(value), |palette| palette.color(value))
    })
}

pub(crate) fn apply_theme(appearance: WindowAppearance, cx: &mut App) {
    gpui_kit::component::Theme::change(appearance, None, cx);
    let dark = Theme::global(cx).is_dark();
    let theme = if dark { ink_theme() } else { paper_theme() };
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::global_mut(cx).apply_config(&theme);
    Theme::change(mode, None, cx);
    sync_palette(cx);
}

pub(crate) fn change_color(kind: loom_protocol::WorkspaceChangeKind) -> Rgba {
    match kind {
        loom_protocol::WorkspaceChangeKind::Created => rgb(0x9ad7bd),
        loom_protocol::WorkspaceChangeKind::Deleted => rgb(0xfca5a5),
        loom_protocol::WorkspaceChangeKind::Modified => rgb(0xfef3c7),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        WINDOW_CORNERS, WindowCorners as _, change_color, ink_theme, legacy_color_role,
        paper_theme, sync_conversation_corners,
    };
    use gpui_kit::{Corners, Styled as _, div, px};

    #[test]
    fn theme_configs_define_the_ink_and_paper_palettes() {
        let ink = ink_theme();
        let paper = paper_theme();
        assert_eq!(ink.name, "Loom Ink");
        assert_eq!(ink.mode, gpui_kit::component::ThemeMode::Dark);
        assert_eq!(paper.name, "Loom Paper");
        assert_eq!(paper.mode, gpui_kit::component::ThemeMode::Light);

        assert_eq!(ink.colors.background.as_deref(), Some("#161615"));
        assert_eq!(ink.colors.sidebar.as_deref(), Some("#1b1b19"));
        assert_eq!(ink.colors.foreground.as_deref(), Some("#ecebe6"));
        assert_eq!(ink.colors.primary.as_deref(), Some("#8c99ff"));

        assert_eq!(paper.colors.background.as_deref(), Some("#f6f5f1"));
        assert_eq!(paper.colors.sidebar.as_deref(), Some("#efede7"));
        assert_eq!(paper.colors.foreground.as_deref(), Some("#1d1d1b"));
        assert_eq!(paper.colors.primary.as_deref(), Some("#3346c9"));
        assert_eq!(paper.colors.success.as_deref(), Some("#2f7a4c"));
        assert_eq!(paper.colors.danger.as_deref(), Some("#b3402f"));

        for theme in [&ink, &paper] {
            // The window frame is rounded and as subtle as other borders.
            assert_eq!(theme.window_radius, Some(10));
            assert_eq!(theme.colors.window_border, theme.colors.border);
            // A selected row must not look identical to a hovered row.
            assert_ne!(theme.colors.list_active, theme.colors.list_hover);
            // `accent` is the neutral highlight fill; the blue action color
            // lives in `primary`, so ghost hovers are not painted blue.
            assert_ne!(theme.colors.accent, theme.colors.primary);
        }
    }

    #[test]
    fn every_legacy_color_literal_used_by_the_view_is_mapped() {
        fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().and_then(|name| name.to_str()) == Some("tests") {
                        continue;
                    }
                    collect_rs_files(&path, out);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs")
                    && path.file_name().and_then(|name| name.to_str()) != Some("theme.rs")
                {
                    out.push(path);
                }
            }
        }

        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        files.sort();
        assert!(!files.is_empty());

        let mut failures = Vec::new();
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            let mut rest = source.as_str();
            let mut offset = 0usize;
            while let Some(index) = rest.find("rgb(0x") {
                let abs = offset + index;
                let before = &source[..abs];
                let explicit_kit = before.ends_with("gpui_kit::");
                let after = &rest[index + "rgb(0x".len()..];
                let digits = after
                    .chars()
                    .take_while(|character| character.is_ascii_hexdigit())
                    .take(6)
                    .collect::<String>();
                if !explicit_kit
                    && let Ok(value) = u32::from_str_radix(&digits, 16)
                    && legacy_color_role(value).is_none()
                {
                    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
                    failures.push(format!("{}:{line}: 0x{value:06x}", path.display()));
                }
                offset = abs + "rgb(0x".len();
                rest = after;
            }
        }
        assert!(
            failures.is_empty(),
            "ui source uses colors that are not mapped to a theme role:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn only_corners_the_conversation_pane_reaches_are_rounded() {
        let radius = px(10.);
        WINDOW_CORNERS.set(Corners::all(radius));
        for (left, right) in [(false, false), (true, false), (false, true), (true, true)] {
            sync_conversation_corners(left, right);
            let mut surface = div().window_rounded_conversation();
            let corners = &surface.style().corner_radii;
            assert_eq!(corners.bottom_left, left.then(|| radius.into()));
            assert_eq!(corners.bottom_right, right.then(|| radius.into()));
            assert_eq!(corners.top_left, None);
            assert_eq!(corners.top_right, None);
        }
    }

    #[test]
    fn workspace_change_colors_keep_their_semantic_defaults() {
        assert_eq!(
            change_color(loom_protocol::WorkspaceChangeKind::Created),
            gpui_kit::rgb(0x9ad7bd)
        );
        assert_eq!(
            change_color(loom_protocol::WorkspaceChangeKind::Deleted),
            gpui_kit::rgb(0xfca5a5)
        );
        assert_eq!(
            change_color(loom_protocol::WorkspaceChangeKind::Modified),
            gpui_kit::rgb(0xfef3c7)
        );
    }
}
