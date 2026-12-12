//! The editor's dynamic UI theme tokens, backed by lock-free atomics so every
//! panel and overlay reads the active palette in a single relaxed load without
//! lock contention on Desktop or Web (`wasm32`).
//!
//! Default palette (`defaults::*`): Roblox Studio's dark theme, sampled from a
//! Studio Baseplate screenshot (Vinegar) — panel #191a1f, headers #202227, menu
//! bar #121215, fields #2c2d33, active tab #33343a, dividers #353741, accent
//! #335fff (the Play button) — and Studio's "Select Color" (0.1, 0.6, 1) /
//! "Hover Over Color" (0.7, 0.9, 1) settings. rustudio's name and icons stay
//! its own.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

use egui::{Color32, CornerRadius, Stroke};

/// Original compile-time Studio Dark default tokens (used for initial atomic
/// values, tests and fallbacks).
pub mod defaults {
    use egui::Color32;

    pub const BG: Color32 = Color32::from_rgb(25, 26, 31);
    pub const PANEL: Color32 = Color32::from_rgb(25, 26, 31);
    pub const PANEL_ALT: Color32 = Color32::from_rgb(44, 45, 51);
    pub const PANEL_DARK: Color32 = Color32::from_rgb(32, 34, 39);
    /// The menu bar.
    pub const MENU_BAR: Color32 = Color32::from_rgb(18, 18, 21);
    /// The selected ribbon tab / toggled tool.
    pub const ACTIVE_TAB: Color32 = Color32::from_rgb(51, 52, 58);
    pub const DIVIDER: Color32 = Color32::from_rgb(53, 55, 65);
    pub const TEXT: Color32 = Color32::from_rgb(247, 247, 248);
    pub const TEXT_DIM: Color32 = Color32::from_rgb(165, 167, 174);
    pub const ACCENT: Color32 = Color32::from_rgb(51, 95, 255);
    pub const SELECT: Color32 = Color32::from_rgb(25, 153, 255);
    pub const SELECT_BG: Color32 = Color32::from_rgb(38, 62, 120);
    pub const HOVER_BG: Color32 = Color32::from_rgb(44, 45, 51);
    /// 3D hover outline (Studio's "Hover Over Color").
    pub const HOVER_3D: Color32 = Color32::from_rgb(179, 230, 255);
    pub const FAINT_BG: Color32 = Color32::from_rgb(30, 31, 37);
    /// The Device Simulator (sampled from Studio 0.748's captures): its bar,
    /// the bar's pills (light while their menu is open), the device frame's
    /// black and dark grey bodies, its side buttons and side frame, and the
    /// speaker, camera and home button in older bezels.
    pub const DEVICE_BAR_BG: Color32 = Color32::from_rgb(19, 18, 21);
    pub const DEVICE_PILL_BG: Color32 = Color32::from_rgb(40, 42, 47);
    pub const DEVICE_PILL_OPEN_BG: Color32 = Color32::from_rgb(237, 238, 241);
    pub const DEVICE_FRAME_BODY: Color32 = Color32::from_rgb(0, 0, 0);
    pub const DEVICE_FRAME_BODY_GREY: Color32 = Color32::from_rgb(11, 11, 11);
    pub const DEVICE_SIDE_BUTTON: Color32 = Color32::from_rgb(42, 42, 42);
    pub const DEVICE_BEZEL_FEATURE: Color32 = Color32::from_rgb(30, 30, 30);
    /// The size chip in the device dropdown.
    pub const DEVICE_CHIP_BG: Color32 = Color32::from_rgb(44, 46, 52);
    /// Floating toast notification defaults (derived from the theme palette).
    pub const TOAST_BG: Color32 = PANEL;
    pub const TOAST_TEXT: Color32 = TEXT;
    pub const TOAST_ACTION: Color32 = SELECT;
    pub const TOAST_BORDER: Color32 = DIVIDER;
    pub const INFO: Color32 = Color32::from_rgb(143, 180, 255);
    pub const WARN: Color32 = Color32::from_rgb(240, 200, 90);
    pub const ERROR: Color32 = Color32::from_rgb(240, 96, 86);
    pub const SUCCESS: Color32 = Color32::from_rgb(78, 201, 120);
    pub const SELECTION_TEXT: Color32 = Color32::from_rgb(255, 255, 255);
    /// Text and icons drawn on bright accent-colored fills (accent, select,
    /// warn, error, success); [`text_on`] picks it over white when it reads better.
    pub const ON_ACCENT: Color32 = Color32::from_rgb(255, 255, 255);

    pub const CORNER_RADIUS_WINDOW: u8 = 3;
    pub const CORNER_RADIUS_WIDGET: u8 = 2;
    pub const ITEM_SPACING: [f32; 2] = [6.0, 4.0];
    pub const BUTTON_PADDING: [f32; 2] = [6.0, 2.0];
    pub const TAB_BAR_HEIGHT: f32 = 24.0;
    pub const DOCK_SEPARATOR_WIDTH: f32 = 2.0;
}

/// Base light or dark visual appearance of the active UI theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Appearance {
    #[default]
    Dark,
    Light,
}

/// Complete palette and layout metrics applied atomically via [`set_palette`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiThemePalette {
    pub appearance: Appearance,
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub panel_dark: Color32,
    pub menu_bar: Color32,
    pub active_tab: Color32,
    pub divider: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub accent: Color32,
    pub select: Color32,
    pub select_bg: Color32,
    pub hover_bg: Color32,
    pub hover_3d: Color32,
    pub faint_bg: Color32,
    pub info: Color32,
    pub warn: Color32,
    pub error: Color32,
    pub success: Color32,
    pub selection_text: Color32,
    pub on_accent: Color32,
    pub device_bar_bg: Color32,
    pub device_pill_bg: Color32,
    pub device_pill_open_bg: Color32,
    pub device_frame_body: Color32,
    pub device_frame_body_grey: Color32,
    pub device_side_button: Color32,
    pub device_bezel_feature: Color32,
    pub device_chip_bg: Color32,
    pub toast_bg: Color32,
    pub toast_text: Color32,
    pub toast_action: Color32,
    pub toast_border: Color32,
    pub corner_radius_window: u8,
    pub corner_radius_widget: u8,
    pub item_spacing: [f32; 2],
    pub button_padding: [f32; 2],
    pub tab_bar_height: f32,
    pub dock_separator_width: f32,
}

impl UiThemePalette {
    /// Exact default Studio Dark palette.
    pub const fn studio_dark() -> Self {
        Self {
            appearance: Appearance::Dark,
            bg: defaults::BG,
            panel: defaults::PANEL,
            panel_alt: defaults::PANEL_ALT,
            panel_dark: defaults::PANEL_DARK,
            menu_bar: defaults::MENU_BAR,
            active_tab: defaults::ACTIVE_TAB,
            divider: defaults::DIVIDER,
            text: defaults::TEXT,
            text_dim: defaults::TEXT_DIM,
            accent: defaults::ACCENT,
            select: defaults::SELECT,
            select_bg: defaults::SELECT_BG,
            hover_bg: defaults::HOVER_BG,
            hover_3d: defaults::HOVER_3D,
            faint_bg: defaults::FAINT_BG,
            info: defaults::INFO,
            warn: defaults::WARN,
            error: defaults::ERROR,
            success: defaults::SUCCESS,
            selection_text: defaults::SELECTION_TEXT,
            on_accent: defaults::ON_ACCENT,
            device_bar_bg: defaults::DEVICE_BAR_BG,
            device_pill_bg: defaults::DEVICE_PILL_BG,
            device_pill_open_bg: defaults::DEVICE_PILL_OPEN_BG,
            device_frame_body: defaults::DEVICE_FRAME_BODY,
            device_frame_body_grey: defaults::DEVICE_FRAME_BODY_GREY,
            device_side_button: defaults::DEVICE_SIDE_BUTTON,
            device_bezel_feature: defaults::DEVICE_BEZEL_FEATURE,
            device_chip_bg: defaults::DEVICE_CHIP_BG,
            toast_bg: defaults::TOAST_BG,
            toast_text: defaults::TOAST_TEXT,
            toast_action: defaults::TOAST_ACTION,
            toast_border: defaults::TOAST_BORDER,
            corner_radius_window: defaults::CORNER_RADIUS_WINDOW,
            corner_radius_widget: defaults::CORNER_RADIUS_WIDGET,
            item_spacing: defaults::ITEM_SPACING,
            button_padding: defaults::BUTTON_PADDING,
            tab_bar_height: defaults::TAB_BAR_HEIGHT,
            dock_separator_width: defaults::DOCK_SEPARATOR_WIDTH,
        }
    }
}

impl Default for UiThemePalette {
    fn default() -> Self {
        Self::studio_dark()
    }
}

#[inline]
const fn pack(c: Color32) -> u32 {
    u32::from_le_bytes(c.to_array())
}

#[inline]
fn unpack(bits: u32) -> Color32 {
    let [r, g, b, a] = bits.to_le_bytes();
    Color32::from_rgba_premultiplied(r, g, b, a)
}

#[inline]
fn load_color(slot: &AtomicU32) -> Color32 {
    unpack(slot.load(Ordering::Relaxed))
}

#[inline]
fn store_color(slot: &AtomicU32, c: Color32) {
    slot.store(pack(c), Ordering::Relaxed);
}

static APPEARANCE: AtomicU8 = AtomicU8::new(0);
static THEME_REV: AtomicU64 = AtomicU64::new(1);

static SLOT_BG: AtomicU32 = AtomicU32::new(pack(defaults::BG));
static SLOT_PANEL: AtomicU32 = AtomicU32::new(pack(defaults::PANEL));
static SLOT_PANEL_ALT: AtomicU32 = AtomicU32::new(pack(defaults::PANEL_ALT));
static SLOT_PANEL_DARK: AtomicU32 = AtomicU32::new(pack(defaults::PANEL_DARK));
static SLOT_MENU_BAR: AtomicU32 = AtomicU32::new(pack(defaults::MENU_BAR));
static SLOT_ACTIVE_TAB: AtomicU32 = AtomicU32::new(pack(defaults::ACTIVE_TAB));
static SLOT_DIVIDER: AtomicU32 = AtomicU32::new(pack(defaults::DIVIDER));
static SLOT_TEXT: AtomicU32 = AtomicU32::new(pack(defaults::TEXT));
static SLOT_TEXT_DIM: AtomicU32 = AtomicU32::new(pack(defaults::TEXT_DIM));
static SLOT_ACCENT: AtomicU32 = AtomicU32::new(pack(defaults::ACCENT));
static SLOT_SELECT: AtomicU32 = AtomicU32::new(pack(defaults::SELECT));
static SLOT_SELECT_BG: AtomicU32 = AtomicU32::new(pack(defaults::SELECT_BG));
static SLOT_HOVER_BG: AtomicU32 = AtomicU32::new(pack(defaults::HOVER_BG));
static SLOT_HOVER_3D: AtomicU32 = AtomicU32::new(pack(defaults::HOVER_3D));
static SLOT_FAINT_BG: AtomicU32 = AtomicU32::new(pack(defaults::FAINT_BG));
static SLOT_INFO: AtomicU32 = AtomicU32::new(pack(defaults::INFO));
static SLOT_WARN: AtomicU32 = AtomicU32::new(pack(defaults::WARN));
static SLOT_ERROR: AtomicU32 = AtomicU32::new(pack(defaults::ERROR));
static SLOT_SUCCESS: AtomicU32 = AtomicU32::new(pack(defaults::SUCCESS));
static SLOT_SELECTION_TEXT: AtomicU32 = AtomicU32::new(pack(defaults::SELECTION_TEXT));
static SLOT_ON_ACCENT: AtomicU32 = AtomicU32::new(pack(defaults::ON_ACCENT));
static SLOT_DEVICE_BAR_BG: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_BAR_BG));
static SLOT_DEVICE_PILL_BG: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_PILL_BG));
static SLOT_DEVICE_PILL_OPEN_BG: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_PILL_OPEN_BG));
static SLOT_DEVICE_FRAME_BODY: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_FRAME_BODY));
static SLOT_DEVICE_FRAME_BODY_GREY: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_FRAME_BODY_GREY));
static SLOT_DEVICE_SIDE_BUTTON: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_SIDE_BUTTON));
static SLOT_DEVICE_BEZEL_FEATURE: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_BEZEL_FEATURE));
static SLOT_DEVICE_CHIP_BG: AtomicU32 = AtomicU32::new(pack(defaults::DEVICE_CHIP_BG));
static SLOT_TOAST_BG: AtomicU32 = AtomicU32::new(pack(defaults::TOAST_BG));
static SLOT_TOAST_TEXT: AtomicU32 = AtomicU32::new(pack(defaults::TOAST_TEXT));
static SLOT_TOAST_ACTION: AtomicU32 = AtomicU32::new(pack(defaults::TOAST_ACTION));
static SLOT_TOAST_BORDER: AtomicU32 = AtomicU32::new(pack(defaults::TOAST_BORDER));

static SLOT_CORNER_RADIUS_WINDOW: AtomicU8 = AtomicU8::new(defaults::CORNER_RADIUS_WINDOW);
static SLOT_CORNER_RADIUS_WIDGET: AtomicU8 = AtomicU8::new(defaults::CORNER_RADIUS_WIDGET);
static SLOT_ITEM_SPACING_X: AtomicU32 = AtomicU32::new(defaults::ITEM_SPACING[0].to_bits());
static SLOT_ITEM_SPACING_Y: AtomicU32 = AtomicU32::new(defaults::ITEM_SPACING[1].to_bits());
static SLOT_BUTTON_PADDING_X: AtomicU32 = AtomicU32::new(defaults::BUTTON_PADDING[0].to_bits());
static SLOT_BUTTON_PADDING_Y: AtomicU32 = AtomicU32::new(defaults::BUTTON_PADDING[1].to_bits());
static SLOT_TAB_BAR_HEIGHT: AtomicU32 = AtomicU32::new(defaults::TAB_BAR_HEIGHT.to_bits());
static SLOT_DOCK_SEPARATOR_WIDTH: AtomicU32 = AtomicU32::new(defaults::DOCK_SEPARATOR_WIDTH.to_bits());

#[inline]
pub fn bg() -> Color32 {
    load_color(&SLOT_BG)
}
#[inline]
pub fn panel() -> Color32 {
    load_color(&SLOT_PANEL)
}
#[inline]
pub fn panel_alt() -> Color32 {
    load_color(&SLOT_PANEL_ALT)
}
#[inline]
pub fn panel_dark() -> Color32 {
    load_color(&SLOT_PANEL_DARK)
}
#[inline]
pub fn menu_bar() -> Color32 {
    load_color(&SLOT_MENU_BAR)
}
#[inline]
pub fn active_tab() -> Color32 {
    load_color(&SLOT_ACTIVE_TAB)
}
#[inline]
pub fn divider() -> Color32 {
    load_color(&SLOT_DIVIDER)
}
#[inline]
pub fn text() -> Color32 {
    load_color(&SLOT_TEXT)
}
#[inline]
pub fn text_dim() -> Color32 {
    load_color(&SLOT_TEXT_DIM)
}
#[inline]
pub fn accent() -> Color32 {
    load_color(&SLOT_ACCENT)
}
#[inline]
pub fn select() -> Color32 {
    load_color(&SLOT_SELECT)
}
#[inline]
pub fn select_bg() -> Color32 {
    load_color(&SLOT_SELECT_BG)
}
#[inline]
pub fn hover_bg() -> Color32 {
    load_color(&SLOT_HOVER_BG)
}
#[inline]
pub fn hover_3d() -> Color32 {
    load_color(&SLOT_HOVER_3D)
}
#[inline]
pub fn faint_bg() -> Color32 {
    load_color(&SLOT_FAINT_BG)
}
#[inline]
pub fn info() -> Color32 {
    load_color(&SLOT_INFO)
}
#[inline]
pub fn warn() -> Color32 {
    load_color(&SLOT_WARN)
}
#[inline]
pub fn error() -> Color32 {
    load_color(&SLOT_ERROR)
}
#[inline]
pub fn success() -> Color32 {
    load_color(&SLOT_SUCCESS)
}
#[inline]
pub fn selection_text() -> Color32 {
    load_color(&SLOT_SELECTION_TEXT)
}
#[inline]
pub fn on_accent() -> Color32 {
    load_color(&SLOT_ON_ACCENT)
}

/// Text/icon color for content drawn on a solid colored `fill` (accent
/// buttons, toggled tools, warn/error/success badges): white or the theme's
/// [`on_accent`], whichever contrasts more with `fill`.
pub fn text_on(fill: Color32) -> Color32 {
    let on = on_accent();
    if contrast(on, fill) > contrast(Color32::WHITE, fill) { on } else { Color32::WHITE }
}

fn contrast(a: Color32, b: Color32) -> f32 {
    fn lum(c: Color32) -> f32 {
        let lin = |ch: u8| {
            let s = ch as f32 / 255.0;
            if s <= 0.039_28 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}
#[inline]
pub fn device_bar_bg() -> Color32 {
    load_color(&SLOT_DEVICE_BAR_BG)
}
#[inline]
pub fn device_pill_bg() -> Color32 {
    load_color(&SLOT_DEVICE_PILL_BG)
}
#[inline]
pub fn device_pill_open_bg() -> Color32 {
    load_color(&SLOT_DEVICE_PILL_OPEN_BG)
}
#[inline]
pub fn device_frame_body() -> Color32 {
    load_color(&SLOT_DEVICE_FRAME_BODY)
}
#[inline]
pub fn device_frame_body_grey() -> Color32 {
    load_color(&SLOT_DEVICE_FRAME_BODY_GREY)
}
#[inline]
pub fn device_side_button() -> Color32 {
    load_color(&SLOT_DEVICE_SIDE_BUTTON)
}
#[inline]
pub fn device_bezel_feature() -> Color32 {
    load_color(&SLOT_DEVICE_BEZEL_FEATURE)
}
#[inline]
pub fn device_chip_bg() -> Color32 {
    load_color(&SLOT_DEVICE_CHIP_BG)
}
#[inline]
pub fn toast_bg() -> Color32 {
    load_color(&SLOT_TOAST_BG)
}
#[inline]
pub fn toast_text() -> Color32 {
    load_color(&SLOT_TOAST_TEXT)
}
#[inline]
pub fn toast_action() -> Color32 {
    load_color(&SLOT_TOAST_ACTION)
}
#[inline]
pub fn toast_border() -> Color32 {
    load_color(&SLOT_TOAST_BORDER)
}
#[inline]
pub fn corner_radius_window() -> u8 {
    SLOT_CORNER_RADIUS_WINDOW.load(Ordering::Relaxed)
}

/// Active theme appearance (`Dark` or `Light`).
#[inline]
pub fn appearance() -> Appearance {
    match APPEARANCE.load(Ordering::Relaxed) {
        1 => Appearance::Light,
        _ => Appearance::Dark,
    }
}

#[inline]
pub fn is_dark() -> bool {
    appearance() == Appearance::Dark
}

/// Monotonic revision bumped on every [`set_palette`] call.
#[inline]
pub fn rev() -> u64 {
    THEME_REV.load(Ordering::Acquire)
}

/// Reads a snapshot of the active palette.
pub fn palette() -> UiThemePalette {
    UiThemePalette {
        appearance: appearance(),
        bg: bg(),
        panel: panel(),
        panel_alt: panel_alt(),
        panel_dark: panel_dark(),
        menu_bar: menu_bar(),
        active_tab: active_tab(),
        divider: divider(),
        text: text(),
        text_dim: text_dim(),
        accent: accent(),
        select: select(),
        select_bg: select_bg(),
        hover_bg: hover_bg(),
        hover_3d: hover_3d(),
        faint_bg: faint_bg(),
        info: info(),
        warn: warn(),
        error: error(),
        success: success(),
        selection_text: selection_text(),
        on_accent: on_accent(),
        device_bar_bg: device_bar_bg(),
        device_pill_bg: device_pill_bg(),
        device_pill_open_bg: device_pill_open_bg(),
        device_frame_body: device_frame_body(),
        device_frame_body_grey: device_frame_body_grey(),
        device_side_button: device_side_button(),
        device_bezel_feature: device_bezel_feature(),
        device_chip_bg: device_chip_bg(),
        toast_bg: toast_bg(),
        toast_text: toast_text(),
        toast_action: toast_action(),
        toast_border: toast_border(),
        corner_radius_window: SLOT_CORNER_RADIUS_WINDOW.load(Ordering::Relaxed),
        corner_radius_widget: SLOT_CORNER_RADIUS_WIDGET.load(Ordering::Relaxed),
        item_spacing: [
            f32::from_bits(SLOT_ITEM_SPACING_X.load(Ordering::Relaxed)),
            f32::from_bits(SLOT_ITEM_SPACING_Y.load(Ordering::Relaxed)),
        ],
        button_padding: [
            f32::from_bits(SLOT_BUTTON_PADDING_X.load(Ordering::Relaxed)),
            f32::from_bits(SLOT_BUTTON_PADDING_Y.load(Ordering::Relaxed)),
        ],
        tab_bar_height: f32::from_bits(SLOT_TAB_BAR_HEIGHT.load(Ordering::Relaxed)),
        dock_separator_width: f32::from_bits(SLOT_DOCK_SEPARATOR_WIDTH.load(Ordering::Relaxed)),
    }
}

/// Replaces all active UI theme tokens and bumps [`rev()`].
pub fn set_palette(p: &UiThemePalette) -> u64 {
    APPEARANCE.store(
        match p.appearance {
            Appearance::Dark => 0,
            Appearance::Light => 1,
        },
        Ordering::Relaxed,
    );
    store_color(&SLOT_BG, p.bg);
    store_color(&SLOT_PANEL, p.panel);
    store_color(&SLOT_PANEL_ALT, p.panel_alt);
    store_color(&SLOT_PANEL_DARK, p.panel_dark);
    store_color(&SLOT_MENU_BAR, p.menu_bar);
    store_color(&SLOT_ACTIVE_TAB, p.active_tab);
    store_color(&SLOT_DIVIDER, p.divider);
    store_color(&SLOT_TEXT, p.text);
    store_color(&SLOT_TEXT_DIM, p.text_dim);
    store_color(&SLOT_ACCENT, p.accent);
    store_color(&SLOT_SELECT, p.select);
    store_color(&SLOT_SELECT_BG, p.select_bg);
    store_color(&SLOT_HOVER_BG, p.hover_bg);
    store_color(&SLOT_HOVER_3D, p.hover_3d);
    store_color(&SLOT_FAINT_BG, p.faint_bg);
    store_color(&SLOT_INFO, p.info);
    store_color(&SLOT_WARN, p.warn);
    store_color(&SLOT_ERROR, p.error);
    store_color(&SLOT_SUCCESS, p.success);
    store_color(&SLOT_SELECTION_TEXT, p.selection_text);
    store_color(&SLOT_ON_ACCENT, p.on_accent);
    store_color(&SLOT_DEVICE_BAR_BG, p.device_bar_bg);
    store_color(&SLOT_DEVICE_PILL_BG, p.device_pill_bg);
    store_color(&SLOT_DEVICE_PILL_OPEN_BG, p.device_pill_open_bg);
    store_color(&SLOT_DEVICE_FRAME_BODY, p.device_frame_body);
    store_color(&SLOT_DEVICE_FRAME_BODY_GREY, p.device_frame_body_grey);
    store_color(&SLOT_DEVICE_SIDE_BUTTON, p.device_side_button);
    store_color(&SLOT_DEVICE_BEZEL_FEATURE, p.device_bezel_feature);
    store_color(&SLOT_DEVICE_CHIP_BG, p.device_chip_bg);
    store_color(&SLOT_TOAST_BG, p.toast_bg);
    store_color(&SLOT_TOAST_TEXT, p.toast_text);
    store_color(&SLOT_TOAST_ACTION, p.toast_action);
    store_color(&SLOT_TOAST_BORDER, p.toast_border);

    SLOT_CORNER_RADIUS_WINDOW.store(p.corner_radius_window, Ordering::Relaxed);
    SLOT_CORNER_RADIUS_WIDGET.store(p.corner_radius_widget, Ordering::Relaxed);
    SLOT_ITEM_SPACING_X.store(p.item_spacing[0].to_bits(), Ordering::Relaxed);
    SLOT_ITEM_SPACING_Y.store(p.item_spacing[1].to_bits(), Ordering::Relaxed);
    SLOT_BUTTON_PADDING_X.store(p.button_padding[0].to_bits(), Ordering::Relaxed);
    SLOT_BUTTON_PADDING_Y.store(p.button_padding[1].to_bits(), Ordering::Relaxed);
    SLOT_TAB_BAR_HEIGHT.store(p.tab_bar_height.to_bits(), Ordering::Relaxed);
    SLOT_DOCK_SEPARATOR_WIDTH.store(p.dock_separator_width.to_bits(), Ordering::Relaxed);

    THEME_REV.fetch_add(1, Ordering::Release) + 1
}

pub fn apply(ctx: &egui::Context) {
    let app = appearance();
    let egui_theme = match app {
        Appearance::Dark => egui::Theme::Dark,
        Appearance::Light => egui::Theme::Light,
    };
    // eframe can report the system theme after app creation. Select our
    // theme before customizing it so later frames keep using it.
    ctx.set_theme(egui_theme);
    let mut style = (*ctx.global_style()).clone();
    let v = &mut style.visuals;
    *v = match app {
        Appearance::Dark => egui::Visuals::dark(),
        Appearance::Light => egui::Visuals::light(),
    };
    v.panel_fill = panel();
    v.window_fill = panel();
    v.extreme_bg_color = panel_dark();
    v.faint_bg_color = faint_bg();
    v.override_text_color = Some(text());
    v.selection.bg_fill = select_bg();
    v.selection.stroke = Stroke::new(1.0, select());
    v.hyperlink_color = accent();
    let win_r = SLOT_CORNER_RADIUS_WINDOW.load(Ordering::Relaxed);
    v.window_corner_radius = CornerRadius::same(win_r);
    v.menu_corner_radius = CornerRadius::same(win_r);
    // Studio's menus and tooltips sit flat on the view (no drop shadow).
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.window_stroke = Stroke::new(1.0, divider());
    v.widgets.noninteractive.bg_fill = panel_dark();
    v.widgets.noninteractive.weak_bg_fill = panel_dark();
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, divider());
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, text());
    v.widgets.inactive.weak_bg_fill = panel_alt();
    v.widgets.inactive.bg_fill = panel_alt();
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, text());
    v.widgets.hovered.weak_bg_fill = hover_bg();
    v.widgets.hovered.bg_fill = hover_bg();
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, divider());
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, text());
    v.widgets.active.weak_bg_fill = select_bg();
    v.widgets.active.bg_fill = select_bg();
    v.widgets.active.bg_stroke = Stroke::new(1.0, select());
    v.widgets.active.fg_stroke = Stroke::new(1.0, selection_text());
    v.widgets.open.bg_fill = menu_bar();
    v.widgets.open.weak_bg_fill = menu_bar();
    v.widgets.open.bg_stroke = Stroke::new(1.0, divider());
    v.widgets.open.fg_stroke = Stroke::new(1.0, text());
    let wid_r = SLOT_CORNER_RADIUS_WIDGET.load(Ordering::Relaxed);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(wid_r);
    }
    style.spacing.item_spacing = egui::vec2(
        f32::from_bits(SLOT_ITEM_SPACING_X.load(Ordering::Relaxed)),
        f32::from_bits(SLOT_ITEM_SPACING_Y.load(Ordering::Relaxed)),
    );
    // Studio's menus and panels appear at once (no fades).
    style.animation_time = 0.0;
    style.spacing.button_padding = egui::vec2(
        f32::from_bits(SLOT_BUTTON_PADDING_X.load(Ordering::Relaxed)),
        f32::from_bits(SLOT_BUTTON_PADDING_Y.load(Ordering::Relaxed)),
    );
    // Studio's scroll bars take their own strip beside the content (Qt);
    // egui's default floats them over it, covering the right edge of rows
    // (values, checkboxes, buttons) so they can't be clicked.
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    ctx.set_global_style(style);
}

pub fn dock_style(style: &egui::Style) -> egui_dock::Style {
    let mut s = egui_dock::Style::from_egui(style);
    let tab_rounding = CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 };
    s.tab_bar.bg_fill = panel_dark();
    s.tab_bar.hline_color = divider();
    s.tab_bar.height = f32::from_bits(SLOT_TAB_BAR_HEIGHT.load(Ordering::Relaxed));
    // Compact left-aligned tabs by default; single docked tool panels override
    // this per leaf to keep Studio's full-width centred title bar.
    s.tab_bar.fill_tab_bar = false;
    s.tab.spacing = 2.0;
    s.tab.active.bg_fill = active_tab();
    s.tab.active.text_color = text();
    s.tab.active.outline_color = divider();
    s.tab.active.corner_radius = tab_rounding;
    s.tab.focused.bg_fill = active_tab();
    s.tab.focused.text_color = text();
    s.tab.focused.outline_color = divider();
    s.tab.focused.corner_radius = tab_rounding;
    s.tab.inactive.bg_fill = Color32::TRANSPARENT;
    s.tab.inactive.text_color = text_dim();
    s.tab.inactive.outline_color = Color32::TRANSPARENT;
    s.tab.inactive.corner_radius = tab_rounding;
    s.tab.hovered.bg_fill = hover_bg();
    s.tab.hovered.text_color = text();
    s.tab.hovered.outline_color = Color32::TRANSPARENT;
    s.tab.hovered.corner_radius = tab_rounding;
    s.tab.active_with_kb_focus = s.tab.active.clone();
    s.tab.focused_with_kb_focus = s.tab.focused.clone();
    s.tab.inactive_with_kb_focus = s.tab.inactive.clone();
    s.tab.tab_body.bg_fill = panel();
    s.tab.tab_body.inner_margin = egui::Margin::same(4);
    s.separator.width = f32::from_bits(SLOT_DOCK_SEPARATOR_WIDTH.load(Ordering::Relaxed));
    if cfg!(any(target_os = "ios", target_os = "android"))
        || rustudio_core::rustudio_settings::touch_device()
    {
        // Keep the full-height touch hit strip thin (~9dp total, ~2.5dp overhang
        // per side) so it stays completely clear of Explorer's expand chevrons
        // (+5..23dp); `egui_dock::show_separator` provides a centered 32×52dp
        // touch grab notch for comfortable panel resizing.
        s.separator.width = s.separator.width.max(4.0);
        s.separator.extra_interact_width = 5.0;
        // On touch devices, 5 small center dock-widget icons get buried under a
        // finger and make tab-docking nearly impossible. HighlightedAreas with
        // a generous center coverage lets dragging into the middle of a panel
        // (or onto its tab bar) reliably dock as a tab, while dragging near the
        // outer 22% edges splits.
        s.overlay.overlay_type = egui_dock::OverlayType::HighlightedAreas;
        s.overlay.feel.center_drop_coverage = 0.56;
        s.overlay.feel.window_drop_coverage = 0.56;
    }
    s.separator.color_idle = divider();
    s.separator.color_hovered = accent();
    s.separator.color_dragged = select();
    s.overlay.selection_color = accent().gamma_multiply(0.4);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Serialize tests that mutate process-global theme atomics.
    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn studio_style_survives_system_theme_changes() {
        let _g = LOCK.lock().unwrap();
        set_palette(&UiThemePalette::studio_dark());

        let ctx = egui::Context::default();
        apply(&ctx);

        for system_theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let input = egui::RawInput {
                system_theme: Some(system_theme),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                assert_eq!(ctx.theme(), egui::Theme::Dark);
                assert!(ui.visuals().dark_mode);
                assert_eq!(ui.visuals().widgets.inactive.bg_fill, defaults::PANEL_ALT);
                assert_eq!(ui.visuals().widgets.open.weak_bg_fill, defaults::MENU_BAR);
                assert_eq!(ui.visuals().widgets.noninteractive.bg_fill, defaults::PANEL_DARK);
                assert_eq!(ui.visuals().window_stroke.color, defaults::DIVIDER);
                assert_eq!(ui.visuals().override_text_color, Some(defaults::TEXT));
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn set_palette_updates_tokens_rev_and_light_appearance() {
        let _g = LOCK.lock().unwrap();
        let before = rev();
        let mut light = UiThemePalette::studio_dark();
        light.appearance = Appearance::Light;
        light.bg = Color32::from_rgb(244, 245, 247);
        light.panel = Color32::from_rgb(255, 255, 255);
        light.text = Color32::from_rgb(27, 29, 34);
        light.accent = Color32::from_rgb(29, 91, 255);

        let after = set_palette(&light);
        assert!(after > before);
        assert_eq!(rev(), after);
        assert_eq!(appearance(), Appearance::Light);
        assert!(!is_dark());
        assert_eq!(bg(), Color32::from_rgb(244, 245, 247));
        assert_eq!(panel(), Color32::from_rgb(255, 255, 255));
        assert_eq!(text(), Color32::from_rgb(27, 29, 34));
        assert_eq!(accent(), Color32::from_rgb(29, 91, 255));

        let ctx = egui::Context::default();
        apply(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(ctx.theme(), egui::Theme::Light);
            assert!(!ui.visuals().dark_mode);
            assert_eq!(ui.visuals().panel_fill, Color32::from_rgb(255, 255, 255));
            assert_eq!(ui.visuals().override_text_color, Some(Color32::from_rgb(27, 29, 34)));
        });
        output.textures_delta.clear();

        // Restore Studio Dark default for subsequent tests.
        let restored = set_palette(&UiThemePalette::studio_dark());
        assert!(restored > after);
        assert_eq!(appearance(), Appearance::Dark);
        assert_eq!(bg(), defaults::BG);
    }

    #[test]
    fn touch_device_dock_style_widens_panel_resize_handles() {
        let _g = LOCK.lock().unwrap();
        let prev = rustudio_core::rustudio_settings::touch_device();
        let style_src = egui::Style::default();

        rustudio_core::rustudio_settings::set_touch_device(true);
        let touch_dock = dock_style(&style_src);
        assert!(
            touch_dock.separator.width >= 4.0,
            "touch dock separator visual width should be >= 4.0, got {}",
            touch_dock.separator.width
        );
        assert!(
            (touch_dock.separator.extra_interact_width - 5.0).abs() < 1e-3,
            "touch dock separator interact width should be 5.0 (thin full-height strip), got {}",
            touch_dock.separator.extra_interact_width
        );

        rustudio_core::rustudio_settings::set_touch_device(prev);
    }
}
