//! Opt-in touch-first, fully customizable Mobile Studio UI + Edit-mode dynamic fly pad.
//!
//! Features:
//! - Layout-driven floating HUD (`MobileLayoutConfig`) with independent Landscape
//!   & Portrait placements, per-widget scale/opacity/visibility, custom bars, and
//!   user-created custom dropdown menus.
//! - Direct-manipulation visual HUD Customizer ("Customize UI"): drag widgets anywhere
//!   with 8dp grid & center-snap guides, drag corner handles to scale, drag the joystick's
//!   outer capture handle to resize its touch zone, edit items & dropdowns visually,
//!   switch starter presets, and safely export/share/import `RSTUI1:...` share codes or JSON.
//! - Multi-select Box Select mode + tap-to-add toggle, Double-Tap to Focus, and
//!   Long-Press Quick Context Popover (part actions or empty-space Insert Here).
//! - Native Android haptic feedback (`Tick`, `Click`, `Heavy`, `Double`).

use std::collections::HashMap;

use egui::{
    Align2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use glam::Vec3;
use rbx_dom_weak::types::Ref;
use rustudio_core::mobile_layout::{
    ImportPreview, LayoutPreset, MenuItem, MobileAction, MobileLayoutConfig, WidgetKind,
    WidgetPlacement, ALLOWED_CUSTOM_ICONS,
};

use crate::android_bridge::{self, HapticKind};
use crate::app::{Editor, Tool};
use rustudio_engine::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileDrawer {
    Explorer,
    Properties,
    Output,
    Toolbox,
    Terrain,
    Scripts,
    Anim,
    BeeAnimate,
    Plugins,
    Assets,
    Assistant,
    Rigs,
    Profiler,
    Controller,
}

impl MobileDrawer {
    pub const ALL: [Self; 14] = [
        Self::Explorer,
        Self::Properties,
        Self::Output,
        Self::Toolbox,
        Self::Terrain,
        Self::Scripts,
        Self::Anim,
        Self::BeeAnimate,
        Self::Plugins,
        Self::Assets,
        Self::Assistant,
        Self::Rigs,
        Self::Profiler,
        Self::Controller,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Explorer => "Explorer",
            Self::Properties => "Props",
            Self::Output => "Output",
            Self::Toolbox => "Toolbox",
            Self::Terrain => "Terrain",
            Self::Scripts => "Scripts",
            Self::Anim => "Anim",
            Self::BeeAnimate => "Clip+",
            Self::Plugins => "Plugins",
            Self::Assets => "Assets",
            Self::Assistant => "AI",
            Self::Rigs => "Rigs",
            Self::Profiler => "Perf",
            Self::Controller => "Pad",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Explorer => "Explorer",
            Self::Properties => "Properties",
            Self::Output => "Output & Command Bar",
            Self::Toolbox => "Toolbox",
            Self::Terrain => "Terrain Editor",
            Self::Scripts => "Script Editor",
            Self::Anim => "Animation Editor",
            Self::BeeAnimate => "Clip Editor+",
            Self::Plugins => "Plugins",
            Self::Assets => "Asset Manager",
            Self::Assistant => "AI Assistant",
            Self::Rigs => "Rig Builder",
            Self::Profiler => "MicroProfiler",
            Self::Controller => "Controller Emulator",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Explorer => "list-tree",
            Self::Properties => "list-details",
            Self::Output => "terminal",
            Self::Toolbox => "package",
            Self::Terrain => "mountain",
            Self::Scripts => "file-code",
            Self::Anim => "movie",
            Self::BeeAnimate => "rs-bee-animate",
            Self::Plugins => "puzzle",
            Self::Assets => "folders",
            Self::Assistant => "sparkles",
            Self::Rigs => "user-plus",
            Self::Profiler => "activity",
            Self::Controller => "rs-virtual-controller",
        }
    }

    /// Timeline/graph-heavy panels that open as a wide bottom sheet in landscape
    /// (keeping the 3D viewport visible above and the Panels Dock accessible on
    /// the right) instead of a narrow right sidebar.
    pub fn is_wide_bottom_in_landscape(self) -> bool {
        matches!(self, Self::Anim | Self::BeeAnimate | Self::Profiler)
    }

    fn from_action(a: MobileAction) -> Option<Self> {
        match a {
            MobileAction::DrawerExplorer => Some(Self::Explorer),
            MobileAction::DrawerProps => Some(Self::Properties),
            MobileAction::DrawerOutput => Some(Self::Output),
            MobileAction::DrawerToolbox => Some(Self::Toolbox),
            MobileAction::DrawerTerrain => Some(Self::Terrain),
            MobileAction::DrawerScripts => Some(Self::Scripts),
            MobileAction::DrawerAnim => Some(Self::Anim),
            MobileAction::DrawerBeeAnimate => Some(Self::BeeAnimate),
            MobileAction::DrawerPlugins => Some(Self::Plugins),
            MobileAction::DrawerAssets => Some(Self::Assets),
            MobileAction::DrawerAssistant => Some(Self::Assistant),
            MobileAction::DrawerRigs => Some(Self::Rigs),
            MobileAction::DrawerProfiler => Some(Self::Profiler),
            MobileAction::DrawerController => Some(Self::Controller),
            _ => None,
        }
    }
}

/// Quick popover shown when long-pressing the 3D viewport on touchscreens.
#[derive(Debug, Clone)]
pub struct TouchContextPopover {
    pub screen_pos: Pos2,
    pub hit_part: Option<Ref>,
    pub world_pos: Vec3,
}

/// Lifecycle of a single touch hold gesture for the Quick Context Popover.
/// Once a touch drifts >12dp or enters multi-touch/drag, it transitions to
/// `Cancelled` until lifted so pausing mid-camera-drag never re-arms the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LongPressPhase {
    Pending,
    Fired,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZoneDragEdge {
    Move,
    North,
    South,
    West,
    East,
    NorthWest,
    NorthEast,
    SouthWest,
    SouthEast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditDragKind {
    Move,
    Scale,
    Zone(ZoneDragEdge),
}

#[derive(Debug, Clone)]
pub(crate) struct DesktopFlyDrag {
    pub gizmo_idx: u8,
    pub kind: EditDragKind,
    pub start_pointer: Pos2,
    pub start_rect: Rect,
    pub start_zone: Rect,
    pub start_scale: f32,
}

#[derive(Debug, Clone)]
struct HudDragEdit {
    widget_id: String,
    kind: EditDragKind,
    start_pointer: Pos2,
    start_rect: Rect,
    start_zone: Rect,
    start_scale: f32,
    snapped_center_x: bool,
    snapped_center_y: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MobileMenuTab {
    #[default]
    Place,
    Controls,
    Display,
}

#[derive(Debug, Clone)]
struct MobileAnims {
    menu: f32,
    insert: f32,
    drawer: f32,
    last_drawer: Option<MobileDrawer>,
    dropdown: f32,
    last_dropdown: Option<(String, Pos2)>,
    context: f32,
    last_context: Option<TouchContextPopover>,
    box_select: f32,
    selection_bar: f32,
    customizer: f32,
    hud_hide: f32,
    menu_tab_pos: f32,
    toggle_haptics: f32,
    toggle_double_tap: f32,
    toggle_long_press: f32,
    toggle_virtual_cursor: f32,
    toggle_virtual_keyboard: f32,
    toggle_classic_thumbstick: f32,
    toggle_rotation_lock: f32,
}

impl MobileAnims {
    fn new(
        layout: &MobileLayoutConfig,
        virtual_cursor_enabled: bool,
        virtual_keyboard_enabled: bool,
    ) -> Self {
        #[cfg(test)]
        let classic_stick = crate::viewport::gizmo_tests::test_classic_thumbstick_override()
            .unwrap_or_else(rustudio_core::rustudio_settings::classic_thumbstick);
        #[cfg(not(test))]
        let classic_stick = rustudio_core::rustudio_settings::classic_thumbstick();
        Self {
            menu: 0.0,
            insert: 0.0,
            drawer: 0.0,
            last_drawer: None,
            dropdown: 0.0,
            last_dropdown: None,
            context: 0.0,
            last_context: None,
            box_select: 0.0,
            selection_bar: 0.0,
            customizer: 0.0,
            hud_hide: 0.0,
            menu_tab_pos: 0.0,
            toggle_haptics: if layout.haptics_enabled { 1.0 } else { 0.0 },
            toggle_double_tap: if layout.double_tap_focus { 1.0 } else { 0.0 },
            toggle_long_press: if layout.long_press_menu { 1.0 } else { 0.0 },
            toggle_virtual_cursor: if virtual_cursor_enabled { 1.0 } else { 0.0 },
            toggle_virtual_keyboard: if virtual_keyboard_enabled { 1.0 } else { 0.0 },
            toggle_classic_thumbstick: if classic_stick { 1.0 } else { 0.0 },
            toggle_rotation_lock: if android_bridge::orientation_mode() == 3 { 1.0 } else { 0.0 },
        }
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

#[inline]
fn step_anim(val: &mut f32, open: bool, dt: f32, open_dur: f32, close_dur: f32) -> bool {
    let target = if open { 1.0 } else { 0.0 };
    let dur = if open { open_dur } else { close_dur }.max(0.01);
    let diff = target - *val;
    if diff.abs() <= 0.004 {
        *val = target;
        return false;
    }
    let step = (dt / dur).min(1.0);
    if diff > 0.0 {
        *val = (*val + step).min(1.0);
    } else {
        *val = (*val - step).max(0.0);
    }
    (*val - target).abs() > 0.004
}

#[inline]
fn damp_anim(val: &mut f32, target: f32, dt: f32, speed: f32) -> bool {
    let diff = target - *val;
    if diff.abs() <= 0.003 {
        *val = target;
        return false;
    }
    let k = 1.0 - (-speed * dt).exp();
    *val += diff * k;
    (target - *val).abs() > 0.003
}

#[inline]
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let u = |x: u8, y: u8| ((x as f32) + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(u(a.r(), b.r()), u(a.g(), b.g()), u(a.b(), b.b()), u(a.a(), b.a()))
}

/// Computes a smooth off-screen slide delta toward a widget's nearest screen edge
/// as `hide` animates from `0.0` (visible) to `1.0` (hidden off-screen).
fn hud_hide_offset(
    pl: &WidgetPlacement,
    pos: Pos2,
    size: [f32; 2],
    screen: Rect,
    horizontal: bool,
    hide: f32,
) -> Vec2 {
    if hide <= 0.001 {
        return Vec2::ZERO;
    }
    use rustudio_core::mobile_layout::{AnchorH, AnchorV};
    let pad = 24.0;
    let dx_left = -(pos.x + size[0] + pad - screen.min.x);
    let dx_right = screen.max.x + pad - pos.x;
    let dy_top = -(pos.y + size[1] + pad - screen.min.y);
    let dy_bot = screen.max.y + pad - pos.y;
    let raw = match (pl.anchor_h, pl.anchor_v) {
        (AnchorH::Right, _) if !horizontal => Vec2::new(dx_right, 0.0),
        (AnchorH::Left, _) if !horizontal => Vec2::new(dx_left, 0.0),
        (_, AnchorV::Top) => Vec2::new(0.0, dy_top),
        (AnchorH::Center, AnchorV::Bottom) => Vec2::new(0.0, dy_bot),
        (AnchorH::Left, AnchorV::Bottom) => Vec2::new(dx_left, dy_bot * 0.35),
        (AnchorH::Right, AnchorV::Bottom) => Vec2::new(dx_right, dy_bot * 0.35),
        (AnchorH::Left, AnchorV::Center) => Vec2::new(dx_left, 0.0),
        (AnchorH::Right, AnchorV::Center) => Vec2::new(dx_right, 0.0),
        (AnchorH::Center, AnchorV::Center) => Vec2::new(0.0, dy_bot),
    };
    raw * hide
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolSettingsPopover {
    MoveInc,
    RotInc,
    Material,
    InsertPart,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActionToastTone {
    Neutral,
    Success,
    Warning,
}

pub struct ActionToast {
    pub icon: &'static str,
    pub text: String,
    pub tone: ActionToastTone,
    pub shown_at: rustudio_core::time::Instant,
    pub duration_s: f32,
}

/// Returns `(opacity, y_offset_dp)` for the floating top action toast, or `None` once expired.
fn action_toast_anim(elapsed_s: f32, duration_s: f32) -> Option<(f32, f32)> {
    const FADE_IN_S: f32 = 0.12;
    const FADE_OUT_S: f32 = 0.28;
    let total = duration_s.max(FADE_IN_S + FADE_OUT_S);
    if elapsed_s < 0.0 {
        return Some((0.0, -10.0));
    }
    if elapsed_s >= total {
        return None;
    }
    if elapsed_s < FADE_IN_S {
        let e = ease_out_cubic(elapsed_s / FADE_IN_S);
        Some((e, -(1.0 - e) * 10.0))
    } else if elapsed_s > total - FADE_OUT_S {
        let t = ((elapsed_s - (total - FADE_OUT_S)) / FADE_OUT_S).clamp(0.0, 1.0);
        let e = 1.0 - ease_out_cubic(t);
        Some((e, -t * 6.0))
    } else {
        Some((1.0, 0.0))
    }
}

#[derive(Default)]
pub struct TwoFingerTapUndo {
    started: Option<f64>,
    touches: Vec<(egui::TouchId, Pos2)>,
    max_fingers: usize,
    invalidated: bool,
}

impl TwoFingerTapUndo {
    const MAX_DURATION_S: f64 = 0.30;
    const MAX_STAGGER_S: f64 = 0.18;
    const MAX_DRIFT_DP: f32 = 22.0;

    pub fn cancel(&mut self) {
        self.started = None;
        self.touches.clear();
        self.max_fingers = 0;
        self.invalidated = false;
    }

    pub fn invalidate(&mut self) {
        if self.started.is_some() || !self.touches.is_empty() {
            self.invalidated = true;
        }
    }

    pub fn on_start(&mut self, id: egui::TouchId, pos: Pos2, now: f64) {
        if self.touches.iter().any(|(tid, _)| *tid == id) {
            return;
        }
        if self.started.is_none() {
            self.started = Some(now);
            self.max_fingers = 0;
            self.invalidated = false;
        } else if self.started.is_some_and(|t0| now - t0 > Self::MAX_STAGGER_S)
            || self.max_fingers >= 2
        {
            self.invalidated = true;
        }
        self.touches.push((id, pos));
        self.max_fingers = self.max_fingers.max(self.touches.len());
        if self.max_fingers > 2 {
            self.invalidated = true;
        }
    }

    pub fn on_move(&mut self, id: egui::TouchId, pos: Pos2) {
        if let Some((_, origin)) = self.touches.iter().find(|(tid, _)| *tid == id) {
            if pos.distance(*origin) > Self::MAX_DRIFT_DP {
                self.invalidated = true;
            }
        }
    }

    pub fn on_end(&mut self, id: egui::TouchId, cancelled: bool, now: f64) -> bool {
        let before = self.touches.len();
        self.touches.retain(|(tid, _)| *tid != id);
        if before == self.touches.len() {
            return false;
        }
        if cancelled {
            self.invalidated = true;
        }
        if self.touches.is_empty() {
            let fired = !self.invalidated
                && self.max_fingers == 2
                && self
                    .started
                    .is_some_and(|t0| now >= t0 && (now - t0) <= Self::MAX_DURATION_S);
            self.cancel();
            return fired;
        }
        false
    }
}

/// Evaluated thumbstick deflection for the Roblox-style Edit-mode fly pad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ThumbstickSample {
    /// Visual knob offset from anchor center (elastically clamped past the rim).
    pub knob_offset: Vec2,
    /// Unit push direction (`Vec2::ZERO` inside micro-jitter deadzone).
    pub dir: Vec2,
    /// Continuous speed magnitude (`0.0..=1.0` inside rim, `1.0..=2.5` in turbo).
    pub magnitude: f32,
    /// True when pulled past the outer rim into smooth turbo speed.
    pub turbo: bool,
}

/// Evaluates a Roblox-style DynamicThumbstick offset with micro-jitter filtering,
/// smooth quadratic proportional precision inside the rim, and ease-out turbo
/// acceleration past the rim.
pub(crate) fn evaluate_thumbstick(offset: Vec2, pad_r: f32) -> ThumbstickSample {
    let r = pad_r.max(1.0);
    let len = offset.length();
    let raw = len / r;
    let max_vis = r * 1.10;
    let knob_offset = if len > max_vis {
        offset * (max_vis / len)
    } else {
        offset
    };
    const MICRO_EPS: f32 = 0.015;
    if raw <= MICRO_EPS || len <= 1e-4 {
        return ThumbstickSample {
            knob_offset,
            dir: Vec2::ZERO,
            magnitude: 0.0,
            turbo: false,
        };
    }
    let dir = offset / len;
    if raw <= 1.0 {
        let t = ((raw - MICRO_EPS) / (1.0 - MICRO_EPS)).clamp(0.0, 1.0);
        let mag = t * (0.15 + 0.85 * t);
        ThumbstickSample {
            knob_offset,
            dir,
            magnitude: mag,
            turbo: false,
        }
    } else {
        let bt = ((raw - 1.0) / 0.50).clamp(0.0, 1.0);
        let mag = 1.0 + 1.5 * bt * (2.0 - bt);
        ThumbstickSample {
            knob_offset,
            dir,
            magnitude: mag,
            turbo: true,
        }
    }
}

/// Roblox CoreGui `TouchThumbstick` (`PlayerModule/ControlModule/TouchThumbstick.lua`
/// & `ClassicThumbstick.lua`) scaled radial deadzone constant (`local deadZone = 0.05`).
pub(crate) const CLASSIC_THUMBSTICK_DEADZONE: f32 = 0.05;

/// 1:1 Rust port of Roblox CoreGui `TouchThumbstick:DoMove` + `MoveStick`:
/// - `maxLength = thumbstickFrame.AbsoluteSize.X / 2` (`pad_r`)
/// - Visual knob center (`StickImage`, size `thumbstickSize / 2`) clamped to `min(length, maxLength)`
/// - Scaled radial deadzone `0.05`: below `0.05` returns zero; above maps linearly
///   `unit * min(1, (mag - 0.05) / (1 - 0.05))` with no turbo or nonlinear curve.
pub(crate) fn evaluate_classic_thumbstick(direction: Vec2, pad_r: f32) -> ThumbstickSample {
    let max_length = pad_r.max(1.0);
    let length = direction.length();
    let knob_offset = if length > max_length {
        direction * (max_length / length)
    } else {
        direction
    };
    let input_axis_mag = length / max_length;
    if input_axis_mag < CLASSIC_THUMBSTICK_DEADZONE || length <= 1e-6 {
        return ThumbstickSample {
            knob_offset,
            dir: Vec2::ZERO,
            magnitude: 0.0,
            turbo: false,
        };
    }
    let dir = direction / length;
    let magnitude = ((input_axis_mag - CLASSIC_THUMBSTICK_DEADZONE)
        / (1.0 - CLASSIC_THUMBSTICK_DEADZONE))
        .clamp(0.0, 1.0);
    ThumbstickSample {
        knob_offset,
        dir,
        magnitude,
        turbo: false,
    }
}

/// GPU-cached 1:1 Roblox CoreGui `TouchThumbstick` sprites (`OuterImage` 220×220
/// and `StickImage` 111×111 cropped from `rbxasset://textures/ui/TouchControlsSheet.png`,
/// with an identical procedural fallback when Studio content is not yet installed).
struct ClassicThumbstickSprites {
    outer: egui::TextureHandle,
    stick: egui::TextureHandle,
    from_sheet: bool,
    last_probe_s: f64,
}

/// Crops `OuterImage` `(0, 0, 220, 220)` and `StickImage` `(220, 0, 111, 111)`
/// from Roblox's `TouchControlsSheet.png` bytes.
pub(crate) fn decode_touch_controls_sheet_sprites(
    bytes: &[u8],
) -> Option<(egui::ColorImage, egui::ColorImage)> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w < 331 || h < 220 {
        return None;
    }
    let crop = |x0: u32, y0: u32, cw: u32, ch: u32| -> egui::ColorImage {
        let mut buf = Vec::with_capacity((cw * ch * 4) as usize);
        let raw = rgba.as_raw();
        let stride = (w * 4) as usize;
        for y in y0..(y0 + ch) {
            let start = (y as usize) * stride + (x0 as usize) * 4;
            buf.extend_from_slice(&raw[start..start + (cw as usize) * 4]);
        }
        egui::ColorImage::from_rgba_unmultiplied([cw as usize, ch as usize], &buf)
    };
    Some((crop(0, 0, 220, 220), crop(220, 0, 111, 111)))
}

/// Pixel-accurate procedural replica of `TouchControlsSheet.png` `OuterImage`
/// `(0, 0, 220, 220)` used only if Studio content has not been unpacked yet.
pub(crate) fn synthesize_classic_outer_image() -> egui::ColorImage {
    const N: usize = 220;
    let c = (N as f32 - 1.0) * 0.5;
    let rad = c;
    let mut px = vec![0u8; N * N * 4];
    for y in 0..N {
        let dy = y as f32 - c;
        let ny = (dy / rad).clamp(-1.0, 1.0);
        for x in 0..N {
            let dx = x as f32 - c;
            let r = dx.hypot(dy) / rad;
            if r < 0.50 || r > 1.005 {
                continue;
            }
            let (rgb, alpha) = if r < 0.905 {
                // Soft translucent dark inner drop-shadow vignette
                let t = ((r - 0.50) / (0.905 - 0.50)).clamp(0.0, 1.0);
                let g = (78.0 * (1.0 - t) + 18.0 * t).round().clamp(0.0, 255.0);
                let a = (72.0 * t * t).round().clamp(0.0, 255.0);
                (g as u8, a as u8)
            } else {
                // Metallic beveled grey ring matching TouchControlsSheet.png
                let ring_t = ((r - 0.905) / (1.0 - 0.905)).clamp(0.0, 1.0);
                let inner_lip = (1.0 - (ring_t / 0.22).min(1.0)) * 36.0 * ny.max(0.0)
                    - (1.0 - (ring_t / 0.18).min(1.0)) * 8.0 * (-ny).max(0.0);
                let outer_lip = ((ring_t - 0.72) / 0.28).clamp(0.0, 1.0)
                    * (52.0 * (-ny).max(0.0) - 34.0 * ny.max(0.0));
                let g = (153.0 + inner_lip + outer_lip).round().clamp(0.0, 255.0);
                let aa_in = ((r - 0.902) / 0.008).clamp(0.0, 1.0);
                let aa_out = ((1.002 - r) / 0.012).clamp(0.0, 1.0);
                let a = (255.0 * aa_in.min(aa_out)).round().clamp(0.0, 255.0);
                (g as u8, a as u8)
            };
            let idx = (y * N + x) * 4;
            px[idx] = rgb;
            px[idx + 1] = rgb;
            px[idx + 2] = rgb;
            px[idx + 3] = alpha;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([N, N], &px)
}

/// Pixel-accurate procedural replica of `TouchControlsSheet.png` `StickImage`
/// `(220, 0, 111, 111)` used only if Studio content has not been unpacked yet.
pub(crate) fn synthesize_classic_stick_image() -> egui::ColorImage {
    const N: usize = 111;
    let c = (N as f32 - 1.0) * 0.5;
    let rad = c;
    let mut px = vec![0u8; N * N * 4];
    for y in 0..N {
        let dy = y as f32 - c;
        let ny = (dy / rad).clamp(-1.0, 1.0);
        for x in 0..N {
            let dx = x as f32 - c;
            let r = dx.hypot(dy) / rad;
            if r > 1.005 {
                continue;
            }
            let (rgb, alpha) = if r < 0.835 {
                // Translucent shaded dome: brighter & more see-through in center,
                // darker & more opaque toward rim
                let t = (r / 0.835).clamp(0.0, 1.0);
                let g = (122.0 - 61.0 * t * t).round().clamp(0.0, 255.0);
                let a = (90.0 + 98.0 * t.powf(1.35)).round().clamp(0.0, 255.0);
                (g as u8, a as u8)
            } else if r < 0.905 {
                // Bright inner bevel ridge
                let g = (125.0 - 18.0 * ny).round().clamp(0.0, 255.0);
                (g as u8, 204u8)
            } else {
                // Outer rim with subtle bottom specular catchlight
                let bottom_hl = ny.max(0.0).powf(2.0);
                let g = (73.0 + 96.0 * bottom_hl).round().clamp(0.0, 255.0);
                let base_a = 191.0 + 29.0 * bottom_hl;
                let aa_out = ((1.003 - r) / 0.022).clamp(0.0, 1.0);
                (g as u8, (base_a * aa_out).round().clamp(0.0, 255.0) as u8)
            };
            let idx = (y * N + x) * 4;
            px[idx] = rgb;
            px[idx + 1] = rgb;
            px[idx + 2] = rgb;
            px[idx + 3] = alpha;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([N, N], &px)
}

fn load_classic_thumbstick_sprites<'a>(
    ctx: &egui::Context,
    cache: &'a mut Option<ClassicThumbstickSprites>,
) -> (&'a egui::TextureHandle, &'a egui::TextureHandle) {
    let now = ctx.input(|i| i.time);
    let need_load = match cache {
        None => true,
        Some(c) => !c.from_sheet && (now - c.last_probe_s) >= 2.0,
    };
    if need_load {
        let sheet_sprites = rustudio_core::assets::read_local_bytes(
            "rbxasset://textures/ui/TouchControlsSheet.png",
            None,
        )
        .or_else(|| rustudio_core::assets::read_studio_file("content/textures/ui/TouchControlsSheet.png"))
        .and_then(|bytes| decode_touch_controls_sheet_sprites(&bytes));

        if let Some((outer_img, stick_img)) = sheet_sprites {
            let outer = ctx.load_texture(
                "roblox_classic_thumbstick_outer",
                outer_img,
                egui::TextureOptions::LINEAR,
            );
            let stick = ctx.load_texture(
                "roblox_classic_thumbstick_stick",
                stick_img,
                egui::TextureOptions::LINEAR,
            );
            *cache = Some(ClassicThumbstickSprites {
                outer,
                stick,
                from_sheet: true,
                last_probe_s: now,
            });
        } else if let Some(existing) = cache.as_mut() {
            existing.last_probe_s = now;
        } else {
            let outer = ctx.load_texture(
                "roblox_classic_thumbstick_outer_fallback",
                synthesize_classic_outer_image(),
                egui::TextureOptions::LINEAR,
            );
            let stick = ctx.load_texture(
                "roblox_classic_thumbstick_stick_fallback",
                synthesize_classic_stick_image(),
                egui::TextureOptions::LINEAR,
            );
            *cache = Some(ClassicThumbstickSprites {
                outer,
                stick,
                from_sheet: false,
                last_probe_s: now,
            });
        }
    }
    let c = cache.as_ref().expect("classic sprites initialized");
    (&c.outer, &c.stick)
}

/// 1:1 Roblox Playtest CoreScript `DynamicThumbstick.lua` middle-dot alphas
/// (`1 - MIDDLE_TRANSPARENCIES` from `PlayerModule/ControlModule/DynamicThumbstick.lua:9-17`).
pub(crate) const DYNAMIC_THUMBSTICK_MIDDLE_ALPHAS: [f32; 7] = [
    0.89, 0.70, 0.60, 0.50, 0.40, 0.30, 0.25,
];

/// Exact Roblox `DynamicThumbstick.lua:21,25-27` animation & fade constants.
const DYNAMIC_FADE_DURATION: f32 = 0.15;
const DYNAMIC_FIRST_TOUCH_DURATION: f32 = 0.50;
const DYNAMIC_BG_MAX_ALPHA: f32 = 0.35;
const DYNAMIC_BG_HALF_DURATION_DEFAULT: f32 = 0.30;
const DYNAMIC_BG_BALANCE_DEFAULT: f32 = 0.50;

/// Exact Roblox `DynamicThumbstick.lua:466-525` geometry & deadzone metrics.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DynamicThumbstickMetrics {
    pub outer_ring_size: f32,
    pub thumbstick_size: f32,
    pub thumbstick_ring_size: f32,
    pub middle_size: f32,
    pub middle_spacing: f32,
    pub radius_of_dead_zone: f32,
    pub radius_of_max_speed: f32,
}

impl DynamicThumbstickMetrics {
    /// Derives exact `DynamicThumbstick.lua` metrics from the resolved outer-ring
    /// diameter (`74 * scaleFactor * userScale`, where `scaleFactor` is `2` when
    /// `min(viewport.w, viewport.h) > 500` else `1`).
    pub(crate) fn from_outer_ring_size(outer_ring_size: f32) -> Self {
        let unit = (outer_ring_size / 74.0).max(0.1);
        Self {
            outer_ring_size: 74.0 * unit,
            thumbstick_size: 45.0 * unit,
            thumbstick_ring_size: 20.0 * unit,
            middle_size: 10.0 * unit,
            middle_spacing: 14.0 * unit, // DEFAULT_MIDDLE_SIZE + 4
            radius_of_dead_zone: 2.0 * unit,
            radius_of_max_speed: 20.0 * unit,
        }
    }
}

/// 1:1 Rust port of Roblox `DynamicThumbstick:DoMove` (`DynamicThumbstick.lua:220-235`):
/// - Below `radiusOfDeadZone` (2 * scale): zero vector.
/// - Above `radiusOfDeadZone`: `dir * (1 - max(0, (radiusOfMaxSpeed - mag) / radiusOfMaxSpeed))`.
/// - `knob_offset` is unclamped (`endImage` tracks exact finger position).
pub(crate) fn evaluate_dynamic_thumbstick(
    direction: Vec2,
    metrics: &DynamicThumbstickMetrics,
) -> ThumbstickSample {
    let mag = direction.length();
    if mag < metrics.radius_of_dead_zone || mag <= 1e-6 {
        return ThumbstickSample {
            knob_offset: direction,
            dir: Vec2::ZERO,
            magnitude: 0.0,
            turbo: false,
        };
    }
    let dir = direction / mag;
    let max_r = metrics.radius_of_max_speed.max(1e-4);
    let scale = (1.0 - ((max_r - mag) / max_r).max(0.0)).clamp(0.0, 1.0);
    ThumbstickSample {
        knob_offset: direction,
        dir,
        magnitude: scale,
        turbo: false,
    }
}

/// 1:1 Rust port of Roblox `DynamicThumbstick:LayoutMiddleImages`
/// (`DynamicThumbstick.lua:238-267`). Returns `(center_pos, diameter, base_alpha)`
/// for each of the 7 trailing middle dots (`None` when hidden).
pub(crate) fn layout_dynamic_middle_images(
    start_pos: Pos2,
    end_pos: Pos2,
    metrics: &DynamicThumbstickMetrics,
) -> [Option<(Pos2, f32, f32)>; 7] {
    let mut out = [None; 7];
    let vector = end_pos - start_pos;
    let mag = vector.length();
    if mag <= 1e-5 {
        return out;
    }
    let dir = vector / mag;
    let start_dist = (metrics.thumbstick_size * 0.5) + metrics.middle_size;
    let dist_available = mag - (metrics.thumbstick_ring_size * 0.5) - metrics.middle_size;
    let num = DYNAMIC_THUMBSTICK_MIDDLE_ALPHAS.len() as f32;
    let dist_needed = metrics.middle_spacing * num;
    let spacing = if dist_needed < dist_available {
        dist_available / num
    } else {
        metrics.middle_spacing
    }
    .max(1e-4);

    for (idx, &alpha) in DYNAMIC_THUMBSTICK_MIDDLE_ALPHAS.iter().enumerate() {
        let i_lua = (idx + 1) as f32;
        let dist_without = start_dist + spacing * (i_lua - 2.0);
        let current_dist = start_dist + spacing * (i_lua - 1.0);
        if dist_without < dist_available {
            let pos = end_pos - dir * current_dist;
            let exposed = (1.0 - ((current_dist - dist_available) / spacing)).clamp(0.0, 1.0);
            let size = metrics.middle_size * exposed;
            if size > 0.25 {
                out[idx] = Some((pos, size, alpha));
            }
        }
    }
    out
}

/// GPU-cached 1:1 Roblox Playtest CoreScript `DynamicThumbstick` sprite:
/// rect `(1, 1, 144, 144)` from `rbxasset://textures/ui/Input/TouchControlsSheetV2.png`,
/// with a pixel-accurate procedural fallback when Studio content is not yet unpacked.
struct DynamicThumbstickSprite {
    disc: egui::TextureHandle,
    from_sheet: bool,
    last_probe_s: f64,
}

/// Crops the exact `(1, 1, 144, 144)` thumbstick disc from `TouchControlsSheetV2.png`.
pub(crate) fn decode_touch_controls_sheet_v2_disc(bytes: &[u8]) -> Option<egui::ColorImage> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w < 145 || h < 145 {
        return None;
    }
    const CW: u32 = 144;
    const CH: u32 = 144;
    let mut buf = Vec::with_capacity((CW * CH * 4) as usize);
    let raw = rgba.as_raw();
    let stride = (w * 4) as usize;
    for y in 1..(1 + CH) {
        let start = (y as usize) * stride + 4;
        buf.extend_from_slice(&raw[start..start + (CW as usize) * 4]);
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([CW as usize, CH as usize], &buf))
}

/// Pixel-accurate procedural replica of `TouchControlsSheetV2.png` `(1, 1, 144, 144)`
/// (semi-transparent white disc `alpha=128`, dark inner groove `r=64..67 alpha=64`,
/// crisp white outer rim `r=68..71 alpha=128`).
pub(crate) fn synthesize_dynamic_thumbstick_disc() -> egui::ColorImage {
    const N: usize = 144;
    let c = (N as f32) * 0.5;
    let mut px = vec![0u8; N * N * 4];
    for y in 0..N {
        let dy = y as f32 - c;
        for x in 0..N {
            let dx = x as f32 - c;
            let r = dx.hypot(dy);
            if r > 72.0 {
                continue;
            }
            let (rgb, alpha) = if r < 63.0 {
                (255u8, 128u8)
            } else if r < 64.0 {
                let t = r - 63.0;
                let rgb = (255.0 * (1.0 - t)).round() as u8;
                let a = (128.0 * (1.0 - t) + 64.0 * t).round() as u8;
                (rgb, a)
            } else if r < 67.0 {
                (0u8, 64u8)
            } else if r < 68.0 {
                let t = r - 67.0;
                let rgb = (255.0 * t).round() as u8;
                let a = (64.0 * (1.0 - t) + 128.0 * t).round() as u8;
                (rgb, a)
            } else if r <= 71.0 {
                (255u8, 128u8)
            } else {
                let aa = (72.0 - r).clamp(0.0, 1.0);
                (255u8, (128.0 * aa).round() as u8)
            };
            let idx = (y * N + x) * 4;
            px[idx] = rgb;
            px[idx + 1] = rgb;
            px[idx + 2] = rgb;
            px[idx + 3] = alpha;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([N, N], &px)
}

fn load_dynamic_thumbstick_sprite<'a>(
    ctx: &egui::Context,
    cache: &'a mut Option<DynamicThumbstickSprite>,
) -> &'a egui::TextureHandle {
    let now = ctx.input(|i| i.time);
    let need_load = match cache {
        None => true,
        Some(c) => !c.from_sheet && (now - c.last_probe_s) >= 2.0,
    };
    if need_load {
        let sheet_disc = rustudio_core::assets::read_local_bytes(
            "rbxasset://textures/ui/Input/TouchControlsSheetV2.png",
            None,
        )
        .or_else(|| {
            rustudio_core::assets::read_studio_file(
                "content/textures/ui/Input/TouchControlsSheetV2.png",
            )
        })
        .and_then(|bytes| decode_touch_controls_sheet_v2_disc(&bytes));

        if let Some(disc_img) = sheet_disc {
            let disc = ctx.load_texture(
                "roblox_dynamic_thumbstick_v2_disc",
                disc_img,
                egui::TextureOptions::LINEAR,
            );
            *cache = Some(DynamicThumbstickSprite {
                disc,
                from_sheet: true,
                last_probe_s: now,
            });
        } else if let Some(existing) = cache.as_mut() {
            existing.last_probe_s = now;
        } else {
            let disc = ctx.load_texture(
                "roblox_dynamic_thumbstick_v2_disc_fallback",
                synthesize_dynamic_thumbstick_disc(),
                egui::TextureOptions::LINEAR,
            );
            *cache = Some(DynamicThumbstickSprite {
                disc,
                from_sheet: false,
                last_probe_s: now,
            });
        }
    }
    &cache.as_ref().expect("dynamic thumbstick sprite initialized").disc
}

/// 1:1 runtime state for Roblox Playtest CoreScript `DynamicThumbstick.lua`.
#[derive(Clone, Debug)]
pub(crate) struct DynamicThumbstickState {
    pub is_first_touch: bool,
    /// `0.0..=1.0` elapsed fraction of the 0.5s Quad-Out first-touch morph.
    pub first_touch_elapsed: f32,
    /// True while a touch/drag is currently held down.
    pub touch_down: bool,
    /// True once the active finger has moved (`moveTouchFirstChanged == false`).
    pub touch_moved: bool,
    pub start_pos: Option<Pos2>,
    pub end_pos: Option<Pos2>,
    /// Current fade opacity `0.0..=1.0` (`ThumbstickFadeTweenInfo`: 0.15s Quad InOut).
    pub fade_alpha: f32,
    fade_from: f32,
    fade_to: f32,
    fade_elapsed: f32,
    /// Optional brief activation-zone background flash (`FADE_IN_OUT_MAX_ALPHA = 0.35`).
    bg_flash_elapsed: Option<f32>,
    bg_flash_half_dur: f32,
    bg_flash_balance: f32,
    has_flashed_landscape: bool,
    has_flashed_portrait: bool,
}

impl Default for DynamicThumbstickState {
    fn default() -> Self {
        Self {
            is_first_touch: true,
            first_touch_elapsed: 0.0,
            touch_down: false,
            touch_moved: false,
            start_pos: None,
            end_pos: None,
            fade_alpha: 1.0,
            fade_from: 1.0,
            fade_to: 1.0,
            fade_elapsed: DYNAMIC_FADE_DURATION,
            bg_flash_elapsed: None,
            bg_flash_half_dur: DYNAMIC_BG_HALF_DURATION_DEFAULT,
            bg_flash_balance: DYNAMIC_BG_BALANCE_DEFAULT,
            has_flashed_landscape: false,
            has_flashed_portrait: false,
        }
    }
}

fn quad_out(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    1.0 - (1.0 - u) * (1.0 - u)
}

fn quad_in_out(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    if u < 0.5 {
        2.0 * u * u
    } else {
        let p = -2.0 * u + 2.0;
        1.0 - (p * p) * 0.5
    }
}

impl DynamicThumbstickState {
    fn start_fade(&mut self, visible: bool) {
        if self.is_first_touch {
            return;
        }
        let target = if visible { 1.0 } else { 0.0 };
        if (self.fade_to - target).abs() < 1e-4 {
            return;
        }
        self.fade_from = self.fade_alpha;
        self.fade_to = target;
        self.fade_elapsed = 0.0;
    }

    pub(crate) fn on_touch_began(&mut self, start_pos: Pos2, portrait: bool) {
        if self.is_first_touch {
            self.is_first_touch = false;
            self.first_touch_elapsed = 0.0;
        }
        self.touch_down = true;
        self.touch_moved = false;
        self.start_pos = Some(start_pos);
        self.end_pos = Some(start_pos);
        // One-shot per-orientation subtle background flash (`DoFadeInBackground`).
        let already = if portrait {
            let prev = self.has_flashed_portrait;
            self.has_flashed_portrait = true;
            prev
        } else {
            let prev = self.has_flashed_landscape;
            self.has_flashed_landscape = true;
            prev
        };
        if !already {
            self.bg_flash_half_dur = DYNAMIC_BG_HALF_DURATION_DEFAULT;
            self.bg_flash_balance = DYNAMIC_BG_BALANCE_DEFAULT;
            self.bg_flash_elapsed = Some(0.0);
        }
    }

    pub(crate) fn on_touch_moved(&mut self, start_pos: Pos2, end_pos: Pos2) {
        self.start_pos = Some(start_pos);
        self.end_pos = Some(end_pos);
        if !self.touch_moved && (end_pos - start_pos).length_sq() > 0.25 {
            self.touch_moved = true;
            self.start_fade(true);
        }
    }

    pub(crate) fn on_touch_ended(&mut self) {
        if self.touch_down {
            self.touch_down = false;
            self.start_fade(false);
        }
    }

    /// Advances active tweens by `dt`. Returns `true` while any animation is running.
    pub(crate) fn step(&mut self, dt: f32) -> bool {
        let mut animating = false;
        if !self.is_first_touch && self.first_touch_elapsed < DYNAMIC_FIRST_TOUCH_DURATION {
            self.first_touch_elapsed =
                (self.first_touch_elapsed + dt).min(DYNAMIC_FIRST_TOUCH_DURATION);
            animating = true;
        }
        if self.fade_elapsed < DYNAMIC_FADE_DURATION {
            self.fade_elapsed = (self.fade_elapsed + dt).min(DYNAMIC_FADE_DURATION);
            let t = quad_in_out(self.fade_elapsed / DYNAMIC_FADE_DURATION);
            self.fade_alpha = self.fade_from + (self.fade_to - self.fade_from) * t;
            animating = true;
        } else {
            self.fade_alpha = self.fade_to;
        }
        if let Some(el) = self.bg_flash_elapsed.as_mut() {
            *el += dt;
            let total = self.bg_flash_half_dur * 2.0;
            if *el >= total {
                self.bg_flash_elapsed = None;
            } else {
                animating = true;
            }
        }
        animating
    }

    /// Quad-Out first-touch morph factor (`0.0` = initial idle look, `1.0` = post-first-touch look).
    pub(crate) fn first_touch_morph(&self) -> f32 {
        if self.is_first_touch {
            0.0
        } else {
            quad_out(self.first_touch_elapsed / DYNAMIC_FIRST_TOUCH_DURATION)
        }
    }

    /// Diameter of the idle pre-first-touch `startImage` outer ring, or `0.0`
    /// while/after dragging (`touch_moved`) so no black origin bubble ever
    /// paints over `s_pos` or the 7 trailing white middle dots.
    pub(crate) fn start_disc_size(&self, metrics: &DynamicThumbstickMetrics) -> f32 {
        if self.is_first_touch {
            metrics.outer_ring_size
        } else if self.touch_moved {
            0.0
        } else {
            let sz = metrics.outer_ring_size * (1.0 - self.first_touch_morph());
            if sz > 0.5 { sz } else { 0.0 }
        }
    }

    /// Current activation-zone background flash alpha (`0.0..=0.35`).
    pub(crate) fn bg_flash_alpha(&self) -> f32 {
        let Some(el) = self.bg_flash_elapsed else {
            return 0.0;
        };
        let total = (self.bg_flash_half_dur * 2.0).max(1e-4);
        let fade_in = (total * self.bg_flash_balance).max(1e-4);
        let fade_out = (total - fade_in).max(1e-4);
        if el <= fade_in {
            DYNAMIC_BG_MAX_ALPHA * (el / fade_in).clamp(0.0, 1.0)
        } else {
            let out_t = ((el - fade_in) / fade_out).clamp(0.0, 1.0);
            DYNAMIC_BG_MAX_ALPHA * (1.0 - out_t)
        }
    }
}

pub(crate) fn rect_to_fly_zone(
    r: Rect,
    viewport: Rect,
) -> rustudio_core::rustudio_settings::FlyZoneRect {
    let vw = viewport.width().max(1.0);
    let vh = viewport.height().max(1.0);
    rustudio_core::rustudio_settings::FlyZoneRect {
        x: (r.min.x - viewport.min.x) / vw,
        y: (r.min.y - viewport.min.y) / vh,
        w: r.width() / vw,
        h: r.height() / vh,
    }
    .sanitized()
}

pub(crate) fn fly_zone_to_rect(
    z: rustudio_core::rustudio_settings::FlyZoneRect,
    viewport: Rect,
) -> Rect {
    let s = z.sanitized();
    let vw = viewport.width().max(1.0);
    let vh = viewport.height().max(1.0);
    Rect::from_min_size(
        Pos2::new(viewport.min.x + s.x * vw, viewport.min.y + s.y * vh),
        Vec2::new(s.w * vw, s.h * vh),
    )
}

/// Applies an independent edge, corner, or free-move drag to an activation zone
/// rectangle, keeping only basic sanity guards (min 24dp / 2% size, inside viewport).
pub(crate) fn apply_zone_drag(
    start_zone: Rect,
    edge: ZoneDragEdge,
    delta: Vec2,
    viewport: Rect,
) -> Rect {
    let vw = viewport.width().max(24.0);
    let vh = viewport.height().max(24.0);
    let min_w = (vw * 0.02).max(24.0).min(vw);
    let min_h = (vh * 0.02).max(24.0).min(vh);
    let mut min_x = start_zone.min.x;
    let mut min_y = start_zone.min.y;
    let mut max_x = start_zone.max.x;
    let mut max_y = start_zone.max.y;

    match edge {
        ZoneDragEdge::Move => {
            let w = start_zone.width().clamp(min_w, vw);
            let h = start_zone.height().clamp(min_h, vh);
            min_x = (start_zone.min.x + delta.x).clamp(viewport.min.x, (viewport.max.x - w).max(viewport.min.x));
            min_y = (start_zone.min.y + delta.y).clamp(viewport.min.y, (viewport.max.y - h).max(viewport.min.y));
            max_x = min_x + w;
            max_y = min_y + h;
        }
        ZoneDragEdge::West | ZoneDragEdge::NorthWest | ZoneDragEdge::SouthWest => {
            min_x = (start_zone.min.x + delta.x).clamp(viewport.min.x, (max_x - min_w).max(viewport.min.x));
        }
        ZoneDragEdge::East | ZoneDragEdge::NorthEast | ZoneDragEdge::SouthEast => {
            max_x = (start_zone.max.x + delta.x).clamp((min_x + min_w).min(viewport.max.x), viewport.max.x);
        }
        ZoneDragEdge::North | ZoneDragEdge::South => {}
    }

    match edge {
        ZoneDragEdge::North | ZoneDragEdge::NorthWest | ZoneDragEdge::NorthEast => {
            min_y = (start_zone.min.y + delta.y).clamp(viewport.min.y, (max_y - min_h).max(viewport.min.y));
        }
        ZoneDragEdge::South | ZoneDragEdge::SouthWest | ZoneDragEdge::SouthEast => {
            max_y = (start_zone.max.y + delta.y).clamp((min_y + min_h).min(viewport.max.y), viewport.max.y);
        }
        ZoneDragEdge::Move | ZoneDragEdge::West | ZoneDragEdge::East => {}
    }

    Rect::from_min_max(Pos2::new(min_x, min_y), Pos2::new(max_x, max_y))
}

fn hit_test_zone_handle(zone: Rect, pos: Pos2, hit_r: f32) -> Option<ZoneDragEdge> {
    let corners = [
        (ZoneDragEdge::NorthWest, Pos2::new(zone.min.x, zone.min.y)),
        (ZoneDragEdge::NorthEast, Pos2::new(zone.max.x, zone.min.y)),
        (ZoneDragEdge::SouthWest, Pos2::new(zone.min.x, zone.max.y)),
        (ZoneDragEdge::SouthEast, Pos2::new(zone.max.x, zone.max.y)),
    ];
    for (edge, c) in corners {
        if (pos - c).length() <= hit_r {
            return Some(edge);
        }
    }
    let edges = [
        (ZoneDragEdge::North, Pos2::new(zone.center().x, zone.min.y)),
        (ZoneDragEdge::South, Pos2::new(zone.center().x, zone.max.y)),
        (ZoneDragEdge::West, Pos2::new(zone.min.x, zone.center().y)),
        (ZoneDragEdge::East, Pos2::new(zone.max.x, zone.center().y)),
    ];
    for (edge, c) in edges {
        if (pos - c).length() <= hit_r {
            return Some(edge);
        }
    }
    // Also allow grabbing anywhere directly along a border line.
    let edge_tol = (hit_r * 0.65).max(8.0);
    if pos.x >= zone.min.x - edge_tol && pos.x <= zone.max.x + edge_tol {
        if (pos.y - zone.min.y).abs() <= edge_tol {
            return Some(ZoneDragEdge::North);
        }
        if (pos.y - zone.max.y).abs() <= edge_tol {
            return Some(ZoneDragEdge::South);
        }
    }
    if pos.y >= zone.min.y - edge_tol && pos.y <= zone.max.y + edge_tol {
        if (pos.x - zone.min.x).abs() <= edge_tol {
            return Some(ZoneDragEdge::West);
        }
        if (pos.x - zone.max.x).abs() <= edge_tol {
            return Some(ZoneDragEdge::East);
        }
    }
    None
}

fn zone_edge_cursor(edge: ZoneDragEdge) -> egui::CursorIcon {
    match edge {
        ZoneDragEdge::Move => egui::CursorIcon::Grab,
        ZoneDragEdge::North | ZoneDragEdge::South => egui::CursorIcon::ResizeVertical,
        ZoneDragEdge::West | ZoneDragEdge::East => egui::CursorIcon::ResizeHorizontal,
        ZoneDragEdge::NorthWest | ZoneDragEdge::SouthEast => egui::CursorIcon::ResizeNwSe,
        ZoneDragEdge::NorthEast | ZoneDragEdge::SouthWest => egui::CursorIcon::ResizeNeSw,
    }
}

fn paint_zone_overlay(p: &egui::Painter, zone: Rect, selected: bool, label: &str) {
    let fill_a = if selected { 30 } else { 14 };
    let stroke_a = if selected { 215 } else { 105 };
    p.rect_filled(zone, 12.0, Color32::from_rgba_unmultiplied(64, 210, 120, fill_a));
    p.rect_stroke(
        zone,
        12.0,
        Stroke::new(
            if selected { 1.6 } else { 1.1 },
            Color32::from_rgba_unmultiplied(80, 230, 138, stroke_a),
        ),
        egui::StrokeKind::Inside,
    );
    if selected {
        let handle_col = Color32::from_rgb(56, 200, 114);
        // 4 independent corner handles
        for c in [
            Pos2::new(zone.min.x, zone.min.y),
            Pos2::new(zone.max.x, zone.min.y),
            Pos2::new(zone.min.x, zone.max.y),
            Pos2::new(zone.max.x, zone.max.y),
        ] {
            p.circle_filled(c, 8.0, handle_col);
            p.circle_stroke(c, 8.0, Stroke::new(1.5, Color32::WHITE));
        }
        // Highlight top-right corner with maximize icon (familiar primary resize handle)
        let ne = Pos2::new(zone.max.x, zone.min.y);
        rustudio_engine::ti::paint(
            p,
            Rect::from_center_size(ne, Vec2::splat(10.0)),
            "arrows-maximize",
            Color32::WHITE,
        );
        // 4 independent edge midpoint pill handles (N, S, W, E)
        let h_pill = |c: Pos2, w: f32, h: f32| {
            let r = Rect::from_center_size(c, Vec2::new(w, h));
            p.rect_filled(r, 4.0, handle_col);
            p.rect_stroke(r, 4.0, Stroke::new(1.2, Color32::WHITE), egui::StrokeKind::Outside);
        };
        if zone.width() >= 44.0 {
            h_pill(Pos2::new(zone.center().x, zone.min.y), 22.0, 6.0);
            h_pill(Pos2::new(zone.center().x, zone.max.y), 22.0, 6.0);
        }
        if zone.height() >= 44.0 {
            h_pill(Pos2::new(zone.min.x, zone.center().y), 6.0, 22.0);
            h_pill(Pos2::new(zone.max.x, zone.center().y), 6.0, 22.0);
        }
        // Compact dimensions badge in top-left inside zone
        let badge = format!("{label} {:.0}×{:.0}", zone.width(), zone.height());
        p.text(
            Pos2::new(zone.min.x + 12.0, zone.min.y + 8.0),
            Align2::LEFT_TOP,
            badge,
            FontId::proportional(10.5),
            Color32::from_rgba_unmultiplied(150, 248, 185, 225),
        );
    }
}

/// Exponential spring-back step for smooth thumbstick recentering.
/// Returns `(next_pos, still_moving)`.
pub(crate) fn step_thumbstick_spring(current: Vec2, target: Vec2, dt: f32) -> (Vec2, bool) {
    let diff = target - current;
    if diff.length_sq() <= 0.04 {
        return (target, false);
    }
    let k = 1.0 - (-22.0 * dt.clamp(0.0, 0.1)).exp();
    let next = current + diff * k;
    let moving = (target - next).length_sq() > 0.04;
    if moving {
        (next, true)
    } else {
        (target, false)
    }
}

pub struct MobileUiState {
    pub layout: MobileLayoutConfig,
    pub layout_undo: Option<MobileLayoutConfig>,
    pub open_drawer: Option<MobileDrawer>,
    pub menu_open: bool,
    pub menu_tab: MobileMenuTab,
    pub insert_open: bool,
    pub show_fly_pad: bool,
    /// When true, all mobile editor HUD & joystick visuals smoothly slide off-screen
    /// (except the bottom-right eye toggle); invisible joystick + look still work,
    /// while altitude buttons are disabled.
    pub hud_hidden: bool,
    /// When true, the full Mobile Editor HUD is revealed over the live Mobile Playtest.
    pub play_editor_ui_open: bool,
    /// Camera fly movement vector this frame (x = right, y = up, z = forward).
    pub fly_vec: Vec3,
    /// True while a finger is dragging the fly pad so the viewport doesn't also orbit.
    pub joystick_active: bool,
    /// Active touch finger currently steering the fly joystick (id, dynamic anchor center, last position).
    pub joystick_touch: Option<(egui::TouchId, Pos2, Pos2)>,
    /// Mouse/single-pointer dynamic anchor while dragging the joystick without raw Touch events.
    pub joystick_mouse_origin: Option<Pos2>,
    /// Smoothly interpolated visual knob offset for Roblox-style thumbstick spring-back.
    pub joystick_knob_vis: Vec2,
    /// Smoothly interpolated dynamic ring anchor (glides back to rest center on release).
    pub joystick_anchor_vis: Option<Pos2>,
    /// Smoothly damped active highlight intensity (`0.0..=1.0`) for thumbstick glow.
    pub joystick_glow: f32,
    /// Smoothed push direction for directional chevron illumination.
    pub joystick_dir_vis: Vec2,
    /// State for the optional floating Virtual Keyboard (quick-key bar + compact QWERTY).
    pub virtual_keyboard: crate::virtual_keyboard::VirtualKeyboardState,
    /// Active touch finger currently holding an Up/Down altitude button (id + +1/-1).
    pub altitude_touch: Option<(egui::TouchId, f32)>,
    /// Secondary touch finger looking around the viewport while the fly pad is held.
    pub look_touch: Option<(egui::TouchId, Pos2)>,
    /// Touch-down origin for `look_touch`, used for a 10dp camera-look deadzone
    /// so slight thumb jitter during a tap never shifts the camera.
    pub look_touch_origin: Option<Pos2>,
    /// True once `look_touch` has moved past the deadzone and begun rotating.
    pub look_touch_engaged: bool,
    /// Touch-down position of the latest single-finger viewport tap, so touch
    /// selection raycasts where the finger landed even if it rolls slightly on lift.
    pub touch_tap_origin: Option<Pos2>,
    /// Active non-pad, non-gizmo touch fingers on the 3D viewport (used for
    /// 2-finger pinch-to-scale and 2-finger pan in main editing).
    pub viewport_touches: Vec<(egui::TouchId, Pos2)>,
    /// Quick 2-finger tap gesture recognizer for Undo.
    pub two_finger_tap: TwoFingerTapUndo,
    /// Transient top floating toast pill for misc actions (Undo/Redo/Duplicate/etc.).
    pub action_toast: Option<ActionToast>,
    /// Currently open popover from the top Tool Settings bar `(kind, anchor_bottom_left)`.
    pub tool_settings_popover: Option<(ToolSettingsPopover, Pos2)>,
    /// True while customizing Desktop UI Movement Gizmos (fly joystick & altitude pad).
    pub desktop_fly_customize: bool,
    /// Selected gizmo in Desktop Movement Gizmos customizer (`0` = Joystick, `1` = Altitude Pad).
    pub desktop_fly_selected: u8,
    /// Active direct drag/resize state in Desktop Movement Gizmos customizer.
    pub(crate) desktop_fly_drag: Option<DesktopFlyDrag>,
    /// Cached 1:1 Roblox CoreGui Classic Thumbstick (`TouchControlsSheet.png`) textures.
    classic_sprites: Option<ClassicThumbstickSprites>,
    /// Cached 1:1 Roblox Playtest CoreScript DynamicThumbstick (`TouchControlsSheetV2.png`) texture.
    dynamic_sprite: Option<DynamicThumbstickSprite>,
    /// 1:1 Roblox Playtest CoreScript `DynamicThumbstick.lua` tween & trail state.
    dynamic_stick: DynamicThumbstickState,
    /// Suppress single-finger look rotation after a multi-touch gesture until
    /// all remaining fingers lift, so releasing one finger never whips the camera.
    pub suppress_look_until_no_touches: bool,
    /// Expanded interactive touch zone of the left-thumb dynamic fly joystick.
    pub joystick_zone_rect: Rect,
    /// Expanded interactive touch zone of the right-thumb Up/Down altitude buttons.
    pub altitude_zone_rect: Rect,
    /// Multi-select touch mode: dragging in viewport draws a marquee selection box.
    pub box_select_mode: bool,
    /// When true, tapping parts or dragging a marquee adds/toggles selection.
    pub multi_select_add: bool,
    /// Tracks last single tap for double-tap-to-focus.
    pub last_tap: Option<(rustudio_core::time::Instant, Pos2, Option<Ref>)>,
    /// Tracks stationary touch hold for long-press quick context menu.
    pub long_press: Option<(rustudio_core::time::Instant, Pos2, LongPressPhase)>,
    /// Currently visible long-press quick action / insert popover.
    pub context_popover: Option<TouchContextPopover>,
    /// Currently open custom dropdown `(dropdown_id, anchor_pos)`.
    pub open_dropdown: Option<(String, Pos2)>,
    /// Interactive direct-manipulation HUD customizer state.
    pub customize_mode: bool,
    pub selected_widget_id: Option<String>,
    pub editing_items_widget_id: Option<String>,
    pub editing_dropdown_id: Option<String>,
    pub show_presets_modal: bool,
    pub show_share_modal: bool,
    pub share_import_text: String,
    pub share_preview: Option<Result<ImportPreview, String>>,
    pub share_status: Option<String>,
    pub new_dd_name: String,
    pub new_dd_icon_idx: usize,
    pub add_action_category: usize,
    /// Last rendered screen rects of each widget (used by Customize Mode overlay).
    pub(crate) widget_rects: HashMap<String, Rect>,
    drag_edit: Option<HudDragEdit>,
    /// User-dragged top-left position of the Playtest Stop/FPS pill (`None` = default top-right).
    play_pill_pos: Option<Pos2>,
    /// Last measured size of the Playtest Stop/FPS pill (for safe-area clamping).
    play_pill_size: Vec2,
    pub cmd_input: String,
    pub open_scripts: Vec<Ref>,
    pub active_script: Option<Ref>,
    pub scripts_fullscreen: bool,
    pub wide_drawer_fullscreen: bool,
    /// Side-by-side Split View for the Animation Editor (hides HUD chrome,
    /// puts compact Animation Editor on the left half and centers the 3D
    /// viewport camera on the middle of the right half).
    pub anim_split_view: bool,
    /// In Split View, `false` = 1-finger Orbit around pivot (2-finger Pan +
    /// Pinch Zoom); `true` = 1-finger Pan (2-finger Pinch Zoom).
    pub split_cam_pan_default: bool,
    pub script_touch_select: bool,
    /// Suppresses soft-keyboard popup while keeping the script `TextEdit` focused
    /// (so disabling Text Select mode or hiding the keyboard preserves an active selection).
    pub script_ime_suppressed: bool,
    pub scripts_browser_open: bool,
    pub scripts_search: String,
    /// `0 = All`, `1 = Script`, `2 = LocalScript`, `3 = ModuleScript`.
    pub scripts_filter: u8,
    /// Current page index of the rotating Panels Dock switcher.
    pub drawer_page: usize,
    /// `[0, 1]` slide/fade progress after rotating the Panels Dock page.
    pub drawer_page_anim: f32,
    was_ime_open: bool,
    /// Locks drawer geometry while a finger/pointer is held down so a transient
    /// `ime_open` focus blur during text selection never resizes the drawer mid-drag.
    locked_drawer_rect: Option<(MobileDrawer, bool, Rect, Rect)>,
    anims: MobileAnims,
}

impl MobileUiState {
    /// Currently open drawer, or the drawer still animating closed.
    pub fn active_or_closing_drawer(&self) -> Option<MobileDrawer> {
        self.open_drawer.or(self.anims.last_drawer)
    }

    /// Smoothed `[0, 1]` horizontal slide progress for a right-docked drawer
    /// (used to glide the ViewCube, altitude rocker, and right-edge widgets
    /// smoothly in sync). Returns `0.0` for bottom-docked landscape sheets such
    /// as Animation Editor and MicroProfiler.
    pub fn drawer_slide(&self) -> f32 {
        if self
            .active_or_closing_drawer()
            .is_some_and(MobileDrawer::is_wide_bottom_in_landscape)
        {
            return 0.0;
        }
        ease_out_cubic(self.anims.drawer)
    }

    /// Width of a right-docked drawer in landscape mode. Gives Properties
    /// slightly wider breathing room so common property names and values sit
    /// cleanly side-by-side without clipping.
    pub fn landscape_drawer_width(&self, screen_w: f32) -> f32 {
        if self.active_or_closing_drawer() == Some(MobileDrawer::Properties) {
            (screen_w * 0.40).clamp(276.0, 380.0)
        } else {
            (screen_w * 0.38).clamp(250.0, 360.0)
        }
    }

    /// Smoothed `[0, 1]` clean-HUD hide progress (`0` = shown, `1` = hidden off-screen).
    pub fn hud_hide_eased(&self) -> f32 {
        ease_out_cubic(self.anims.hud_hide)
    }
}

impl Default for MobileUiState {
    fn default() -> Self {
        let layout = android_bridge::load_mobile_layout();
        android_bridge::set_haptics_enabled(layout.haptics_enabled);
        let saved_play_pill_pos = layout
            .play_pill_pos
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .map(|p| Pos2::new(p[0], p[1]));
        let saved_scripts_fullscreen = layout.scripts_fullscreen;
        let saved_wide_drawer_fullscreen = layout.wide_drawer_fullscreen;
        let saved_anim_split_view = layout.anim_split_view;
        let saved_split_cam_pan_default = layout.split_cam_pan_default;
        let virtual_keyboard = crate::virtual_keyboard::VirtualKeyboardState::default();
        let anims = MobileAnims::new(
            &layout,
            rustudio_core::rustudio_settings::virtual_mouse_enabled(),
            virtual_keyboard.enabled,
        );
        Self {
            layout,
            layout_undo: None,
            open_drawer: None,
            menu_open: false,
            menu_tab: MobileMenuTab::Place,
            insert_open: false,
            show_fly_pad: true,
            hud_hidden: false,
            play_editor_ui_open: false,
            fly_vec: Vec3::ZERO,
            joystick_active: false,
            joystick_touch: None,
            joystick_mouse_origin: None,
            joystick_knob_vis: Vec2::ZERO,
            joystick_anchor_vis: None,
            joystick_glow: 0.0,
            joystick_dir_vis: Vec2::ZERO,
            virtual_keyboard,
            altitude_touch: None,
            look_touch: None,
            look_touch_origin: None,
            look_touch_engaged: false,
            touch_tap_origin: None,
            viewport_touches: Vec::new(),
            two_finger_tap: TwoFingerTapUndo::default(),
            action_toast: None,
            tool_settings_popover: None,
            desktop_fly_customize: false,
            desktop_fly_selected: 0,
            desktop_fly_drag: None,
            classic_sprites: None,
            dynamic_sprite: None,
            dynamic_stick: DynamicThumbstickState::default(),
            suppress_look_until_no_touches: false,
            joystick_zone_rect: Rect::NOTHING,
            altitude_zone_rect: Rect::NOTHING,
            box_select_mode: false,
            multi_select_add: false,
            last_tap: None,
            long_press: None,
            context_popover: None,
            open_dropdown: None,
            customize_mode: false,
            selected_widget_id: None,
            editing_items_widget_id: None,
            editing_dropdown_id: None,
            show_presets_modal: false,
            show_share_modal: false,
            share_import_text: String::new(),
            share_preview: None,
            share_status: None,
            new_dd_name: "Custom".into(),
            new_dd_icon_idx: 0,
            add_action_category: 0,
            widget_rects: HashMap::new(),
            drag_edit: None,
            play_pill_pos: saved_play_pill_pos,
            play_pill_size: Vec2::ZERO,
            cmd_input: String::new(),
            open_scripts: Vec::new(),
            active_script: None,
            scripts_fullscreen: saved_scripts_fullscreen,
            wide_drawer_fullscreen: saved_wide_drawer_fullscreen,
            anim_split_view: saved_anim_split_view,
            split_cam_pan_default: saved_split_cam_pan_default,
            script_touch_select: false,
            script_ime_suppressed: false,
            scripts_browser_open: false,
            scripts_search: String::new(),
            scripts_filter: 0,
            drawer_page: 0,
            drawer_page_anim: 1.0,
            was_ime_open: false,
            locked_drawer_rect: None,
            anims,
        }
    }
}

/// Computes `(items_per_page, page_count, show_switcher)` for a responsive
/// paged dock bar (such as the Panels Dock).
///
/// - When all `total_items` fit within `avail_span` at `item_stride`, every
///   entry is shown directly (`show_switcher = false`, `page_count = 1`).
/// - Otherwise, the final slot is reserved for the rotating page switcher and
///   each page shows `capacity - 1` entries (`>= 2`).
fn compute_dock_paging(
    total_items: usize,
    avail_span: f32,
    item_stride: f32,
    frame_pad: f32,
) -> (usize, usize, bool) {
    if total_items == 0 {
        return (0, 1, false);
    }
    let inner = (avail_span - frame_pad).max(item_stride * 3.0);
    let capacity = ((inner / item_stride.max(1.0)).floor() as usize).max(3);
    if capacity >= total_items {
        (total_items, 1, false)
    } else {
        let per_page = (capacity - 1).max(2);
        let pages = total_items.div_ceil(per_page);
        (per_page, pages, true)
    }
}

fn mobile_debug_enabled() -> bool {
    crate::debug_report::web_is_enabled()
}

#[inline]
fn mobile_is_dark() -> bool {
    theme::appearance() == theme::Appearance::Dark
}

/// Translucent glass surface derived from the active UI theme's panel surface.
#[inline]
pub(crate) fn glass_surface(a: u8) -> Color32 {
    let p = theme::panel_dark();
    if mobile_is_dark() && p == theme::defaults::PANEL_DARK {
        Color32::from_rgba_unmultiplied(20, 23, 30, a)
    } else {
        Color32::from_rgba_unmultiplied(p.r(), p.g(), p.b(), a)
    }
}

/// Subtle translucent surface/border ink (light on dark themes, dark on light themes).
#[inline]
pub(crate) fn glass_ink(a: u8) -> Color32 {
    if mobile_is_dark() {
        Color32::from_rgba_unmultiplied(255, 255, 255, a)
    } else {
        let t = theme::text();
        Color32::from_rgba_unmultiplied(t.r(), t.g(), t.b(), a)
    }
}

/// Primary glass label color with alpha, derived from `theme::text()`.
#[inline]
pub(crate) fn glass_text(a: u8) -> Color32 {
    let t = theme::text();
    Color32::from_rgba_unmultiplied(t.r(), t.g(), t.b(), a)
}

fn glass_bg_alpha(opacity: f32) -> Color32 {
    let a = (opacity.clamp(0.35, 1.0) * 245.0).round() as u8;
    glass_surface(a)
}

fn glass_border() -> Stroke {
    Stroke::new(1.0, glass_ink(30))
}

fn glass_frame(margin: Margin, rounding: u8, opacity: f32) -> Frame {
    Frame::new()
        .fill(glass_bg_alpha(opacity))
        .stroke(glass_border())
        .corner_radius(CornerRadius::same(rounding))
        .inner_margin(margin)
}

const TOOL_SETTINGS_ITEM_COUNT: usize = 8;

/// Computes the total scrollable content span (width when `horizontal`, height
/// when vertical) of the top Tools bar combining its configured `items`, a
/// separating divider (when `items` is non-empty), and the 8 Tool Settings tiles.
fn compute_tools_bar_content_span(
    items: &[MenuItem],
    horizontal: bool,
    use_icon_labels: bool,
    tile_w: f32,
    tile_h: f32,
    btn_sz: f32,
    spacing: f32,
) -> f32 {
    let mut sum = 0.0f32;
    let mut count = 0usize;
    let default_tile = if horizontal {
        if use_icon_labels { tile_w } else { btn_sz }
    } else if use_icon_labels {
        tile_h
    } else {
        btn_sz
    };
    for item in items {
        let span = match item {
            MenuItem::Separator => 1.0,
            MenuItem::Action { action: MobileAction::Account } => btn_sz,
            MenuItem::Action { action: MobileAction::CycleSnapStep } => {
                if horizontal { btn_sz + 4.0 } else { btn_sz }
            }
            MenuItem::Action { .. } => default_tile,
            MenuItem::Dropdown { .. } => {
                if use_icon_labels {
                    default_tile
                } else if horizontal {
                    btn_sz + 14.0
                } else {
                    btn_sz
                }
            }
        };
        sum += span;
        count += 1;
    }
    if !items.is_empty() {
        sum += 1.0;
        count += 1;
    }
    sum += TOOL_SETTINGS_ITEM_COUNT as f32 * default_tile;
    count += TOOL_SETTINGS_ITEM_COUNT;
    sum + count.saturating_sub(1) as f32 * spacing
}

/// Computes the maximum inner scroll viewport width for a horizontal top Tools
/// bar so it stays within the screen safe bounds and never overlaps right-side
/// top-row widgets (like `play_pill` or `top_right`).
fn compute_tools_scroll_max_inner_w(
    pl: &WidgetPlacement,
    portrait: bool,
    full_bounds: [f32; 4],
    right_neighbor_min_x: Option<f32>,
    device_sim_active: bool,
    h_margin: f32,
) -> f32 {
    use rustudio_core::mobile_layout::{AnchorH, AnchorV};
    if !portrait
        && pl.anchor_h == AnchorH::Left
        && pl.anchor_v == AnchorV::Top
        && pl.offset_y < 36.0
    {
        let tools_left = full_bounds[0] + pl.offset_x;
        let right_limit = right_neighbor_min_x
            .map(|rx| rx - 10.0)
            .unwrap_or(full_bounds[2] - 8.0)
            .min(full_bounds[2] - 8.0);
        let mut avail_outer = (right_limit - tools_left).max(152.0);
        if device_sim_active && avail_outer > 540.0 {
            avail_outer -= 165.0;
        }
        (avail_outer - h_margin).max(140.0)
    } else {
        let avail_outer = (full_bounds[2] - full_bounds[0] - 16.0).max(160.0);
        (avail_outer - h_margin).max(140.0)
    }
}

/// Paints subtle directional chevron indicators at the outer edge of a
/// scrollable HUD bar when additional items exist beyond either edge.
fn paint_scroll_edge_fades(
    painter: &egui::Painter,
    view_r: Rect,
    horizontal: bool,
    can_start: bool,
    can_end: bool,
    effective_op: f32,
) {
    let painter = painter.with_clip_rect(painter.clip_rect().expand(6.0));
    let alpha = (145.0 * effective_op.clamp(0.35, 1.0)).round() as u8;
    let col = glass_text(alpha);
    let sz = Vec2::splat(7.5);
    if horizontal {
        if can_start {
            let cr = Rect::from_center_size(Pos2::new(view_r.min.x - 3.0, view_r.center().y), sz);
            rustudio_engine::ti::paint(&painter, cr, "chevron-left", col);
        }
        if can_end {
            let cr = Rect::from_center_size(Pos2::new(view_r.max.x + 3.0, view_r.center().y), sz);
            rustudio_engine::ti::paint(&painter, cr, "chevron-right", col);
        }
    } else {
        if can_start {
            let cr = Rect::from_center_size(Pos2::new(view_r.center().x, view_r.min.y - 2.5), sz);
            rustudio_engine::ti::paint(&painter, cr, "chevron-up", col);
        }
        if can_end {
            let cr = Rect::from_center_size(Pos2::new(view_r.center().x, view_r.max.y + 2.5), sz);
            rustudio_engine::ti::paint(&painter, cr, "chevron-down", col);
        }
    }
}

fn icon_pill(
    ui: &mut egui::Ui,
    icon: &str,
    size: f32,
    active: bool,
    tint: Color32,
    tip: &str,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let bg = if active {
        theme::accent()
    } else if resp.hovered() {
        glass_ink(24)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(r, 8.0, bg);
    let col = if active { theme::text_on(bg) } else { tint };
    rustudio_engine::ti::paint(ui.painter(), r.shrink(size * 0.24), icon, col);
    if ui.input(|i| i.has_touch_screen()) {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

fn icon_labeled_pill(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    width: f32,
    height: f32,
    active: bool,
    tint: Color32,
    tip: &str,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let bg = if active {
        theme::accent()
    } else if resp.hovered() {
        glass_ink(24)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(r, 8.0, bg);
    let col = if active { theme::text_on(bg) } else { tint };
    let icon_sz = (height * 0.44).clamp(13.0, 20.0);
    let icon_r = Rect::from_center_size(
        Pos2::new(r.center().x, r.min.y + height * 0.34),
        Vec2::splat(icon_sz),
    );
    rustudio_engine::ti::paint(ui.painter(), icon_r, icon, col);
    let lbl_col = if active {
        theme::text_on(bg)
    } else {
        glass_text(225)
    };
    ui.painter().text(
        Pos2::new(r.center().x, r.max.y - 6.5),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional((height * 0.23).clamp(8.5, 10.5)),
        lbl_col,
    );
    if ui.input(|i| i.has_touch_screen()) {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

fn portrait_dock_tab(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    width: f32,
    height: f32,
    active: bool,
    tint: Color32,
    tip: &str,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let bg = if active {
        theme::accent()
    } else if resp.is_pointer_button_down_on() {
        glass_ink(32)
    } else if resp.hovered() {
        glass_ink(20)
    } else {
        Color32::TRANSPARENT
    };
    let rounding = 9.0;
    let p = ui.painter();
    if bg != Color32::TRANSPARENT {
        p.rect_filled(r, rounding, bg);
    }
    if active {
        p.rect_stroke(
            r,
            rounding,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42)),
            egui::StrokeKind::Inside,
        );
    }
    let icon_col = if active { theme::text_on(bg) } else { tint.gamma_multiply(0.92) };
    let icon_sz = (height * 0.45).clamp(13.5, 17.5);
    let icon_r = Rect::from_center_size(
        Pos2::new(r.center().x, r.min.y + height * 0.34),
        Vec2::splat(icon_sz),
    );
    rustudio_engine::ti::paint(p, icon_r, icon, icon_col);
    let lbl_col = if active {
        theme::text_on(bg)
    } else {
        glass_text(185)
    };
    p.text(
        Pos2::new(r.center().x, r.max.y - (height * 0.21).clamp(5.5, 7.5)),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional((height * 0.27).clamp(8.5, 10.0)),
        lbl_col,
    );
    if ui.input(|i| i.has_touch_screen()) {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

fn safe_bounds(screen: Rect, insets: [f32; 4], right_reserved: f32) -> [f32; 4] {
    [
        screen.min.x + insets[0].max(4.0),
        screen.min.y + insets[1].max(4.0),
        (screen.max.x - insets[2].max(4.0) - right_reserved).max(screen.min.x + 180.0),
        screen.max.y - insets[3].max(4.0),
    ]
}

fn resolve_widget_top_left(
    pl: &WidgetPlacement,
    screen: Rect,
    bounds: [f32; 4],
    right_reserved: f32,
    size: [f32; 2],
) -> [f32; 2] {
    let [mut x, y] = pl.resolve_top_left(bounds, size);
    if pl.anchor_h == rustudio_core::mobile_layout::AnchorH::Center {
        // Center against the true visible screen span (ignoring asymmetric left/right
        // notch insets like Dynamic Island in landscape) while still clamping inside `bounds`.
        let center_x = (screen.min.x + (screen.max.x - right_reserved).max(screen.min.x)) * 0.5;
        let raw_x = center_x - size[0] * 0.5 + pl.offset_x;
        x = raw_x.clamp(bounds[0], (bounds[2] - size[0]).max(bounds[0]));
    }
    [x, y]
}

const SNAP_STEPS: &[f32] = &[0.25, 0.5, 1.0, 2.0, 4.0];

#[derive(Default)]
struct LivePlayPillActions {
    stop: bool,
    switch_side: Option<rustudio_engine::runtime::Side>,
    focus_server: bool,
    focus_client: Option<usize>,
    disconnect_client: Option<usize>,
    add_client: bool,
    toggle_server_hq: bool,
    toggle_client_hq: Option<usize>,
    toggle_default_hq: Option<bool>,
    toggle_editor_ui: bool,
}

fn has_hardware_keyboard() -> bool {
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::has_hardware_keyboard();
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::has_hardware_keyboard();
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        false
    }
}

impl Editor {
    /// Resets per-frame touch fly state and draws the Edit-mode dynamic fly
    /// joystick + right-thumb Up/Down altitude buttons.
    /// Used in both Mobile UI (layout-driven) and Desktop UI (viewport-bounded).
    pub fn draw_edit_fly_pad(&mut self, ctx: &egui::Context) {
        self.mobile_ui.fly_vec = Vec3::ZERO;
        self.mobile_ui.joystick_active = false;
        self.mobile_ui.joystick_zone_rect = Rect::NOTHING;
        self.mobile_ui.altitude_zone_rect = Rect::NOTHING;

        #[cfg(test)]
        let mobile_on = crate::viewport::gizmo_tests::test_mobile_ui_override()
            .unwrap_or_else(rustudio_core::rustudio_settings::mobile_ui);
        #[cfg(not(test))]
        let mobile_on = rustudio_core::rustudio_settings::mobile_ui();
        let desktop_on = !mobile_on && rustudio_core::rustudio_settings::desktop_fly_pad();
        if !mobile_on && !desktop_on {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
            self.mobile_ui.altitude_touch = None;
            return;
        }
        let customizing = (mobile_on && self.mobile_ui.customize_mode)
            || (desktop_on && self.mobile_ui.desktop_fly_customize);
        if self.game.play_game_input()
            || (mobile_on && self.mobile_client_playing())
            || (mobile_on && !self.mobile_ui.show_fly_pad && !customizing)
            || (mobile_on && has_hardware_keyboard() && !customizing)
            || (desktop_on && self.ui.viewport_hidden)
        {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
            self.mobile_ui.altitude_touch = None;
            return;
        }
        if self.start.visible
            || (mobile_on && (self.mobile_ui.menu_open || self.mobile_ui.insert_open || self.mobile_ui.open_dropdown.is_some()))
            || self.device_sim.popup.is_some()
            || self.device_sim.calibrating.is_some()
            || self.device_sim.manage.is_some()
            || self.ui.studio_settings.open
            || self.ui.beta_features.is_some()
            || self.props.number_seq_editor.is_some()
            || self.props.color_seq_editor.is_some()
            || self.ui.debug_report.open
            || self.plugin_bar.shortcuts.open
            || self.cloud.settings_open
            || self.plugin_store.ui.open
            || self.game.account.open
            || (mobile_on && self.mobile_ui.open_drawer == Some(MobileDrawer::Scripts) && self.mobile_ui.scripts_fullscreen)
            || (mobile_on
                && self.mobile_ui.open_drawer.is_some_and(MobileDrawer::is_wide_bottom_in_landscape)
                && self.mobile_ui.wide_drawer_fullscreen)
        {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
            self.mobile_ui.altitude_touch = None;
            return;
        }
        let screen = ctx.content_rect();
        let rect = if mobile_on && self.game.device.is_some() { screen } else { self.game.viewport_rect };
        let (min_w, min_h) = if mobile_on { (260.0, 180.0) } else { (120.0, 86.0) };
        if !rect.is_positive() || rect.width() < min_w || rect.height() < min_h {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
            self.mobile_ui.altitude_touch = None;
            return;
        }
        let portrait = screen.height() > screen.width();
        let anim_open = mobile_on
            && matches!(
                self.mobile_ui.open_drawer,
                Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)
            );
        let wide_bottom_open = mobile_on
            && self
                .mobile_ui
                .open_drawer
                .is_some_and(MobileDrawer::is_wide_bottom_in_landscape);
        if mobile_on
            && !anim_open
            && (portrait || wide_bottom_open)
            && self.mobile_ui.open_drawer.is_some()
            && !customizing
        {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
            self.mobile_ui.altitude_touch = None;
            return;
        }

        let insets = crate::android_bridge::safe_insets_for(ctx);
        self.game.native_safe_insets = crate::android_bridge::play_safe_insets_for(ctx);
        let compact = portrait || screen.height() < 420.0;
        let drawer_slide = if mobile_on && !portrait && !customizing {
            self.mobile_ui.drawer_slide()
        } else {
            0.0
        };
        let drawer_w = if drawer_slide > 0.005 {
            (self.mobile_ui.landscape_drawer_width(screen.width()) + 8.0) * drawer_slide
        } else {
            0.0
        };
        let mut bounds = if mobile_on {
            safe_bounds(screen, insets, drawer_w)
        } else {
            let pad = (rect.width().min(rect.height()) * 0.04).clamp(6.0, 14.0);
            [
                (rect.min.x + pad).min(rect.center().x),
                (rect.min.y + pad).min(rect.center().y),
                (rect.max.x - pad).max(rect.center().x),
                (rect.max.y - pad).max(rect.center().y),
            ]
        };
        // When Animation Editor is open as a bottom sheet, lift the fly joystick
        // and altitude rocker cleanly above the timeline so camera movement stays
        // available while posing the rig in the upper 3D viewport.
        let anim_lifted = mobile_on && anim_open && !customizing;
        if anim_lifted {
            let sheet_top = self
                .mobile_ui
                .widget_rects
                .get("mobile_drawer_sheet")
                .filter(|r| r.is_positive())
                .map(|r| r.min.y)
                .unwrap_or_else(|| {
                    let est_h = if portrait {
                        (screen.height() * 0.48).clamp(160.0, 440.0) + 46.0
                    } else {
                        (screen.height() * 0.46).clamp(180.0, 340.0)
                    };
                    screen.max.y - insets[3].max(8.0) - est_h
                });
            bounds[3] = (sheet_top - 8.0).max(bounds[1] + 96.0);
        }
        let hud_hide = if mobile_on && !customizing {
            self.mobile_ui.hud_hide_eased()
        } else {
            0.0
        };
        let hud_hidden = mobile_on && !customizing && self.mobile_ui.hud_hidden;
        if hud_hidden {
            self.mobile_ui.altitude_touch = None;
        }

        // Read Joystick config from layout (Mobile UI) or persisted `desktop_fly` config (Desktop UI),
        // layered with unconstrained user overrides from `rustudio_settings::fly_gizmos_settings()`.
        #[cfg(test)]
        let classic_stick = crate::viewport::gizmo_tests::test_classic_thumbstick_override()
            .unwrap_or_else(rustudio_core::rustudio_settings::classic_thumbstick);
        #[cfg(not(test))]
        let classic_stick = rustudio_core::rustudio_settings::classic_thumbstick();
        let fly_custom_all = rustudio_core::rustudio_settings::fly_gizmos_settings();
        let fly_ov = fly_custom_all.profile(mobile_on, portrait);
        let (j_vis, j_pl, j_rad, j_hit, j_dyn_cfg, j_op_base) = if mobile_on {
            self.mobile_ui
                .layout
                .widget("joystick")
                .map(|w| {
                    let pl = *w.placement(portrait);
                    let (r, h, d) = match w.kind {
                        WidgetKind::Joystick { radius, touch_pad, dynamic } => (radius, touch_pad, dynamic),
                        _ => (56.0, 91.0, true),
                    };
                    (pl.visible, pl, r, h, d, w.opacity)
                })
                .unwrap_or((true, WidgetPlacement::new(rustudio_core::mobile_layout::AnchorH::Left, rustudio_core::mobile_layout::AnchorV::Bottom, 71.0, 62.0), 56.0, 91.0, true, 0.88))
        } else {
            let df = &self.mobile_ui.layout.desktop_fly;
            (
                df.joystick_placement.visible,
                df.joystick_placement,
                df.joystick_radius,
                df.joystick_touch_pad,
                df.joystick_dynamic,
                df.joystick_opacity,
            )
        };
        let j_dyn = j_dyn_cfg && !classic_stick;
        let j_scale = fly_ov.joy_scale.unwrap_or(j_pl.scale).clamp(0.20, 8.0);
        let j_op = fly_ov.joy_opacity.unwrap_or(j_op_base).clamp(0.0, 1.0);

        // Read Altitude Pad config from layout (Mobile UI) or persisted `desktop_fly` config (Desktop UI).
        let (a_vis, a_pl, a_sz, a_horiz, a_op_base) = if mobile_on {
            self.mobile_ui
                .layout
                .widget("altitude")
                .map(|w| {
                    let pl = *w.placement(portrait);
                    let (s, hz) = match w.kind {
                        WidgetKind::AltitudePad { button_size, horizontal } => (button_size, horizontal),
                        _ => (46.0, false),
                    };
                    (pl.visible, pl, s, hz, w.opacity)
                })
                .unwrap_or((true, WidgetPlacement::new(rustudio_core::mobile_layout::AnchorH::Right, rustudio_core::mobile_layout::AnchorV::Bottom, 80.0, 62.0), 46.0, false, 0.88))
        } else {
            let df = &self.mobile_ui.layout.desktop_fly;
            (
                df.altitude_placement.visible,
                df.altitude_placement,
                df.altitude_button_size,
                df.altitude_horizontal,
                df.altitude_opacity,
            )
        };
        let a_scale = fly_ov.alt_scale.unwrap_or(a_pl.scale).clamp(0.20, 8.0);
        let a_op = fly_ov.alt_opacity.unwrap_or(a_op_base).clamp(0.0, 1.0);

        let mut j_pl = j_pl;
        let mut a_pl = a_pl;
        let tight_anim = anim_lifted && (bounds[3] - bounds[1]) < 240.0;
        let lift_scale = if tight_anim { 0.78 } else { 1.0 };
        if anim_lifted {
            j_pl.offset_y = j_pl.offset_y.min(10.0);
            a_pl.offset_y = a_pl.offset_y.min(10.0);
        }

        let desktop_scale = if mobile_on {
            1.0
        } else {
            (rect.width().min(rect.height()) / 360.0).clamp(0.56, 0.92)
        };
        // Basic sanity guards only: allow shrinking small or scaling up to fit the viewport.
        let max_pad_r = (rect.width().min(rect.height()) * 0.48).max(32.0);
        // 1:1 Roblox Playtest CoreScript DynamicThumbstick.lua:468 — scaleFactor = 2 if min(w,h) > 500 else 1.
        let dyn_base_scale = if rect.width().min(rect.height()) > 500.0 {
            2.0
        } else {
            1.0
        };
        let dyn_outer_ring = (74.0 * dyn_base_scale * j_scale * lift_scale).clamp(24.0, max_pad_r * 2.0);
        let dyn_metrics = DynamicThumbstickMetrics::from_outer_ring_size(dyn_outer_ring);
        let pad_r = if classic_stick {
            if mobile_on {
                (j_rad * j_scale * if compact { 0.86 } else { 1.0 } * lift_scale).clamp(12.0, max_pad_r)
            } else {
                (j_rad * desktop_scale * j_scale).clamp(12.0, max_pad_r)
            }
        } else {
            dyn_metrics.outer_ring_size * 0.5
        };
        let hit_pad = if mobile_on {
            (j_hit * if compact { 0.72 } else { 1.0 } * if anim_lifted { 0.55 } else { 1.0 }).max(0.0)
        } else {
            j_hit.max(0.0)
        };

        let ring_size = [pad_r * 2.0, pad_r * 2.0];
        let [jx, jy] = j_pl.resolve_top_left(bounds, ring_size);
        let default_rest_center = Pos2::new(jx + pad_r, jy + pad_r);
        let rest_center = if fly_ov.joy_pos_x.is_some() || fly_ov.joy_pos_y.is_some() {
            let cx = fly_ov
                .joy_pos_x
                .map_or(default_rest_center.x, |nx| rect.min.x + nx * rect.width());
            let cy = fly_ov
                .joy_pos_y
                .map_or(default_rest_center.y, |ny| rect.min.y + ny * rect.height());
            let min_cx = (rect.min.x + pad_r).min(rect.center().x);
            let max_cx = (rect.max.x - pad_r).max(rect.center().x);
            let min_cy = (rect.min.y + pad_r).min(rect.center().y);
            let max_cy = if anim_lifted {
                (bounds[3] - pad_r).max(min_cy)
            } else {
                (rect.max.y - pad_r).max(rect.center().y)
            };
            Pos2::new(cx.clamp(min_cx, max_cx), cy.clamp(min_cy, max_cy))
        } else {
            default_rest_center
        };
        let ring_rect = Rect::from_center_size(rest_center, Vec2::splat(pad_r * 2.0));
        self.mobile_ui.widget_rects.insert("joystick".into(), ring_rect);

        let zone_max_y = if anim_lifted {
            bounds[3].min(rect.max.y)
        } else {
            rect.max.y
        };

        let max_alt_btn = (rect.width().min(rect.height()) * 0.46).max(24.0);
        let alt_btn_sz = if mobile_on {
            (a_sz * a_scale * if compact { 0.91 } else { 1.0 } * lift_scale).clamp(12.0, max_alt_btn)
        } else {
            (a_sz * desktop_scale * a_scale).clamp(12.0, max_alt_btn)
        };
        // Connected rocker capsule: Up and Down touch seamlessly at the center divider.
        let alt_size = if a_horiz {
            [alt_btn_sz * 2.0, alt_btn_sz]
        } else {
            [alt_btn_sz, alt_btn_sz * 2.0]
        };
        let [ax_def, ay_def] = a_pl.resolve_top_left(bounds, alt_size);
        let [ax, ay] = if fly_ov.alt_pos_x.is_some() || fly_ov.alt_pos_y.is_some() {
            let def_cx = ax_def + alt_size[0] * 0.5;
            let def_cy = ay_def + alt_size[1] * 0.5;
            let cx = fly_ov
                .alt_pos_x
                .map_or(def_cx, |nx| rect.min.x + nx * rect.width());
            let cy = fly_ov
                .alt_pos_y
                .map_or(def_cy, |ny| rect.min.y + ny * rect.height());
            let half_w = alt_size[0] * 0.5;
            let half_h = alt_size[1] * 0.5;
            let min_cx = (rect.min.x + half_w).min(rect.center().x);
            let max_cx = (rect.max.x - half_w).max(rect.center().x);
            let min_cy = (rect.min.y + half_h).min(rect.center().y);
            let max_cy = if anim_lifted {
                (bounds[3] - half_h).max(min_cy)
            } else {
                (rect.max.y - half_h).max(rect.center().y)
            };
            [
                cx.clamp(min_cx, max_cx) - half_w,
                cy.clamp(min_cy, max_cy) - half_h,
            ]
        } else {
            [ax_def, ay_def]
        };
        let up_r = Rect::from_min_size(Pos2::new(ax, ay), Vec2::splat(alt_btn_sz));
        let dn_r = if a_horiz {
            Rect::from_min_size(Pos2::new(ax + alt_btn_sz, ay), Vec2::splat(alt_btn_sz))
        } else {
            Rect::from_min_size(Pos2::new(ax, ay + alt_btn_sz), Vec2::splat(alt_btn_sz))
        };
        let alt_rect = up_r.union(dn_r);
        let alt_zone = if let Some(z) = fly_ov.alt_zone {
            let zr = fly_zone_to_rect(z, rect);
            if anim_lifted {
                Rect::from_min_max(
                    Pos2::new(zr.min.x, zr.min.y.min(zone_max_y - 24.0)),
                    Pos2::new(zr.max.x, zr.max.y.min(zone_max_y)),
                )
            } else {
                zr
            }
        } else {
            Rect::from_min_max(
                Pos2::new((alt_rect.min.x - 8.0).max(rect.min.x), (alt_rect.min.y - 8.0).max(rect.min.y)),
                Pos2::new((alt_rect.max.x + 8.0).min(rect.max.x), (alt_rect.max.y + 8.0).min(zone_max_y)),
            )
        };
        self.mobile_ui.widget_rects.insert("altitude".into(), alt_rect);
        self.mobile_ui.widget_rects.insert("altitude_zone".into(), alt_zone);

        let stick_zone = if let Some(z) = fly_ov.joy_zone {
            let zr = fly_zone_to_rect(z, rect);
            if anim_lifted {
                Rect::from_min_max(
                    Pos2::new(zr.min.x, zr.min.y.min(zone_max_y - 24.0)),
                    Pos2::new(zr.max.x, zr.max.y.min(zone_max_y)),
                )
            } else {
                zr
            }
        } else {
            // Compensate for small UI zoom so the dynamic thumbstick touch area
            // never shrinks to an unusable corner strip when the user lowers UI scale.
            let zoom_comp = (1.0 / ctx.zoom_factor().max(0.45)).clamp(1.0, 2.2);
            let eff_hit_pad = if !classic_stick {
                (hit_pad * zoom_comp).max(52.0 * zoom_comp)
            } else {
                hit_pad
            };
            let min_zone_w = if !classic_stick {
                (rect.width() * 0.28).clamp(150.0, 320.0)
            } else {
                0.0
            };
            let min_zone_h = if !classic_stick {
                (rect.height() * 0.34).clamp(140.0, 280.0)
            } else {
                0.0
            };
            let x0 = (rest_center.x - pad_r - eff_hit_pad).max(rect.min.x);
            let y1 = (rest_center.y + pad_r + eff_hit_pad * 0.6).min(zone_max_y);
            let x1 = (rest_center.x + pad_r + eff_hit_pad)
                .max(x0 + min_zone_w)
                .min(rect.max.x);
            let y0 = (rest_center.y - pad_r - eff_hit_pad)
                .min(y1 - min_zone_h)
                .max(rect.min.y);
            Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1))
        };
        self.mobile_ui.widget_rects.insert("joystick_zone".into(), stick_zone);
        let paint_clip = if mobile_on { screen } else { rect };

        // Continuous signed altitude velocity (-1.0..=1.0) from touch position relative
        // to the rocker midpoint (or custom activation zone center if moved away) so
        // sliding cleanly switches Up <-> Down even if the thumb drifts slightly sideways.
        let alt_vel_center = if alt_zone.contains(alt_rect.center()) {
            alt_rect.center()
        } else {
            alt_zone.center()
        };
        let alt_vel_at = |pos: Pos2| -> f32 {
            let delta = if a_horiz {
                alt_vel_center.x - pos.x
            } else {
                alt_vel_center.y - pos.y
            };
            if delta.abs() < 3.0 {
                0.0
            } else {
                let t = ((delta.abs() - 3.0) / (alt_btn_sz * 0.72).max(12.0)).clamp(0.0, 1.0);
                let mag = 0.38 + 0.62 * t;
                delta.signum() * mag
            }
        };

        let gui_editing = self.gui_gizmo.is_dragging() || self.gui_gizmo.is_editing_text();
        if gui_editing {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
            self.mobile_ui.altitude_touch = None;
        }
        let selected_gui_bounds = self.selected_screen_gui_bounds(rect);
        let joy_active_already =
            self.mobile_ui.joystick_touch.is_some() || self.mobile_ui.joystick_mouse_origin.is_some();
        let plugin_wants_pos = |p: Pos2| {
            self.plugin_ui.core_object_at(p).is_some()
                || self.plugin_ui.core_adornment_at(p, 14.0)
        };
        let (ptr_pos, touch_pos) = ctx.input(|i| {
            // On iOS/Android, `PointerGone` is stripped so `hover_pos()` stays
            // pinned at the last tapped UI/GUI position after finger lift; only
            // consult `hover_pos()` when a pointer is actively down (or on non-touch
            // desktop pointers) so a stale hover never locks out the fly joystick.
            let use_hover = i.pointer.any_down()
                || (!cfg!(any(target_os = "ios", target_os = "android"))
                    && !rustudio_core::rustudio_settings::touch_device());
            let pp = i
                .pointer
                .press_origin()
                .or_else(|| i.pointer.any_down().then(|| i.pointer.interact_pos()).flatten())
                .or_else(|| use_hover.then(|| i.pointer.hover_pos()).flatten());
            let mut tp = None;
            for ev in &i.events {
                if let egui::Event::Touch { phase, pos, .. } = *ev {
                    if matches!(phase, egui::TouchPhase::Start | egui::TouchPhase::Move) {
                        tp = Some(pos);
                    }
                }
            }
            (pp, tp)
        });
        let ptr_on_gui = ptr_pos
            .is_some_and(|p| self.gui_gizmo_wants_pointer(rect, p) || plugin_wants_pos(p))
            || touch_pos
                .is_some_and(|p| self.gui_gizmo_wants_pointer(rect, p) || plugin_wants_pos(p));
        let gui_overlaps_stick = selected_gui_bounds.is_some_and(|b| b.intersects(stick_zone));
        let joy_interactable =
            !customizing && (joy_active_already || (!gui_editing && !gui_overlaps_stick && !ptr_on_gui));

        let joy_layer_id = egui::LayerId::new(egui::Order::Middle, egui::Id::new("edit_fly_joystick_area"));
        let alt_layer_id = egui::LayerId::new(egui::Order::Middle, egui::Id::new("edit_fly_altitude_area"));
        let viewport_layer_id = self.hud.viewport_layer;
        let modal_open_now = ctx.memory(|m| m.top_modal_layer()).is_some();
        let drawer_sheet_rect = self
            .mobile_ui
            .open_drawer
            .and_then(|_| self.mobile_ui.widget_rects.get("mobile_drawer_sheet").copied());
        // Collect every visible non-fly overlying UI area rect (Middle / Foreground /
        // Tooltip) so coverage checks do not depend on `layer_id_at` z-order promotion
        // when the altitude area hides and reappears on a later frame.
        let overlay_rects: Vec<Rect> = {
            let visible_layers = ctx.memory(|m| {
                let vis = m.areas().visible_layer_ids();
                m.layer_ids()
                    .filter(|l| {
                        vis.contains(l)
                            && *l != joy_layer_id
                            && *l != alt_layer_id
                            && viewport_layer_id != Some(*l)
                            && matches!(
                                l.order,
                                egui::Order::Middle | egui::Order::Foreground | egui::Order::Tooltip
                            )
                            && m.areas().is_interactable(*l)
                    })
                    .filter_map(|l| m.area_rect(l.id).map(|r| (l, r)))
                    .collect::<Vec<_>>()
            });
            visible_layers
                .into_iter()
                .map(|(l, r)| {
                    ctx.layer_transform_to_global(l)
                        .map_or(r, |t| t.mul_rect(r))
                })
                .filter(|r| r.is_positive())
                .collect()
        };
        let ui_covers_point = |ed: &Editor, pos: Pos2| -> bool {
            if modal_open_now || ed.mobile_ui.context_popover.is_some() {
                return true;
            }
            if drawer_sheet_rect.is_some_and(|r| r.contains(pos)) {
                return true;
            }
            if ed.plugin_ui.core_object_at(pos).is_some()
                || ed.plugin_ui.core_adornment_at(pos, 14.0)
            {
                return true;
            }
            if overlay_rects.iter().any(|r| r.contains(pos)) {
                return true;
            }
            ctx.layer_id_at(pos).is_some_and(|l| {
                l != joy_layer_id
                    && l != alt_layer_id
                    && viewport_layer_id != Some(l)
                    && l.order != egui::Order::Background
            })
        };
        let up_covered = !customizing && ui_covers_point(self, up_r.center());
        let dn_covered = !customizing && ui_covers_point(self, dn_r.center());
        let alt_covered_by_ui = !customizing
            && (modal_open_now
                || self.mobile_ui.context_popover.is_some()
                || drawer_sheet_rect.is_some_and(|r| r.intersects(alt_rect))
                || ui_covers_point(self, alt_rect.center())
                || up_covered
                || dn_covered);

        if !j_vis {
            self.mobile_ui.joystick_touch = None;
            self.mobile_ui.joystick_mouse_origin = None;
        }
        if (j_vis || a_vis) && !customizing && !gui_editing {
            let can_start_at = |ed: &Editor, pos: Pos2, allow_alt: bool| -> bool {
                if allow_alt && alt_covered_by_ui {
                    return false;
                }
                if ui_covers_point(ed, pos) {
                    return false;
                }
                if allow_alt && up_r.contains(pos) && up_covered {
                    return false;
                }
                if allow_alt && dn_r.contains(pos) && dn_covered {
                    return false;
                }
                true
            };
            // Copy touch events out of `ctx.input` first — calling
            // `ctx.layer_id_at` inside `ctx.input` deadlocks egui's RwLock.
            // Note: check the `WindowFocused(false)` edge event rather than
            // `!i.focused`, because `egui-winit` initializes `focused: false`
            // and on Android `MainEvent::GainedFocus` often fires before
            // `egui_winit::State::new()`, leaving `i.focused == false` on launch.
            let (focus_lost, no_touches, touch_events) = ctx.input(|i| {
                let focus_lost = i
                    .events
                    .iter()
                    .any(|ev| matches!(ev, egui::Event::WindowFocused(false)));
                let no_t = focus_lost || (!i.any_touches() && !i.pointer.primary_down());
                let evs: Vec<(egui::TouchId, egui::TouchPhase, Pos2)> = i
                    .events
                    .iter()
                    .filter_map(|ev| match *ev {
                        egui::Event::Touch { id, phase, pos, .. } => Some((id, phase, pos)),
                        _ => None,
                    })
                    .collect();
                (focus_lost, no_t, evs)
            });
            if modal_open_now || no_touches {
                #[cfg(any(target_os = "android", target_os = "ios"))]
                if (focus_lost || modal_open_now)
                    && (self.mobile_ui.joystick_touch.is_some()
                        || self.mobile_ui.altitude_touch.is_some())
                {
                    rustudio_core::android_telemetry::push(
                        "input",
                        &format!(
                            "touch_reset kind=fly_pad focus_lost={focus_lost} modal={modal_open_now}"
                        ),
                    );
                }
                let _ = focus_lost;
                self.mobile_ui.joystick_touch = None;
                self.mobile_ui.joystick_mouse_origin = None;
                self.mobile_ui.altitude_touch = None;
            }
            let exclusive_user_plugin = self.plugins.has_exclusive_user_plugin();
            let plugin_dragging_now = exclusive_user_plugin && self.plugin_ui.view_primary_down();
            for (id, phase, pos) in touch_events {
                if self.virtual_mouse.is_touch_owned(id)
                    || self.mobile_ui.virtual_keyboard.is_touch_owned(id)
                {
                    continue;
                }
                match phase {
                    egui::TouchPhase::Start => {
                        if self.drag.is_some()
                            || self.part_drag.is_some()
                            || plugin_dragging_now
                            || self.gui_gizmo_wants_pointer(rect, pos)
                        {
                            continue;
                        }
                        if a_vis
                            && !hud_hidden
                            && hud_hide < 0.05
                            && !alt_covered_by_ui
                            && self.mobile_ui.altitude_touch.is_none()
                            && alt_zone
                                .union(alt_rect)
                                .expand(if mobile_on && !exclusive_user_plugin { 4.0 } else { 2.0 })
                                .contains(pos)
                            && can_start_at(self, pos, true)
                        {
                            let v = alt_vel_at(pos);
                            let init = if v == 0.0 {
                                if up_r.contains(pos) { 0.5 } else { -0.5 }
                            } else {
                                v
                            };
                            self.mobile_ui.altitude_touch = Some((id, init));
                            android_bridge::haptic(HapticKind::Tick);
                        } else if j_vis
                            && self.mobile_ui.joystick_touch.is_none()
                            && if !exclusive_user_plugin {
                                if fly_ov.joy_zone.is_some() {
                                    stick_zone.contains(pos)
                                } else {
                                    stick_zone.union(ring_rect).contains(pos)
                                }
                            } else {
                                ring_rect.expand(6.0).contains(pos)
                            }
                            && can_start_at(self, pos, false)
                        {
                            let anchor = if j_dyn && !exclusive_user_plugin {
                                // 1:1 Roblox TouchThumbstick.lua:198 & DynamicThumbstick.lua:300:
                                // start position is the exact touch-down point.
                                pos
                            } else {
                                rest_center
                            };
                            self.mobile_ui.joystick_touch = Some((id, anchor, pos));
                            if !classic_stick {
                                self.mobile_ui.dynamic_stick.on_touch_began(anchor, portrait);
                            }
                        }
                    }
                    egui::TouchPhase::Move => {
                        if let Some((jid, anchor, jpos)) = &mut self.mobile_ui.joystick_touch {
                            if *jid == id {
                                *jpos = pos;
                                if !classic_stick {
                                    self.mobile_ui.dynamic_stick.on_touch_moved(*anchor, pos);
                                }
                            }
                        }
                        if let Some((aid, y_dir)) = &mut self.mobile_ui.altitude_touch {
                            if *aid == id {
                                let next = alt_vel_at(pos);
                                if next != 0.0 && *y_dir != 0.0 && next.signum() != y_dir.signum() {
                                    android_bridge::haptic(HapticKind::Tick);
                                }
                                *y_dir = next;
                            }
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        if self.mobile_ui.joystick_touch.is_some_and(|(jid, _, _)| jid == id) {
                            self.mobile_ui.joystick_touch = None;
                            if !classic_stick {
                                self.mobile_ui.dynamic_stick.on_touch_ended();
                            }
                        }
                        if self.mobile_ui.altitude_touch.is_some_and(|(aid, _)| aid == id) {
                            self.mobile_ui.altitude_touch = None;
                        }
                    }
                }
            }
        }

        if j_vis || customizing {
            if joy_interactable {
                self.mobile_ui.joystick_zone_rect = stick_zone;
            }
            egui::Area::new(egui::Id::new("edit_fly_joystick_area"))
                .order(egui::Order::Middle)
                .fixed_pos(stick_zone.min)
                .constrain(false)
                .interactable(joy_interactable)
                .show(ctx, |ui| {
                    let (zone_r, stick_resp) = ui.allocate_exact_size(
                        stick_zone.size(),
                        if joy_interactable { Sense::click_and_drag() } else { Sense::hover() },
                    );

                    // If a tap inside the joystick zone landed on an unselected ScreenGui
                    // object, select it (and focus TextBox) instead of swallowing the tap.
                    if !customizing && !gui_editing && stick_resp.clicked() {
                        if let Some(p) = stick_resp.interact_pointer_pos() {
                            if let Some(hit) = self.screen_gui_at(p) {
                                self.select(vec![hit]);
                                if self.game.doc.class_of(hit).is_some_and(|c| c.as_str() == "TextBox") {
                                    let canvas_p = self.game.gui.pointer_map.map_or(p, |m| m * p);
                                    self.start_inline_text(ctx, hit, Some(canvas_p), false);
                                }
                            }
                        }
                    }

                    let mut active_center = rest_center;
                    let mut active_pos: Option<Pos2> = None;
                    if !customizing && !gui_editing {
                        if let Some((_, anchor, pos)) = self.mobile_ui.joystick_touch {
                            active_center = anchor;
                            active_pos = Some(pos);
                        } else if self.mobile_ui.altitude_touch.is_none()
                            && self.mobile_ui.look_touch.is_none()
                            && self.mobile_ui.viewport_touches.is_empty()
                            && (stick_resp.dragged() || stick_resp.is_pointer_button_down_on())
                        {
                            let (press_origin, interact_pos) = ctx.input(|i| (i.pointer.press_origin(), i.pointer.interact_pos()));
                            let stick_hit = zone_r.union(ring_rect).expand(4.0);
                            let origin_ok = self.mobile_ui.joystick_mouse_origin.is_some()
                                || press_origin.is_none_or(|o| stick_hit.contains(o));
                            let press_on_gui = self.mobile_ui.joystick_mouse_origin.is_none()
                                && press_origin
                                    .or(interact_pos)
                                    .is_some_and(|p| {
                                        self.gui_gizmo_wants_pointer(rect, p)
                                            || self.plugin_ui.core_object_at(p).is_some()
                                            || self.plugin_ui.core_adornment_at(p, 14.0)
                                    });
                            if origin_ok && !press_on_gui {
                                if let Some(p) = interact_pos {
                                    let is_new_mouse_drag = self.mobile_ui.joystick_mouse_origin.is_none();
                                    let origin = *self.mobile_ui.joystick_mouse_origin.get_or_insert_with(|| {
                                        if j_dyn {
                                            press_origin.unwrap_or(p)
                                        } else {
                                            rest_center
                                        }
                                    });
                                    if !classic_stick {
                                        if is_new_mouse_drag {
                                            self.mobile_ui.dynamic_stick.on_touch_began(origin, portrait);
                                        }
                                        self.mobile_ui.dynamic_stick.on_touch_moved(origin, p);
                                    }
                                    active_center = origin;
                                    active_pos = Some(p);
                                }
                            }
                        } else {
                            if self.mobile_ui.joystick_mouse_origin.take().is_some() && !classic_stick {
                                self.mobile_ui.dynamic_stick.on_touch_ended();
                            }
                        }
                    }

                    let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.1);
                    if let Some(p) = active_pos {
                        let sample = if classic_stick {
                            evaluate_classic_thumbstick(p - active_center, pad_r)
                        } else {
                            self.mobile_ui.dynamic_stick.on_touch_moved(active_center, p);
                            evaluate_dynamic_thumbstick(p - active_center, &dyn_metrics)
                        };
                        if sample.magnitude > 0.0 {
                            self.mobile_ui.fly_vec.x = sample.dir.x * sample.magnitude;
                            self.mobile_ui.fly_vec.z = -sample.dir.y * sample.magnitude;
                        }
                        self.mobile_ui.joystick_active = true;
                        self.mobile_ui.joystick_knob_vis = sample.knob_offset;
                        self.mobile_ui.joystick_anchor_vis = Some(active_center);
                        ctx.request_repaint();
                    } else {
                        if !classic_stick {
                            self.mobile_ui.dynamic_stick.on_touch_ended();
                        }
                        // Snap classic stick cleanly back to rest center (`TouchThumbstick:OnInputEnded`).
                        self.mobile_ui.joystick_knob_vis = Vec2::ZERO;
                        self.mobile_ui.joystick_anchor_vis = None;
                    }
                    if !classic_stick && self.mobile_ui.dynamic_stick.step(dt) {
                        ctx.request_repaint();
                    }

                    if hud_hide < 0.995 {
                        let p = ui.painter().with_clip_rect(paint_clip);
                        let j_slide = hud_hide_offset(&j_pl, ring_rect.min, ring_size, screen, true, hud_hide);
                        let vis_anchor = self.mobile_ui.joystick_anchor_vis.unwrap_or(active_center);
                        let draw_center = vis_anchor + j_slide;
                        let vis_mul = (if j_vis { j_op } else { 0.30 }) * (1.0 - hud_hide);

                        if classic_stick {
                            // 1:1 Roblox CoreGui TouchThumbstick (`TouchControlsSheet.png`):
                            // OuterImage (220×220 -> thumbstickSize × thumbstickSize)
                            // StickImage (111×111 -> thumbstickSize/2 × thumbstickSize/2, ZIndex 2)
                            let (outer_tex, stick_tex) =
                                load_classic_thumbstick_sprites(ctx, &mut self.mobile_ui.classic_sprites);
                            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                            let tint = Color32::from_white_alpha(
                                (255.0 * vis_mul).round().clamp(0.0, 255.0) as u8,
                            );
                            let outer_rect =
                                Rect::from_center_size(draw_center, Vec2::splat(pad_r * 2.0));
                            let knob_center = draw_center + self.mobile_ui.joystick_knob_vis;
                            let stick_rect =
                                Rect::from_center_size(knob_center, Vec2::splat(pad_r));
                            p.image(outer_tex.id(), outer_rect, uv, tint);
                            p.image(stick_tex.id(), stick_rect, uv, tint);
                        } else {
                            // 1:1 Roblox Playtest CoreScript `DynamicThumbstick.lua`:
                            // Uses `TouchControlsSheetV2.png` rect `(1, 1, 144, 144)` for:
                            // - `ThumbstickStart` (ZIndex 10, black outerRingSize before first touch,
                            //   then shrinks to 0 over 0.5s Quad Out)
                            // - `ThumbstickEnd` (ZIndex 10, white 0.8×thumbstickSize before first touch,
                            //   morphs to black 1.0×thumbstickSize at exact finger pos with ImageTransparency 0.2)
                            // - 7 `ThumbstickMiddle` trailing dots (ZIndex 9, white, alphas 0.89..0.25)
                            let disc_tex = load_dynamic_thumbstick_sprite(
                                ctx,
                                &mut self.mobile_ui.dynamic_sprite,
                            );
                            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                            let ds = &self.mobile_ui.dynamic_stick;

                            // Brief black background flash over the activation zone on first touch per orientation.
                            if !customizing {
                                let bg_a = ds.bg_flash_alpha() * (1.0 - hud_hide);
                                if bg_a > 0.004 {
                                    p.rect_filled(
                                        zone_r,
                                        0.0,
                                        Color32::from_rgba_unmultiplied(
                                            0,
                                            0,
                                            0,
                                            (bg_a * 255.0).round().clamp(0.0, 255.0) as u8,
                                        ),
                                    );
                                }
                            }

                            // Desktop UI keeps the configured pad visible between gestures.
                            if customizing || ds.is_first_touch || (desktop_on && !self.mobile_ui.joystick_active) {
                                // Initial idle appearance (`DynamicThumbstick.lua:429-524`):
                                // Black outer startImage (`outerRingSize`) + white inner endImage (`0.8 * thumbstickSize`).
                                let idle_center = rest_center + j_slide;
                                let alpha_u8 = (255.0 * vis_mul).round().clamp(0.0, 255.0) as u8;
                                let start_rect = Rect::from_center_size(
                                    idle_center,
                                    Vec2::splat(dyn_metrics.outer_ring_size),
                                );
                                let end_rect = Rect::from_center_size(
                                    idle_center,
                                    Vec2::splat(dyn_metrics.thumbstick_size * 0.8),
                                );
                                p.image(
                                    disc_tex.id(),
                                    start_rect,
                                    uv,
                                    Color32::from_rgba_unmultiplied(0, 0, 0, alpha_u8),
                                );
                                p.image(
                                    disc_tex.id(),
                                    end_rect,
                                    uv,
                                    Color32::from_rgba_unmultiplied(255, 255, 255, alpha_u8),
                                );
                            } else {
                                let fade = ds.fade_alpha;
                                let morph = ds.first_touch_morph();
                                if fade > 0.004 || morph < 0.996 {
                                    let s_pos = ds.start_pos.unwrap_or(rest_center) + j_slide;
                                    let e_pos = ds.end_pos.unwrap_or(s_pos - j_slide) + j_slide;

                                    // ZIndex 9: 7 white trailing middle dots (`LayoutMiddleImages`).
                                    if ds.touch_moved && fade > 0.004 {
                                        let dots = layout_dynamic_middle_images(
                                            s_pos,
                                            e_pos,
                                            &dyn_metrics,
                                        );
                                        for dot in dots.into_iter().flatten() {
                                            let (d_pos, d_sz, d_base_alpha) = dot;
                                            let a = (255.0 * d_base_alpha * fade * vis_mul)
                                                .round()
                                                .clamp(0.0, 255.0)
                                                as u8;
                                            if a > 0 {
                                                let d_rect = Rect::from_center_size(
                                                    d_pos,
                                                    Vec2::splat(d_sz),
                                                );
                                                p.image(
                                                    disc_tex.id(),
                                                    d_rect,
                                                    uv,
                                                    Color32::from_rgba_unmultiplied(255, 255, 255, a),
                                                );
                                            }
                                        }
                                    }

                                    // Pre-drag first-touch idle ring smoothly fades/shrinks at `rest_center`
                                    // without ever snapping over `s_pos` or the 7 trailing white dots while
                                    // dragging (`ds.touch_moved == true` -> `start_disc_size == 0.0`).
                                    let start_sz = ds.start_disc_size(&dyn_metrics);
                                    if start_sz > 0.5 && fade > 0.004 {
                                        let a = (255.0 * fade * (1.0 - morph) * vis_mul)
                                            .round()
                                            .clamp(0.0, 255.0)
                                            as u8;
                                        if a > 0 {
                                            let start_rect = Rect::from_center_size(
                                                rest_center + j_slide,
                                                Vec2::splat(start_sz),
                                            );
                                            p.image(
                                                disc_tex.id(),
                                                start_rect,
                                                uv,
                                                Color32::from_rgba_unmultiplied(0, 0, 0, a),
                                            );
                                        }
                                    }

                                    // ZIndex 10: `endImage` tracks exact finger position, morphs
                                    // `0.8 -> 1.0 * thumbstickSize` and `white -> black`, `ImageTransparency = 0.2`.
                                    if fade > 0.004 {
                                        let end_sz = dyn_metrics.thumbstick_size
                                            * (0.8 + 0.2 * morph);
                                        let end_rgb = (255.0 * (1.0 - morph))
                                            .round()
                                            .clamp(0.0, 255.0)
                                            as u8;
                                        let end_alpha = (255.0 * 0.8 * fade * vis_mul)
                                            .round()
                                            .clamp(0.0, 255.0)
                                            as u8;
                                        let end_rect = Rect::from_center_size(
                                            e_pos,
                                            Vec2::splat(end_sz),
                                        );
                                        p.image(
                                            disc_tex.id(),
                                            end_rect,
                                            uv,
                                            Color32::from_rgba_unmultiplied(
                                                end_rgb,
                                                end_rgb,
                                                end_rgb,
                                                end_alpha,
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                });
        }

        if (a_vis || customizing) && hud_hide < 0.995 {
            let alt_enabled = !customizing
                && !hud_hidden
                && hud_hide < 0.05
                && !gui_editing
                && !alt_covered_by_ui
                && !selected_gui_bounds.is_some_and(|b| b.intersects(alt_zone));
            if !alt_enabled {
                self.mobile_ui.altitude_touch = None;
            }
            if alt_enabled {
                self.mobile_ui.altitude_zone_rect = alt_zone;
            }
            if !alt_covered_by_ui {
            let alt_slide = hud_hide_offset(&a_pl, alt_rect.min, alt_size, screen, a_horiz, hud_hide);
            let draw_alt_zone = alt_zone.translate(alt_slide);
            let draw_alt_rect = alt_rect.translate(alt_slide);
            let draw_up_r = up_r.translate(alt_slide);
            let draw_dn_r = dn_r.translate(alt_slide);
            let alt_touch_y = if alt_enabled {
                self.mobile_ui.altitude_touch.map_or(0.0, |(_, y)| y)
            } else {
                0.0
            };
            egui::Area::new(egui::Id::new("edit_fly_altitude_area"))
                .order(egui::Order::Middle)
                .fixed_pos(draw_alt_zone.min)
                .constrain(false)
                .interactable(alt_enabled)
                .show(ctx, |ui| {
                    let _ = ui.allocate_exact_size(draw_alt_zone.size(), Sense::hover());
                    let rocker_resp = ui.interact(
                        draw_alt_zone.union(draw_alt_rect),
                        ui.id().with("fly_alt_rocker"),
                        if alt_enabled { Sense::click_and_drag() } else { Sense::hover() },
                    );
                    let mut active_y = if alt_enabled && self.mobile_ui.altitude_touch.is_some() {
                        alt_touch_y
                    } else if alt_enabled
                        && self.mobile_ui.joystick_touch.is_none()
                        && self.mobile_ui.look_touch.is_none()
                        && (rocker_resp.is_pointer_button_down_on() || rocker_resp.dragged())
                    {
                        let (press_origin, interact_pos) = ctx.input(|i| (i.pointer.press_origin(), i.pointer.interact_pos()));
                        let alt_hit = draw_alt_zone.union(draw_alt_rect).expand(6.0);
                        if press_origin.is_none_or(|o| alt_hit.contains(o)) {
                            interact_pos.map_or(0.0, |p| {
                                let v = alt_vel_at(p);
                                if v == 0.0 {
                                    if draw_up_r.contains(p) {
                                        0.5
                                    } else if draw_dn_r.contains(p) {
                                        -0.5
                                    } else {
                                        0.0
                                    }
                                } else {
                                    v
                                }
                            })
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    };
                    if active_y != 0.0 {
                        self.mobile_ui.fly_vec.y = active_y;
                        self.mobile_ui.joystick_active = true;
                        ctx.request_repaint();
                    } else if alt_enabled && (self.mobile_ui.altitude_touch.is_some() || rocker_resp.is_pointer_button_down_on()) {
                        self.mobile_ui.joystick_active = true;
                        ctx.request_repaint();
                        active_y = 0.0;
                    }

                    let p = &ui.painter().with_clip_rect(paint_clip);
                    let vis_mul = (if a_vis { a_op } else { 0.30 }) * (1.0 - hud_hide);
                    let rad = (alt_btn_sz * 0.5).round().clamp(4.0, 255.0) as u8;
                    let pill_cr = CornerRadius::same(rad);
                    p.rect_filled(
                        draw_alt_rect,
                        pill_cr,
                        glass_surface((165.0 * vis_mul) as u8),
                    );
                    if active_y > 0.0 {
                        let up_cr = if a_horiz {
                            CornerRadius { nw: rad, sw: rad, ne: 0, se: 0 }
                        } else {
                            CornerRadius { nw: rad, ne: rad, sw: 0, se: 0 }
                        };
                        p.rect_filled(draw_up_r, up_cr, theme::accent().gamma_multiply((0.55 + 0.40 * active_y.abs()) * (1.0 - hud_hide)));
                    } else if active_y < 0.0 {
                        let dn_cr = if a_horiz {
                            CornerRadius { nw: 0, sw: 0, ne: rad, se: rad }
                        } else {
                            CornerRadius { nw: 0, ne: 0, sw: rad, se: rad }
                        };
                        p.rect_filled(draw_dn_r, dn_cr, theme::accent().gamma_multiply((0.55 + 0.40 * active_y.abs()) * (1.0 - hud_hide)));
                    }
                    let div_col = glass_ink((60.0 * vis_mul) as u8);
                    if a_horiz {
                        let mx = draw_alt_rect.center().x;
                        p.line_segment(
                            [Pos2::new(mx, draw_alt_rect.min.y + 6.0), Pos2::new(mx, draw_alt_rect.max.y - 6.0)],
                            Stroke::new(1.0, div_col),
                        );
                    } else {
                        let my = draw_alt_rect.center().y;
                        p.line_segment(
                            [Pos2::new(draw_alt_rect.min.x + 6.0, my), Pos2::new(draw_alt_rect.max.x - 6.0, my)],
                            Stroke::new(1.0, div_col),
                        );
                    }
                    p.rect_stroke(
                        draw_alt_rect,
                        pill_cr,
                        Stroke::new(1.25, glass_ink((90.0 * vis_mul) as u8)),
                        egui::StrokeKind::Inside,
                    );
                    let ic_sz = Vec2::splat((alt_btn_sz * 0.48).max(10.0));
                    rustudio_engine::ti::paint(
                        p,
                        Rect::from_center_size(draw_up_r.center(), ic_sz),
                        "chevron-up",
                        if active_y > 0.0 { theme::text_on(theme::accent()).gamma_multiply(1.0 - hud_hide) } else { glass_text((220.0 * vis_mul) as u8) },
                    );
                    rustudio_engine::ti::paint(
                        p,
                        Rect::from_center_size(draw_dn_r.center(), ic_sz),
                        "chevron-down",
                        if active_y < 0.0 { theme::text_on(theme::accent()).gamma_multiply(1.0 - hud_hide) } else { glass_text((220.0 * vis_mul) as u8) },
                    );
                });
            }
        }
        // Keep the fly joystick and Up/Down altitude pad pinned at the bottom of
        // `Order::Middle` without touching any other layer. Calling `move_to_top`
        // on layers from `visible_layer_ids()` would re-mark closed areas as
        // visible every frame forever, turning closed drawers/modals into
        // invisible touch-eating layers.
        if !customizing {
            if j_vis {
                ctx.move_to_bottom(joy_layer_id);
            }
            if a_vis {
                ctx.move_to_bottom(alt_layer_id);
            }
        }
        if desktop_on && self.mobile_ui.desktop_fly_customize {
            self.desktop_fly_customizer_ui(ctx, rect, bounds, ring_rect, stick_zone, alt_rect, alt_zone);
        }
    }

    fn desktop_fly_customizer_ui(
        &mut self,
        ctx: &egui::Context,
        viewport: Rect,
        bounds: [f32; 4],
        ring_rect: Rect,
        stick_zone: Rect,
        alt_rect: Rect,
        alt_zone: Rect,
    ) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.mobile_ui.desktop_fly_customize = false;
            self.mobile_ui.desktop_fly_drag = None;
            rustudio_core::rustudio_settings::flush();
            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
            return;
        }

        let mut fly_cfg = rustudio_core::rustudio_settings::fly_gizmos_settings();
        let mut fly_cfg_dirty = false;
        let mut fly_cfg_flush = false;

        // 1. Direct-manipulation drag & resize canvas inside the 3D viewport.
        egui::Area::new(egui::Id::new("desktop_fly_customizer_canvas"))
            .order(egui::Order::Foreground)
            .fixed_pos(viewport.min)
            .sense(Sense::click_and_drag())
            .show(ctx, |ui| {
                let (canvas_r, resp) = ui.allocate_exact_size(viewport.size(), Sense::click_and_drag());
                let p = ui.painter().with_clip_rect(canvas_r);
                p.rect_filled(canvas_r, 0.0, Color32::from_rgba_unmultiplied(8, 12, 18, 56));

                let sel_idx = self.mobile_ui.desktop_fly_selected;
                // Draw unselected activation zone first, then selected zone on top with all 8 independent handles.
                if sel_idx == 0 {
                    paint_zone_overlay(&p, alt_zone, false, "Altitude Zone");
                    paint_zone_overlay(&p, stick_zone, true, "Joystick Zone");
                } else {
                    paint_zone_overlay(&p, stick_zone, false, "Joystick Zone");
                    paint_zone_overlay(&p, alt_zone, true, "Altitude Zone");
                }

                let items = [
                    (0u8, "Joystick", ring_rect, self.mobile_ui.layout.desktop_fly.joystick_placement.visible),
                    (1u8, "Altitude", alt_rect, self.mobile_ui.layout.desktop_fly.altitude_placement.visible),
                ];
                for &(idx, label, r, vis) in &items {
                    let sel = sel_idx == idx;
                    let stroke_col = if sel {
                        theme::select()
                    } else if !vis {
                        theme::error().gamma_multiply(0.75)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 165)
                    };
                    p.rect_stroke(r.expand(4.0), 10.0, Stroke::new(if sel { 2.2 } else { 1.25 }, stroke_col), egui::StrokeKind::Outside);
                    p.text(
                        Pos2::new(r.center().x, r.min.y - 10.0),
                        Align2::CENTER_BOTTOM,
                        if vis { label.to_string() } else { format!("{label} (Hidden)") },
                        FontId::proportional(11.0),
                        stroke_col,
                    );
                    if sel {
                        // Bottom-right Scale handle.
                        let sc_c = r.right_bottom() + Vec2::splat(4.0);
                        p.circle_filled(sc_c, 9.0, theme::select());
                        p.circle_stroke(sc_c, 9.0, Stroke::new(1.5, Color32::WHITE));
                        rustudio_engine::ti::paint(&p, Rect::from_center_size(sc_c, Vec2::splat(11.0)), "arrows-diagonal", Color32::WHITE);
                    }
                }

                let cur_j_scale = fly_cfg
                    .desktop
                    .joy_scale
                    .unwrap_or(self.mobile_ui.layout.desktop_fly.joystick_placement.scale)
                    .clamp(0.20, 8.0);
                let cur_a_scale = fly_cfg
                    .desktop
                    .alt_scale
                    .unwrap_or(self.mobile_ui.layout.desktop_fly.altitude_placement.scale)
                    .clamp(0.20, 8.0);

                // Hover cursor feedback for handles and draggable regions.
                if let Some(hover) = ctx.input(|i| i.pointer.hover_pos()) {
                    let sel_r = if sel_idx == 0 { ring_rect } else { alt_rect };
                    let sel_z = if sel_idx == 0 { stick_zone } else { alt_zone };
                    let sc_c = sel_r.right_bottom() + Vec2::splat(4.0);
                    if (hover - sc_c).length() <= 16.0 {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                    } else if let Some(edge) = hit_test_zone_handle(sel_z, hover, 16.0) {
                        ctx.set_cursor_icon(zone_edge_cursor(edge));
                    } else if ring_rect.expand(10.0).contains(hover)
                        || alt_rect.expand(10.0).contains(hover)
                        || sel_z.contains(hover)
                    {
                        ctx.set_cursor_icon(egui::CursorIcon::Grab);
                    }
                }

                let ptr = ctx.input(|i| i.pointer.interact_pos());
                if resp.drag_started() || resp.clicked() {
                    if let Some(pos) = ptr {
                        let sel_r = if sel_idx == 0 { ring_rect } else { alt_rect };
                        let sel_z = if sel_idx == 0 { stick_zone } else { alt_zone };
                        let sel_scale = if sel_idx == 0 { cur_j_scale } else { cur_a_scale };
                        let sc_c = sel_r.right_bottom() + Vec2::splat(4.0);

                        if (pos - sc_c).length() <= 18.0 {
                            self.mobile_ui.desktop_fly_drag = Some(DesktopFlyDrag {
                                gizmo_idx: sel_idx,
                                kind: EditDragKind::Scale,
                                start_pointer: pos,
                                start_rect: sel_r,
                                start_zone: sel_z,
                                start_scale: sel_scale,
                            });
                        } else if let Some(edge) = hit_test_zone_handle(sel_z, pos, 18.0) {
                            self.mobile_ui.desktop_fly_drag = Some(DesktopFlyDrag {
                                gizmo_idx: sel_idx,
                                kind: EditDragKind::Zone(edge),
                                start_pointer: pos,
                                start_rect: sel_r,
                                start_zone: sel_z,
                                start_scale: sel_scale,
                            });
                        } else if ring_rect.expand(10.0).contains(pos) {
                            self.mobile_ui.desktop_fly_selected = 0;
                            if resp.drag_started() {
                                self.mobile_ui.desktop_fly_drag = Some(DesktopFlyDrag {
                                    gizmo_idx: 0,
                                    kind: EditDragKind::Move,
                                    start_pointer: pos,
                                    start_rect: ring_rect,
                                    start_zone: stick_zone,
                                    start_scale: cur_j_scale,
                                });
                            }
                        } else if alt_rect.expand(10.0).contains(pos) {
                            self.mobile_ui.desktop_fly_selected = 1;
                            if resp.drag_started() {
                                self.mobile_ui.desktop_fly_drag = Some(DesktopFlyDrag {
                                    gizmo_idx: 1,
                                    kind: EditDragKind::Move,
                                    start_pointer: pos,
                                    start_rect: alt_rect,
                                    start_zone: alt_zone,
                                    start_scale: cur_a_scale,
                                });
                            }
                        } else if sel_z.contains(pos) {
                            if resp.drag_started() {
                                self.mobile_ui.desktop_fly_drag = Some(DesktopFlyDrag {
                                    gizmo_idx: sel_idx,
                                    kind: EditDragKind::Zone(ZoneDragEdge::Move),
                                    start_pointer: pos,
                                    start_rect: sel_r,
                                    start_zone: sel_z,
                                    start_scale: sel_scale,
                                });
                            }
                        } else {
                            let other_idx = 1 - sel_idx;
                            let other_z = if other_idx == 0 { stick_zone } else { alt_zone };
                            let other_r = if other_idx == 0 { ring_rect } else { alt_rect };
                            let other_scale = if other_idx == 0 { cur_j_scale } else { cur_a_scale };
                            if other_z.contains(pos) {
                                self.mobile_ui.desktop_fly_selected = other_idx;
                                if resp.drag_started() {
                                    self.mobile_ui.desktop_fly_drag = Some(DesktopFlyDrag {
                                        gizmo_idx: other_idx,
                                        kind: EditDragKind::Zone(ZoneDragEdge::Move),
                                        start_pointer: pos,
                                        start_rect: other_r,
                                        start_zone: other_z,
                                        start_scale: other_scale,
                                    });
                                }
                            }
                        }
                    }
                }

                if let Some(drag) = self.mobile_ui.desktop_fly_drag.take() {
                    if ctx.input(|i| i.pointer.primary_down()) {
                        if let Some(pos) = ptr {
                            let delta = pos - drag.start_pointer;
                            let df = &mut self.mobile_ui.layout.desktop_fly;
                            let vw = viewport.width().max(1.0);
                            let vh = viewport.height().max(1.0);
                            match drag.kind {
                                EditDragKind::Move => {
                                    let w = drag.start_rect.width();
                                    let h = drag.start_rect.height();
                                    let nx = (drag.start_rect.min.x + delta.x)
                                        .clamp(viewport.min.x, (viewport.max.x - w).max(viewport.min.x));
                                    let ny = (drag.start_rect.min.y + delta.y)
                                        .clamp(viewport.min.y, (viewport.max.y - h).max(viewport.min.y));
                                    let cx_norm = ((nx + w * 0.5) - viewport.min.x) / vw;
                                    let cy_norm = ((ny + h * 0.5) - viewport.min.y) / vh;
                                    if drag.gizmo_idx == 0 {
                                        fly_cfg.desktop.joy_pos_x = Some(cx_norm.clamp(0.0, 1.0));
                                        fly_cfg.desktop.joy_pos_y = Some(cy_norm.clamp(0.0, 1.0));
                                        df.joystick_placement.set_from_top_left(bounds, [nx, ny], [w, h]);
                                    } else {
                                        fly_cfg.desktop.alt_pos_x = Some(cx_norm.clamp(0.0, 1.0));
                                        fly_cfg.desktop.alt_pos_y = Some(cy_norm.clamp(0.0, 1.0));
                                        df.altitude_placement.set_from_top_left(bounds, [nx, ny], [w, h]);
                                    }
                                    fly_cfg_dirty = true;
                                }
                                EditDragKind::Scale => {
                                    let next = (drag.start_scale + (delta.x + delta.y) * 0.006).clamp(0.20, 8.0);
                                    let snapped = (next * 20.0).round() / 20.0;
                                    if drag.gizmo_idx == 0 {
                                        fly_cfg.desktop.joy_scale = Some(snapped);
                                        df.joystick_placement.scale = snapped;
                                    } else {
                                        fly_cfg.desktop.alt_scale = Some(snapped);
                                        df.altitude_placement.scale = snapped;
                                    }
                                    fly_cfg_dirty = true;
                                }
                                EditDragKind::Zone(edge) => {
                                    let next_r = apply_zone_drag(drag.start_zone, edge, delta, viewport);
                                    let next_z = rect_to_fly_zone(next_r, viewport);
                                    if drag.gizmo_idx == 0 {
                                        fly_cfg.desktop.joy_zone = Some(next_z);
                                    } else {
                                        fly_cfg.desktop.alt_zone = Some(next_z);
                                    }
                                    fly_cfg_dirty = true;
                                }
                            }
                        }
                        self.mobile_ui.desktop_fly_drag = Some(drag);
                    } else {
                        fly_cfg_flush = true;
                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                    }
                }
            });

        // Let the inspector extend over docked panels on short screens so
        // resizing the viewport cannot put the controls out of reach.
        let screen = ctx.content_rect().shrink(8.0);
        let card_w = screen.width().min(500.0);
        let card_pos = Pos2::new(viewport.center().x - card_w * 0.5, viewport.min.y + 6.0);
        let mut layout_changed = false;
        let mut done = false;
        let vw = viewport.width().max(1.0);
        let vh = viewport.height().max(1.0);
        egui::Area::new(egui::Id::new("desktop_fly_customizer_inspector"))
            .order(egui::Order::Tooltip)
            .default_pos(card_pos)
            .constrain_to(screen)
            .show(ctx, |ui| {
                glass_frame(Margin::symmetric(12, 8), 14, 0.96).show(ui, |ui| {
                    ui.set_max_width(card_w - 24.0);
                    ui.horizontal(|ui| {
                        if card_w >= 410.0 {
                            ui.label(RichText::new("Movement Gizmos").size(12.5).strong().color(theme::text()));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let done_btn = egui::Button::new(RichText::new("Done").size(11.5).color(Color32::WHITE).strong())
                                .fill(theme::success())
                                .corner_radius(8.0);
                            if ui.add(done_btn).clicked() {
                                done = true;
                            }
                            if ui.small_button("Reset").clicked() {
                                self.mobile_ui.layout.desktop_fly = rustudio_core::mobile_layout::DesktopFlyPadConfig::default();
                                fly_cfg.desktop = rustudio_core::rustudio_settings::FlyGizmoOverrides::default();
                                layout_changed = true;
                                fly_cfg_dirty = true;
                                fly_cfg_flush = true;
                            }
                            if ui.small_button("Swap Sides").clicked() {
                                self.mobile_ui.layout.desktop_fly.swap_sides();
                                fly_cfg.desktop.mirror_x();
                                layout_changed = true;
                                fly_cfg_dirty = true;
                                fly_cfg_flush = true;
                            }
                        });
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("movement_settings")
                        .max_height((screen.height() - 58.0).clamp(60.0, 250.0))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let tab = |ui: &mut egui::Ui, lbl: &str, active: bool| {
                                    ui.add(
                                        egui::Button::new(RichText::new(lbl).size(11.5).color(if active { Color32::WHITE } else { theme::text() }).strong())
                                            .fill(if active { theme::accent() } else { glass_ink(16) })
                                            .corner_radius(8.0),
                                    )
                                    .clicked()
                                };
                                if tab(ui, "Joystick", self.mobile_ui.desktop_fly_selected == 0) {
                                    self.mobile_ui.desktop_fly_selected = 0;
                                }
                                if tab(ui, "Altitude Pad", self.mobile_ui.desktop_fly_selected == 1) {
                                    self.mobile_ui.desktop_fly_selected = 1;
                                }
                                ui.label(RichText::new("Drag box or any green edge/corner").size(10.5).color(theme::text_dim()));
                            });
                            ui.add_space(4.0);
                            let df = &mut self.mobile_ui.layout.desktop_fly;
                            let is_joy = self.mobile_ui.desktop_fly_selected == 0;
                            if is_joy {
                                ui.horizontal_wrapped(|ui| {
                                    if ui.checkbox(&mut df.joystick_placement.visible, "Visible").changed() {
                                        layout_changed = true;
                                    }
                                    if ui.checkbox(&mut df.joystick_dynamic, "Dynamic Anchor").changed() {
                                        layout_changed = true;
                                    }
                                    let mut classic_on = rustudio_core::rustudio_settings::classic_thumbstick();
                                    if ui.checkbox(&mut classic_on, "Classic Thumbstick").changed() {
                                        rustudio_core::rustudio_settings::set_classic_thumbstick(classic_on);
                                        android_bridge::haptic(HapticKind::Tick);
                                    }
                                });
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    if ui.checkbox(&mut df.altitude_placement.visible, "Visible").changed() {
                                        layout_changed = true;
                                    }
                                    if ui.checkbox(&mut df.altitude_horizontal, "Horizontal Row").changed() {
                                        layout_changed = true;
                                    }
                                });
                            }

                            // Independent Control Position (X, Y across 0..=100% of viewport)
                            let cur_ctrl_rect = if is_joy { ring_rect } else { alt_rect };
                            let mut pos_x_pct = if is_joy {
                                fly_cfg.desktop.joy_pos_x.unwrap_or((cur_ctrl_rect.center().x - viewport.min.x) / vw) * 100.0
                            } else {
                                fly_cfg.desktop.alt_pos_x.unwrap_or((cur_ctrl_rect.center().x - viewport.min.x) / vw) * 100.0
                            };
                            let mut pos_y_pct = if is_joy {
                                fly_cfg.desktop.joy_pos_y.unwrap_or((cur_ctrl_rect.center().y - viewport.min.y) / vh) * 100.0
                            } else {
                                fly_cfg.desktop.alt_pos_y.unwrap_or((cur_ctrl_rect.center().y - viewport.min.y) / vh) * 100.0
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Position").size(11.5).color(theme::text_dim()));
                                ui.label(RichText::new("X").size(11.0).color(theme::text_dim()));
                                let cx_resp = ui.add(egui::DragValue::new(&mut pos_x_pct).range(0.0..=100.0).speed(0.4).suffix("%").fixed_decimals(1));
                                ui.label(RichText::new("Y").size(11.0).color(theme::text_dim()));
                                let cy_resp = ui.add(egui::DragValue::new(&mut pos_y_pct).range(0.0..=100.0).speed(0.4).suffix("%").fixed_decimals(1));
                                if cx_resp.changed() || cy_resp.changed() {
                                    if is_joy {
                                        fly_cfg.desktop.joy_pos_x = Some((pos_x_pct / 100.0).clamp(0.0, 1.0));
                                        fly_cfg.desktop.joy_pos_y = Some((pos_y_pct / 100.0).clamp(0.0, 1.0));
                                    } else {
                                        fly_cfg.desktop.alt_pos_x = Some((pos_x_pct / 100.0).clamp(0.0, 1.0));
                                        fly_cfg.desktop.alt_pos_y = Some((pos_y_pct / 100.0).clamp(0.0, 1.0));
                                    }
                                    fly_cfg_dirty = true;
                                    fly_cfg_flush = true;
                                }
                            });

                            // Unconstrained Size/Scale & Opacity
                            let mut scale_val = if is_joy {
                                fly_cfg.desktop.joy_scale.unwrap_or(df.joystick_placement.scale)
                            } else {
                                fly_cfg.desktop.alt_scale.unwrap_or(df.altitude_placement.scale)
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Size").size(11.5).color(theme::text_dim()));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut scale_val, 0.25..=4.0)
                                            .clamping(egui::SliderClamping::Never)
                                            .show_value(true)
                                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                                    )
                                    .changed()
                                {
                                    let s = scale_val.clamp(0.20, 8.0);
                                    if is_joy {
                                        fly_cfg.desktop.joy_scale = Some(s);
                                        df.joystick_placement.scale = s;
                                    } else {
                                        fly_cfg.desktop.alt_scale = Some(s);
                                        df.altitude_placement.scale = s;
                                    }
                                    fly_cfg_dirty = true;
                                    fly_cfg_flush = true;
                                }
                            });

                            let mut op_val = if is_joy {
                                fly_cfg.desktop.joy_opacity.unwrap_or(df.joystick_opacity)
                            } else {
                                fly_cfg.desktop.alt_opacity.unwrap_or(df.altitude_opacity)
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Opacity").size(11.5).color(theme::text_dim()));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut op_val, 0.0..=1.0)
                                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                                    )
                                    .changed()
                                {
                                    let o = op_val.clamp(0.0, 1.0);
                                    if is_joy {
                                        fly_cfg.desktop.joy_opacity = Some(o);
                                        df.joystick_opacity = o;
                                    } else {
                                        fly_cfg.desktop.alt_opacity = Some(o);
                                        df.altitude_opacity = o;
                                    }
                                    fly_cfg_dirty = true;
                                    fly_cfg_flush = true;
                                }
                            });

                            // Independent Activation Zone Geometry (X, Y, Width, Height)
                            let cur_z = if is_joy {
                                fly_cfg.desktop.joy_zone.unwrap_or_else(|| rect_to_fly_zone(stick_zone, viewport))
                            } else {
                                fly_cfg.desktop.alt_zone.unwrap_or_else(|| rect_to_fly_zone(alt_zone, viewport))
                            };
                            let mut zx = cur_z.x * 100.0;
                            let mut zy = cur_z.y * 100.0;
                            let mut zw = cur_z.w * 100.0;
                            let mut zh = cur_z.h * 100.0;
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Zone").size(11.5).color(Color32::from_rgb(80, 230, 138)));
                                ui.label(RichText::new("W").size(11.0).color(theme::text_dim()));
                                let rw = ui.add(egui::DragValue::new(&mut zw).range(2.0..=100.0).speed(0.5).suffix("%").fixed_decimals(1));
                                ui.label(RichText::new("H").size(11.0).color(theme::text_dim()));
                                let rh = ui.add(egui::DragValue::new(&mut zh).range(2.0..=100.0).speed(0.5).suffix("%").fixed_decimals(1));
                                ui.label(RichText::new("X").size(11.0).color(theme::text_dim()));
                                let rx = ui.add(egui::DragValue::new(&mut zx).range(0.0..=100.0).speed(0.5).suffix("%").fixed_decimals(1));
                                ui.label(RichText::new("Y").size(11.0).color(theme::text_dim()));
                                let ry = ui.add(egui::DragValue::new(&mut zy).range(0.0..=100.0).speed(0.5).suffix("%").fixed_decimals(1));
                                if rw.changed() || rh.changed() || rx.changed() || ry.changed() {
                                    let next = rustudio_core::rustudio_settings::FlyZoneRect {
                                        x: zx / 100.0,
                                        y: zy / 100.0,
                                        w: zw / 100.0,
                                        h: zh / 100.0,
                                    }
                                    .sanitized();
                                    if is_joy {
                                        fly_cfg.desktop.joy_zone = Some(next);
                                    } else {
                                        fly_cfg.desktop.alt_zone = Some(next);
                                    }
                                    fly_cfg_dirty = true;
                                    fly_cfg_flush = true;
                                }
                                if ui.small_button("Fit").on_hover_text("Snap zone tightly around control").clicked() {
                                    let fit = cur_ctrl_rect.expand(12.0).intersect(viewport);
                                    let z = rect_to_fly_zone(fit, viewport);
                                    if is_joy {
                                        fly_cfg.desktop.joy_zone = Some(z);
                                    } else {
                                        fly_cfg.desktop.alt_zone = Some(z);
                                    }
                                    fly_cfg_dirty = true;
                                    fly_cfg_flush = true;
                                }
                                if ui.small_button("Reset Zone").clicked() {
                                    if is_joy {
                                        fly_cfg.desktop.joy_zone = None;
                                    } else {
                                        fly_cfg.desktop.alt_zone = None;
                                    }
                                    fly_cfg_dirty = true;
                                    fly_cfg_flush = true;
                                }
                            });
                        });
                });
            });

        if fly_cfg_dirty {
            if fly_cfg_flush {
                rustudio_core::rustudio_settings::set_fly_gizmos_settings(fly_cfg);
            } else {
                rustudio_core::rustudio_settings::set_fly_gizmos_settings_unflushed(fly_cfg);
            }
        } else if fly_cfg_flush {
            rustudio_core::rustudio_settings::flush();
        }
        if layout_changed {
            let mut _clamped = 0;
            self.mobile_ui.layout.desktop_fly.sanitize(&mut _clamped);
            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
        }
        if done {
            self.mobile_ui.desktop_fly_customize = false;
            self.mobile_ui.desktop_fly_drag = None;
            rustudio_core::rustudio_settings::flush();
            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
        }
    }

    /// Handles Android Back button press when running Mobile UI (returns true if consumed).
    pub fn mobile_handle_back(&mut self) -> bool {
        if self.plugin_store.ui.open {
            self.plugin_store.ui.open = false;
            return true;
        }
        if self.device_sim.manage.take().is_some() {
            return true;
        }
        if self.device_sim.calibrating.take().is_some() {
            return true;
        }
        if self.device_sim.popup.take().is_some() {
            return true;
        }
        if self.mobile_ui.editing_dropdown_id.take().is_some() {
            return true;
        }
        if self.mobile_ui.editing_items_widget_id.take().is_some() {
            return true;
        }
        if self.mobile_ui.show_share_modal {
            self.mobile_ui.show_share_modal = false;
            return true;
        }
        if self.mobile_ui.show_presets_modal {
            self.mobile_ui.show_presets_modal = false;
            return true;
        }
        if self.mobile_ui.customize_mode {
            self.mobile_ui.customize_mode = false;
            self.mobile_ui.selected_widget_id = None;
            self.mobile_ui.drag_edit = None;
            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
            return true;
        }
        if self.virtual_mouse.clear_drag_lock() {
            return true;
        }
        if self.part_comments.is_popover_open() {
            self.part_comments.close_popover();
            return true;
        }
        if self.mobile_ui.context_popover.take().is_some() {
            return true;
        }
        if self.mobile_ui.tool_settings_popover.take().is_some() {
            return true;
        }
        if self.mobile_ui.open_dropdown.take().is_some() {
            return true;
        }
        if self.mobile_ui.box_select_mode {
            self.mobile_ui.box_select_mode = false;
            self.mobile_ui.multi_select_add = false;
            return true;
        }
        if self.mobile_ui.menu_open {
            self.mobile_ui.menu_open = false;
            return true;
        }
        if self.mobile_ui.hud_hidden {
            self.mobile_ui.hud_hidden = false;
            return true;
        }
        if self.mobile_ui.insert_open {
            self.mobile_ui.insert_open = false;
            return true;
        }
        if self.mobile_ui.open_drawer.is_some() {
            if self.mobile_ui.open_drawer == Some(MobileDrawer::Controller) {
                self.device_sim.controller = false;
            }
            self.mobile_ui.open_drawer = None;
            return true;
        }
        false
    }

    /// Full touch-first, customizable Mobile Studio UI frame.
    pub fn mobile_editor_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Use generous mobile touch slop (24dp) instead of egui's 6dp mouse default
        // so thumb taps on 3D parts and HUD controls aren't cancelled by slight finger roll.
        ctx.options_mut(|o| {
            if o.input_options.max_click_dist < 24.0 {
                o.input_options.max_click_dist = 24.0;
            }
        });
        for r in std::mem::take(&mut self.open_script) {
            if !self.mobile_ui.open_scripts.contains(&r) {
                self.mobile_ui.open_scripts.push(r);
            }
            self.mobile_ui.active_script = Some(r);
            self.mobile_ui.scripts_browser_open = false;
            self.mobile_ui.open_drawer = Some(MobileDrawer::Scripts);
        }
        for r in std::mem::take(&mut self.close_script) {
            self.mobile_ui.open_scripts.retain(|x| *x != r);
            self.live_script_closed(r);
            if self.mobile_ui.active_script == Some(r) {
                self.mobile_ui.active_script = self.mobile_ui.open_scripts.first().copied();
            }
        }
        self.mobile_ui.open_scripts.retain(|r| self.game.doc.exists(*r));
        if self.mobile_ui.active_script.is_some_and(|r| !self.game.doc.exists(r)) {
            self.mobile_ui.active_script = self.mobile_ui.open_scripts.first().copied();
        }
        if std::mem::take(&mut self.switch_to_viewport) {
            self.mobile_ui.open_drawer = None;
            self.mobile_ui.menu_open = false;
            self.mobile_ui.insert_open = false;
            self.mobile_ui.open_dropdown = None;
            self.mobile_ui.tool_settings_popover = None;
            self.mobile_ui.context_popover = None;
            self.mobile_ui.customize_mode = false;
        }

        let playing = self.game.is_playing();
        let server_editor = self.mobile_server_editor();
        let client_playing = playing && !server_editor;
        let screen = ctx.content_rect();
        let portrait = screen.height() > screen.width();
        let insets = crate::android_bridge::safe_insets_for(ctx);
        self.game.native_safe_insets = crate::android_bridge::play_safe_insets_for(ctx);
        let ime_h = crate::android_bridge::ime_height_for(ctx);

        // Advance smooth Mobile UI animations (only requests repaint while moving).
        {
            let dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);
            let m = &mut self.mobile_ui;
            let not_custom = !m.customize_mode && (!client_playing || m.play_editor_ui_open);
            if let Some(d) = m.open_drawer {
                m.anims.last_drawer = Some(d);
            }
            if let Some(ref dd) = m.open_dropdown {
                m.anims.last_dropdown = Some(dd.clone());
            }
            if let Some(ref pop) = m.context_popover {
                m.anims.last_context = Some(pop.clone());
            }
            let has_sel = !self.game.doc.selection.is_empty();
            let plugin_active = self.plugins.active_plugin().is_some();
            let wide_bottom = m
                .open_drawer
                .is_some_and(MobileDrawer::is_wide_bottom_in_landscape);
            let sel_show = has_sel
                && !plugin_active
                && !((portrait || wide_bottom) && m.open_drawer.is_some())
                && not_custom;
            let tab_target = match m.menu_tab {
                MobileMenuTab::Place => 0.0,
                MobileMenuTab::Controls => 1.0,
                MobileMenuTab::Display => 2.0,
            };
            let mut moving = false;
            moving |= step_anim(&mut m.anims.menu, m.menu_open && not_custom, dt, 0.18, 0.13);
            moving |= step_anim(&mut m.anims.insert, m.insert_open && not_custom, dt, 0.17, 0.13);
            let allow_drawer_anim = not_custom || (client_playing && m.play_editor_ui_open);
            moving |= step_anim(&mut m.anims.drawer, m.open_drawer.is_some() && allow_drawer_anim, dt, 0.21, 0.16);
            moving |= step_anim(&mut m.drawer_page_anim, true, dt, 0.17, 0.17);
            moving |= step_anim(&mut m.anims.dropdown, m.open_dropdown.is_some() && not_custom, dt, 0.16, 0.12);
            moving |= step_anim(&mut m.anims.context, m.context_popover.is_some() && not_custom, dt, 0.16, 0.12);
            moving |= step_anim(&mut m.anims.box_select, m.box_select_mode && not_custom, dt, 0.16, 0.12);
            moving |= step_anim(&mut m.anims.selection_bar, sel_show, dt, 0.17, 0.13);
            moving |= step_anim(&mut m.anims.customizer, m.customize_mode && !playing, dt, 0.18, 0.13);
            moving |= step_anim(&mut m.anims.hud_hide, m.hud_hidden && not_custom, dt, 0.24, 0.22);
            if !playing {
                m.play_editor_ui_open = false;
            }
            moving |= damp_anim(&mut m.anims.menu_tab_pos, tab_target, dt, 22.0);
            moving |= damp_anim(&mut m.anims.toggle_haptics, if m.layout.haptics_enabled { 1.0 } else { 0.0 }, dt, 22.0);
            moving |= damp_anim(&mut m.anims.toggle_double_tap, if m.layout.double_tap_focus { 1.0 } else { 0.0 }, dt, 22.0);
            moving |= damp_anim(&mut m.anims.toggle_long_press, if m.layout.long_press_menu { 1.0 } else { 0.0 }, dt, 22.0);
            let vm_on = rustudio_core::rustudio_settings::virtual_mouse_enabled();
            moving |= damp_anim(&mut m.anims.toggle_virtual_cursor, if vm_on { 1.0 } else { 0.0 }, dt, 22.0);
            moving |= damp_anim(&mut m.anims.toggle_virtual_keyboard, if m.virtual_keyboard.enabled { 1.0 } else { 0.0 }, dt, 22.0);
            moving |= damp_anim(
                &mut m.anims.toggle_classic_thumbstick,
                if rustudio_core::rustudio_settings::classic_thumbstick() { 1.0 } else { 0.0 },
                dt,
                22.0,
            );
            moving |= damp_anim(
                &mut m.anims.toggle_rotation_lock,
                if android_bridge::orientation_mode() == 3 { 1.0 } else { 0.0 },
                dt,
                22.0,
            );
            if m.anims.drawer <= 0.004 && m.open_drawer.is_none() {
                m.anims.last_drawer = None;
            }
            if m.anims.dropdown <= 0.004 && m.open_dropdown.is_none() {
                m.anims.last_dropdown = None;
            }
            if m.anims.context <= 0.004 && m.context_popover.is_none() {
                m.anims.last_context = None;
            }
            if moving {
                ctx.request_repaint();
            }
        }

        // Keep the modular Animation Editor native plugin's open state synced
        // with `MobileDrawer::Anim` before drawing the 3D viewport so joint
        // picking, rig draggers, and floor grid lines activate immediately.
        let want_anim = !playing && self.mobile_ui.open_drawer == Some(MobileDrawer::Anim);
        self.plugins
            .native_mut()
            .set_widget_open(crate::anim_editor::host::PLUGIN_ID, want_anim);
        self.plugins
            .native_mut()
            .note_widget_open(crate::anim_editor::host::PLUGIN_ID, want_anim);
        let want_bee = !playing && self.mobile_ui.open_drawer == Some(MobileDrawer::BeeAnimate);
        self.plugins
            .native_mut()
            .set_widget_open(crate::bee_animate::host::PLUGIN_ID, want_bee);
        self.plugins
            .native_mut()
            .note_widget_open(crate::bee_animate::host::PLUGIN_ID, want_bee);

        // Clear any active Terrain Editor tool/stroke once the mobile Terrain
        // drawer is closed (or Client Play starts) so normal single-finger viewport
        // look-around and selection resume immediately instead of staying
        // trapped in terrain brush mode.
        if (client_playing || self.mobile_ui.open_drawer != Some(MobileDrawer::Terrain))
            && (self.terrain_ed.tool.is_some()
                || self.terrain_ed.stroke_active()
                || self.terrain_ed.hover.is_some())
        {
            self.terrain_ed.clear_active_tool();
        }

        self.game.cam.ndc_offset = glam::Vec2::ZERO;
        if self.mobile_anim_split_active() {
            self.mobile_anim_split_ui(ui, ctx, screen, insets, portrait);
            self.mobile_virtual_keyboard_ui(ctx, screen, insets, portrait);
            self.hud.status_drawn = true;
            return;
        }

        // 1. Full-bleed 3D viewport!
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::bg()))
            .show(ui, |ui| {
                if self.game.is_multi_window() {
                    if let Some(idx) = self.game.focused_play_client() {
                        let client_rect = ui.available_rect_before_wrap();
                        if client_rect.is_positive() {
                            let layer = ui.layer_id();
                            ui.ctx().data_mut(|d| {
                                let key = egui::Id::new(crate::virtual_mouse::VM_CLIENT_ZONES_KEY);
                                let mut zones = d
                                    .get_temp::<Vec<(egui::Rect, egui::LayerId)>>(key)
                                    .unwrap_or_default();
                                zones.push((client_rect, layer));
                                d.insert_temp(key, zones);
                            });
                        }
                        self.game.render_client_window_opts(
                            ui,
                            idx,
                            self.harness.run.started,
                            self.ui.play_client_frame_dt,
                            true,
                            true,
                        );
                        return;
                    }
                }
                self.viewport_ui(ui);
            });
        self.hud.status_drawn = true;

        if client_playing && !self.mobile_ui.play_editor_ui_open {
            self.mobile_play_top_pill(ctx, screen, insets, true);
            if self.device_sim.shown {
                let sim_actions = self.mobile_device_sim_bar(ctx, screen, insets, portrait, true);
                self.device_sim_windows(ctx, self.game.view_panel, sim_actions);
            } else if self.device_sim.calibrating.is_some() || self.device_sim.manage.is_some() {
                self.device_sim_windows(ctx, self.game.view_panel, Vec::new());
            }
            if self.device_sim.controller {
                self.mobile_play_controller_sheet(ctx, screen, insets, portrait);
            }
            self.mobile_virtual_keyboard_ui(ctx, screen, insets, portrait);
            return;
        }

        // Record live ViewCube rect for Customize Mode overlay.
        let vc_rect = self.view_selector_rect(ctx, self.game.viewport_rect);
        self.mobile_ui.widget_rects.insert("view_cube".into(), vc_rect);

        // 2. Render layout-driven HUD widgets unless a fullscreen drawer covers the screen.
        let mut play_pill_drawn = false;
        if !self.mobile_chrome_hidden() {
            play_pill_drawn = self.render_customizable_hud(ctx, screen, insets, portrait);
            self.draw_edit_fly_pad(ctx);
        } else {
            self.mobile_ui.joystick_zone_rect = Rect::NOTHING;
            self.mobile_ui.altitude_zone_rect = Rect::NOTHING;
            self.mobile_ui.fly_vec = Vec3::ZERO;
        }

        // 3. Active Drawer & popovers (rendered while open or animating closed).
        if !self.mobile_ui.customize_mode {
            if client_playing {
                // Keep the draggable Playtest pill pinned in place above the revealed
                // full editor HUD so its eye-off button stays right under the user's thumb.
                self.mobile_play_top_pill(ctx, screen, insets, true);
            }
            if !self.mobile_chrome_hidden() {
                if server_editor && !play_pill_drawn {
                    // Keep Stop + Server/Client controls reachable when the HUD is hidden via the eye button.
                    self.mobile_play_top_pill(ctx, screen, insets, false);
                }
                if self.device_sim.shown && !self.mobile_ui.hud_hidden {
                    let sim_actions = self.mobile_device_sim_bar(ctx, screen, insets, portrait, playing);
                    self.device_sim_windows(ctx, self.game.view_panel, sim_actions);
                } else if self.device_sim.calibrating.is_some() || self.device_sim.manage.is_some() {
                    self.device_sim_windows(ctx, self.game.view_panel, Vec::new());
                }
                if playing && self.device_sim.controller {
                    self.mobile_play_controller_sheet(ctx, screen, insets, portrait);
                }
            }
            if self.mobile_ui.open_drawer.is_some() || self.mobile_ui.anims.drawer > 0.005 {
                self.mobile_active_drawer(ctx, screen, insets, ime_h, portrait);
            } else {
                self.mobile_ui.widget_rects.remove("mobile_drawer_sheet");
                self.mobile_ui.was_ime_open = ime_h > 40.0;
                if self.game.gui.focus.is_none() && self.gui_gizmo.inline_text.is_none() {
                    let _ = android_bridge::take_input_blurred();
                }
            }
            if self.mobile_ui.box_select_mode || self.mobile_ui.anims.box_select > 0.005 {
                self.mobile_box_select_banner(ctx, screen, insets);
            }
            if self.mobile_ui.action_toast.is_some() {
                self.mobile_action_toast(ctx, screen, insets);
            }
            if self.mobile_ui.menu_open
                || self.mobile_ui.insert_open
                || self.mobile_ui.open_dropdown.is_some()
                || self.mobile_ui.tool_settings_popover.is_some()
                || self.mobile_ui.context_popover.is_some()
            {
                let scrim_ease = if self.mobile_ui.menu_open {
                    ease_out_cubic(self.mobile_ui.anims.menu)
                } else if self.mobile_ui.insert_open {
                    ease_out_cubic(self.mobile_ui.anims.insert)
                } else {
                    0.0
                };
                egui::Area::new(egui::Id::new("mobile_popup_backdrop"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(screen.min)
                    .sense(Sense::click_and_drag())
                    .show(ctx, |ui| {
                        let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click_and_drag());
                        if scrim_ease > 0.01 {
                            ui.painter().rect_filled(
                                r,
                                0.0,
                                Color32::from_rgba_unmultiplied(8, 10, 14, (44.0 * scrim_ease) as u8),
                            );
                        }
                        if resp.clicked() || resp.drag_started() {
                            self.mobile_ui.menu_open = false;
                            self.mobile_ui.insert_open = false;
                            self.mobile_ui.open_dropdown = None;
                            self.mobile_ui.tool_settings_popover = None;
                            self.mobile_ui.context_popover = None;
                        }
                    });
            }
            if self.mobile_ui.tool_settings_popover.is_some() {
                self.mobile_tool_settings_popover(ctx, screen, insets);
            }
            self.ribbon_color_popup(ctx);
            self.mobile_color_dialog_ui(ctx);
            if self.mobile_ui.open_dropdown.is_some() || self.mobile_ui.anims.dropdown > 0.005 {
                self.mobile_open_dropdown_popover(ctx, screen, insets);
            }
            if self.mobile_ui.context_popover.is_some() || self.mobile_ui.anims.context > 0.005 {
                self.mobile_touch_context_popover(ctx, screen, insets);
            }
            if self.mobile_ui.menu_open || self.mobile_ui.anims.menu > 0.005 {
                self.mobile_menu_sheet(ctx, screen, insets);
            }
            if self.mobile_ui.insert_open || self.mobile_ui.anims.insert > 0.005 {
                self.mobile_insert_sheet(ctx, screen, insets);
            }
            // Floating bottom-right eye icon (no bg/frame) to cleanly toggle all editor UI + joystick visuals.
            self.mobile_hud_eye_toggle(ctx, screen, insets, portrait);
            // Optional floating Virtual Keyboard (quick-key bar + compact QWERTY).
            self.mobile_virtual_keyboard_ui(ctx, screen, insets, portrait);
        } else {
            // 4. Direct-manipulation visual HUD Customizer overlay & modals!
            self.mobile_customizer_overlay(ctx, screen, insets, portrait);
            if self.mobile_ui.editing_items_widget_id.is_some() {
                self.mobile_items_editor_modal(ctx, screen, insets);
            }
            if self.mobile_ui.show_presets_modal {
                self.mobile_presets_modal(ctx, screen, insets);
            }
            if self.mobile_ui.show_share_modal {
                self.mobile_share_modal(ctx, screen, insets);
            }
        }
    }

    /// True during Mobile Playtest when viewing a Client (single-client
    /// `Side::Client`, initial client join before switching, or a focused
    /// Client viewport in Server & Clients mode).
    pub fn mobile_client_playing(&self) -> bool {
        self.game.is_playing()
            && (self.game.play_game_input()
                || (self.game.is_multi_window() && self.game.focused_play_client().is_some())
                || self.game.play.as_ref().is_some_and(|p| {
                    p.mode == rustudio_engine::runtime::RunMode::Play
                        && !p.multi_window
                        && p.client_count == 0
                        && self.game.play_shows_client
                }))
    }

    /// True during Mobile Playtest when viewing the Server (Server view in
    /// Play, Run mode, or the Server viewport in Server & Clients mode), which
    /// gets the full mobile editor HUD.
    pub fn mobile_server_editor(&self) -> bool {
        self.game.is_playing() && !self.mobile_client_playing()
    }

    fn close_mobile_transient_popups(&mut self) {
        self.mobile_ui.menu_open = false;
        self.mobile_ui.insert_open = false;
        self.mobile_ui.open_dropdown = None;
        self.mobile_ui.tool_settings_popover = None;
        self.mobile_ui.context_popover = None;
        self.mobile_ui.box_select_mode = false;
        self.mobile_ui.multi_select_add = false;
    }

    /// True when the Animation Editor's distraction-free Split View is active.
    pub fn mobile_anim_split_active(&self) -> bool {
        !self.game.is_playing()
            && !self.mobile_ui.customize_mode
            && self.mobile_ui.open_drawer == Some(MobileDrawer::Anim)
            && self.mobile_ui.anim_split_view
    }

    /// True when a fullscreen drawer or Split View hides the surrounding mobile
    /// HUD chrome (top bars, tools, Panels Dock, ViewCube, fly joystick).
    pub fn mobile_chrome_hidden(&self) -> bool {
        if self.mobile_ui.customize_mode || self.mobile_client_playing() {
            return false;
        }
        (self.mobile_ui.open_drawer == Some(MobileDrawer::Scripts) && self.mobile_ui.scripts_fullscreen)
            || (self
                .mobile_ui
                .open_drawer
                .is_some_and(MobileDrawer::is_wide_bottom_in_landscape)
                && self.mobile_ui.wide_drawer_fullscreen)
            || self.mobile_anim_split_active()
    }

    /// Frames the currently selected joint (or the attached rig's bounding center)
    /// so `cam.focus` sits dead-center on it in the viewport.
    pub fn focus_anim_target(&mut self) {
        let mut target: Option<(Vec3, f32)> = None;
        if let Some(hosted) = self
            .plugins
            .native()
            .find(crate::anim_editor::host::PLUGIN_ID)
        {
            if let Some(anim) = hosted
                .plugin
                .as_any()
                .downcast_ref::<crate::anim_editor::host::AnimationEditorPlugin>()
            {
                let cache = &anim.state.rig_cache;
                if let Some(sel_part) = anim
                    .state
                    .selected_tracks
                    .last()
                    .and_then(|p| p.first())
                    .and_then(|name| cache.part_refs.get(name))
                    .copied()
                {
                    if let Some(xf) = rustudio_core::doc::xform_of(&self.game.doc, sel_part) {
                        target = Some((xf.pos, 2.6));
                    }
                }
                if target.is_none() && !cache.part_refs.is_empty() {
                    let mut mn = Vec3::splat(f32::INFINITY);
                    let mut mx = Vec3::splat(f32::NEG_INFINITY);
                    for &r in cache.part_refs.values() {
                        if let Some(xf) = rustudio_core::doc::xform_of(&self.game.doc, r) {
                            mn = mn.min(xf.pos);
                            mx = mx.max(xf.pos);
                        }
                    }
                    if mn.is_finite() && mx.is_finite() {
                        let center = (mn + mx) * 0.5;
                        let radius = ((mx - mn).length() * 0.5).max(2.5);
                        target = Some((center, radius));
                    }
                }
            }
        }
        if let Some((center, radius)) = target {
            self.game.cam.frame(center, radius);
            self.game.cam.mode = rustudio_render::camera::CameraMode::Orbit;
            self.mobile_ui.split_cam_pan_default = false;
        } else {
            self.focus_selection();
            if self.selection_bounds().is_some() {
                self.game.cam.mode = rustudio_render::camera::CameraMode::Orbit;
                self.mobile_ui.split_cam_pan_default = false;
            }
        }
    }

    /// Returns the active animator viewport dragger's `(tool, world_space)` state.
    fn anim_dragger_state(&self) -> (crate::anim_editor::state::ToolMode, bool) {
        if self.mobile_ui.open_drawer == Some(MobileDrawer::BeeAnimate) || self.bee_animate_active() {
            return self
                .plugins
                .native()
                .find(crate::bee_animate::host::PLUGIN_ID)
                .and_then(|h| {
                    h.plugin
                        .as_any()
                        .downcast_ref::<crate::bee_animate::host::BeeAnimatePlugin>()
                })
                .map(|b| {
                    (
                        b.inner.state.viewport_dragger.tool,
                        b.inner.state.viewport_dragger.world_space,
                    )
                })
                .unwrap_or((crate::anim_editor::state::ToolMode::Rotate, false));
        }
        self.plugins
            .native()
            .find(crate::anim_editor::host::PLUGIN_ID)
            .and_then(|h| {
                h.plugin
                    .as_any()
                    .downcast_ref::<crate::anim_editor::host::AnimationEditorPlugin>()
            })
            .map(|a| (a.state.viewport_dragger.tool, a.state.viewport_dragger.world_space))
            .unwrap_or((crate::anim_editor::state::ToolMode::Rotate, false))
    }

    fn set_anim_dragger_tool(&mut self, tool: crate::anim_editor::state::ToolMode) {
        if self.mobile_ui.open_drawer == Some(MobileDrawer::BeeAnimate) || self.bee_animate_active() {
            if let Some(hosted) = self
                .plugins
                .native_mut()
                .find_mut(crate::bee_animate::host::PLUGIN_ID)
            {
                if let Some(bee) = hosted
                    .plugin
                    .as_any_mut()
                    .downcast_mut::<crate::bee_animate::host::BeeAnimatePlugin>()
                {
                    bee.inner.state.viewport_dragger.tool = tool;
                }
            }
            return;
        }
        if let Some(hosted) = self
            .plugins
            .native_mut()
            .find_mut(crate::anim_editor::host::PLUGIN_ID)
        {
            if let Some(anim) = hosted
                .plugin
                .as_any_mut()
                .downcast_mut::<crate::anim_editor::host::AnimationEditorPlugin>()
            {
                anim.state.viewport_dragger.tool = tool;
            }
        }
    }

    pub(crate) fn toggle_anim_world_space(&mut self) {
        if self.mobile_ui.open_drawer == Some(MobileDrawer::BeeAnimate) || self.bee_animate_active() {
            if let Some(hosted) = self
                .plugins
                .native_mut()
                .find_mut(crate::bee_animate::host::PLUGIN_ID)
            {
                if let Some(bee) = hosted
                    .plugin
                    .as_any_mut()
                    .downcast_mut::<crate::bee_animate::host::BeeAnimatePlugin>()
                {
                    bee.inner.state.viewport_dragger.world_space =
                        !bee.inner.state.viewport_dragger.world_space;
                }
            }
            return;
        }
        if let Some(hosted) = self
            .plugins
            .native_mut()
            .find_mut(crate::anim_editor::host::PLUGIN_ID)
        {
            if let Some(anim) = hosted
                .plugin
                .as_any_mut()
                .downcast_mut::<crate::anim_editor::host::AnimationEditorPlugin>()
            {
                anim.state.viewport_dragger.world_space = !anim.state.viewport_dragger.world_space;
            }
        }
    }

    pub fn show_mobile_toast(
        &mut self,
        icon: &'static str,
        text: impl Into<String>,
        tone: ActionToastTone,
    ) {
        self.mobile_ui.action_toast = Some(ActionToast {
            icon,
            text: text.into(),
            tone,
            shown_at: rustudio_core::time::Instant::now(),
            duration_s: 1.55,
        });
    }

    pub(crate) fn anim_history_step(&mut self, is_undo: bool) {
        if self.bee_animate_active() {
            if let Some(hosted) = self
                .plugins
                .native_mut()
                .find_mut(crate::bee_animate::host::PLUGIN_ID)
            {
                if let Some(bee) = hosted
                    .plugin
                    .as_any_mut()
                    .downcast_mut::<crate::bee_animate::host::BeeAnimatePlugin>()
                {
                    let changed = if is_undo {
                        crate::anim_editor::history::undo(&mut bee.inner.state)
                    } else {
                        crate::anim_editor::history::redo(&mut bee.inner.state)
                    };
                    if changed {
                        bee.step_all(&mut self.game.doc, None);
                        self.info(if is_undo { "Undo: Clip Editor+" } else { "Redo: Clip Editor+" });
                        self.show_mobile_toast(
                            if is_undo { "arrow-back-up" } else { "arrow-forward-up" },
                            if is_undo { "Undo: Clip Editor+" } else { "Redo: Clip Editor+" },
                            ActionToastTone::Neutral,
                        );
                    } else {
                        self.warn(if is_undo { "Nothing to undo" } else { "Nothing to redo" });
                    }
                }
            }
            return;
        }
        if let Some(hosted) = self
            .plugins
            .native_mut()
            .find_mut(crate::anim_editor::host::PLUGIN_ID)
        {
            if let Some(anim) = hosted
                .plugin
                .as_any_mut()
                .downcast_mut::<crate::anim_editor::host::AnimationEditorPlugin>()
            {
                let changed = if is_undo {
                    crate::anim_editor::history::undo(&mut anim.state)
                } else {
                    crate::anim_editor::history::redo(&mut anim.state)
                };
                if changed {
                    anim.step_rig(&mut self.game.doc);
                    self.info(if is_undo { "Undo: Animation" } else { "Redo: Animation" });
                    self.show_mobile_toast(
                        if is_undo { "arrow-back-up" } else { "arrow-forward-up" },
                        if is_undo { "Undo: Keyframe" } else { "Redo: Keyframe" },
                        ActionToastTone::Neutral,
                    );
                } else {
                    self.warn(if is_undo { "Nothing to undo" } else { "Nothing to redo" });
                    self.show_mobile_toast(
                        if is_undo { "arrow-back-up" } else { "arrow-forward-up" },
                        if is_undo { "Nothing to undo" } else { "Nothing to redo" },
                        ActionToastTone::Warning,
                    );
                }
            }
        }
    }

    /// Routes Studio `copy` / `cut` / `paste` / `delete` shortcuts to the active
    /// Animation Editor (`BeeAnimate` or stock `Clip Editor`) so pressing `Delete`
    /// or `Ctrl+X` deletes/cuts keyframes instead of deleting the rig from Workspace.
    pub(crate) fn anim_editor_edit_action(&mut self, action: &str) {
        let apply = |state: &mut crate::anim_editor::state::EditorState| -> bool {
            let has_kf = !crate::anim_editor::state::is_selection_empty(&state.selected_keyframes);
            let has_ev = !state.selected_events.is_empty();
            match action {
                "copy" => {
                    if has_kf {
                        crate::anim_editor::ops::copy_selected_keyframes(state);
                    } else if has_ev {
                        crate::anim_editor::events::copy_selected_events(state);
                    }
                    false
                }
                "cut" => {
                    let mut stepped = false;
                    if has_kf {
                        crate::anim_editor::ops::copy_selected_keyframes(state);
                        crate::anim_editor::ops::delete_selected_keyframes(state);
                        stepped = true;
                    } else if has_ev {
                        crate::anim_editor::events::copy_selected_events(state);
                        crate::anim_editor::events::delete_selected_events(state);
                        stepped = true;
                    }
                    stepped
                }
                "paste" | "paste_into" => {
                    let tick = state.playback.playhead;
                    match state.clipboard {
                        crate::anim_editor::state::Clipboard::Events(_) => {
                            crate::anim_editor::events::paste_events(state, tick);
                            true
                        }
                        crate::anim_editor::state::Clipboard::Empty => false,
                        _ => {
                            crate::anim_editor::ops::paste_keyframes(state, tick);
                            true
                        }
                    }
                }
                "delete" => {
                    let mut stepped = false;
                    if has_kf {
                        crate::anim_editor::ops::delete_selected_keyframes(state);
                        stepped = true;
                    }
                    if has_ev {
                        crate::anim_editor::events::delete_selected_events(state);
                        stepped = true;
                    }
                    stepped
                }
                _ => false,
            }
        };

        if self.bee_animate_active() {
            if let Some(hosted) = self
                .plugins
                .native_mut()
                .find_mut(crate::bee_animate::host::PLUGIN_ID)
            {
                if let Some(bee) = hosted
                    .plugin
                    .as_any_mut()
                    .downcast_mut::<crate::bee_animate::host::BeeAnimatePlugin>()
                {
                    if apply(&mut bee.inner.state) {
                        bee.step_all(&mut self.game.doc, None);
                    }
                }
            }
            return;
        }
        if let Some(hosted) = self
            .plugins
            .native_mut()
            .find_mut(crate::anim_editor::host::PLUGIN_ID)
        {
            if let Some(anim) = hosted
                .plugin
                .as_any_mut()
                .downcast_mut::<crate::anim_editor::host::AnimationEditorPlugin>()
            {
                if apply(&mut anim.state) {
                    anim.step_rig(&mut self.game.doc);
                }
            }
        }
    }

    fn anim_time_readout(&self) -> Option<String> {
        let hosted = self.plugins.native().find(crate::anim_editor::host::PLUGIN_ID)?;
        let anim = hosted
            .plugin
            .as_any()
            .downcast_ref::<crate::anim_editor::host::AnimationEditorPlugin>()?;
        let s = &anim.state;
        let fps = s.frame_rate.max(1);
        let unit = s.settings.timeline_unit;
        let cur = crate::anim_editor::playback::format_time(s.playback.playhead, fps, unit);
        let end = crate::anim_editor::playback::format_time(s.playback.editing_length, fps, unit);
        Some(format!("{cur} / {end}"))
    }

    fn anim_open_duration_dialog(&mut self) {
        if let Some(hosted) = self
            .plugins
            .native_mut()
            .find_mut(crate::anim_editor::host::PLUGIN_ID)
        {
            if let Some(anim) = hosted
                .plugin
                .as_any_mut()
                .downcast_mut::<crate::anim_editor::host::AnimationEditorPlugin>()
            {
                let s = &mut anim.state;
                let end_tick = s
                    .animation_data
                    .as_ref()
                    .map(|a| a.metadata.end_tick)
                    .unwrap_or(0)
                    .max(s.playback.editing_length);
                let cur_frames = ((end_tick as f64) * (s.frame_rate.max(1) as f64)
                    / (crate::anim_editor::constants::TICK_FREQUENCY as f64))
                    .round() as i32;
                s.active_dialog = crate::anim_editor::state::ActiveDialog::ChangeDuration {
                    text: cur_frames.to_string(),
                    current_duration_frames: cur_frames,
                    error: None,
                };
            }
        }
    }

    /// Distraction-free 50/50 Split View for the Animation Editor:
    /// - Hides all surrounding mobile HUD bars, ViewCube, and fly joystick.
    /// - Full-bleed 3D viewport with camera principal-point shifted to the center
    ///   of the unobstructed right half (landscape) or top half (portrait).
    /// - Floating rounded card on the left half (landscape) / bottom half (portrait)
    ///   matching the normal & fullscreen drawers so switching feels seamless.
    fn mobile_anim_split_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        screen: Rect,
        insets: [f32; 4],
        portrait: bool,
    ) {
        self.mobile_ui.joystick_zone_rect = Rect::NOTHING;
        self.mobile_ui.altitude_zone_rect = Rect::NOTHING;
        self.mobile_ui.fly_vec = Vec3::ZERO;
        self.mobile_ui.widget_rects.remove("mobile_drawer_sheet");

        let mut close_anim = false;
        let mut exit_split = false;
        let mut go_fullscreen = false;
        let mut set_tool: Option<crate::anim_editor::state::ToolMode> = None;
        let mut toggle_world = false;
        let mut do_undo = false;
        let mut do_redo = false;
        let mut open_duration = false;
        let (cur_tool, cur_world) = self.anim_dragger_state();
        let time_label = self.anim_time_readout();

        // Compute floating rounded card bounds (matching normal & fullscreen drawers)
        // and the unobstructed 3D half so we can center the camera cleanly in it.
        let edge_l = insets[0].max(8.0);
        let edge_t = insets[1].max(8.0);
        let edge_r = insets[2].max(8.0);
        let edge_b = insets[3].max(8.0);
        let avail_w = (screen.width() - edge_l - edge_r).max(240.0);
        let avail_h = (screen.height() - edge_t - edge_b).max(200.0);

        let (card_rect, open_3d_rect) = if portrait {
            let card_h = (avail_h * 0.50).clamp(220.0, (avail_h - 160.0).max(220.0));
            let card = Rect::from_min_max(
                Pos2::new(screen.min.x + edge_l, screen.max.y - edge_b - card_h),
                Pos2::new(screen.max.x - edge_r, screen.max.y - edge_b),
            );
            let open_3d = Rect::from_min_max(screen.min, Pos2::new(screen.max.x, card.min.y));
            (card, open_3d)
        } else {
            let card_w = (avail_w * 0.50).clamp(300.0, (avail_w - 200.0).max(300.0));
            let card = Rect::from_min_max(
                Pos2::new(screen.min.x + edge_l, screen.min.y + edge_t),
                Pos2::new(screen.min.x + edge_l + card_w, screen.max.y - edge_b),
            );
            let open_3d = Rect::from_min_max(Pos2::new(card.max.x, screen.min.y), screen.max);
            (card, open_3d)
        };

        // Shift the camera's NDC optical center to the exact middle of the unobstructed
        // 3D half while keeping the 3D scene full-bleed behind the rounded card corners.
        if screen.width() > 1.0 && screen.height() > 1.0 {
            let cx = open_3d_rect.center().x - screen.min.x;
            let cy = open_3d_rect.center().y - screen.min.y;
            self.game.cam.ndc_offset = glam::Vec2::new(
                2.0 * (cx / screen.width()) - 1.0,
                1.0 - 2.0 * (cy / screen.height()),
            );
        }

        // 1. Full-bleed 3D viewport behind the floating rounded Split View card.
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::bg()))
            .show(ui, |ui| {
                self.viewport_ui(ui);
            });

        // 2. Floating rounded Animation Editor card (same glass card + 14px rounding as
        //    normal and fullscreen drawers, with Sense::click_and_drag so taps never leak).
        egui::Area::new(egui::Id::new("mobile_anim_split_sheet"))
            .order(egui::Order::Middle)
            .fixed_pos(card_rect.min)
            .default_size(card_rect.size())
            .constrain(false)
            .interactable(true)
            .sense(Sense::click_and_drag())
            .show(ctx, |ui| {
                let (sheet_rect, _) = ui.allocate_exact_size(card_rect.size(), Sense::hover());
                let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(sheet_rect));
                child_ui.set_clip_rect(sheet_rect);
                let ui = &mut child_ui;
                ui.set_min_size(card_rect.size());
                ui.set_max_size(card_rect.size());
                Frame::new()
                    .fill(glass_surface(245))
                    .stroke(glass_border())
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            ui.label(
                                RichText::new("Anim")
                                    .size(13.0)
                                    .strong()
                                    .color(theme::text()),
                            );
                            ui.add_space(3.0);
                            if icon_pill(
                                ui,
                                "rotate-clockwise-2",
                                24.0,
                                cur_tool == crate::anim_editor::state::ToolMode::Rotate,
                                theme::text(),
                                "Rotate Joint (R)",
                            )
                            .clicked()
                            {
                                set_tool = Some(crate::anim_editor::state::ToolMode::Rotate);
                            }
                            if icon_pill(
                                ui,
                                "arrows-move",
                                24.0,
                                cur_tool == crate::anim_editor::state::ToolMode::Move,
                                theme::text(),
                                "Move Joint (R)",
                            )
                            .clicked()
                            {
                                set_tool = Some(crate::anim_editor::state::ToolMode::Move);
                            }
                            if icon_pill(
                                ui,
                                "world",
                                24.0,
                                cur_world,
                                theme::text(),
                                if cur_world {
                                    "Space: World (tap for Local)"
                                } else {
                                    "Space: Local (tap for World)"
                                },
                            )
                            .clicked()
                            {
                                toggle_world = true;
                            }
                            ui.add_space(2.0);
                            if icon_pill(ui, "arrow-back-up", 24.0, false, theme::text(), "Undo")
                                .clicked()
                            {
                                do_undo = true;
                            }
                            if icon_pill(ui, "arrow-forward-up", 24.0, false, theme::text(), "Redo")
                                .clicked()
                            {
                                do_redo = true;
                            }
                            if let Some(ref tl) = time_label {
                                if ui.available_width() > 140.0 {
                                    ui.add_space(4.0);
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(tl)
                                                    .size(11.0)
                                                    .monospace()
                                                    .color(theme::text()),
                                            )
                                            .fill(theme::panel())
                                            .stroke(Stroke::new(1.0, theme::divider()))
                                            .corner_radius(CornerRadius::same(6))
                                            .min_size(Vec2::new(0.0, 22.0)),
                                        )
                                        .on_hover_text("Playhead / Duration (tap to change duration)")
                                        .clicked()
                                    {
                                        open_duration = true;
                                    }
                                }
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if icon_pill(ui, "x", 24.0, false, theme::text(), "Close")
                                        .clicked()
                                    {
                                        close_anim = true;
                                    }
                                    if icon_pill(
                                        ui,
                                        "maximize",
                                        24.0,
                                        false,
                                        theme::text(),
                                        "Fullscreen",
                                    )
                                    .clicked()
                                    {
                                        go_fullscreen = true;
                                    }
                                    if icon_pill(
                                        ui,
                                        "layout-columns",
                                        24.0,
                                        true,
                                        theme::text(),
                                        "Exit Split View",
                                    )
                                    .clicked()
                                    {
                                        exit_split = true;
                                    }
                                },
                            );
                        });
                        ui.separator();
                        let body_rect = ui.available_rect_before_wrap();
                        ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                            ui.set_clip_rect(body_rect);
                            self.native_plugin_render_widget(
                                crate::anim_editor::host::PLUGIN_ID,
                                ui,
                            );
                        });
                    });
            });

        // 3. Minimal corner camera pill inside the unobstructed 3D half:
        //    1-finger Orbit/Pan toggle + Focus Pivot on selected joint/rig.
        if open_3d_rect.is_positive() {
            let mut toggle_mode = false;
            let mut do_focus = false;
            let pill_pos = Pos2::new(
                (open_3d_rect.max.x - insets[2].max(10.0) - 96.0).max(open_3d_rect.min.x + 8.0),
                (open_3d_rect.max.y - insets[3].max(10.0) - 42.0).max(open_3d_rect.min.y + 8.0),
            );
            egui::Area::new(egui::Id::new("mobile_anim_split_cam_pill"))
                .order(egui::Order::Foreground)
                .fixed_pos(pill_pos)
                .constrain_to(open_3d_rect)
                .show(ctx, |ui| {
                    glass_frame(Margin::symmetric(5, 4), 14, 0.90).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                            let is_pan = self.mobile_ui.split_cam_pan_default;
                            let (icon, tip) = if is_pan {
                                ("hand-move", "1-Finger: Pan (tap to switch to Orbit)")
                            } else {
                                ("360-view", "1-Finger: Orbit around pivot (tap to switch to Pan)")
                            };
                            if icon_pill(ui, icon, 28.0, is_pan, theme::text(), tip).clicked() {
                                toggle_mode = true;
                            }
                            if icon_pill(
                                ui,
                                "focus-2",
                                28.0,
                                false,
                                theme::text(),
                                "Focus Pivot on Selected Joint / Rig",
                            )
                            .clicked()
                            {
                                do_focus = true;
                            }
                        });
                    });
                });
            if toggle_mode {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.split_cam_pan_default = !self.mobile_ui.split_cam_pan_default;
                self.mobile_ui.layout.split_cam_pan_default = self.mobile_ui.split_cam_pan_default;
                android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                ctx.request_repaint();
            }
            if do_focus {
                android_bridge::haptic(HapticKind::Click);
                self.focus_anim_target();
                ctx.request_repaint();
            }
        }

        if open_duration {
            android_bridge::haptic(HapticKind::Tick);
            self.anim_open_duration_dialog();
            ctx.request_repaint();
        }

        if let Some(tool) = set_tool {
            android_bridge::haptic(HapticKind::Tick);
            self.set_anim_dragger_tool(tool);
            ctx.request_repaint();
        }
        if toggle_world {
            android_bridge::haptic(HapticKind::Tick);
            self.toggle_anim_world_space();
            ctx.request_repaint();
        }
        if do_undo {
            android_bridge::haptic(HapticKind::Tick);
            self.anim_history_step(true);
            ctx.request_repaint();
        }
        if do_redo {
            android_bridge::haptic(HapticKind::Tick);
            self.anim_history_step(false);
            ctx.request_repaint();
        }
        if close_anim {
            android_bridge::haptic(HapticKind::Tick);
            self.mobile_ui.open_drawer = None;
            self.mobile_ui.anim_split_view = false;
            self.mobile_ui.wide_drawer_fullscreen = false;
            self.plugins
                .native_mut()
                .set_widget_open(crate::anim_editor::host::PLUGIN_ID, false);
            self.plugins
                .native_mut()
                .note_widget_open(crate::anim_editor::host::PLUGIN_ID, false);
            ctx.request_repaint();
        } else if go_fullscreen {
            android_bridge::haptic(HapticKind::Tick);
            self.mobile_ui.anim_split_view = false;
            self.mobile_ui.wide_drawer_fullscreen = true;
            ctx.request_repaint();
        } else if exit_split {
            android_bridge::haptic(HapticKind::Tick);
            self.mobile_ui.anim_split_view = false;
            ctx.request_repaint();
        }
    }

    /// Renders the optional floating Virtual Keyboard in Mobile Studio.
    pub fn mobile_virtual_keyboard_ui(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        insets: [f32; 4],
        portrait: bool,
    ) {
        if !self.mobile_ui.virtual_keyboard.enabled || self.mobile_ui.customize_mode {
            self.mobile_ui.virtual_keyboard.panel_rect = Rect::NOTHING;
            return;
        }
        let drawer_shift = if portrait { 0.0 } else { self.mobile_ui.drawer_slide() * 270.0 };
        self.mobile_ui
            .virtual_keyboard
            .show_ui(ctx, screen, insets, portrait, drawer_shift, true);
    }

    /// Renders the optional floating Virtual Keyboard in Desktop/Tablet Studio.
    pub fn desktop_virtual_keyboard_ui(&mut self, ctx: &egui::Context) {
        if !self.mobile_ui.virtual_keyboard.enabled {
            self.mobile_ui.virtual_keyboard.panel_rect = Rect::NOTHING;
            return;
        }
        let screen = ctx.content_rect();
        let portrait = screen.height() > screen.width();
        let insets = if rustudio_core::rustudio_settings::touch_device() {
            crate::android_bridge::safe_insets_for(ctx)
        } else {
            [0.0; 4]
        };
        self.mobile_ui
            .virtual_keyboard
            .show_ui(ctx, screen, insets, portrait, 0.0, false);
    }

    fn mobile_hud_eye_toggle(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4], portrait: bool) {
        if self.start.visible
            || self.mobile_client_playing()
            || self.ui.studio_settings.open
            || self.ui.beta_features.is_some()
            || self.props.number_seq_editor.is_some()
            || self.props.color_seq_editor.is_some()
            || self.ui.debug_report.open
            || self.plugin_bar.shortcuts.open
            || self.cloud.settings_open
            || self.plugin_store.ui.open
            || self.game.account.open
            || (self.mobile_ui.open_drawer == Some(MobileDrawer::Scripts) && self.mobile_ui.scripts_fullscreen)
            || (self.mobile_ui.open_drawer.is_some_and(MobileDrawer::is_wide_bottom_in_landscape)
                && self.mobile_ui.wide_drawer_fullscreen)
        {
            return;
        }
        let hit_sz = 30.0;
        let right_pad = insets[2].max(10.0);
        let bottom_dock_rect = self
            .mobile_ui
            .widget_rects
            .get("drawers")
            .copied()
            .filter(|r| r.width() > r.height() && r.max.y > screen.max.y - insets[3] - 120.0);
        let has_bottom_dock = portrait || bottom_dock_rect.is_some();
        let eye_y = if has_bottom_dock {
            let bar_top = bottom_dock_rect
                .map(|r| r.min.y)
                .unwrap_or(screen.max.y - insets[3].max(4.0) - 56.0);
            let alt_bottom = self
                .mobile_ui
                .widget_rects
                .get("altitude")
                .copied()
                .filter(|r| r.center().x > screen.center().x && r.max.y < bar_top)
                .map(|r| r.max.y);
            if let Some(ab) = alt_bottom {
                let gap = bar_top - ab;
                if gap >= hit_sz + 4.0 {
                    (ab + bar_top) * 0.5 - hit_sz * 0.5
                } else {
                    bar_top - hit_sz - 6.0
                }
            } else {
                bar_top - hit_sz - 8.0
            }
        } else {
            screen.max.y - insets[3].max(10.0) - hit_sz
        };
        let pos = Pos2::new(
            (screen.max.x - right_pad - hit_sz).max(screen.min.x + 4.0),
            eye_y.max(screen.min.y + insets[1].max(4.0)),
        );
        let eye_rect = Rect::from_min_size(pos, Vec2::splat(hit_sz));
        // Don't float the HUD eye toggle over an open drawer's bottom-right controls
        // (such as the AI Assistant Send/Stop button). Always keep it visible when the
        // HUD is hidden so the user can unhide it.
        if !self.mobile_ui.hud_hidden
            && self.mobile_ui.open_drawer.is_some_and(|drawer| {
                portrait
                    || !drawer.is_wide_bottom_in_landscape()
                    || self.mobile_ui.wide_drawer_fullscreen
                    || self
                        .mobile_ui
                        .widget_rects
                        .get("mobile_drawer_sheet")
                        .is_some_and(|dr| dr.intersects(eye_rect))
            })
        {
            return;
        }
        egui::Area::new(egui::Id::new("mobile_hud_eye_toggle"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .constrain(false)
            .show(ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::splat(hit_sz), Sense::click());
                let hidden = self.mobile_ui.hud_hidden;
                let glyph = if hidden { "eye-off" } else { "eye" };
                let alpha = if resp.is_pointer_button_down_on() || resp.hovered() {
                    255
                } else if hidden {
                    165
                } else {
                    215
                };
                let icon_rect = Rect::from_center_size(r.center(), Vec2::splat(19.0));
                let p = ui.painter();
                // Subtle shadow directly behind the glyph so it reads cleanly over bright sky or dark ground,
                // with zero background fill and zero frame.
                rustudio_engine::ti::paint(
                    p,
                    icon_rect.translate(Vec2::new(0.0, 1.0)),
                    glyph,
                    Color32::from_rgba_unmultiplied(0, 0, 0, (alpha as f32 * 0.48) as u8),
                );
                rustudio_engine::ti::paint(
                    p,
                    icon_rect,
                    glyph,
                    Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                );
                let clicked = resp
                    .on_hover_text(if hidden { "Show Editor UI" } else { "Hide Editor UI" })
                    .clicked();
                if clicked {
                    android_bridge::haptic(HapticKind::Tick);
                    self.mobile_ui.hud_hidden = !self.mobile_ui.hud_hidden;
                    if self.mobile_ui.hud_hidden {
                        self.mobile_ui.open_drawer = None;
                        self.mobile_ui.menu_open = false;
                        self.mobile_ui.insert_open = false;
                        self.mobile_ui.open_dropdown = None;
                        self.mobile_ui.context_popover = None;
                        self.mobile_ui.box_select_mode = false;
                        self.mobile_ui.multi_select_add = false;
                        self.mobile_ui.altitude_touch = None;
                        self.mobile_ui.long_press = None;
                    }
                    ctx.request_repaint();
                }
            });
    }

    fn draw_live_play_pill_controls(
        &self,
        ui: &mut egui::Ui,
        portrait: bool,
        scale: f32,
        show_play_drawers: bool,
        picker_id: &str,
    ) -> LivePlayPillActions {
        let mut actions = LivePlayPillActions::default();
        let mode = self.game.play.as_ref().map(|p| p.mode);
        let s = scale.clamp(0.85, 1.25);
        let stop_w = (if portrait { 54.0 } else { 62.0 }) * s;
        let btn_h = (if portrait { 26.0 } else { 28.0 }) * s;
        let icon_btn_w = btn_h + 4.0;
        let stop_fs = (if portrait { 11.5 } else { 12.5 }) * s;
        let sub_fs = (if portrait { 10.5 } else { 11.5 }) * s;
        let stop_btn = egui::Button::new(
            RichText::new("■ Stop").size(stop_fs).color(theme::text_on(theme::error())).strong(),
        )
        .fill(theme::error())
        .corner_radius(12.0);
        if ui.add_sized([stop_w, btn_h], stop_btn).clicked() && mode.is_some() {
            actions.stop = true;
        }
        if let Some((side, multi_client, multi_window, client_count, viewed_client, focused_client, client_names, client_open, client_hq, server_hq)) = self
            .game
            .play
            .as_ref()
            .filter(|p| p.mode == rustudio_engine::runtime::RunMode::Play)
            .map(|p| {
                (
                    p.showing,
                    p.multi_client,
                    p.multi_window,
                    p.client_count,
                    p.viewed_client,
                    p.focused_client,
                    p.client_names.clone(),
                    p.client_windows.iter().map(|w| w.open).collect::<Vec<_>>(),
                    p.client_windows.iter().map(|w| w.full_quality).collect::<Vec<_>>(),
                    p.server_full_quality,
                )
            })
        {
            use rustudio_engine::runtime::Side;
            if multi_window || multi_client || client_count > 1 {
                let label = if multi_window {
                    match focused_client {
                        Some(idx) => client_names
                            .get(idx)
                            .cloned()
                            .unwrap_or_else(|| format!("P{}", idx + 1)),
                        None => format!("Srv ({client_count})"),
                    }
                } else if side == Side::Server {
                    format!("Srv ({client_count})")
                } else {
                    client_names
                        .get(viewed_client)
                        .cloned()
                        .unwrap_or_else(|| format!("P{}", viewed_client + 1))
                };
                let cur_default_hq = self.ui.play_clients_default_hq;
                egui::ComboBox::from_id_salt(picker_id)
                    .width(if portrait { 74.0 } else { 88.0 })
                    .selected_text(RichText::new(label).size(sub_fs).color(Color32::WHITE))
                    .show_ui(ui, |ui| {
                        ui.set_min_width(176.0);
                        let srv_active = if multi_window {
                            focused_client.is_none()
                        } else {
                            side == Side::Server
                        };
                        ui.horizontal(|ui| {
                            if ui.selectable_label(srv_active, "Server").clicked() {
                                actions.focus_server = true;
                            }
                            if multi_window {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let hq_btn = egui::Button::new(
                                        RichText::new("HQ").size(10.0).color(if server_hq {
                                            Color32::WHITE
                                        } else {
                                            theme::text_dim()
                                        }),
                                    )
                                    .fill(if server_hq { theme::accent() } else { theme::panel_alt() })
                                    .corner_radius(3.0);
                                    if ui.add(hq_btn).clicked() {
                                        actions.toggle_server_hq = true;
                                    }
                                });
                            }
                        });
                        if client_count > 0 {
                            ui.separator();
                        }
                        for idx in 0..client_count {
                            let cname = client_names
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| format!("Player{}", idx + 1));
                            let is_open = !multi_window || client_open.get(idx).copied().unwrap_or(false);
                            let is_hq = client_hq.get(idx).copied().unwrap_or(false);
                            let is_active = if multi_window {
                                focused_client == Some(idx)
                            } else {
                                side == Side::Client && viewed_client == idx
                            };
                            let text = if is_open {
                                cname.clone()
                            } else {
                                format!("{cname} (hidden)")
                            };
                            ui.horizontal(|ui| {
                                if ui.selectable_label(is_active, text).clicked() {
                                    actions.focus_client = Some(idx);
                                }
                                if multi_client || multi_window {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if multi_client
                                            && ui
                                                .small_button(RichText::new("×").color(theme::error()))
                                                .clicked()
                                        {
                                            actions.disconnect_client = Some(idx);
                                        }
                                        if multi_window {
                                            let hq_btn = egui::Button::new(
                                                RichText::new("HQ").size(10.0).color(if is_hq {
                                                    Color32::WHITE
                                                } else {
                                                    theme::text_dim()
                                                }),
                                            )
                                            .fill(if is_hq { theme::accent() } else { theme::panel_alt() })
                                            .corner_radius(3.0);
                                            if ui.add(hq_btn).clicked() {
                                                actions.toggle_client_hq = Some(idx);
                                            }
                                        }
                                    });
                                }
                            });
                        }
                        if multi_client {
                            ui.separator();
                            if ui
                                .add_enabled(client_count < 8, egui::Button::selectable(false, "+ Add Client"))
                                .clicked()
                            {
                                actions.add_client = true;
                            }
                        }
                        if multi_window {
                            ui.separator();
                            let mut hq_def = cur_default_hq;
                            if ui.checkbox(&mut hq_def, "Default to HQ").changed() {
                                actions.toggle_default_hq = Some(hq_def);
                            }
                        }
                    });
            } else {
                let is_srv = side == Side::Server;
                let (r, resp) = ui.allocate_exact_size(Vec2::new(icon_btn_w, btn_h), Sense::click());
                let fill = if is_srv {
                    theme::success()
                } else if resp.hovered() {
                    glass_ink(32)
                } else {
                    glass_ink(22)
                };
                ui.painter().rect_filled(r, 12.0, fill);
                let icon_r = Rect::from_center_size(r.center(), Vec2::splat((if portrait { 15.0 } else { 16.0 }) * s));
                rustudio_engine::ti::paint(
                    ui.painter(),
                    icon_r,
                    if is_srv { "server" } else { "user" },
                    if is_srv { theme::text_on(fill) } else { Color32::WHITE },
                );
                let tip = if is_srv {
                    "Server view (tap to switch to Client)"
                } else {
                    "Client view (tap to switch to Server)"
                };
                let resp = if ui.input(|i| i.has_touch_screen()) {
                    resp
                } else {
                    resp.on_hover_text(tip)
                };
                if resp.clicked() {
                    actions.switch_side = Some(if is_srv { Side::Client } else { Side::Server });
                }
            }
        }
        if show_play_drawers {
            // Eye toggle button: reveals/hides the full Editor HUD (top bar, tools,
            // drawers, Explorer, Properties, Output, Assistant, etc.) during Playtest.
            {
                let ed_open = self.mobile_ui.play_editor_ui_open;
                let (r, resp) = ui.allocate_exact_size(Vec2::new(icon_btn_w, btn_h), Sense::click());
                let fill = if ed_open {
                    theme::accent()
                } else if resp.hovered() {
                    glass_ink(32)
                } else {
                    glass_ink(22)
                };
                ui.painter().rect_filled(r, 12.0, fill);
                let icon_r = Rect::from_center_size(r.center(), Vec2::splat((if portrait { 15.0 } else { 16.0 }) * s));
                rustudio_engine::ti::paint(
                    ui.painter(),
                    icon_r,
                    if ed_open { "eye-off" } else { "eye" },
                    if ed_open { theme::text_on(fill) } else { theme::text() },
                );
                let resp = if ui.input(|i| i.has_touch_screen()) {
                    resp
                } else {
                    resp.on_hover_text(if ed_open { "Hide Editor UI" } else { "Show Editor UI" })
                };
                if resp.clicked() {
                    actions.toggle_editor_ui = true;
                }
            }
        }
        actions
    }

    fn apply_live_play_pill_actions(&mut self, actions: LivePlayPillActions) {
        use rustudio_engine::runtime::Side;
        if actions.stop {
            android_bridge::haptic(HapticKind::Double);
            self.mobile_ui.play_editor_ui_open = false;
            self.close_mobile_transient_popups();
            self.stop_play();
            return;
        }
        let multi_window = self.game.is_multi_window();
        if let Some(target_side) = actions.switch_side {
            android_bridge::haptic(HapticKind::Tick);
            if target_side == Side::Client {
                self.close_mobile_transient_popups();
            }
            self.show_play_side(target_side);
        }
        if actions.focus_server {
            android_bridge::haptic(HapticKind::Tick);
            if multi_window {
                if let Some(p) = self.game.play.as_mut() {
                    p.focused_client = None;
                    p.inspected_client = None;
                }
            } else {
                self.show_play_side(Side::Server);
            }
        } else if let Some(idx) = actions.focus_client {
            android_bridge::haptic(HapticKind::Tick);
            self.close_mobile_transient_popups();
            if multi_window {
                if let Some(p) = self.game.play.as_mut() {
                    if let Some(w) = p.client_windows.get_mut(idx) {
                        w.open = true;
                        w.focus_requested = true;
                    }
                    p.focused_client = Some(idx);
                }
            } else {
                self.show_play_client(idx);
            }
        }
        if actions.toggle_server_hq {
            android_bridge::haptic(HapticKind::Tick);
            if let Some(p) = self.game.play.as_mut() {
                p.server_full_quality = !p.server_full_quality;
            }
        }
        if let Some(idx) = actions.toggle_client_hq {
            android_bridge::haptic(HapticKind::Tick);
            if let Some(w) = self
                .game
                .play
                .as_mut()
                .and_then(|p| p.client_windows.get_mut(idx))
            {
                w.full_quality = !w.full_quality;
            }
        }
        if let Some(hq_def) = actions.toggle_default_hq {
            android_bridge::haptic(HapticKind::Tick);
            self.ui.play_clients_default_hq = hq_def;
            self.ui.layout_dirty = true;
            if let Some(p) = self.game.play.as_mut() {
                p.default_full_quality = hq_def;
            }
        }
        if let Some(idx) = actions.disconnect_client {
            android_bridge::haptic(HapticKind::Tick);
            self.remove_play_client(idx);
        }
        if actions.add_client {
            android_bridge::haptic(HapticKind::Tick);
            if let Some(new_idx) = self.add_play_client() {
                if let Some(w) = self
                    .game
                    .play
                    .as_mut()
                    .and_then(|p| p.client_windows.get_mut(new_idx))
                {
                    w.open = true;
                    w.focus_requested = true;
                }
            }
        }
        if actions.toggle_editor_ui {
            android_bridge::haptic(HapticKind::Tick);
            self.mobile_ui.play_editor_ui_open = !self.mobile_ui.play_editor_ui_open;
            if self.mobile_ui.play_editor_ui_open {
                self.mobile_ui.hud_hidden = false;
            } else {
                self.mobile_ui.open_drawer = None;
                self.close_mobile_transient_popups();
                android_bridge::hide_keyboard_now();
            }
        }
    }

    fn mobile_play_top_pill(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        insets: [f32; 4],
        show_play_drawers: bool,
    ) {
        let portrait = screen.height() > screen.width();
        // Align on the same row as Roblox's top-left TopBarApp/Unibar (which sits
        // at safe_top + 12px, 44px tall) while staying clear of the top safe area
        // (Dynamic Island / status bar) in both portrait and landscape.
        let top_y = screen.min.y + insets[1] + if portrait { 12.0 } else { 10.0 };
        let right_pad = insets[2].max(if portrait { 8.0 } else { 16.0 });
        let btn_h = if portrait { 26.0 } else { 28.0 };
        let sub_fs = if portrait { 10.5 } else { 11.5 };
        let est = if self.mobile_ui.play_pill_size.x > 1.0 && self.mobile_ui.play_pill_size.y > 1.0 {
            self.mobile_ui.play_pill_size
        } else {
            Vec2::new(if portrait { 196.0 } else { 224.0 }, btn_h + 8.0)
        };
        let min_x = screen.min.x + insets[0].max(6.0);
        let max_x = (screen.max.x - insets[2].max(6.0) - est.x).max(min_x);
        let min_y = screen.min.y + insets[1].max(6.0);
        let max_y = (screen.max.y - insets[3].max(6.0) - est.y).max(min_y);
        let default_pos = Pos2::new((screen.max.x - right_pad - est.x).clamp(min_x, max_x), top_y.clamp(min_y, max_y));
        let pill_pos = match self.mobile_ui.play_pill_pos {
            Some(p) => Pos2::new(p.x.clamp(min_x, max_x), p.y.clamp(min_y, max_y)),
            None => default_pos,
        };
        let mut live_actions = LivePlayPillActions::default();
        let mut dragged_delta: Option<Vec2> = None;
        let mut drag_finished = false;
        let area_resp = egui::Area::new(egui::Id::new("mobile_play_top_pill"))
            .order(if self.mobile_ui.play_editor_ui_open {
                egui::Order::Foreground
            } else {
                egui::Order::Middle
            })
            .sense(Sense::click_and_drag())
            .fixed_pos(pill_pos)
            .constrain(false)
            .show(ctx, |ui| {
                glass_frame(Margin::symmetric(if portrait { 6 } else { 8 }, 4), 18, 0.88).show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(if portrait { 5.0 } else { 6.0 }, 0.0);
                        live_actions = self.draw_live_play_pill_controls(
                            ui,
                            portrait,
                            1.0,
                            show_play_drawers,
                            "mobile_play_clients_picker",
                        );
                        // Draggable FPS handle: drag here to reposition the Stop/FPS pill anywhere.
                        let fps_w = if portrait { 52.0 } else { 58.0 };
                        let (fr, fps_resp) = ui.allocate_exact_size(Vec2::new(fps_w, btn_h), Sense::drag());
                        if fps_resp.dragged() {
                            ui.painter().rect_filled(fr, 10.0, glass_ink(28));
                        }
                        let text_center = Pos2::new(fr.center().x - 4.0, fr.center().y);
                        ui.painter().text(
                            text_center,
                            Align2::CENTER_CENTER,
                            format!("{:.0} fps", self.fps),
                            FontId::monospace(sub_fs),
                            if fps_resp.dragged() { theme::text() } else { theme::text_dim() },
                        );
                        // Subtle 2x3 grip dots on the right edge to hint draggability.
                        let dot_col = theme::text_dim().gamma_multiply(if fps_resp.dragged() { 0.9 } else { 0.45 });
                        for row in -1i32..=1 {
                            for col in 0i32..=1 {
                                let dp = Pos2::new(fr.max.x - 6.0 + col as f32 * 3.0, fr.center().y + row as f32 * 3.5);
                                ui.painter().circle_filled(dp, 1.0, dot_col);
                            }
                        }
                        if fps_resp.drag_started() {
                            android_bridge::haptic(HapticKind::Tick);
                        }
                        if fps_resp.dragged() {
                            dragged_delta = Some(fps_resp.drag_delta());
                        }
                        if fps_resp.drag_stopped() {
                            drag_finished = true;
                        }
                    });
                });
            });
        self.mobile_ui.play_pill_size = area_resp.response.rect.size();
        if let Some(delta) = dragged_delta {
            let next = pill_pos + delta;
            let clamped = Pos2::new(
                next.x.clamp(min_x, max_x),
                next.y.clamp(min_y, max_y),
            );
            self.mobile_ui.play_pill_pos = Some(clamped);
            self.mobile_ui.layout.play_pill_pos = Some([clamped.x, clamped.y]);
            ctx.request_repaint();
        }
        if drag_finished {
            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
        }
        self.apply_live_play_pill_actions(live_actions);
    }

    pub(crate) fn mobile_open_controller_drawer(&mut self) {
        let prev = self.mobile_ui.open_drawer;
        self.mobile_ui.open_drawer = Some(MobileDrawer::Controller);
        self.mobile_ui.scripts_fullscreen = false;
        self.mobile_ui.wide_drawer_fullscreen = false;
        self.mobile_ui.anim_split_view = false;
        self.mobile_ui.open_dropdown = None;
        self.mobile_ui.context_popover = None;
        self.mobile_ui.menu_open = false;
        self.mobile_ui.insert_open = false;
        if prev.is_none() {
            self.mobile_ui.anims.drawer = self.mobile_ui.anims.drawer.max(0.08);
            self.mobile_ui.anims.last_drawer = Some(MobileDrawer::Controller);
        }
    }

    /// Layout decision for the floating Mobile Device Simulator bar, shared with
    /// `mobile_device_sim_panel` so the simulated viewport hugs the bar tightly
    /// without wasting a second row when the top HUD row has room.
    fn mobile_device_sim_bar_layout(
        &self,
        screen: Rect,
        insets: [f32; 4],
        portrait: bool,
        playing: bool,
    ) -> (bool, f32, f32, f32, f32) {
        use crate::device_sim::toolbar::{right_buttons, BarButton};

        let left_safe = screen.min.x + insets[0].max(6.0);
        let right_safe = screen.max.x - insets[2].max(6.0);
        if playing {
            let right_bound = if portrait {
                right_safe
            } else {
                (screen.max.x - insets[2].max(16.0) - 216.0).max(left_safe + 200.0)
            };
            let top_y = screen.min.y + insets[1] + if portrait { 52.0 } else { 10.0 };
            return (false, left_safe, right_bound, top_y, top_y);
        }

        let top_band_limit = screen.min.y + insets[1] + 150.0;
        let row1_limit = screen.min.y + insets[1] + 44.0;
        let mut hud_bottom = 0.0f32;
        let mut left_max_x = 0.0f32;
        let mut right_min_x = f32::MAX;
        let mut row1_cy: Option<f32> = None;
        for id in ["play_pill", "top_left", "top_right", "tools"] {
            if let Some(r) = self.mobile_ui.widget_rects.get(id) {
                if r.is_positive() && r.min.y < top_band_limit && r.max.y < top_band_limit {
                    hud_bottom = hud_bottom.max(r.max.y);
                    if !portrait && r.min.y < row1_limit {
                        if matches!(id, "top_left" | "tools") {
                            left_max_x = left_max_x.max(r.max.x);
                        } else {
                            right_min_x = right_min_x.min(r.min.x);
                        }
                        if row1_cy.is_none() {
                            row1_cy = Some(r.center().y);
                        }
                    }
                }
            }
        }
        let row1_cy = row1_cy.unwrap_or(screen.min.y + insets[1].max(4.0) + 24.0);
        let hud_bottom = if hud_bottom > screen.min.y {
            hud_bottom
        } else {
            screen.min.y + insets[1].max(4.0) + if portrait { 94.0 } else { 52.0 }
        };

        // In Landscape Edit mode, dock the compact bar inline into the gap
        // between Tools and Play whenever it fits comfortably (eliminates the
        // second toolbar row and gives the simulated viewport +46pt height).
        if !portrait && left_max_x > 0.0 && right_min_x < f32::MAX {
            let gap = (right_min_x - left_max_x - 8.0).max(0.0);
            // Inline mode omits Scaling (available inside the Device Picker popup)
            // when the device also has Rotate/Back, keeping the bar <= 152px wide
            // so it fits cleanly between Tools and Play on landscape phones.
            let inline_btns = right_buttons(self.device_sim.current())
                .into_iter()
                .filter(|b| {
                    !matches!(
                        b,
                        BarButton::Touch | BarButton::Lan | BarButton::Quality | BarButton::Auto | BarButton::Scaling
                    )
                })
                .count()
                + 1; // +1 for Close (x)
            let min_inline_w = 8.0
                + 18.0
                + 42.0
                + 5.0
                + (inline_btns as f32) * 22.0
                + (inline_btns.saturating_sub(1) as f32) * 2.0;
            if gap >= min_inline_w {
                return (true, left_max_x + 4.0, right_min_x - 4.0, row1_cy, hud_bottom);
            }
        }

        // Row 2 fallback (Portrait or narrow Landscape): center cleanly over the
        // unobstructed viewport width, clear of the Panels Dock and right drawers.
        let right_bound = if portrait {
            right_safe
        } else {
            let wide_bottom = self
                .mobile_ui
                .open_drawer
                .is_some_and(MobileDrawer::is_wide_bottom_in_landscape);
            let mut r = right_safe;
            if let Some(dock) = self
                .mobile_ui
                .widget_rects
                .get("drawers")
                .filter(|d| d.is_positive() && d.height() > d.width())
            {
                r = r.min(dock.min.x - 6.0);
            } else {
                r = r.min(right_safe - 60.0);
            }
            if self.mobile_ui.open_drawer.is_some() && !wide_bottom {
                if let Some(sheet) = self
                    .mobile_ui
                    .widget_rects
                    .get("mobile_drawer_sheet")
                    .filter(|s| s.is_positive())
                {
                    r = r.min(sheet.min.x - 6.0);
                }
            }
            r.max(left_safe + 200.0)
        };
        (false, left_safe, right_bound, hud_bottom + 8.0, hud_bottom)
    }

    /// Computes the unobstructed area for the Device Simulator frame inside the
    /// full-bleed Mobile UI viewport, clear of safe insets, floating HUD bars,
    /// the Mobile Device Simulator bar, and any open drawer/play sheet.
    pub(crate) fn mobile_device_sim_panel(&self, full: Rect, ctx: &egui::Context, playing: bool) -> Rect {
        let insets = android_bridge::safe_insets_for(ctx);
        let portrait = full.height() > full.width();
        let left = full.min.x + insets[0].max(4.0);
        let mut right = full.max.x - insets[2].max(4.0);
        let (inline_top, _, _, bar_y, top_hud_bottom) =
            self.mobile_device_sim_bar_layout(full, insets, portrait, playing);
        let bar_h = self
            .mobile_ui
            .widget_rects
            .get("mobile_device_sim_bar")
            .filter(|r| r.is_positive())
            .map_or(36.0, |r| r.height());
        let top;
        let mut bottom = if portrait {
            full.max.y - insets[3].max(6.0)
        } else {
            // In landscape, use full vertical height down to 4px margin (matching
            // `play_safe_insets_dp` which sets bottom = 0 in landscape).
            full.max.y - 4.0
        };
        if playing {
            top = bar_y + bar_h + 4.0;
            if self.device_sim.controller {
                if portrait {
                    let sheet_h = (full.height() * 0.40).clamp(160.0, 340.0);
                    bottom = (bottom - sheet_h - 4.0).max(top + 120.0);
                } else {
                    let sheet_w = (full.width() * 0.42).clamp(260.0, 400.0);
                    right = (right - sheet_w - 6.0).max(left + 160.0);
                }
            }
        } else if self.mobile_ui.hud_hidden {
            top = full.min.y + insets[1].max(4.0);
        } else if portrait {
            top = bar_y + bar_h + 4.0;
            if let Some(sheet) = self
                .mobile_ui
                .widget_rects
                .get("mobile_drawer_sheet")
                .filter(|_| self.mobile_ui.open_drawer.is_some())
            {
                bottom = (sheet.min.y - 4.0).max(top + 120.0);
            } else if let Some(dock) = self
                .mobile_ui
                .widget_rects
                .get("drawers")
                .filter(|d| d.is_positive() && d.width() > d.height())
            {
                bottom = (dock.min.y - 4.0).max(top + 120.0);
            } else {
                bottom = (bottom - 52.0).max(top + 120.0);
            }
        } else {
            top = if inline_top {
                top_hud_bottom + 4.0
            } else {
                bar_y + bar_h + 4.0
            };
            let wide_bottom = self
                .mobile_ui
                .open_drawer
                .is_some_and(MobileDrawer::is_wide_bottom_in_landscape);
            if let Some(dock) = self
                .mobile_ui
                .widget_rects
                .get("drawers")
                .filter(|d| d.is_positive() && d.height() > d.width())
            {
                right = right.min(dock.min.x - 4.0);
            } else {
                right = (right - 56.0).max(left + 160.0);
            }
            if self.mobile_ui.open_drawer.is_some() {
                if wide_bottom {
                    if let Some(sheet) = self
                        .mobile_ui
                        .widget_rects
                        .get("mobile_drawer_sheet")
                        .filter(|s| s.is_positive())
                    {
                        bottom = (sheet.min.y - 4.0).max(top + 120.0);
                    }
                } else if let Some(sheet) = self
                    .mobile_ui
                    .widget_rects
                    .get("mobile_drawer_sheet")
                    .filter(|s| s.is_positive())
                {
                    right = right.min(sheet.min.x - 4.0);
                } else {
                    let slide = self.mobile_ui.drawer_slide();
                    let drawer_w = self.mobile_ui.landscape_drawer_width(full.width()) * slide;
                    right = (full.max.x - insets[2].max(4.0) - drawer_w - 60.0).max(left + 160.0);
                }
            }
        }
        let mut rect = Rect::from_min_max(
            Pos2::new(left, top),
            Pos2::new(right.max(left + 80.0), bottom.max(top + 80.0)),
        );
        // `DeviceView::layout` reserves 17pt on every edge around framed devices
        // for desktop letterbox breathing room. On mobile we already keep clean
        // bounds from the HUD, so reclaim 11pt per side in FitToWindow mode
        // (leaving a crisp ~6pt visual gap around the phone bezel).
        if self.device_sim.scaling == rustudio_player::device_view::Scaling::FitToWindow
            && self.device_sim.current().is_some_and(|d| d.frame.is_some())
        {
            rect = rect.expand(11.0);
        }
        rect
    }

    /// Touch-first floating glass Device Simulator bar for Mobile UI (Edit & Play).
    fn mobile_device_sim_bar(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        insets: [f32; 4],
        portrait: bool,
        playing: bool,
    ) -> Vec<String> {
        use crate::device_sim::toolbar::{form_icon, form_key, left_slots, right_buttons, BarButton, LeftSlot};
        use crate::device_sim::Popup;
        use rustudio_core::devices::FormButton;

        let mut out = Vec::new();
        let (inline_top, left_bound, right_bound, bar_y, _) =
            self.mobile_device_sim_bar_layout(screen, insets, portrait, playing);
        let avail_w = (right_bound - left_bound).max(120.0);
        let device = self.device_sim.current().cloned();
        let wide = !inline_top && avail_w >= 460.0;
        let show_forms = !inline_top && (wide || device.is_none());
        let btn_h = if inline_top { 24.0 } else { 28.0 };
        let btn_w = if inline_top { 22.0 } else { 28.0 };
        let show_pill_icon = !inline_top || avail_w >= 176.0;
        let touch = ctx.input(|i| i.has_touch_screen());
        let sim_form = self.device_sim.form();
        let sim_popup = self.device_sim.popup;
        let sim_controller = self.device_sim.controller;

        let mut area = egui::Area::new(egui::Id::new("mobile_device_sim_bar"))
            .order(egui::Order::Middle)
            .sense(Sense::click_and_drag());
        if inline_top {
            let center_x = (left_bound + right_bound) * 0.5;
            area = area.pivot(Align2::CENTER_CENTER).fixed_pos(Pos2::new(center_x, bar_y));
        } else if playing && !portrait {
            area = area.fixed_pos(Pos2::new(left_bound, bar_y));
        } else {
            let center_x = (left_bound + right_bound) * 0.5;
            area = area.pivot(Align2::CENTER_TOP).fixed_pos(Pos2::new(center_x, bar_y));
        }

        let pill_pad = if inline_top { 5.0 } else { 8.0 };
        let pill_gap = if inline_top { 3.0 } else { 5.0 };
        let pill_icon = if inline_top { 12.0 } else { 14.0 };
        let pill_font_sz = if inline_top { 11.5 } else { 12.5 };
        let dev_pill = |ui: &mut egui::Ui,
                        id: &str,
                        icon: &str,
                        text: &str,
                        open: bool,
                        dim: bool,
                        max_text_w: f32|
         -> egui::Response {
            let font = FontId::proportional(pill_font_sz);
            let mut job = egui::text::LayoutJob::single_section(
                text.to_string(),
                egui::TextFormat::simple(font, Color32::WHITE),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(max_text_w.max(36.0));
            let galley = ui.painter().layout_job(job);
            let icon_part = if show_pill_icon { pill_icon + pill_gap } else { 0.0 };
            let w = pill_pad + icon_part + galley.size().x + pill_gap + 9.0 + pill_pad;
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, btn_h), Sense::click());
            let (bg, fg) = if open {
                (theme::accent(), theme::text_on(theme::accent()))
            } else if resp.hovered() {
                (glass_ink(34), theme::text())
            } else {
                (glass_ink(22), if dim { theme::text_dim() } else { theme::text() })
            };
            ui.painter().rect_filled(r, CornerRadius::same(12), bg);
            let mut x = r.min.x + pill_pad;
            if show_pill_icon {
                rustudio_engine::ti::paint(
                    ui.painter(),
                    Rect::from_center_size(Pos2::new(x + pill_icon * 0.5, r.center().y), Vec2::splat(pill_icon)),
                    icon,
                    fg,
                );
                x += pill_icon + pill_gap;
            }
            let mut fg_job = egui::text::LayoutJob::single_section(
                text.to_string(),
                egui::TextFormat::simple(FontId::proportional(pill_font_sz), fg),
            );
            fg_job.wrap = egui::text::TextWrapping::truncate_at_width(max_text_w.max(36.0));
            let fg_galley = ui.painter().layout_job(fg_job);
            ui.painter().galley(
                Pos2::new(x, r.center().y - fg_galley.size().y * 0.5),
                fg_galley,
                fg,
            );
            rustudio_engine::ti::paint(
                ui.painter(),
                Rect::from_center_size(Pos2::new(r.max.x - pill_pad - 4.5, r.center().y), Vec2::splat(9.0)),
                "chevron-down",
                fg,
            );
            let _ = id;
            resp
        };

        let icon_glyph = if inline_top { 13.0 } else { 15.0 };
        let bar_icon = |ui: &mut egui::Ui,
                        icon: &str,
                        enabled: bool,
                        on: bool,
                        tip: &str|
         -> egui::Response {
            let (r, resp) = ui.allocate_exact_size(
                Vec2::new(btn_w, btn_h),
                if enabled { Sense::click() } else { Sense::hover() },
            );
            let fill = if on {
                theme::accent()
            } else if enabled && resp.hovered() {
                glass_ink(32)
            } else {
                glass_ink(16)
            };
            ui.painter().rect_filled(r, CornerRadius::same(if inline_top { 8 } else { 10 }), fill);
            let col = if !enabled {
                theme::text().gamma_multiply(0.35)
            } else if on {
                theme::text_on(fill)
            } else {
                theme::text()
            };
            rustudio_engine::ti::paint(
                ui.painter(),
                Rect::from_center_size(r.center(), Vec2::splat(icon_glyph)),
                icon,
                col,
            );
            if touch { resp } else { resp.on_hover_text(tip) }
        };

        let frame_margin = if inline_top { Margin::symmetric(4, 4) } else { Margin::symmetric(6, 4) };
        let item_gap = if inline_top { 2.0 } else { 4.0 };
        let hide_inline_scaling = inline_top && avail_w < 196.0;
        let kept_right: Vec<BarButton> = right_buttons(device.as_ref())
            .into_iter()
            .filter(|b| {
                !matches!(b, BarButton::Touch | BarButton::Lan | BarButton::Quality | BarButton::Auto)
                    && !(hide_inline_scaling && *b == BarButton::Scaling)
            })
            .collect();
        let right_btn_total = kept_right.len() + if playing { 0 } else { 1 };
        let ui_rects = &mut self.ui_rects;
        let bar_resp = area.show(ctx, |ui| {
            glass_frame(frame_margin, if inline_top { 14 } else { 16 }, 0.90).show(ui, |ui| {
                ui.set_max_width((avail_w - f32::from(frame_margin.left + frame_margin.right)).max(116.0));
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(item_gap, 0.0);
                    let dev_name = device.as_ref().map_or("Current device", |d| d.name.as_str());
                    let buttons_w = (right_btn_total as f32) * btn_w
                        + (right_btn_total.saturating_sub(1) as f32) * item_gap
                        + if show_forms { 3.0 * (btn_w + item_gap) } else { 0.0 };
                    let pill_chrome = pill_pad * 2.0
                        + if show_pill_icon { pill_icon + pill_gap } else { 0.0 }
                        + pill_gap
                        + 9.0;
                    let overhead = f32::from(frame_margin.left + frame_margin.right)
                        + pill_chrome
                        + (item_gap * 2.0 + 3.0)
                        + buttons_w;
                    let max_pill_text = if wide {
                        160.0
                    } else {
                        (avail_w - overhead).clamp(38.0, 148.0)
                    };

                    if show_forms {
                        for slot in left_slots(sim_form) {
                            match slot {
                                LeftSlot::Pill => {
                                    let resp = dev_pill(
                                        ui,
                                        "pill",
                                        form_icon(sim_form),
                                        dev_name,
                                        sim_popup == Some(Popup::Devices),
                                        false,
                                        max_pill_text,
                                    );
                                    ui_rects.insert("devsim.pill", resp.rect);
                                    if resp.clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        out.push("device_popup:devices".into());
                                    }
                                }
                                LeftSlot::Form(b) => {
                                    let (key, tip) = match b {
                                        FormButton::Mobile => ("devsim.form.mobile", "Switch to Phone"),
                                        FormButton::Desktop => ("devsim.form.desktop", "Switch to Desktop"),
                                        FormButton::Console => ("devsim.form.console", "Switch to Console"),
                                        FormButton::Headset => ("devsim.form.headset", "Switch to Headset"),
                                    };
                                    let resp = bar_icon(ui, form_icon(b), true, false, tip);
                                    ui_rects.insert(key, resp.rect);
                                    if resp.clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        out.push(format!("device_form:{}", form_key(b)));
                                    }
                                }
                            }
                        }
                    } else {
                        let resp = dev_pill(
                            ui,
                            "pill",
                            form_icon(sim_form),
                            dev_name,
                            sim_popup == Some(Popup::Devices),
                            false,
                            max_pill_text,
                        );
                        ui_rects.insert("devsim.pill", resp.rect);
                        if resp.clicked() {
                            android_bridge::haptic(HapticKind::Tick);
                            out.push("device_popup:devices".into());
                        }
                    }

                    // Thin vertical divider between device selector and action controls.
                    let (sr, _) = ui.allocate_exact_size(Vec2::new(3.0, btn_h - 8.0), Sense::hover());
                    ui.painter().vline(sr.center().x, sr.y_range(), Stroke::new(1.0, glass_ink(26)));

                    for b in &kept_right {
                        let (key, icon, tip, enabled, on, action) = match b {
                            BarButton::Rotate => ("devsim.rotate", "rotate-dot", "Rotate", true, false, "device_rotate"),
                            BarButton::Back => ("devsim.back", "circle-chevron-left", "Mock Android back", playing, false, "device_back"),
                            BarButton::Controller => ("devsim.controller", "rs-virtual-controller", "Controller Emulator", true, sim_controller, "device_controller"),
                            _ => ("devsim.scaling", "adjustments-horizontal", "Display scaling", true, sim_popup == Some(Popup::Scaling), "device_popup:scaling"),
                        };
                        let resp = bar_icon(ui, icon, enabled, on, tip);
                        ui_rects.insert(key, resp.rect);
                        if enabled && resp.clicked() {
                            android_bridge::haptic(HapticKind::Tick);
                            out.push(action.into());
                        }
                    }

                    if !playing {
                        let resp = bar_icon(ui, "x", true, false, "Close Device Simulator");
                        if resp.clicked() {
                            android_bridge::haptic(HapticKind::Tick);
                            out.push("device_simulator".into());
                        }
                    }
                });
            });
        });
        if bar_resp.response.rect.is_positive() {
            self.mobile_ui
                .widget_rects
                .insert("mobile_device_sim_bar".into(), bar_resp.response.rect);
        }
        out
    }

    /// Floating Controller Emulator sheet shown during Mobile Playtest when
    /// `self.device_sim.controller` is enabled.
    fn mobile_play_controller_sheet(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        insets: [f32; 4],
        portrait: bool,
    ) {
        let top_clear = screen.min.y + insets[1] + if portrait { 94.0 } else { 52.0 };
        let bottom_edge = (screen.max.y - insets[3].max(8.0)).max(top_clear + 140.0);
        let sheet_rect = if portrait {
            let h = (screen.height() * 0.38).clamp(180.0, 320.0);
            let top = (bottom_edge - h).max(top_clear);
            Rect::from_min_max(
                Pos2::new(screen.min.x + insets[0].max(6.0), top),
                Pos2::new(screen.max.x - insets[2].max(6.0), bottom_edge),
            )
        } else {
            let w = (screen.width() * 0.42).clamp(260.0, 400.0);
            let right = screen.max.x - insets[2].max(8.0);
            let left = (right - w).max(screen.min.x + insets[0].max(8.0));
            Rect::from_min_max(Pos2::new(left, top_clear), Pos2::new(right, bottom_edge))
        };
        let mut close = false;
        egui::Area::new(egui::Id::new("mobile_play_controller_sheet"))
            .order(egui::Order::Foreground)
            .fixed_pos(sheet_rect.min)
            .constrain(false)
            .interactable(true)
            .sense(Sense::click_and_drag())
            .show(ctx, |ui| {
                glass_frame(Margin::same(10), 16, 0.94).show(ui, |ui| {
                    let inner_w = (sheet_rect.width() - 20.0).max(160.0);
                    let inner_h = (sheet_rect.height() - 20.0).max(120.0);
                    ui.set_min_size(Vec2::new(inner_w, inner_h));
                    ui.set_max_size(Vec2::new(inner_w, inner_h));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            rustudio_engine::ti::paint(ui.painter(), ir, "rs-virtual-controller", theme::accent());
                            ui.label(
                                RichText::new("Controller Emulator")
                                    .size(14.0)
                                    .strong()
                                    .color(theme::text()),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_pill(ui, "x", 26.0, false, theme::text(), "Close Controller Emulator").clicked() {
                                    close = true;
                                }
                            });
                        });
                        ui.separator();
                        let body_rect = ui.available_rect_before_wrap();
                        ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                            ui.set_clip_rect(body_rect);
                            self.controller_emulator_ui(ui);
                        });
                    });
                });
            });
        if close {
            android_bridge::haptic(HapticKind::Tick);
            self.device_sim.controller = false;
        }
    }

    fn execute_mobile_action(&mut self, ctx: &egui::Context, action: MobileAction) {
        match action {
            MobileAction::Menu => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.menu_open = !self.mobile_ui.menu_open;
                self.mobile_ui.insert_open = false;
                self.mobile_ui.open_dropdown = None;
            }
            MobileAction::Undo => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "undo");
            }
            MobileAction::Redo => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "redo");
            }
            MobileAction::Insert => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.insert_open = !self.mobile_ui.insert_open;
                self.mobile_ui.menu_open = false;
                self.mobile_ui.open_dropdown = None;
            }
            MobileAction::Account => {
                android_bridge::haptic(HapticKind::Tick);
                self.game.account.open = !self.game.account.open;
                self.game.account.adding = false;
            }
            MobileAction::ToolSelect => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.box_select_mode = false;
                self.ui_action(ctx, "tool_select");
            }
            MobileAction::ToolMove => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.box_select_mode = false;
                if matches!(self.mobile_ui.open_drawer, Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)) {
                    self.set_anim_dragger_tool(crate::anim_editor::state::ToolMode::Move);
                } else {
                    self.ui_action(ctx, "tool_move");
                }
            }
            MobileAction::ToolScale => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.box_select_mode = false;
                self.ui_action(ctx, "tool_scale");
            }
            MobileAction::ToolRotate => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.box_select_mode = false;
                if matches!(self.mobile_ui.open_drawer, Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)) {
                    self.set_anim_dragger_tool(crate::anim_editor::state::ToolMode::Rotate);
                } else {
                    self.ui_action(ctx, "tool_rotate");
                }
            }
            MobileAction::ToolTransform => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.box_select_mode = false;
                self.ui_action(ctx, "transform");
            }
            MobileAction::BoxSelect => {
                android_bridge::haptic(HapticKind::Click);
                self.mobile_ui.box_select_mode = !self.mobile_ui.box_select_mode;
                if !self.mobile_ui.box_select_mode {
                    self.mobile_ui.multi_select_add = false;
                }
            }
            MobileAction::MultiSelectAdd => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.multi_select_add = !self.mobile_ui.multi_select_add;
                self.show_mobile_toast(
                    "layers-union",
                    if self.mobile_ui.multi_select_add { "Multi-Select On" } else { "Multi-Select Off" },
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::GridSnap => {
                android_bridge::haptic(HapticKind::Tick);
                self.part_snap = !self.part_snap;
                self.ui.layout_dirty = true;
                self.show_mobile_toast(
                    "magnet",
                    if self.part_snap { "Snap to Parts On" } else { "Snap to Parts Off" },
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::CycleSnapStep => {
                android_bridge::haptic(HapticKind::Tick);
                let idx = SNAP_STEPS
                    .iter()
                    .position(|&s| (s - self.game.move_inc).abs() < 0.05)
                    .map_or(0, |i| (i + 1) % SNAP_STEPS.len());
                self.game.move_inc = SNAP_STEPS[idx];
                self.game.snap_move = true;
                self.ui.layout_dirty = true;
                self.show_mobile_toast(
                    "ruler-2",
                    format!("Snap: {} stud{}", self.game.move_inc, if (self.game.move_inc - 1.0).abs() < 0.01 { "" } else { "s" }),
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::MoveIncrement
            | MobileAction::RotateIncrement
            | MobileAction::PartMaterial
            | MobileAction::InsertPart => {
                android_bridge::haptic(HapticKind::Tick);
                let kind = match action {
                    MobileAction::MoveIncrement => ToolSettingsPopover::MoveInc,
                    MobileAction::RotateIncrement => ToolSettingsPopover::RotInc,
                    MobileAction::PartMaterial => ToolSettingsPopover::Material,
                    _ => ToolSettingsPopover::InsertPart,
                };
                self.props.ribbon_brick = None;
                if self.mobile_ui.tool_settings_popover.is_some_and(|(k, _)| k == kind) {
                    self.mobile_ui.tool_settings_popover = None;
                } else if kind == ToolSettingsPopover::Material && !self.has_selected_parts() {
                    self.show_mobile_toast("texture", "Select a part first", ActionToastTone::Warning);
                } else {
                    let screen = ctx.content_rect();
                    let anchor = ctx
                        .pointer_interact_pos()
                        .map(|p| Pos2::new((p.x - 40.0).max(screen.min.x + 8.0), p.y + 18.0))
                        .unwrap_or_else(|| Pos2::new(screen.center().x - 100.0, screen.min.y + 64.0));
                    self.mobile_ui.tool_settings_popover = Some((kind, anchor));
                    self.mobile_ui.menu_open = false;
                    self.mobile_ui.insert_open = false;
                    self.mobile_ui.open_dropdown = None;
                }
            }
            MobileAction::PartColor => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.tool_settings_popover = None;
                if !self.has_selected_parts() {
                    self.show_mobile_toast("palette", "Select a part first", ActionToastTone::Warning);
                } else if self.props.ribbon_brick.is_some() {
                    self.props.ribbon_brick = None;
                } else {
                    let screen = ctx.content_rect();
                    let anchor = ctx
                        .pointer_interact_pos()
                        .map(|p| Pos2::new((p.x - 40.0).max(screen.min.x + 8.0), p.y + 18.0))
                        .unwrap_or_else(|| Pos2::new(screen.center().x - 100.0, screen.min.y + 64.0));
                    self.props.ribbon_brick = Some(crate::color_editors::BrickPopup {
                        prop: "BrickColor".into(),
                        origin: anchor,
                        opened_frame: self.game.frame_no,
                        hovered: None,
                    });
                }
            }
            MobileAction::Collisions => {
                android_bridge::haptic(HapticKind::Tick);
                self.collisions = !self.collisions;
                self.show_mobile_toast(
                    "shield",
                    if self.collisions { "Collisions On" } else { "Collisions Off" },
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::JoinSurfaces => {
                android_bridge::haptic(HapticKind::Tick);
                self.join_surfaces = !self.join_surfaces;
                self.show_mobile_toast(
                    "link",
                    if self.join_surfaces { "Join Surfaces On" } else { "Join Surfaces Off" },
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::Copy => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "copy");
                self.show_mobile_toast("copy", "Copied", ActionToastTone::Neutral);
            }
            MobileAction::Paste => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "paste");
                self.show_mobile_toast("clipboard", "Pasted", ActionToastTone::Neutral);
            }
            MobileAction::PasteInto => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "paste_into");
                self.show_mobile_toast("clipboard-plus", "Pasted Into", ActionToastTone::Neutral);
            }
            MobileAction::AvatarSettings => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "avatar_settings");
            }
            MobileAction::LocalSpace => {
                android_bridge::haptic(HapticKind::Tick);
                if matches!(self.mobile_ui.open_drawer, Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)) {
                    self.toggle_anim_world_space();
                } else {
                    self.game.local_space = !self.game.local_space;
                    self.ui.layout_dirty = true;
                    self.show_mobile_toast(
                        if self.game.local_space { "cube" } else { "world" },
                        if self.game.local_space { "Local Space" } else { "World Space" },
                        ActionToastTone::Neutral,
                    );
                }
            }
            MobileAction::Focus => {
                android_bridge::haptic(HapticKind::Click);
                if self.mobile_ui.open_drawer == Some(MobileDrawer::Anim) {
                    self.focus_anim_target();
                } else {
                    self.focus_selection();
                    if self.selection_bounds().is_some() {
                        self.game.cam.mode = rustudio_render::camera::CameraMode::Orbit;
                    }
                }
            }
            MobileAction::ToggleFlyPad => {
                android_bridge::haptic(HapticKind::Tick);
                self.mobile_ui.show_fly_pad = !self.mobile_ui.show_fly_pad;
                self.ui.layout_dirty = true;
            }
            MobileAction::Duplicate => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "duplicate");
            }
            MobileAction::Delete => {
                android_bridge::haptic(HapticKind::Heavy);
                self.ui_action(ctx, "delete");
            }
            MobileAction::Anchor => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "anchor");
                let anchored = self.action_state("anchor").1 == Some(true);
                self.show_mobile_toast(
                    "anchor",
                    if anchored { "Anchored" } else { "Unanchored" },
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::Lock => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "lock");
                let locked = self.action_state("lock").1 == Some(true);
                self.show_mobile_toast(
                    "lock",
                    if locked { "Locked" } else { "Unlocked" },
                    ActionToastTone::Neutral,
                );
            }
            MobileAction::Group => {
                android_bridge::haptic(HapticKind::Click);
                if self.selection_should_ungroup() {
                    self.ui_action(ctx, "ungroup");
                } else {
                    self.ui_action(ctx, "group");
                }
            }
            MobileAction::Ungroup => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "ungroup");
            }
            MobileAction::Union => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "union");
            }
            MobileAction::Intersect => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "intersect");
            }
            MobileAction::Negate => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "negate");
            }
            MobileAction::Separate => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "separate");
            }
            MobileAction::DrawerExplorer
            | MobileAction::DrawerProps
            | MobileAction::DrawerOutput
            | MobileAction::DrawerToolbox
            | MobileAction::DrawerTerrain
            | MobileAction::DrawerScripts
            | MobileAction::DrawerAnim
            | MobileAction::DrawerBeeAnimate
            | MobileAction::DrawerPlugins
            | MobileAction::DrawerAssets
            | MobileAction::DrawerAssistant
            | MobileAction::DrawerRigs
            | MobileAction::DrawerProfiler
            | MobileAction::DrawerController => {
                if let Some(d) = MobileDrawer::from_action(action) {
                    android_bridge::haptic(HapticKind::Tick);
                    let prev = self.mobile_ui.open_drawer;
                    let next = if prev == Some(d) { None } else { Some(d) };
                    self.mobile_ui.open_drawer = next;
                    if next == Some(MobileDrawer::Controller) {
                        self.device_sim.controller = true;
                    } else if prev == Some(MobileDrawer::Controller) {
                        self.device_sim.controller = false;
                    }
                    if next != Some(MobileDrawer::Scripts) {
                        self.mobile_ui.scripts_fullscreen = false;
                    }
                    if !next.is_some_and(MobileDrawer::is_wide_bottom_in_landscape) {
                        self.mobile_ui.wide_drawer_fullscreen = false;
                    }
                    if next != Some(MobileDrawer::Anim) {
                        self.mobile_ui.anim_split_view = false;
                    }
                    if next == Some(MobileDrawer::Rigs) {
                        self.chars.open = false;
                    }
                    let want_anim = next == Some(MobileDrawer::Anim);
                    self.plugins
                        .native_mut()
                        .set_widget_open(crate::anim_editor::host::PLUGIN_ID, want_anim);
                    self.plugins
                        .native_mut()
                        .note_widget_open(crate::anim_editor::host::PLUGIN_ID, want_anim);
                    let want_bee = next == Some(MobileDrawer::BeeAnimate);
                    self.plugins
                        .native_mut()
                        .set_widget_open(crate::bee_animate::host::PLUGIN_ID, want_bee);
                    self.plugins
                        .native_mut()
                        .note_widget_open(crate::bee_animate::host::PLUGIN_ID, want_bee);
                    self.mobile_ui.open_dropdown = None;
                    self.mobile_ui.context_popover = None;
                    self.mobile_ui.menu_open = false;
                    self.mobile_ui.insert_open = false;
                    ctx.memory_mut(|m| {
                        if let Some(focused_id) = m.focused() {
                            m.surrender_focus(focused_id);
                        }
                    });
                    android_bridge::hide_keyboard_now();
                    if prev.is_none() && next.is_some() {
                        // Seed slide immediately so the drawer appears on the tap frame.
                        self.mobile_ui.anims.drawer = self.mobile_ui.anims.drawer.max(0.08);
                        self.mobile_ui.anims.last_drawer = next;
                    }
                    if mobile_debug_enabled() {
                        log::info!(
                            "mob_dbg: drawer_switch {:?} -> {:?} anim={:.2} work_ms={:.1} fps={:.0}",
                            prev,
                            next,
                            self.mobile_ui.anims.drawer,
                            self.last_work_ms,
                            self.fps,
                        );
                    }
                }
            }
            MobileAction::DeviceSimulator => {
                android_bridge::haptic(HapticKind::Tick);
                self.run_action("device_simulator");
            }
            MobileAction::ManagePlugins => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "manage_plugins");
            }
            MobileAction::ToggleGrid => {
                android_bridge::haptic(HapticKind::Tick);
                self.show_grid = !self.show_grid;
                self.ui.layout_dirty = true;
            }
            MobileAction::CustomizeUi => {
                android_bridge::haptic(HapticKind::Heavy);
                self.enter_customize_mode();
            }
            MobileAction::Save => {
                android_bridge::haptic(HapticKind::Click);
                self.ui_action(ctx, "save");
            }
            MobileAction::OpenLocal => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "open");
            }
            MobileAction::OpenRoblox => {
                android_bridge::haptic(HapticKind::Tick);
                self.ui_action(ctx, "open_roblox");
            }
            MobileAction::SwitchDesktopUi => {
                android_bridge::haptic(HapticKind::Click);
                ctx.options_mut(|o| {
                    o.input_options.max_click_dist = if cfg!(any(target_os = "ios", target_os = "android")) { 20.0 } else { 6.0 };
                });
                rustudio_core::rustudio_settings::set_mobile_ui(false);
            }
        }
        ctx.request_repaint();
    }

    fn is_mobile_action_active(&self, action: MobileAction) -> bool {
        match action {
            MobileAction::Menu => self.mobile_ui.menu_open,
            MobileAction::Insert => self.mobile_ui.insert_open,
            MobileAction::Account => self.game.account.signed_in(),
            MobileAction::ToolSelect => self.tool == Tool::Select && !self.mobile_ui.box_select_mode,
            MobileAction::ToolMove => {
                if matches!(self.mobile_ui.open_drawer, Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)) {
                    self.anim_dragger_state().0 == crate::anim_editor::state::ToolMode::Move
                } else {
                    self.tool == Tool::Move && !self.mobile_ui.box_select_mode
                }
            }
            MobileAction::ToolScale => self.tool == Tool::Scale && !self.mobile_ui.box_select_mode,
            MobileAction::ToolRotate => {
                if matches!(self.mobile_ui.open_drawer, Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)) {
                    self.anim_dragger_state().0 == crate::anim_editor::state::ToolMode::Rotate
                } else {
                    self.tool == Tool::Rotate && !self.mobile_ui.box_select_mode
                }
            }
            MobileAction::ToolTransform => self.tool == Tool::Transform && !self.mobile_ui.box_select_mode,
            MobileAction::BoxSelect => self.mobile_ui.box_select_mode,
            MobileAction::MultiSelectAdd => self.mobile_ui.multi_select_add,
            MobileAction::GridSnap => self.part_snap,
            MobileAction::MoveIncrement => {
                self.game.snap_move
                    || self.mobile_ui.tool_settings_popover.is_some_and(|(k, _)| k == ToolSettingsPopover::MoveInc)
            }
            MobileAction::RotateIncrement => {
                self.game.snap_rotate
                    || self.mobile_ui.tool_settings_popover.is_some_and(|(k, _)| k == ToolSettingsPopover::RotInc)
            }
            MobileAction::PartColor => self.props.ribbon_brick.is_some(),
            MobileAction::PartMaterial => {
                self.mobile_ui.tool_settings_popover.is_some_and(|(k, _)| k == ToolSettingsPopover::Material)
            }
            MobileAction::Collisions => self.collisions,
            MobileAction::JoinSurfaces => self.join_surfaces,
            MobileAction::InsertPart => {
                self.mobile_ui.tool_settings_popover.is_some_and(|(k, _)| k == ToolSettingsPopover::InsertPart)
            }
            MobileAction::AvatarSettings => self.avatar_settings_open,
            MobileAction::LocalSpace => {
                if matches!(self.mobile_ui.open_drawer, Some(MobileDrawer::Anim | MobileDrawer::BeeAnimate)) {
                    !self.anim_dragger_state().1
                } else {
                    self.game.local_space
                }
            }
            MobileAction::Focus => {
                self.game.cam.mode == rustudio_render::camera::CameraMode::Orbit
            }
            MobileAction::ToggleFlyPad => self.mobile_ui.show_fly_pad,
            MobileAction::Anchor => self.action_state("anchor").1 == Some(true),
            MobileAction::Lock => self.action_state("lock").1 == Some(true),
            MobileAction::ToggleGrid => self.show_grid,
            MobileAction::DeviceSimulator => self.device_sim.shown,
            MobileAction::DrawerController => {
                self.mobile_ui.open_drawer == Some(MobileDrawer::Controller) || self.device_sim.controller
            }
            MobileAction::CustomizeUi => self.mobile_ui.customize_mode,
            MobileAction::ManagePlugins => self.plugin_store.ui.open,
            other => MobileDrawer::from_action(other).is_some_and(|d| self.mobile_ui.open_drawer == Some(d)),
        }
    }

    pub(crate) fn is_mobile_action_enabled(&self, action: MobileAction) -> bool {
        match action {
            MobileAction::Union => self.action_state("union").0,
            MobileAction::Intersect => self.action_state("intersect").0,
            MobileAction::Negate => self.action_state("negate").0,
            MobileAction::Separate => self.action_state("separate").0,
            MobileAction::Group => {
                if self.selection_should_ungroup() {
                    self.action_state("ungroup").0
                } else {
                    self.action_state("group").0
                }
            }
            MobileAction::Ungroup => self.action_state("ungroup").0,
            MobileAction::Undo => self.action_state("undo").0,
            MobileAction::Redo => self.action_state("redo").0,
            MobileAction::Copy => self.action_state("copy").0,
            MobileAction::Paste => self.action_state("paste").0,
            MobileAction::PasteInto => self.action_state("paste_into").0,
            MobileAction::DeviceSimulator
            | MobileAction::CustomizeUi
            | MobileAction::DrawerAnim
            | MobileAction::DrawerBeeAnimate => !self.game.is_playing(),
            _ => true,
        }
    }

    fn mobile_action_tint(action: MobileAction, enabled: bool) -> Color32 {
        let base = match action {
            MobileAction::Delete => theme::error(),
            MobileAction::Negate => Color32::from_rgb(240, 120, 120),
            MobileAction::Union | MobileAction::Intersect | MobileAction::Separate => {
                Color32::from_rgb(183, 135, 242)
            }
            _ => theme::text(),
        };
        if enabled {
            base
        } else {
            base.gamma_multiply(0.35)
        }
    }

    fn mobile_action_disabled_hint(action: MobileAction) -> Option<&'static str> {
        match action {
            MobileAction::Union | MobileAction::Intersect => Some("2+ parts"),
            MobileAction::Negate => Some("Part"),
            MobileAction::Separate => Some("Union"),
            _ => None,
        }
    }

    fn mobile_action_icon(&self, action: MobileAction) -> &'static str {
        match action {
            MobileAction::Group if self.selection_should_ungroup() => "folder-minus",
            MobileAction::LocalSpace => {
                if self.is_mobile_action_active(action) {
                    "cube"
                } else {
                    "world"
                }
            }
            _ => action.icon(),
        }
    }

    fn mobile_action_label(&self, action: MobileAction) -> &'static str {
        match action {
            MobileAction::Group if self.selection_should_ungroup() => "Ungroup",
            MobileAction::LocalSpace => {
                if self.is_mobile_action_active(action) {
                    "Space: Local"
                } else {
                    "Space: World"
                }
            }
            _ => action.label(),
        }
    }

    fn mobile_action_short_label(&self, action: MobileAction) -> &'static str {
        match action {
            MobileAction::Group if self.selection_should_ungroup() => "Ungroup",
            MobileAction::LocalSpace => {
                if self.is_mobile_action_active(action) {
                    "Local"
                } else {
                    "World"
                }
            }
            _ => action.short_label(),
        }
    }

    fn mobile_action_tooltip(&self, action: MobileAction) -> &'static str {
        match action {
            MobileAction::Group => {
                if self.selection_should_ungroup() {
                    "Ungroup Selection"
                } else {
                    "Group Selection"
                }
            }
            MobileAction::LocalSpace => {
                if self.is_mobile_action_active(action) {
                    "Transform Space: Local (tap for World)"
                } else {
                    "Transform Space: World (tap for Local)"
                }
            }
            _ => action.label(),
        }
    }

    fn enter_customize_mode(&mut self) {
        if self.game.is_playing() {
            return;
        }
        self.mobile_ui.customize_mode = true;
        self.mobile_ui.hud_hidden = false;
        self.mobile_ui.menu_open = false;
        self.mobile_ui.insert_open = false;
        self.mobile_ui.open_drawer = None;
        self.mobile_ui.open_dropdown = None;
        self.mobile_ui.context_popover = None;
        self.mobile_ui.box_select_mode = false;
        self.mobile_ui.selected_widget_id = Some("joystick".into());
        self.mobile_ui.layout_undo = Some(self.mobile_ui.layout.clone());
    }

    /// Renders layout-driven HUD widgets. Returns `true` if `WidgetKind::PlayPill`
    /// was actively rendered and interactable on this frame.
    fn render_customizable_hud(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4], portrait: bool) -> bool {
        let customizing = self.mobile_ui.customize_mode;
        let drawer_slide = if !portrait && !customizing {
            self.mobile_ui.drawer_slide()
        } else {
            0.0
        };
        let drawer_w = if drawer_slide > 0.005 {
            (self.mobile_ui.landscape_drawer_width(screen.width()) + 8.0) * drawer_slide
        } else {
            0.0
        };
        let bounds = safe_bounds(screen, insets, drawer_w);
        let hud_hide = if !customizing {
            self.mobile_ui.hud_hide_eased()
        } else {
            0.0
        };
        let hud_hidden = !customizing && self.mobile_ui.hud_hidden;
        if hud_hide >= 0.995 {
            return false;
        }
        let hud_alpha = (1.0 - hud_hide * 0.92).clamp(0.0, 1.0);
        let full_bounds = safe_bounds(screen, insets, 0.0);
        let has_sel = !self.game.doc.selection.is_empty();
        let sel_ease = ease_out_cubic(self.mobile_ui.anims.selection_bar);
        let compact_top = portrait && screen.width() < 370.0;
        let playing = self.game.is_playing();
        let has_play_side_switcher = self
            .game
            .play
            .as_ref()
            .is_some_and(|p| p.mode == rustudio_engine::runtime::RunMode::Play);

        enum ToolSettingsCmd {
            OpenPopover(ToolSettingsPopover, Pos2),
            OpenColor(Pos2),
            ToggleCollisions,
            ToggleJoinSurfaces,
            TogglePartSnap,
        }

        // Clone widget metadata list so we can mutate `self` when an action fires.
        let widgets = self.mobile_ui.layout.widgets.clone();
        let mut pending_action: Option<MobileAction> = None;
        let mut pending_dropdown: Option<(String, Pos2)> = None;
        let mut pending_play = false;
        let mut pending_live_play = LivePlayPillActions::default();
        let mut play_pill_drawn = false;
        let mut pending_play_pill_drag: Option<(String, [f32; 4], [f32; 2], [f32; 2], bool)> = None;
        let mut pending_switch_drawer_page: Option<usize> = None;
        let mut pending_tool_settings_cmd: Option<ToolSettingsCmd> = None;

        for w in &widgets {
            let pl = w.placement(portrait);
            if !pl.visible && !customizing {
                continue;
            }
            let effective_op = if pl.visible { w.opacity } else { 0.30 };

            match &w.kind {
                WidgetKind::Joystick { .. } | WidgetKind::AltitudePad { .. } | WidgetKind::ViewCube { .. } => {
                    // Rendered by draw_edit_fly_pad / draw_viewport_hud.
                }
                WidgetKind::PlayPill => {
                    // During Client Playtest with the full editor HUD revealed,
                    // `mobile_play_top_pill` already renders the draggable Playtest
                    // pill in-place so its eye-off toggle never jumps.
                    if self.mobile_client_playing() {
                        play_pill_drawn = true;
                        continue;
                    }
                    let est = self
                        .mobile_ui
                        .widget_rects
                        .get(&w.id)
                        .map(|r| [r.width(), r.height()])
                        .unwrap_or([
                            (if playing && has_play_side_switcher { 164.0 } else { 118.0 }) * pl.scale,
                            36.0 * pl.scale,
                        ]);
                    let use_full = w.id == "play_pill" && !portrait;
                    let b = if use_full { full_bounds } else { bounds };
                    let [x, y] = resolve_widget_top_left(pl, screen, b, if use_full { 0.0 } else { drawer_w }, est);
                    let slide = hud_hide_offset(pl, Pos2::new(x, y), est, screen, true, hud_hide);
                    let pill_interact = !customizing && !hud_hidden && hud_hide < 0.05;
                    if pill_interact {
                        play_pill_drawn = true;
                    }
                    let resp = egui::Area::new(egui::Id::new(("mob_w", &w.id)))
                        .order(egui::Order::Middle)
                        .fixed_pos(Pos2::new(x + slide.x, y + slide.y))
                        .constrain(false)
                        .interactable(pill_interact)
                        .sense(if pill_interact { Sense::click_and_drag() } else { Sense::hover() })
                        .show(ctx, |ui| {
                            if hud_alpha < 0.999 {
                                ui.multiply_opacity(hud_alpha);
                            }
                            glass_frame(Margin::symmetric(6, 4), 16, effective_op).show(ui, |ui| {
                                let play_w = (if compact_top { 62.0 } else { 70.0 }) * pl.scale;
                                let play_h = (if compact_top { 26.0 } else { 28.0 }) * pl.scale;
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.set_min_height(play_h);
                                    ui.spacing_mut().item_spacing = Vec2::new(if portrait { 5.0 } else { 6.0 }, 0.0);
                                    if playing {
                                        pending_live_play = self.draw_live_play_pill_controls(
                                            ui,
                                            portrait,
                                            pl.scale,
                                            false,
                                            "mobile_hud_play_clients_picker",
                                        );
                                    } else {
                                        let play_btn = egui::Button::new(
                                            RichText::new("▶ Play").size(12.5 * pl.scale.clamp(0.85, 1.25)).color(theme::text_on(theme::accent())).strong(),
                                        )
                                        .fill(theme::accent())
                                        .corner_radius(12.0);
                                        if ui.add_sized([play_w, play_h], play_btn).clicked() {
                                            pending_play = true;
                                        }
                                    }
                                    let show_fps = if playing && has_play_side_switcher {
                                        !portrait || screen.width() >= 400.0
                                    } else {
                                        !portrait || screen.width() >= 340.0
                                    };
                                    if show_fps {
                                        let fps_w = 56.0 * pl.scale.clamp(0.85, 1.25);
                                        let (fr, fps_resp) = ui.allocate_exact_size(
                                            Vec2::new(fps_w, play_h),
                                            if pill_interact { Sense::drag() } else { Sense::hover() },
                                        );
                                        if fps_resp.dragged() {
                                            ui.painter().rect_filled(fr, 10.0, glass_ink(28));
                                        }
                                        let text_center = Pos2::new(fr.center().x - 4.0, fr.center().y);
                                        ui.painter().text(
                                            text_center,
                                            Align2::CENTER_CENTER,
                                            format!("{:.0} fps", self.fps),
                                            FontId::monospace(11.0 * pl.scale.clamp(0.85, 1.2)),
                                            if fps_resp.dragged() { theme::text() } else { theme::text_dim() },
                                        );
                                        let dot_col = theme::text_dim().gamma_multiply(if fps_resp.dragged() { 0.9 } else { 0.45 });
                                        for row in -1i32..=1 {
                                            for col in 0i32..=1 {
                                                let dp = Pos2::new(fr.max.x - 6.0 + col as f32 * 3.0, fr.center().y + row as f32 * 3.5);
                                                ui.painter().circle_filled(dp, 1.0, dot_col);
                                            }
                                        }
                                        if fps_resp.drag_started() {
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        if fps_resp.dragged() || fps_resp.drag_stopped() {
                                            let d = if fps_resp.dragged() { fps_resp.drag_delta() } else { Vec2::ZERO };
                                            let nx = (x + d.x).clamp(b[0], (b[2] - est[0]).max(b[0]));
                                            let ny = (y + d.y).clamp(b[1], (b[3] - est[1]).max(b[1]));
                                            pending_play_pill_drag = Some((
                                                w.id.clone(),
                                                b,
                                                [nx, ny],
                                                est,
                                                fps_resp.drag_stopped(),
                                            ));
                                        }
                                    }
                                });
                            });
                        });
                    self.mobile_ui.widget_rects.insert(w.id.clone(), resp.response.rect.translate(-slide));
                }
                WidgetKind::Bar {
                    horizontal_landscape,
                    horizontal_portrait,
                    show_labels_portrait,
                    only_when_selected,
                    items,
                } => {
                    let sel_anim = if *only_when_selected && !customizing { sel_ease } else { 1.0 };
                    if *only_when_selected && !customizing && sel_anim <= 0.005 {
                        continue;
                    }
                    let horizontal = if portrait { *horizontal_portrait } else { *horizontal_landscape };
                    let use_scrollable_dock = w.id == "drawers" && !items.is_empty();
                    let use_scrollable_tools = w.id == "tools";
                    let use_labels = !use_scrollable_dock && portrait && *show_labels_portrait && horizontal;
                    let use_icon_labels = !use_scrollable_dock
                        && !use_labels
                        && self.mobile_ui.layout.show_tool_labels
                        && (w.id == "tools" || w.id == "drawers" || *only_when_selected)
                        && (!portrait || screen.width() >= 340.0)
                        && (portrait || screen.width() >= 730.0 || !horizontal);
                    let base_btn = if *only_when_selected {
                        28.0
                    } else if compact_top {
                        27.0
                    } else if portrait || screen.height() < 430.0 {
                        30.0
                    } else {
                        32.0
                    };
                    let btn_sz = (base_btn * pl.scale).clamp(22.0, 52.0);
                    let dock_show_labels = horizontal || self.mobile_ui.layout.show_tool_labels;
                    let dock_tab_w = if horizontal {
                        (46.0 * pl.scale).clamp(42.0, 56.0)
                    } else if dock_show_labels {
                        (40.0 * pl.scale).clamp(36.0, 48.0)
                    } else {
                        btn_sz
                    };
                    let dock_tab_h = if horizontal {
                        (31.0 * pl.scale).clamp(28.0, 38.0)
                    } else if dock_show_labels {
                        (30.0 * pl.scale).clamp(27.0, 38.0)
                    } else {
                        btn_sz
                    };
                    let dock_gap = 2.0;
                    let dock_content_w = items.len().max(1) as f32 * dock_tab_w
                        + items.len().saturating_sub(1) as f32 * dock_gap;
                    let dock_max_inner_w = (screen.width() - insets[0] - insets[2] - 24.0).clamp(220.0, 660.0);
                    let dock_inner_w = dock_content_w.min(dock_max_inner_w);
                    let dock_content_h = items.len().max(1) as f32 * dock_tab_h
                        + items.len().saturating_sub(1) as f32 * dock_gap;
                    let dock_eye_top = screen.max.y - insets[3].max(10.0) - 38.0;
                    let dock_top_start = if pl.anchor_v == rustudio_core::mobile_layout::AnchorV::Top {
                        bounds[1] + pl.offset_y
                    } else {
                        bounds[1] + 48.0
                    };
                    let dock_max_inner_h = (dock_eye_top - dock_top_start - 10.0).clamp(140.0, 560.0);
                    let dock_inner_h = dock_content_h.min(dock_max_inner_h);
                    let tile_w = if use_scrollable_dock {
                        dock_tab_w
                    } else if use_icon_labels {
                        if horizontal {
                            (btn_sz + 8.0).clamp(30.0, 52.0)
                        } else {
                            (btn_sz + 10.0).clamp(32.0, 52.0)
                        }
                    } else {
                        btn_sz
                    };
                    let tile_h = if use_scrollable_dock {
                        dock_tab_h
                    } else if use_icon_labels {
                        if horizontal {
                            (btn_sz + 7.0).clamp(29.0, 50.0)
                        } else {
                            (btn_sz + 4.0).clamp(26.0, 48.0)
                        }
                    } else {
                        btn_sz
                    };
                    let item_spacing_px = if use_scrollable_dock {
                        dock_gap
                    } else if horizontal {
                        if use_icon_labels { 2.0 } else { 3.0 }
                    } else if use_icon_labels {
                        2.0
                    } else {
                        4.0
                    };
                    let (per_page, page_count, show_switcher) = if w.id == "drawers" && !items.is_empty() && !use_scrollable_dock {
                        if horizontal {
                            let avail_span = (screen.width() - insets[0] - insets[2] - 24.0).max(240.0);
                            let stride = if use_labels {
                                (46.0 * pl.scale).clamp(36.0, 62.0) + 3.0
                            } else {
                                tile_w + item_spacing_px
                            };
                            compute_dock_paging(items.len(), avail_span, stride, 12.0)
                        } else {
                            let avail_span = (bounds[3] - bounds[1] - 96.0).max(tile_h * 4.0);
                            let stride = tile_h + item_spacing_px;
                            compute_dock_paging(items.len(), avail_span, stride, 12.0)
                        }
                    } else {
                        (items.len(), 1, false)
                    };
                    let active_page = if show_switcher {
                        self.mobile_ui.drawer_page % page_count.max(1)
                    } else {
                        0
                    };
                    let page_start = if show_switcher { active_page * per_page } else { 0 };
                    let page_end = if show_switcher {
                        (page_start + per_page).min(items.len())
                    } else {
                        items.len()
                    };
                    let visible_items = &items[page_start..page_end];
                    let rendered_slots = if show_switcher {
                        visible_items.len().max(1)
                    } else {
                        items.len().max(1)
                    };
                    let total_slots_for_tabs = if show_switcher {
                        per_page + 1
                    } else {
                        items.len().max(1)
                    };
                    let has_hidden_active = show_switcher
                        && items.iter().enumerate().any(|(idx, it)| {
                            (idx < page_start || idx >= page_end)
                                && match it {
                                    MenuItem::Action { action } => self.is_mobile_action_active(*action),
                                    MenuItem::Dropdown { items: d, .. } => {
                                        d.iter().any(|a| self.is_mobile_action_active(*a))
                                    }
                                    MenuItem::Separator => false,
                                }
                        });
                    let tools_content_w = if use_scrollable_tools {
                        compute_tools_bar_content_span(items, true, use_icon_labels, tile_w, tile_h, btn_sz, item_spacing_px)
                    } else {
                        0.0
                    };
                    let tools_content_h = if use_scrollable_tools {
                        compute_tools_bar_content_span(items, false, use_icon_labels, tile_w, tile_h, btn_sz, item_spacing_px)
                    } else {
                        0.0
                    };
                    let tools_right_neighbor = if use_scrollable_tools
                        && horizontal
                        && !portrait
                        && pl.anchor_h == rustudio_core::mobile_layout::AnchorH::Left
                        && pl.anchor_v == rustudio_core::mobile_layout::AnchorV::Top
                        && pl.offset_y < 36.0
                    {
                        let tools_left = full_bounds[0] + pl.offset_x;
                        let row1_limit = full_bounds[1] + 44.0;
                        let mut min_x: Option<f32> = None;
                        for other_id in ["play_pill", "top_right"] {
                            let other_widget = widgets.iter().find(|ow| ow.id == other_id);
                            let Some(ow) = other_widget else { continue };
                            let opl = ow.placement(portrait);
                            if !opl.visible && !customizing {
                                continue;
                            }
                            if let Some(r) = self.mobile_ui.widget_rects.get(other_id) {
                                if r.is_positive() && r.min.y < row1_limit && r.min.x > tools_left + 100.0 {
                                    min_x = Some(min_x.map_or(r.min.x, |cur| cur.min(r.min.x)));
                                }
                            } else if opl.anchor_v == rustudio_core::mobile_layout::AnchorV::Top
                                && opl.offset_y < 36.0
                                && opl.anchor_h == rustudio_core::mobile_layout::AnchorH::Right
                            {
                                let est_w = if other_id == "play_pill" { 144.0 * opl.scale } else { 80.0 * opl.scale };
                                let est_left = full_bounds[2] - opl.offset_x - est_w;
                                if est_left > tools_left + 100.0 {
                                    min_x = Some(min_x.map_or(est_left, |cur| cur.min(est_left)));
                                }
                            }
                        }
                        min_x
                    } else {
                        None
                    };
                    let tools_max_inner_w = if use_scrollable_tools {
                        compute_tools_scroll_max_inner_w(
                            pl,
                            portrait,
                            full_bounds,
                            tools_right_neighbor,
                            self.device_sim.shown,
                            12.0,
                        )
                    } else {
                        0.0
                    };
                    let tools_inner_w = tools_content_w.min(tools_max_inner_w);
                    let tools_max_inner_h = (full_bounds[3] - full_bounds[1] - 64.0).clamp(140.0, 560.0);
                    let tools_inner_h = tools_content_h.min(tools_max_inner_h);
                    let tools_vert_w = if use_icon_labels {
                        tile_w
                    } else if items.iter().any(|i| matches!(i, MenuItem::Action { action: MobileAction::CycleSnapStep })) {
                        btn_sz + 4.0
                    } else {
                        btn_sz
                    };
                    let est = if use_scrollable_dock {
                        if horizontal {
                            [dock_inner_w + 10.0, dock_tab_h + 6.0]
                        } else {
                            [dock_tab_w + 6.0, dock_inner_h + 10.0]
                        }
                    } else if use_scrollable_tools {
                        if horizontal {
                            [tools_inner_w + 12.0, tile_h + 8.0]
                        } else {
                            [tools_vert_w + 8.0, tools_inner_h + 12.0]
                        }
                    } else {
                        self.mobile_ui
                            .widget_rects
                            .get(&w.id)
                            .filter(|r| rendered_slots <= 1 || (r.width() >= r.height()) == horizontal)
                            .map(|r| [r.width(), r.height()])
                            .unwrap_or_else(|| {
                                let n = rendered_slots as f32;
                                if horizontal {
                                    [n * (tile_w + item_spacing_px) + 12.0, tile_h + 10.0]
                                } else {
                                    [tile_w + 10.0, n * (tile_h + item_spacing_px) + 12.0]
                                }
                            })
                    };
                    // Keep top-row bars aligned across the full top width (never shoved over by a drawer).
                    let use_full = w.id == "top_left" || w.id == "top_right" || w.id == "tools";
                    let use_bounds = if use_full { full_bounds } else { bounds };
                    let [mut x, mut y] = resolve_widget_top_left(
                        pl,
                        screen,
                        use_bounds,
                        if use_full { 0.0 } else { drawer_w },
                        est,
                    );
                    if *only_when_selected
                        && portrait
                        && pl.anchor_v == rustudio_core::mobile_layout::AnchorV::Bottom
                    {
                        if let Some(dr) = self.mobile_ui.widget_rects.get("drawers") {
                            if dr.width() > dr.height() {
                                y = y.min(dr.min.y - est[1] - 8.0);
                            }
                        }
                    }
                    // In portrait centered bottom bar, shift the main pill slightly left
                    // so the separate switcher pill sits cleanly beside it centered as a pair.
                    let sw_gap = 6.0;
                    let portrait_avail_w_pre = (screen.width() - insets[0] - insets[2] - 24.0).max(240.0);
                    let portrait_tab_w_pre = ((portrait_avail_w_pre
                        - (total_slots_for_tabs as f32 - 1.0) * 3.0
                        - 24.0)
                        / total_slots_for_tabs as f32)
                        .clamp(36.0, 66.0);
                    let portrait_tab_h_pre = 30.0 * pl.scale.clamp(0.85, 1.25);
                    if show_switcher && horizontal && pl.anchor_h == rustudio_core::mobile_layout::AnchorH::Center {
                        let sw_pill_w = if use_labels {
                            portrait_tab_w_pre + 12.0
                        } else if use_icon_labels {
                            tile_w + 12.0
                        } else {
                            btn_sz + 12.0
                        };
                        x = (x - (sw_pill_w + sw_gap) * 0.5).max(use_bounds[0]);
                    }

                    let sel_label = if *only_when_selected {
                        let n = self.game.doc.selection.len();
                        if n == 0 {
                            Some("Selection".to_string())
                        } else if n == 1 {
                            self.game
                                .doc
                                .dom
                                .get_by_ref(self.game.doc.selection[0])
                                .map(|i| {
                                    if i.name.chars().count() > 12 {
                                        i.name.chars().take(11).collect::<String>() + "…"
                                    } else {
                                        i.name.clone()
                                    }
                                })
                                .or_else(|| Some("1 sel".into()))
                        } else {
                            Some(format!("{n} sel"))
                        }
                    } else {
                        None
                    };

                    let anim_dy = if *only_when_selected && !customizing {
                        (1.0 - sel_anim) * 12.0
                    } else {
                        0.0
                    };
                    let slide = hud_hide_offset(pl, Pos2::new(x, y), est, screen, horizontal, hud_hide);
                    let bar_interact = !customizing
                        && !hud_hidden
                        && hud_hide < 0.05
                        && (!*only_when_selected || (has_sel && !(portrait && self.mobile_ui.open_drawer.is_some())));
                    let bar_alpha = sel_anim * hud_alpha;
                    let resp = egui::Area::new(egui::Id::new(("mob_w", &w.id, horizontal)))
                        .order(egui::Order::Middle)
                        .fixed_pos(Pos2::new(x + slide.x, y + anim_dy + slide.y))
                        .constrain(false)
                        .interactable(bar_interact)
                        .sense(if bar_interact { Sense::click() } else { Sense::hover() })
                        .show(ctx, |ui| {
                            if bar_alpha < 0.999 {
                                ui.multiply_opacity(bar_alpha);
                            }
                            let margin = if use_scrollable_dock {
                                if horizontal { Margin::symmetric(5, 3) } else { Margin::symmetric(3, 5) }
                            } else if horizontal {
                                Margin::symmetric(6, 4)
                            } else {
                                Margin::symmetric(4, 6)
                            };
                            let frame_rounding = 14;
                            glass_frame(margin, frame_rounding, effective_op).show(ui, |ui| {
                                let mut render_items = |ui: &mut egui::Ui| {
                                    if let Some(ref lbl) = sel_label {
                                        if horizontal {
                                            ui.add_space(4.0);
                                        }
                                        ui.label(
                                            RichText::new(lbl)
                                                .size(12.0 * pl.scale.clamp(0.85, 1.2))
                                                .color(theme::text())
                                                .strong(),
                                        );
                                        if horizontal {
                                            ui.add_space(3.0);
                                        }
                                        let sep = ui.allocate_exact_size(
                                            if horizontal { Vec2::new(1.0, btn_sz * 0.58) } else { Vec2::new(btn_sz * 0.58, 1.0) },
                                            Sense::hover(),
                                        ).0;
                                        ui.painter().rect_filled(sep, 0.0, glass_ink(36));
                                        if horizontal {
                                            ui.add_space(2.0);
                                        }
                                    }
                                    if items.is_empty() && !use_scrollable_tools {
                                        ui.label(RichText::new(&w.name).size(11.0).weak());
                                    }
                                    let portrait_tab_w = portrait_tab_w_pre;
                                    let portrait_tab_h = portrait_tab_h_pre;
                                    let drawer_page_anim = self.mobile_ui.drawer_page_anim;

                                    let tool_settings_entries: Option<[(&'static str, String, &'static str, bool, Option<Color32>, u8); TOOL_SETTINGS_ITEM_COUNT]> =
                                        use_scrollable_tools.then(|| {
                                            let cur_part_color: Option<Color32> = self
                                                .selected_parts()
                                                .first()
                                                .and_then(|&r| match self.game.doc.prop(r, "Color") {
                                                    Some(rbx_types::Variant::Color3uint8(c)) => {
                                                        Some(Color32::from_rgb(c.r, c.g, c.b))
                                                    }
                                                    _ => None,
                                                });
                                            let move_lbl = if !self.game.snap_move {
                                                "Off".to_string()
                                            } else if self.game.move_inc < 1.0 {
                                                format!("{:.2}", self.game.move_inc)
                                                    .trim_end_matches('0')
                                                    .trim_end_matches('.')
                                                    .to_string()
                                                    + "s"
                                            } else {
                                                format!("{}s", self.game.move_inc)
                                            };
                                            let rot_lbl = if !self.game.snap_rotate {
                                                "Off".to_string()
                                            } else {
                                                format!("{}°", self.game.rotate_inc.round() as i32)
                                            };
                                            let open_pop = self.mobile_ui.tool_settings_popover.map(|(k, _)| k);
                                            [
                                                ("ruler-2", move_lbl, "Move Increment", self.game.snap_move || open_pop == Some(ToolSettingsPopover::MoveInc), None, 0),
                                                ("rotate-clockwise-2", rot_lbl, "Rotate Increment", self.game.snap_rotate || open_pop == Some(ToolSettingsPopover::RotInc), None, 1),
                                                ("palette", "Color".into(), "Part Color", self.props.ribbon_brick.is_some(), cur_part_color, 2),
                                                ("texture", "Mat".into(), "Part Material", open_pop == Some(ToolSettingsPopover::Material), None, 3),
                                                ("shield", "Collide".into(), "Collisions", self.collisions, None, 4),
                                                ("link", "Join".into(), "Join Surfaces", self.join_surfaces, None, 5),
                                                ("magnet", "Parts".into(), "Snap to Parts", self.part_snap, None, 6),
                                                ("cube", "Part".into(), "Insert Part", open_pop == Some(ToolSettingsPopover::InsertPart), None, 7),
                                            ]
                                        });
                                    let mut draw_tool_settings = |ui: &mut egui::Ui| {
                                        let Some(entries) = tool_settings_entries.as_ref() else {
                                            return;
                                        };
                                        for (ic, lbl, tip, active, swatch, kind_id) in entries {
                                            let bresp = if use_icon_labels {
                                                icon_labeled_pill(ui, ic, lbl, tile_w, tile_h, *active, theme::text(), tip)
                                            } else {
                                                icon_pill(ui, ic, btn_sz, *active, theme::text(), tip)
                                            };
                                            if let Some(col) = *swatch {
                                                let dot_c = Pos2::new(bresp.rect.max.x - 6.0, bresp.rect.min.y + 6.0);
                                                ui.painter().circle_filled(dot_c, 3.6, col);
                                                ui.painter().circle_stroke(dot_c, 3.6, Stroke::new(1.0, Color32::WHITE));
                                            }
                                            if bresp.clicked() {
                                                let anchor = Pos2::new(bresp.rect.left(), bresp.rect.bottom() + 6.0);
                                                pending_tool_settings_cmd = Some(match *kind_id {
                                                    0 => ToolSettingsCmd::OpenPopover(ToolSettingsPopover::MoveInc, anchor),
                                                    1 => ToolSettingsCmd::OpenPopover(ToolSettingsPopover::RotInc, anchor),
                                                    2 => ToolSettingsCmd::OpenColor(anchor),
                                                    3 => ToolSettingsCmd::OpenPopover(ToolSettingsPopover::Material, anchor),
                                                    4 => ToolSettingsCmd::ToggleCollisions,
                                                    5 => ToolSettingsCmd::ToggleJoinSurfaces,
                                                    6 => ToolSettingsCmd::TogglePartSnap,
                                                    _ => ToolSettingsCmd::OpenPopover(ToolSettingsPopover::InsertPart, anchor),
                                                });
                                            }
                                        }
                                    };

                                    let mut draw_item_slice = |ui: &mut egui::Ui, slice: &[MenuItem]| {
                                    for item in slice {
                                        match item {
                                            MenuItem::Separator => {
                                                let sz = if horizontal {
                                                    Vec2::new(1.0, (btn_sz - 8.0).max(12.0))
                                                } else {
                                                    Vec2::new((btn_sz - 8.0).max(12.0), 1.0)
                                                };
                                                let sep = ui.allocate_exact_size(sz, Sense::hover()).0;
                                                ui.painter().rect_filled(sep, 0.0, glass_ink(34));
                                            }
                                            MenuItem::Action { action } => {
                                                let active = self.is_mobile_action_active(*action);
                                                let act_icon = self.mobile_action_icon(*action);
                                                let act_short = self.mobile_action_short_label(*action);
                                                let act_tip = self.mobile_action_tooltip(*action);
                                                if use_scrollable_dock {
                                                    let enabled = self.is_mobile_action_enabled(*action);
                                                    let tint = Self::mobile_action_tint(*action, enabled);
                                                    let clicked = if dock_show_labels {
                                                        portrait_dock_tab(
                                                            ui,
                                                            act_icon,
                                                            act_short,
                                                            dock_tab_w,
                                                            dock_tab_h,
                                                            active && enabled,
                                                            tint,
                                                            act_tip,
                                                        )
                                                        .clicked()
                                                    } else {
                                                        icon_pill(
                                                            ui,
                                                            act_icon,
                                                            btn_sz,
                                                            active && enabled,
                                                            tint,
                                                            act_tip,
                                                        )
                                                        .clicked()
                                                    };
                                                    if clicked && enabled {
                                                        pending_action = Some(*action);
                                                    }
                                                } else if use_labels {
                                                    let tab_w = portrait_tab_w;
                                                    let font_sz = if tab_w < 46.0 { 9.5 } else if tab_w < 54.0 { 10.5 } else { 11.5 };
                                                    let bg = if active { theme::accent() } else { Color32::TRANSPARENT };
                                                    let btn = egui::Button::new(
                                                        RichText::new(act_short)
                                                            .size(font_sz)
                                                            .color(if active { theme::text_on(bg) } else { theme::text() }),
                                                    )
                                                    .fill(bg)
                                                    .corner_radius(10.0);
                                                    if ui.add_sized([tab_w, portrait_tab_h], btn).clicked() {
                                                        pending_action = Some(*action);
                                                    }
                                                } else if *action == MobileAction::Account {
                                                    let (r, bresp) = ui.allocate_exact_size(Vec2::splat(btn_sz), Sense::click());
                                                    self.ui_rects.insert("account", r);
                                                    let head_r = r.shrink((btn_sz * 0.08).max(1.5));
                                                    if let (true, Some(uid)) = (self.game.account.signed_in(), self.game.account.active_id()) {
                                                        let name = self
                                                            .game
                                                            .account
                                                            .profile()
                                                            .map(|p| p.name.as_str())
                                                            .unwrap_or("");
                                                        self.game.account.paint_head(ui, head_r, uid, name);
                                                        if self.game.account.open {
                                                            ui.painter().circle_stroke(
                                                                head_r.center(),
                                                                head_r.width() * 0.5 + 1.0,
                                                                Stroke::new(2.0, theme::accent()),
                                                            );
                                                        }
                                                    } else {
                                                        let fill = if self.game.account.open { theme::accent() } else { theme::panel_alt() };
                                                        ui.painter().circle_filled(r.center(), btn_sz * 0.42, fill);
                                                        rustudio_engine::ti::paint(ui.painter(), r.shrink(btn_sz * 0.23), "user", theme::text_on(fill));
                                                    }
                                                    if bresp.on_hover_text(self.game.account.status_short()).clicked() {
                                                        pending_action = Some(*action);
                                                    }
                                                } else if *action == MobileAction::CycleSnapStep {
                                                    let lbl = if self.game.move_inc < 1.0 {
                                                        format!("{:.2}", self.game.move_inc)
                                                    } else {
                                                        format!("{:.0}s", self.game.move_inc)
                                                    };
                                                    let btn = egui::Button::new(
                                                        RichText::new(lbl).size(11.0 * pl.scale.clamp(0.85, 1.2)).color(theme::text()).strong(),
                                                    )
                                                    .fill(glass_ink(16))
                                                    .corner_radius(8.0);
                                                    if ui.add_sized([btn_sz + 4.0, btn_sz], btn).on_hover_text("Cycle Grid Snap Size").clicked() {
                                                        pending_action = Some(*action);
                                                    }
                                                } else {
                                                    let enabled = self.is_mobile_action_enabled(*action);
                                                    let tint = Self::mobile_action_tint(*action, enabled);
                                                    let clicked = if use_icon_labels {
                                                        icon_labeled_pill(
                                                            ui,
                                                            act_icon,
                                                            act_short,
                                                            tile_w,
                                                            tile_h,
                                                            active && enabled,
                                                            tint,
                                                            act_tip,
                                                        )
                                                        .clicked()
                                                    } else {
                                                        icon_pill(ui, act_icon, btn_sz, active && enabled, tint, act_tip).clicked()
                                                    };
                                                    if clicked && enabled {
                                                        pending_action = Some(*action);
                                                    }
                                                }
                                            }
                                            MenuItem::Dropdown { id, label, icon, items: ditems } => {
                                                let open = self.mobile_ui.open_dropdown.as_ref().is_some_and(|(oid, _)| oid == id);
                                                let is_solid = id == "dd_solid"
                                                    || (!ditems.is_empty()
                                                        && ditems.iter().all(|a| {
                                                            matches!(
                                                                a,
                                                                MobileAction::Union
                                                                    | MobileAction::Intersect
                                                                    | MobileAction::Negate
                                                                    | MobileAction::Separate
                                                            )
                                                        }));
                                                let any_ready = !is_solid
                                                    || ditems.iter().any(|a| self.is_mobile_action_enabled(*a));
                                                let icon_tint = if open {
                                                    theme::text_on(theme::accent())
                                                } else if is_solid {
                                                    let purple = Color32::from_rgb(183, 135, 242);
                                                    if any_ready { purple } else { purple.gamma_multiply(0.45) }
                                                } else {
                                                    theme::text()
                                                };
                                                let dd_labeled = use_icon_labels || (use_scrollable_dock && dock_show_labels);
                                                let (r, bresp) = if dd_labeled {
                                                    ui.allocate_exact_size(Vec2::new(tile_w, tile_h), Sense::click())
                                                } else {
                                                    let pill_w = if horizontal { btn_sz + 14.0 } else { btn_sz };
                                                    ui.allocate_exact_size(Vec2::new(pill_w, btn_sz), Sense::click())
                                                };
                                                let bg = if open {
                                                    theme::accent()
                                                } else if bresp.hovered() {
                                                    glass_ink(24)
                                                } else {
                                                    Color32::TRANSPARENT
                                                };
                                                ui.painter().rect_filled(r, if use_scrollable_dock { 11.0 } else { 8.0 }, bg);
                                                if dd_labeled {
                                                    let icon_sz = (tile_h * 0.48).clamp(14.0, 22.0);
                                                    let icon_r = Rect::from_center_size(
                                                        Pos2::new(r.center().x, r.min.y + tile_h * 0.34),
                                                        Vec2::splat(icon_sz),
                                                    );
                                                    rustudio_engine::ti::paint(ui.painter(), icon_r, icon, icon_tint);
                                                    let chev_r = Rect::from_center_size(
                                                        Pos2::new(r.max.x - 6.0, r.min.y + 7.0),
                                                        Vec2::splat(9.0),
                                                    );
                                                    rustudio_engine::ti::paint(
                                                        ui.painter(),
                                                        chev_r,
                                                        "chevron-up",
                                                        if open { theme::text_on(bg) } else { theme::text_dim() },
                                                    );
                                                    let short = if is_solid {
                                                        "Solid"
                                                    } else {
                                                        label.split_whitespace().next().unwrap_or(label.as_str())
                                                    };
                                                    let lbl_col = if open {
                                                        theme::text_on(bg)
                                                    } else if any_ready {
                                                        glass_text(225)
                                                    } else {
                                                        glass_text(125)
                                                    };
                                                    ui.painter().text(
                                                        Pos2::new(r.center().x, r.max.y - 6.5),
                                                        Align2::CENTER_CENTER,
                                                        short,
                                                        FontId::proportional((tile_h * 0.23).clamp(8.5, 10.5)),
                                                        lbl_col,
                                                    );
                                                } else {
                                                    let icon_r = Rect::from_min_size(r.min, Vec2::splat(btn_sz)).shrink(btn_sz * 0.24);
                                                    rustudio_engine::ti::paint(ui.painter(), icon_r, icon, icon_tint);
                                                    if horizontal {
                                                        let chev_r = Rect::from_center_size(
                                                            Pos2::new(r.max.x - 7.5, r.center().y),
                                                            Vec2::splat(12.0),
                                                        );
                                                        rustudio_engine::ti::paint(
                                                            ui.painter(),
                                                            chev_r,
                                                            "chevron-down",
                                                            if open { theme::text_on(bg) } else { theme::text_dim() },
                                                        );
                                                    }
                                                }
                                                let dd_resp = if ui.input(|i| i.has_touch_screen()) {
                                                    bresp
                                                } else {
                                                    bresp.on_hover_text(label.as_str())
                                                };
                                                if dd_resp.clicked() {
                                                    pending_dropdown = Some((id.clone(), Pos2::new(r.min.x, r.max.y + 4.0)));
                                                }
                                            }
                                        }
                                    }
                                    };

                                    if use_scrollable_dock && horizontal {
                                        let scroll_out = egui::ScrollArea::horizontal()
                                            .id_salt(("mob_dock_hscroll", &w.id))
                                            .auto_shrink([false, true])
                                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                            .max_width(dock_inner_w)
                                            .min_scrolled_width(dock_inner_w)
                                            .max_height(dock_tab_h)
                                            .show(ui, |ui| {
                                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                                    ui.set_min_height(dock_tab_h);
                                                    ui.spacing_mut().item_spacing = Vec2::new(dock_gap, 0.0);
                                                    draw_item_slice(ui, visible_items);
                                                });
                                            });
                                        if dock_content_w > dock_inner_w + 2.0 {
                                            let off_x = scroll_out.state.offset.x;
                                            paint_scroll_edge_fades(
                                                ui.painter(),
                                                scroll_out.inner_rect,
                                                true,
                                                off_x > 3.0,
                                                off_x + dock_inner_w < dock_content_w - 3.0,
                                                effective_op,
                                            );
                                        }
                                    } else if use_scrollable_dock {
                                        let scroll_out = egui::ScrollArea::vertical()
                                            .id_salt(("mob_dock_vscroll", &w.id))
                                            .auto_shrink([true, false])
                                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                            .max_width(dock_tab_w)
                                            .max_height(dock_inner_h)
                                            .min_scrolled_height(dock_inner_h)
                                            .show(ui, |ui| {
                                                ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                                                    ui.set_min_width(dock_tab_w);
                                                    ui.spacing_mut().item_spacing = Vec2::new(0.0, dock_gap);
                                                    draw_item_slice(ui, visible_items);
                                                });
                                            });
                                        if dock_content_h > dock_inner_h + 2.0 {
                                            let off_y = scroll_out.state.offset.y;
                                            paint_scroll_edge_fades(
                                                ui.painter(),
                                                scroll_out.inner_rect,
                                                false,
                                                off_y > 3.0,
                                                off_y + dock_inner_h < dock_content_h - 3.0,
                                                effective_op,
                                            );
                                        }
                                    } else if use_scrollable_tools && horizontal {
                                        let scroll_out = egui::ScrollArea::horizontal()
                                            .id_salt(("mob_tools_hscroll", &w.id))
                                            .auto_shrink([false, true])
                                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                            .max_width(tools_inner_w)
                                            .min_scrolled_width(tools_inner_w)
                                            .max_height(tile_h)
                                            .show(ui, |ui| {
                                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                                    ui.set_min_height(tile_h);
                                                    ui.spacing_mut().item_spacing = Vec2::new(item_spacing_px, 0.0);
                                                    draw_item_slice(ui, visible_items);
                                                    if !visible_items.is_empty() {
                                                        let sz = Vec2::new(1.0, (btn_sz - 8.0).max(12.0));
                                                        let sep = ui.allocate_exact_size(sz, Sense::hover()).0;
                                                        ui.painter().rect_filled(sep, 0.0, glass_ink(34));
                                                    }
                                                    draw_tool_settings(ui);
                                                });
                                            });
                                        let actual_w = scroll_out.content_size.x.max(tools_content_w);
                                        let view_w = scroll_out.inner_rect.width();
                                        if actual_w > view_w + 2.0 {
                                            let off_x = scroll_out.state.offset.x;
                                            paint_scroll_edge_fades(
                                                ui.painter(),
                                                scroll_out.inner_rect,
                                                true,
                                                off_x > 3.0,
                                                off_x + view_w < actual_w - 3.0,
                                                effective_op,
                                            );
                                        }
                                    } else if use_scrollable_tools {
                                        let scroll_out = egui::ScrollArea::vertical()
                                            .id_salt(("mob_tools_vscroll", &w.id))
                                            .auto_shrink([true, false])
                                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                            .max_width(tools_vert_w)
                                            .max_height(tools_inner_h)
                                            .min_scrolled_height(tools_inner_h)
                                            .show(ui, |ui| {
                                                ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                                                    ui.set_min_width(tools_vert_w);
                                                    ui.spacing_mut().item_spacing = Vec2::new(0.0, item_spacing_px);
                                                    draw_item_slice(ui, visible_items);
                                                    if !visible_items.is_empty() {
                                                        let sz = Vec2::new((btn_sz - 8.0).max(12.0), 1.0);
                                                        let sep = ui.allocate_exact_size(sz, Sense::hover()).0;
                                                        ui.painter().rect_filled(sep, 0.0, glass_ink(34));
                                                    }
                                                    draw_tool_settings(ui);
                                                });
                                            });
                                        let actual_h = scroll_out.content_size.y.max(tools_content_h);
                                        let view_h = scroll_out.inner_rect.height();
                                        if actual_h > view_h + 2.0 {
                                            let off_y = scroll_out.state.offset.y;
                                            paint_scroll_edge_fades(
                                                ui.painter(),
                                                scroll_out.inner_rect,
                                                false,
                                                off_y > 3.0,
                                                off_y + view_h < actual_h - 3.0,
                                                effective_op,
                                            );
                                        }
                                    } else if show_switcher {
                                        let vis_count_f = visible_items.len().max(1) as f32;
                                        let items_box_sz = if horizontal {
                                            if use_labels {
                                                Vec2::new(
                                                    vis_count_f * portrait_tab_w + (vis_count_f - 1.0) * 3.0,
                                                    portrait_tab_h,
                                                )
                                            } else {
                                                Vec2::new(
                                                    vis_count_f * tile_w + (vis_count_f - 1.0) * item_spacing_px,
                                                    tile_h,
                                                )
                                            }
                                        } else {
                                            Vec2::new(
                                                tile_w,
                                                vis_count_f * tile_h + (vis_count_f - 1.0) * item_spacing_px,
                                            )
                                        };
                                        let (items_rect, _) = ui.allocate_exact_size(items_box_sz, Sense::hover());
                                        let page_ease = ease_out_cubic(drawer_page_anim);
                                        let slide_off = if horizontal {
                                            Vec2::new((1.0 - page_ease) * 14.0, 0.0)
                                        } else {
                                            Vec2::new(0.0, (1.0 - page_ease) * 14.0)
                                        };
                                        let child_layout = if horizontal {
                                            egui::Layout::left_to_right(egui::Align::Center)
                                        } else {
                                            egui::Layout::top_down(egui::Align::Center)
                                        };
                                        let mut child_ui = ui.new_child(
                                            egui::UiBuilder::new()
                                                .max_rect(items_rect.translate(slide_off))
                                                .layout(child_layout),
                                        );
                                        child_ui.set_clip_rect(items_rect);
                                        if page_ease < 0.999 {
                                            child_ui.multiply_opacity(0.25 + 0.75 * page_ease);
                                        }
                                        child_ui.spacing_mut().item_spacing = if horizontal {
                                            Vec2::new(if use_labels { 3.0 } else { item_spacing_px }, 0.0)
                                        } else {
                                            Vec2::new(0.0, item_spacing_px)
                                        };
                                        draw_item_slice(&mut child_ui, visible_items);
                                    } else {
                                        draw_item_slice(ui, visible_items);
                                    }
                                };

                                if horizontal {
                                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                        ui.set_min_height(tile_h);
                                        ui.spacing_mut().item_spacing = Vec2::new(if use_icon_labels { 2.0 } else { 3.0 }, 0.0);
                                        render_items(ui);
                                    });
                                } else {
                                    ui.vertical(|ui| {
                                        ui.set_max_width(if use_scrollable_dock {
                                            dock_tab_w
                                        } else if use_scrollable_tools {
                                            tools_vert_w
                                        } else {
                                            tile_w + 8.0
                                        });
                                        ui.spacing_mut().item_spacing = Vec2::new(0.0, if use_icon_labels { 2.0 } else { 4.0 });
                                        render_items(ui);
                                    });
                                }
                            });
                        });
                    let bar_rect = resp.response.rect.translate(-slide);
                    self.mobile_ui.widget_rects.insert(w.id.clone(), bar_rect);

                    // Render the Panels Dock row switcher as its own separate matching glass pill
                    // (same rounded corners and translucent glass background, no grey inset box).
                    if show_switcher {
                        let sw_pos = if horizontal {
                            Pos2::new(bar_rect.max.x + sw_gap + slide.x, bar_rect.min.y + anim_dy + slide.y)
                        } else {
                            Pos2::new(bar_rect.min.x + slide.x, bar_rect.max.y + sw_gap + anim_dy + slide.y)
                        };
                        let sw_margin = if horizontal { Margin::symmetric(6, 4) } else { Margin::symmetric(4, 5) };
                        egui::Area::new(egui::Id::new(("mob_w_switcher", &w.id, horizontal)))
                            .order(egui::Order::Middle)
                            .fixed_pos(sw_pos)
                            .constrain(false)
                            .interactable(bar_interact)
                            .sense(if bar_interact { Sense::click() } else { Sense::hover() })
                            .show(ctx, |ui| {
                                if bar_alpha < 0.999 {
                                    ui.multiply_opacity(bar_alpha);
                                }
                                glass_frame(sw_margin, 14, effective_op).show(ui, |ui| {
                                    let sw_sz = if use_labels {
                                        Vec2::new(portrait_tab_w_pre, portrait_tab_h_pre)
                                    } else if use_icon_labels {
                                        Vec2::new(tile_w, tile_h)
                                    } else {
                                        Vec2::splat(btn_sz)
                                    };
                                    let (sw_r, sw_resp) = ui.allocate_exact_size(sw_sz, Sense::click());
                                    if sw_resp.hovered() {
                                        ui.painter().rect_filled(sw_r, if use_labels { 10.0 } else { 8.0 }, glass_ink(22));
                                    }
                                    let sw_icon = if horizontal {
                                        "switch-horizontal"
                                    } else {
                                        "switch-vertical"
                                    };
                                    let page_txt = format!("{}/{}", active_page + 1, page_count);
                                    if use_labels {
                                        let icon_sz = (sw_r.height() * 0.44).clamp(11.0, 15.0);
                                        let icon_r = Rect::from_center_size(
                                            Pos2::new(sw_r.min.x + icon_sz * 0.75 + 4.0, sw_r.center().y),
                                            Vec2::splat(icon_sz),
                                        );
                                        rustudio_engine::ti::paint(ui.painter(), icon_r, sw_icon, theme::text());
                                        ui.painter().text(
                                            Pos2::new(icon_r.max.x + 3.0, sw_r.center().y),
                                            Align2::LEFT_CENTER,
                                            &page_txt,
                                            FontId::proportional((sw_r.height() * 0.36).clamp(9.5, 11.5)),
                                            theme::text(),
                                        );
                                    } else if use_icon_labels {
                                        let icon_sz = (tile_h * 0.48).clamp(13.0, 20.0);
                                        let icon_r = Rect::from_center_size(
                                            Pos2::new(sw_r.center().x, sw_r.min.y + tile_h * 0.34),
                                            Vec2::splat(icon_sz),
                                        );
                                        rustudio_engine::ti::paint(ui.painter(), icon_r, sw_icon, theme::text());
                                        ui.painter().text(
                                            Pos2::new(sw_r.center().x, sw_r.max.y - 6.5),
                                            Align2::CENTER_CENTER,
                                            &page_txt,
                                            FontId::proportional((tile_h * 0.23).clamp(8.5, 10.5)),
                                            glass_text(215),
                                        );
                                    } else {
                                        let icon_r = sw_r.shrink(btn_sz * 0.24);
                                        rustudio_engine::ti::paint(ui.painter(), icon_r, sw_icon, theme::text());
                                    }
                                    if has_hidden_active {
                                        ui.painter().circle_filled(
                                            Pos2::new(sw_r.max.x - 5.5, sw_r.min.y + 5.5),
                                            3.2,
                                            theme::accent(),
                                        );
                                    }
                                    let sw_tip = format!(
                                        "Switch panels row ({}/{})",
                                        active_page + 1,
                                        page_count
                                    );
                                    let sw_resp = if ui.input(|i| i.has_touch_screen()) {
                                        sw_resp
                                    } else {
                                        sw_resp.on_hover_text(sw_tip)
                                    };
                                    if sw_resp.clicked() {
                                        pending_switch_drawer_page = Some(page_count);
                                    }
                                });
                            });
                    }
                }
            }
        }

        if mobile_debug_enabled() {
            let (ev_kind, ptr_pos, any_down, dragging, press_origin, primary_clicked) = ctx.input(|i| {
                let mut kind = "";
                if i.pointer.any_pressed() {
                    kind = "press";
                } else if i.pointer.any_released() {
                    kind = "release";
                } else {
                    for ev in &i.events {
                        if let egui::Event::Touch { phase, .. } = ev {
                            match phase {
                                egui::TouchPhase::Start => kind = "tstart",
                                egui::TouchPhase::End => kind = "tend",
                                egui::TouchPhase::Cancel => kind = "tcancel",
                                egui::TouchPhase::Move => {}
                            }
                        }
                    }
                }
                (
                    kind,
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    i.pointer.any_down(),
                    i.pointer.is_decidedly_dragging(),
                    i.pointer.press_origin(),
                    i.pointer.primary_clicked(),
                )
            });
            let drawers_r = self.mobile_ui.widget_rects.get("drawers").copied();
            let sheet_r = self.mobile_ui.widget_rects.get("mobile_drawer_sheet").copied();
            let near_drawers = match (ptr_pos.or(press_origin), drawers_r) {
                (Some(p), Some(r)) => r.expand(56.0).contains(p),
                _ => false,
            };
            if (!ev_kind.is_empty() && (near_drawers || self.mobile_ui.open_drawer.is_some()))
                || pending_action.is_some()
            {
                let layer_at = ptr_pos.and_then(|p| ctx.layer_id_at(p));
                let (modal, focused) = ctx.memory(|m| (m.top_modal_layer().is_some(), m.focused().is_some()));
                let ime_h = crate::android_bridge::ime_height_for(ctx);
                let fmt_r = |r: Option<Rect>| {
                    r.map(|r| format!("[{:.0}..{:.0},{:.0}..{:.0}]", r.min.x, r.max.x, r.min.y, r.max.y))
                        .unwrap_or_else(|| "none".into())
                };
                log::info!(
                    "mob_dbg: ev={} pos={:?} orig={:?} drawers={} sheet={} layer={:?} open={:?} anim={:.2} act={:?} clk={} down={} drag={} modal={} foc={} ime={:.0} scr={:.0}x{:.0} p={} work={:.1}ms",
                    if ev_kind.is_empty() { "act" } else { ev_kind },
                    ptr_pos.map(|p| (p.x.round() as i32, p.y.round() as i32)),
                    press_origin.map(|p| (p.x.round() as i32, p.y.round() as i32)),
                    fmt_r(drawers_r),
                    fmt_r(sheet_r),
                    layer_at,
                    self.mobile_ui.open_drawer,
                    self.mobile_ui.anims.drawer,
                    pending_action,
                    primary_clicked,
                    any_down,
                    dragging,
                    modal,
                    focused,
                    ime_h,
                    screen.width(),
                    screen.height(),
                    portrait,
                    self.last_work_ms,
                );
            } else if self.last_work_ms > 100.0 {
                log::info!(
                    "mob_dbg: slow_frame work={:.1}ms fps={:.0} open={:?} anim={:.2}",
                    self.last_work_ms,
                    self.fps,
                    self.mobile_ui.open_drawer,
                    self.mobile_ui.anims.drawer,
                );
            }
        }
        if let Some((wid, b, new_pos, sz, stopped)) = pending_play_pill_drag {
            if let Some(w) = self.mobile_ui.layout.widget_mut(&wid) {
                let pl_mut = w.placement_mut(portrait);
                pl_mut.set_from_top_left(b, new_pos, sz);
                if pl_mut.anchor_h == rustudio_core::mobile_layout::AnchorH::Center {
                    pl_mut.offset_x = (new_pos[0] + sz[0] * 0.5) - screen.center().x;
                }
            }
            if stopped {
                android_bridge::save_mobile_layout(&self.mobile_ui.layout);
            }
            ctx.request_repaint();
        }
        if pending_play {
            android_bridge::haptic(HapticKind::Double);
            self.close_mobile_transient_popups();
            self.mobile_ui.open_drawer = None;
            self.ui_action(ctx, "test");
            ctx.request_repaint();
        }
        self.apply_live_play_pill_actions(pending_live_play);
        if let Some((dd_id, pos)) = pending_dropdown {
            android_bridge::haptic(HapticKind::Tick);
            if self.mobile_ui.open_dropdown.as_ref().is_some_and(|(oid, _)| *oid == dd_id) {
                self.mobile_ui.open_dropdown = None;
            } else {
                self.mobile_ui.open_dropdown = Some((dd_id, pos));
                self.mobile_ui.menu_open = false;
                self.mobile_ui.insert_open = false;
            }
            ctx.request_repaint();
        }
        if let Some(pages) = pending_switch_drawer_page {
            android_bridge::haptic(HapticKind::Tick);
            let pages = pages.max(1);
            self.mobile_ui.drawer_page = (self.mobile_ui.drawer_page + 1) % pages;
            self.mobile_ui.drawer_page_anim = 0.0;
            ctx.request_repaint();
        }
        if let Some(cmd) = pending_tool_settings_cmd {
            match cmd {
                ToolSettingsCmd::OpenPopover(kind, anchor) => {
                    android_bridge::haptic(HapticKind::Tick);
                    self.props.ribbon_brick = None;
                    if self.mobile_ui.tool_settings_popover.is_some_and(|(k, _)| k == kind) {
                        self.mobile_ui.tool_settings_popover = None;
                    } else if kind == ToolSettingsPopover::Material && !self.has_selected_parts() {
                        self.show_mobile_toast("texture", "Select a part first", ActionToastTone::Warning);
                    } else {
                        self.mobile_ui.tool_settings_popover = Some((kind, anchor));
                        self.mobile_ui.menu_open = false;
                        self.mobile_ui.insert_open = false;
                        self.mobile_ui.open_dropdown = None;
                    }
                }
                ToolSettingsCmd::OpenColor(anchor) => {
                    android_bridge::haptic(HapticKind::Tick);
                    self.mobile_ui.tool_settings_popover = None;
                    if !self.has_selected_parts() {
                        self.show_mobile_toast("palette", "Select a part first", ActionToastTone::Warning);
                    } else if self.props.ribbon_brick.is_some() {
                        self.props.ribbon_brick = None;
                    } else {
                        self.props.ribbon_brick = Some(crate::color_editors::BrickPopup {
                            prop: "BrickColor".into(),
                            origin: anchor,
                            opened_frame: self.game.frame_no,
                            hovered: None,
                        });
                    }
                }
                ToolSettingsCmd::ToggleCollisions => {
                    android_bridge::haptic(HapticKind::Tick);
                    self.collisions = !self.collisions;
                    self.show_mobile_toast(
                        "shield",
                        if self.collisions { "Collisions On" } else { "Collisions Off" },
                        ActionToastTone::Neutral,
                    );
                }
                ToolSettingsCmd::ToggleJoinSurfaces => {
                    android_bridge::haptic(HapticKind::Tick);
                    self.join_surfaces = !self.join_surfaces;
                    self.show_mobile_toast(
                        "link",
                        if self.join_surfaces { "Join Surfaces On" } else { "Join Surfaces Off" },
                        ActionToastTone::Neutral,
                    );
                }
                ToolSettingsCmd::TogglePartSnap => {
                    android_bridge::haptic(HapticKind::Tick);
                    self.part_snap = !self.part_snap;
                    self.show_mobile_toast(
                        "magnet",
                        if self.part_snap { "Snap to Parts On" } else { "Snap to Parts Off" },
                        ActionToastTone::Neutral,
                    );
                }
            }
            ctx.request_repaint();
        }
        if let Some(act) = pending_action {
            self.execute_mobile_action(ctx, act);
        }
        play_pill_drawn
    }

    fn mobile_tool_settings_popover(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let Some((kind, anchor)) = self.mobile_ui.tool_settings_popover else {
            return;
        };
        let pop_w = match kind {
            ToolSettingsPopover::Material => (screen.width() - insets[0] - insets[2] - 24.0).clamp(240.0, 310.0),
            ToolSettingsPopover::MoveInc | ToolSettingsPopover::RotInc => 228.0,
            ToolSettingsPopover::InsertPart => 220.0,
        };
        let x = anchor
            .x
            .clamp(screen.min.x + insets[0].max(8.0), (screen.max.x - insets[2].max(8.0) - pop_w).max(screen.min.x + 8.0));
        let y = anchor.y.clamp(screen.min.y + insets[1].max(6.0) + 46.0, (screen.max.y - insets[3].max(8.0) - 180.0).max(screen.min.y + 52.0));

        let mut close = false;
        let mut pending_insert: Option<&'static str> = None;
        let mut pending_material: Option<(String, u32)> = None;

        egui::Area::new(egui::Id::new("mobile_tool_settings_popover"))
            .order(egui::Order::Tooltip)
            .fixed_pos(Pos2::new(x, y))
            .constrain_to(screen)
            .show(ctx, |ui| {
                glass_frame(Margin::same(10), 14, 0.96).show(ui, |ui| {
                    ui.set_width(pop_w - 20.0);
                    match kind {
                        ToolSettingsPopover::MoveInc => {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Move Increment").size(12.5).strong().color(theme::text()));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.checkbox(&mut self.game.snap_move, "Snap").changed() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.ui.layout_dirty = true;
                                    }
                                });
                            });
                            ui.add_space(6.0);
                            let presets: [f32; 6] = [0.125, 0.25, 0.5, 1.0, 2.0, 4.0];
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                                for s in presets {
                                    let active = self.game.snap_move && (self.game.move_inc - s).abs() < 0.01;
                                    let btn = egui::Button::new(
                                        RichText::new(format!("{s}")).size(12.0).color(if active { Color32::WHITE } else { theme::text() }).strong(),
                                    )
                                    .fill(if active { theme::accent() } else { glass_ink(16) })
                                    .corner_radius(8.0);
                                    if ui.add_sized([58.0, 30.0], btn).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.game.move_inc = s;
                                        self.game.snap_move = true;
                                        self.ui.layout_dirty = true;
                                        self.show_mobile_toast("ruler-2", format!("Move: {s} studs"), ActionToastTone::Neutral);
                                        close = true;
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Custom").size(11.5).color(theme::text_dim()));
                                let dv = egui::DragValue::new(&mut self.game.move_inc)
                                    .speed(0.05)
                                    .range(0.01..=512.0)
                                    .max_decimals(4)
                                    .suffix(" st");
                                let resp = ui.add(dv);
                                if resp.changed() {
                                    if resp.dragged() {
                                        self.game.move_inc = ((self.game.move_inc as f64 * 100.0).round() / 100.0).clamp(0.01, 512.0) as f32;
                                    }
                                    self.game.snap_move = true;
                                    self.ui.layout_dirty = true;
                                }
                            });
                        }
                        ToolSettingsPopover::RotInc => {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Rotate Increment").size(12.5).strong().color(theme::text()));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.checkbox(&mut self.game.snap_rotate, "Snap").changed() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.ui.layout_dirty = true;
                                    }
                                });
                            });
                            ui.add_space(6.0);
                            let presets: [f32; 6] = [5.0, 15.0, 30.0, 45.0, 60.0, 90.0];
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                                for deg in presets {
                                    let active = self.game.snap_rotate && (self.game.rotate_inc - deg).abs() < 0.1;
                                    let btn = egui::Button::new(
                                        RichText::new(format!("{}°", deg as i32)).size(12.0).color(if active { Color32::WHITE } else { theme::text() }).strong(),
                                    )
                                    .fill(if active { theme::accent() } else { glass_ink(16) })
                                    .corner_radius(8.0);
                                    if ui.add_sized([58.0, 30.0], btn).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.game.rotate_inc = deg;
                                        self.game.snap_rotate = true;
                                        self.ui.layout_dirty = true;
                                        self.show_mobile_toast("rotate-clockwise-2", format!("Rotate: {}°", deg as i32), ActionToastTone::Neutral);
                                        close = true;
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Custom").size(11.5).color(theme::text_dim()));
                                let dv = egui::DragValue::new(&mut self.game.rotate_inc)
                                    .speed(1.0)
                                    .range(0.1..=180.0)
                                    .max_decimals(3)
                                    .suffix("°");
                                let resp = ui.add(dv);
                                if resp.changed() {
                                    if resp.dragged() {
                                        self.game.rotate_inc = ((self.game.rotate_inc as f64 * 10.0).round() / 10.0).clamp(0.1, 180.0) as f32;
                                    }
                                    self.game.snap_rotate = true;
                                    self.ui.layout_dirty = true;
                                }
                            });
                        }
                        ToolSettingsPopover::Material => {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Material").size(12.5).strong().color(theme::text()));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if icon_pill(ui, "x", 22.0, false, theme::text_dim(), "Close").clicked() {
                                        close = true;
                                    }
                                });
                            });
                            ui.add_space(4.0);
                            let use2022 = rustudio_render::scene::use_2022_materials(&self.game.doc);
                            let cur = self.selected_parts_material();
                            let mats = crate::ribbon_quick::part_materials();
                            let max_h = (screen.max.y - y - insets[3].max(10.0) - 54.0).clamp(140.0, 300.0);
                            let mut loading = false;
                            egui::ScrollArea::vertical()
                                .id_salt("mob_tool_mat_scroll")
                                .max_height(max_h)
                                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                .show(ui, |ui| {
                                    const COLS: usize = 4;
                                    let tile = ((pop_w - 44.0) / COLS as f32).clamp(48.0, 64.0);
                                    egui::Grid::new("mob_mat_grid").spacing(Vec2::new(6.0, 6.0)).show(ui, |ui| {
                                        for (i, (name, n)) in mats.iter().enumerate() {
                                            let (r, resp) = ui.allocate_exact_size(Vec2::new(tile, tile + 15.0), Sense::click());
                                            let img_r = Rect::from_min_size(r.min, Vec2::splat(tile));
                                            let p = ui.painter();
                                            if resp.hovered() {
                                                p.rect_filled(r.expand(2.0), 4.0, glass_ink(22));
                                            }
                                            match crate::ribbon_quick::thumb(ctx, *n, use2022) {
                                                Some(tex) => {
                                                    p.image(tex.id(), img_r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                                                }
                                                None => {
                                                    if rustudio_render::matpack::entry(*n, use2022).is_some_and(|e| e.pack != 0)
                                                        && rustudio_render::matpack::enabled()
                                                    {
                                                        loading = true;
                                                    }
                                                    let c = rustudio_render::matpack::entry(*n, use2022)
                                                        .map(|e| rustudio_render::matpack::rgb(e.color))
                                                        .unwrap_or([180; 3]);
                                                    let f = |v: u8| ((v as f32 / 255.0) * 163.0) as u8;
                                                    p.rect_filled(img_r, 4.0, Color32::from_rgb(f(c[0]), f(c[1]), f(c[2])));
                                                }
                                            }
                                            if cur == Some(*n) {
                                                p.rect_stroke(img_r, 4.0, Stroke::new(2.0, theme::accent()), egui::StrokeKind::Inside);
                                            }
                                            let short = if name.chars().count() > 9 {
                                                name.chars().take(8).collect::<String>() + "…"
                                            } else {
                                                name.clone()
                                            };
                                            p.text(
                                                Pos2::new(r.center().x, img_r.max.y + 8.0),
                                                Align2::CENTER_CENTER,
                                                short,
                                                FontId::proportional(10.0),
                                                theme::text(),
                                            );
                                            if resp.clicked() {
                                                pending_material = Some((name.clone(), *n));
                                                close = true;
                                            }
                                            if i % COLS == COLS - 1 {
                                                ui.end_row();
                                            }
                                        }
                                    });
                                });
                            if loading {
                                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                            }
                        }
                        ToolSettingsPopover::InsertPart => {
                            ui.label(RichText::new("Insert Part").size(12.5).strong().color(theme::text()));
                            ui.add_space(6.0);
                            let items = [
                                ("Block", "part_block"),
                                ("Sphere", "part_sphere"),
                                ("Wedge", "part_wedge"),
                                ("Cylinder", "part_cylinder"),
                                ("Corner", "part_corner"),
                                ("Spawn", "insert_spawn"),
                            ];
                            egui::Grid::new("mob_quick_part_grid").num_columns(2).spacing(Vec2::new(6.0, 6.0)).show(ui, |ui| {
                                for (idx, (lbl, act)) in items.iter().enumerate() {
                                    let btn = egui::Button::new(RichText::new(*lbl).size(12.0).color(theme::text()).strong())
                                        .fill(glass_ink(16))
                                        .corner_radius(8.0);
                                    if ui.add_sized([94.0, 32.0], btn).clicked() {
                                        pending_insert = Some(*act);
                                        close = true;
                                    }
                                    if idx % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                        }
                    }
                });
            });

        if let Some((mat_name, n)) = pending_material {
            android_bridge::haptic(HapticKind::Click);
            let edits = self
                .selected_parts()
                .into_iter()
                .map(|r| (r, rbx_dom_weak::ustr("Material"), rbx_types::Variant::Enum(rbx_types::Enum::from_u32(n))))
                .collect();
            self.game.doc.set_props("Set Material", edits, None);
            self.show_mobile_toast("texture", format!("Material: {mat_name}"), ActionToastTone::Neutral);
        }
        if let Some(act) = pending_insert {
            android_bridge::haptic(HapticKind::Click);
            if act == "insert_spawn" {
                let parent = self.game.doc.workspace().unwrap_or_else(|| self.game.doc.dom.root_ref());
                self.insert_class("SpawnLocation", parent);
                self.show_mobile_toast("cube", "Inserted Spawn", ActionToastTone::Neutral);
            } else {
                self.ui_action(ctx, act);
                let label = match act {
                    "part_sphere" => "Inserted Sphere",
                    "part_wedge" => "Inserted Wedge",
                    "part_cylinder" => "Inserted Cylinder",
                    "part_corner" => "Inserted CornerWedge",
                    _ => "Inserted Part",
                };
                self.show_mobile_toast("cube", label, ActionToastTone::Neutral);
            }
        }
        if close {
            self.mobile_ui.tool_settings_popover = None;
        }
    }

    fn mobile_box_select_banner(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let ease = ease_out_cubic(self.mobile_ui.anims.box_select);
        if ease <= 0.005 {
            return;
        }
        let portrait = screen.height() > screen.width();
        let base_y = if portrait { 90.0 } else { 52.0 };
        let top_y = screen.min.y + insets[1].max(6.0) + base_y - (1.0 - ease) * 14.0;
        egui::Area::new(egui::Id::new("mobile_box_select_banner"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, top_y))
            .interactable(self.mobile_ui.box_select_mode)
            .sense(if self.mobile_ui.box_select_mode { Sense::click_and_drag() } else { Sense::hover() })
            .show(ctx, |ui| {
                ui.multiply_opacity(ease);
                glass_frame(Margin::symmetric(12, 6), 16, 0.94).show(ui, |ui| {
                    let btn_h = 28.0;
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_min_height(btn_h);
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                        ui.spacing_mut().button_padding = Vec2::new(12.0, 4.0);
                        ui.label(RichText::new("Box Select: drag to select").size(12.5).color(theme::text()).strong());
                        let add_btn = egui::Button::new(
                            RichText::new(if self.mobile_ui.multi_select_add { "+ Add: ON" } else { "+ Add" })
                                .size(12.0)
                                .color(if self.mobile_ui.multi_select_add { theme::text_on(theme::accent()) } else { Color32::WHITE })
                                .strong(),
                        )
                        .fill(if self.mobile_ui.multi_select_add {
                            theme::accent()
                        } else {
                            glass_ink(20)
                        })
                        .corner_radius(11.0)
                        .min_size(Vec2::new(68.0, btn_h));
                        if ui.add(add_btn).clicked() {
                            android_bridge::haptic(HapticKind::Tick);
                            self.mobile_ui.multi_select_add = !self.mobile_ui.multi_select_add;
                        }
                        let done_btn = egui::Button::new(RichText::new("Done").size(12.0).color(theme::text_on(theme::success())).strong())
                            .fill(theme::success())
                            .corner_radius(11.0)
                            .min_size(Vec2::new(56.0, btn_h));
                        if ui.add(done_btn).clicked() {
                            android_bridge::haptic(HapticKind::Tick);
                            self.mobile_ui.box_select_mode = false;
                            self.mobile_ui.multi_select_add = false;
                        }
                    });
                });
            });
    }

    fn mobile_action_toast(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let Some((icon, text, tone, opacity, y_off)) = self.mobile_ui.action_toast.as_ref().and_then(|t| {
            let elapsed = t.shown_at.elapsed().as_secs_f32();
            action_toast_anim(elapsed, t.duration_s)
                .map(|(op, dy)| (t.icon, t.text.clone(), t.tone, op, dy))
        }) else {
            self.mobile_ui.action_toast = None;
            return;
        };
        ctx.request_repaint();
        if opacity <= 0.01 {
            return;
        }
        let portrait = screen.height() > screen.width();
        let box_banner_offset = if self.mobile_ui.box_select_mode || self.mobile_ui.anims.box_select > 0.05 {
            44.0
        } else {
            0.0
        };
        let tc_banner_offset = if self.live_banner_visible() { 44.0 } else { 0.0 };
        let base_y = if portrait { 90.0 } else { 52.0 };
        let top_y = screen.min.y + insets[1].max(6.0) + base_y + box_banner_offset + tc_banner_offset + y_off;
        let icon_color = match tone {
            ActionToastTone::Neutral => theme::accent(),
            ActionToastTone::Success => theme::success(),
            ActionToastTone::Warning => theme::warn(),
        };
        egui::Area::new(egui::Id::new("mobile_action_toast"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, top_y))
            .interactable(false)
            .show(ctx, |ui| {
                ui.multiply_opacity(opacity);
                glass_frame(Margin::symmetric(12, 6), 16, 0.94).show(ui, |ui| {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        rustudio_engine::ti::paint(ui.painter(), ir, icon, icon_color);
                        ui.label(
                            RichText::new(text)
                                .size(12.5)
                                .color(theme::text())
                                .strong(),
                        );
                    });
                });
            });
    }

    fn mobile_open_dropdown_popover(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let ease = ease_out_cubic(self.mobile_ui.anims.dropdown);
        let Some((dd_id, anchor)) = self
            .mobile_ui
            .open_dropdown
            .clone()
            .or_else(|| self.mobile_ui.anims.last_dropdown.clone())
        else {
            return;
        };
        if ease <= 0.005 {
            return;
        }
        let found = self.mobile_ui.layout.widgets.iter().find_map(|w| {
            let WidgetKind::Bar { items, .. } = &w.kind else { return None };
            items.iter().find_map(|it| match it {
                MenuItem::Dropdown { id, label, items, .. } if *id == dd_id => {
                    Some((label.clone(), items.clone()))
                }
                _ => None,
            })
        });
        let Some((label, items)) = found else {
            self.mobile_ui.open_dropdown = None;
            return;
        };

        let w = 204.0;
        let est_h = (items.len().max(1) as f32 * 34.0 + 44.0).min(300.0);
        let x = anchor.x.clamp(screen.min.x + insets[0].max(6.0), (screen.max.x - insets[2].max(6.0) - w).max(screen.min.x + 6.0));
        let y = if anchor.y + est_h > screen.max.y - insets[3].max(8.0) {
            (anchor.y - est_h - 48.0).max(screen.min.y + insets[1].max(6.0))
        } else {
            anchor.y
        };

        let mut picked: Option<MobileAction> = None;
        let mut close = false;
        egui::Area::new(egui::Id::new("mobile_custom_dropdown_popover"))
            .order(egui::Order::Tooltip)
            .fixed_pos(Pos2::new(x, y - (1.0 - ease) * 12.0))
            .interactable(self.mobile_ui.open_dropdown.is_some())
            .sense(if self.mobile_ui.open_dropdown.is_some() { Sense::click_and_drag() } else { Sense::hover() })
            .show(ctx, |ui| {
                ui.multiply_opacity(ease);
                glass_frame(Margin::same(8), 14, 0.96).show(ui, |ui| {
                    ui.set_width(w - 16.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&label).size(12.5).strong().color(theme::text()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_pill(ui, "x", 24.0, false, theme::text(), "Close").clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.separator();
                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                        if items.is_empty() {
                            ui.weak("Empty dropdown — edit in Customize UI.");
                        }
                        for act in &items {
                            let enabled = self.is_mobile_action_enabled(*act);
                            let active = enabled && self.is_mobile_action_active(*act);
                            let sense = if enabled { Sense::click() } else { Sense::hover() };
                            let (r, resp) = ui.allocate_exact_size(Vec2::new(w - 20.0, 30.0), sense);
                            let bg = if active {
                                theme::accent().gamma_multiply(0.85)
                            } else if enabled && resp.hovered() {
                                glass_ink(22)
                            } else if enabled {
                                glass_ink(10)
                            } else {
                                glass_ink(4)
                            };
                            ui.painter().rect_filled(r, 8.0, bg);
                            let icon_r = Rect::from_min_size(Pos2::new(r.min.x + 6.0, r.center().y - 9.0), Vec2::splat(18.0));
                            let icon_col = if active {
                                theme::text_on(bg)
                            } else {
                                Self::mobile_action_tint(*act, enabled)
                            };
                            rustudio_engine::ti::paint(ui.painter(), icon_r, self.mobile_action_icon(*act), icon_col);
                            let text_col = if active {
                                theme::text_on(bg)
                            } else if enabled {
                                Color32::WHITE
                            } else {
                                theme::text_dim().gamma_multiply(0.55)
                            };
                            ui.painter().text(
                                Pos2::new(r.min.x + 30.0, r.center().y),
                                Align2::LEFT_CENTER,
                                self.mobile_action_label(*act),
                                FontId::proportional(12.5),
                                text_col,
                            );
                            if !enabled {
                                if let Some(hint) = Self::mobile_action_disabled_hint(*act) {
                                    ui.painter().text(
                                        Pos2::new(r.max.x - 8.0, r.center().y),
                                        Align2::RIGHT_CENTER,
                                        hint,
                                        FontId::proportional(10.5),
                                        theme::text_dim().gamma_multiply(0.55),
                                    );
                                }
                            }
                            if enabled && resp.clicked() {
                                picked = Some(*act);
                                close = true;
                            }
                            ui.add_space(3.0);
                        }
                    });
                });
            });
        if let Some(act) = picked {
            self.execute_mobile_action(ctx, act);
        }
        if close {
            self.mobile_ui.open_dropdown = None;
        }
    }

    fn mobile_touch_context_popover(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let ease = ease_out_cubic(self.mobile_ui.anims.context);
        let Some(pop) = self
            .mobile_ui
            .context_popover
            .clone()
            .or_else(|| self.mobile_ui.anims.last_context.clone())
        else {
            return;
        };
        if ease <= 0.005 {
            return;
        }
        let w = 236.0;
        let est_h = if pop.hit_part.is_some() { 236.0 } else { 196.0 };
        // Position safely ABOVE the thumb so the user's finger doesn't occlude the menu.
        let x = (pop.screen_pos.x - w * 0.5)
            .clamp(screen.min.x + insets[0].max(8.0), (screen.max.x - insets[2].max(8.0) - w).max(screen.min.x + 8.0));
        let y = (pop.screen_pos.y - est_h - 28.0)
            .clamp(screen.min.y + insets[1].max(8.0) + 46.0, (screen.max.y - insets[3].max(8.0) - est_h).max(screen.min.y + 52.0));

        let mut close = false;
        let mut run_act: Option<MobileAction> = None;
        let mut save_sel_to_roblox = false;
        let mut insert_cls: Option<&'static str> = None;

        egui::Area::new(egui::Id::new("mobile_touch_context_popover"))
            .order(egui::Order::Tooltip)
            .fixed_pos(Pos2::new(x, y + (1.0 - ease) * 14.0))
            .interactable(self.mobile_ui.context_popover.is_some())
            .sense(if self.mobile_ui.context_popover.is_some() { Sense::click_and_drag() } else { Sense::hover() })
            .show(ctx, |ui| {
                ui.multiply_opacity(ease);
                glass_frame(Margin::same(10), 16, 0.96).show(ui, |ui| {
                    ui.set_width(w - 20.0);
                    if let Some(part_ref) = pop.hit_part {
                        let name = self
                            .game
                            .doc
                            .dom
                            .get_by_ref(part_ref)
                            .map(|i| i.name.clone())
                            .unwrap_or_else(|| "Part".into());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(name).size(13.0).strong().color(theme::text()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                    close = true;
                                }
                            });
                        });
                        ui.separator();
                        let actions = [
                            MobileAction::Focus,
                            MobileAction::Duplicate,
                            MobileAction::Anchor,
                            MobileAction::Lock,
                            MobileAction::Group,
                            MobileAction::Ungroup,
                            MobileAction::LocalSpace,
                            MobileAction::DrawerProps,
                        ];
                        egui::Grid::new("ctx_part_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 6.0))
                            .show(ui, |ui| {
                                for (i, act) in actions.iter().enumerate() {
                                    let enabled = self.is_mobile_action_enabled(*act)
                                        && !(*act == MobileAction::Group && self.selection_should_ungroup());
                                    let active = enabled && self.is_mobile_action_active(*act);
                                    let fill = if active {
                                        theme::accent()
                                    } else if enabled {
                                        glass_ink(16)
                                    } else {
                                        glass_ink(8)
                                    };
                                    let label = if *act == MobileAction::Group {
                                        act.label()
                                    } else {
                                        self.mobile_action_label(*act)
                                    };
                                    let text_col = if active && *act != MobileAction::Delete {
                                        theme::text_on(fill)
                                    } else if enabled {
                                        Color32::WHITE
                                    } else {
                                        Color32::WHITE.gamma_multiply(0.38)
                                    };
                                    let btn = egui::Button::new(
                                        RichText::new(label)
                                            .size(12.0)
                                            .color(text_col),
                                    )
                                    .fill(fill)
                                    .corner_radius(9.0);
                                    if ui
                                        .add_enabled_ui(enabled, |ui| ui.add_sized([102.0, 30.0], btn))
                                        .inner
                                        .clicked()
                                    {
                                        run_act = Some(*act);
                                        close = true;
                                    }
                                    if i % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                        ui.add_space(6.0);
                        let comment_btn = egui::Button::new(
                            RichText::new("Comments…")
                                .size(12.0)
                                .color(Color32::WHITE),
                        )
                        .fill(theme::accent())
                        .corner_radius(9.0);
                        if ui.add_sized([210.0, 30.0], comment_btn).clicked() {
                            self.part_comments.open_composer(part_ref);
                            close = true;
                        }
                        if !self.game.doc.selection.is_empty() {
                            ui.add_space(6.0);
                            let save_roblox_btn = egui::Button::new(
                                RichText::new("Save to Roblox…")
                                    .size(12.0)
                                    .color(Color32::WHITE),
                            )
                            .fill(glass_ink(20))
                            .corner_radius(9.0);
                            if ui.add_sized([210.0, 30.0], save_roblox_btn).clicked() {
                                save_sel_to_roblox = true;
                                close = true;
                            }
                        }
                        ui.add_space(6.0);
                        let del_btn = egui::Button::new(
                            RichText::new(MobileAction::Delete.label())
                                .size(12.0)
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgba_unmultiplied(210, 62, 58, 175))
                        .corner_radius(9.0);
                        if ui.add_sized([210.0, 30.0], del_btn).clicked() {
                            run_act = Some(MobileAction::Delete);
                            close = true;
                        }
                        let csg_acts: Vec<MobileAction> = [
                            MobileAction::Union,
                            MobileAction::Intersect,
                            MobileAction::Negate,
                            MobileAction::Separate,
                        ]
                        .into_iter()
                        .filter(|a| self.is_mobile_action_enabled(*a))
                        .collect();
                        if !csg_acts.is_empty() {
                            ui.add_space(4.0);
                            ui.separator();
                            ui.label(RichText::new("Solid Modeling").size(11.0).color(theme::text_dim()));
                            ui.add_space(2.0);
                            egui::Grid::new("ctx_part_csg_grid")
                                .num_columns(2)
                                .spacing(Vec2::new(6.0, 6.0))
                                .show(ui, |ui| {
                                    for (i, act) in csg_acts.iter().enumerate() {
                                        let fill = if *act == MobileAction::Negate {
                                            Color32::from_rgba_unmultiplied(205, 74, 74, 140)
                                        } else {
                                            Color32::from_rgba_unmultiplied(138, 92, 214, 145)
                                        };
                                        let btn = egui::Button::new(
                                            RichText::new(act.label()).size(12.0).color(Color32::WHITE),
                                        )
                                        .fill(fill)
                                        .corner_radius(9.0);
                                        if ui.add_sized([102.0, 28.0], btn).clicked() {
                                            run_act = Some(*act);
                                            close = true;
                                        }
                                        if i % 2 == 1 {
                                            ui.end_row();
                                        }
                                    }
                                });
                        }
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Insert Here").size(13.0).strong().color(theme::text()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                    close = true;
                                }
                            });
                        });
                        ui.separator();
                        let items = [
                            ("Block Part", "Part"),
                            ("Wedge", "WedgePart"),
                            ("Spawn", "SpawnLocation"),
                            ("Model", "Model"),
                            ("PointLight", "PointLight"),
                            ("Box Select", "__box_select__"),
                        ];
                        egui::Grid::new("ctx_empty_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 6.0))
                            .show(ui, |ui| {
                                for (i, (lbl, cls)) in items.iter().enumerate() {
                                    let btn = egui::Button::new(RichText::new(*lbl).size(12.0).color(Color32::WHITE))
                                        .fill(glass_ink(16))
                                        .corner_radius(9.0);
                                    if ui.add_sized([102.0, 30.0], btn).clicked() {
                                        insert_cls = Some(*cls);
                                        close = true;
                                    }
                                    if i % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(2.0);
                        egui::Grid::new("ctx_empty_toggles_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 6.0))
                            .show(ui, |ui| {
                                for act in [MobileAction::LocalSpace, MobileAction::GridSnap] {
                                    let active = self.is_mobile_action_active(act);
                                    let fill = if active { theme::accent() } else { glass_ink(16) };
                                    let btn = egui::Button::new(
                                        RichText::new(self.mobile_action_label(act))
                                            .size(12.0)
                                            .color(Color32::WHITE),
                                    )
                                    .fill(fill)
                                    .corner_radius(9.0);
                                    if ui.add_sized([102.0, 28.0], btn).clicked() {
                                        run_act = Some(act);
                                        close = true;
                                    }
                                }
                            });
                    }
                });
            });

        if let Some(act) = run_act {
            self.execute_mobile_action(ctx, act);
        }
        if save_sel_to_roblox {
            android_bridge::haptic(HapticKind::Click);
            self.save_selection_to_roblox();
        }
        if let Some(cls) = insert_cls {
            if cls == "__box_select__" {
                self.execute_mobile_action(ctx, MobileAction::BoxSelect);
            } else {
                android_bridge::haptic(HapticKind::Click);
                let parent = self
                    .game
                    .doc
                    .workspace()
                    .unwrap_or_else(|| self.game.doc.dom.root_ref());
                self.insert_class(cls, parent);
                // Place newly inserted BasePart right at the long-pressed world point,
                // honoring grid snapping when enabled.
                if matches!(cls, "Part" | "WedgePart" | "SpawnLocation") {
                    if let Some(&new_ref) = self.game.doc.selection.first() {
                        let p = pop.world_pos;
                        let inc = if self.game.snap_move { self.game.move_inc } else { 0.0 };
                        let half_y = match self.game.doc.prop(new_ref, "Size") {
                            Some(rbx_dom_weak::types::Variant::Vector3(v)) => v.y * 0.5,
                            _ => 0.5,
                        };
                        let cf = rustudio_core::math::Xform {
                            pos: Vec3::new(
                                rustudio_core::math::snap(p.x, inc),
                                p.y + half_y,
                                rustudio_core::math::snap(p.z, inc),
                            ),
                            rot: glam::Mat3::IDENTITY,
                        }
                        .to_cframe();
                        self.game.doc.set_prop_live(
                            new_ref,
                            rustudio_core::ukey!("CFrame"),
                            rbx_dom_weak::types::Variant::CFrame(cf),
                        );
                    }
                }
            }
        }
        if close {
            self.mobile_ui.context_popover = None;
        }
    }

    /// Direct-manipulation visual HUD Customizer: drag widgets anywhere, scale via
    /// corner handles, resize the joystick's touch capture box directly, add custom
    /// bars & dropdowns, switch presets, and export/import share codes.
    fn mobile_customizer_overlay(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4], portrait: bool) {
        let bounds = safe_bounds(screen, insets, 0.0);
        let fly_vp = if self.game.device.is_some() || !self.game.viewport_rect.is_positive() {
            screen
        } else {
            self.game.viewport_rect
        };
        let modal_blocking = self.mobile_ui.editing_items_widget_id.is_some()
            || self.mobile_ui.show_presets_modal
            || self.mobile_ui.show_share_modal;

        let mut fly_cfg = rustudio_core::rustudio_settings::fly_gizmos_settings();
        let mut fly_cfg_dirty = false;
        let mut fly_cfg_flush = false;

        let cust_ease = ease_out_cubic(self.mobile_ui.anims.customizer);
        // 1. Dotted 8dp alignment grid + interactive drag/scale handles on every HUD widget.
        egui::Area::new(egui::Id::new("mobile_customizer_canvas"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .interactable(!modal_blocking)
            .show(ctx, |ui| {
                ui.multiply_opacity(cust_ease);
                let (full_r, _) = ui.allocate_exact_size(screen.size(), Sense::hover());
                let p = ui.painter();
                // Subtle translucent tint & dotted alignment grid.
                p.rect_filled(full_r, 0.0, Color32::from_rgba_unmultiplied(10, 14, 22, 65));
                let step = 32.0;
                let dot_col = glass_ink(26);
                let mut gx = bounds[0];
                while gx <= bounds[2] {
                    let mut gy = bounds[1];
                    while gy <= bounds[3] {
                        p.circle_filled(Pos2::new(gx, gy), 1.0, dot_col);
                        gy += step;
                    }
                    gx += step;
                }
                // Center snap guides when snapping.
                if let Some(ref de) = self.mobile_ui.drag_edit {
                    let guide = Stroke::new(1.2, Color32::from_rgba_unmultiplied(56, 189, 248, 190));
                    if de.snapped_center_x {
                        let cx = screen.center().x;
                        p.line_segment([Pos2::new(cx, bounds[1]), Pos2::new(cx, bounds[3])], guide);
                    }
                    if de.snapped_center_y {
                        let cy = (bounds[1] + bounds[3]) * 0.5;
                        p.line_segment([Pos2::new(bounds[0], cy), Pos2::new(bounds[2], cy)], guide);
                    }
                }

                let widgets_snap = self.mobile_ui.layout.widgets.clone();
                for w in &widgets_snap {
                    let Some(&wrect) = self.mobile_ui.widget_rects.get(&w.id) else {
                        continue;
                    };
                    let selected = self.mobile_ui.selected_widget_id.as_deref() == Some(w.id.as_str());
                    let pl = w.placement(portrait);
                    let cur_scale = match w.kind {
                        WidgetKind::Joystick { .. } => fly_cfg
                            .profile(true, portrait)
                            .joy_scale
                            .unwrap_or(pl.scale),
                        WidgetKind::AltitudePad { .. } => fly_cfg
                            .profile(true, portrait)
                            .alt_scale
                            .unwrap_or(pl.scale),
                        _ => pl.scale,
                    };

                    // For Joystick & AltitudePad: draw independent 8-handle green Activation Zone.
                    let zone_key_label = match w.kind {
                        WidgetKind::Joystick { .. } => Some(("joystick_zone", "Joystick Zone")),
                        WidgetKind::AltitudePad { .. } => Some(("altitude_zone", "Altitude Zone")),
                        _ => None,
                    };
                    if let Some((zkey, zlbl)) = zone_key_label {
                        let tz = self
                            .mobile_ui
                            .widget_rects
                            .get(zkey)
                            .copied()
                            .unwrap_or_else(|| wrect.expand(12.0).intersect(fly_vp));
                        paint_zone_overlay(p, tz, selected, zlbl);
                        if selected && !modal_blocking {
                            let handle_defs = [
                                (ZoneDragEdge::NorthWest, Pos2::new(tz.min.x, tz.min.y), Vec2::splat(26.0)),
                                (ZoneDragEdge::NorthEast, Pos2::new(tz.max.x, tz.min.y), Vec2::splat(26.0)),
                                (ZoneDragEdge::SouthWest, Pos2::new(tz.min.x, tz.max.y), Vec2::splat(26.0)),
                                (ZoneDragEdge::SouthEast, Pos2::new(tz.max.x, tz.max.y), Vec2::splat(26.0)),
                                (ZoneDragEdge::North, Pos2::new(tz.center().x, tz.min.y), Vec2::new(34.0, 22.0)),
                                (ZoneDragEdge::South, Pos2::new(tz.center().x, tz.max.y), Vec2::new(34.0, 22.0)),
                                (ZoneDragEdge::West, Pos2::new(tz.min.x, tz.center().y), Vec2::new(22.0, 34.0)),
                                (ZoneDragEdge::East, Pos2::new(tz.max.x, tz.center().y), Vec2::new(22.0, 34.0)),
                            ];
                            for (i, (edge, h_pos, h_sz)) in handle_defs.into_iter().enumerate() {
                                let h_rect = Rect::from_center_size(h_pos, h_sz);
                                let h_resp = ui.interact(h_rect, ui.id().with(("tz_handle", &w.id, i)), Sense::drag());
                                if h_resp.hovered() {
                                    ctx.set_cursor_icon(zone_edge_cursor(edge));
                                }
                                if h_resp.drag_started() {
                                    if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
                                        android_bridge::haptic(HapticKind::Click);
                                        self.mobile_ui.drag_edit = Some(HudDragEdit {
                                            widget_id: w.id.clone(),
                                            kind: EditDragKind::Zone(edge),
                                            start_pointer: ptr,
                                            start_rect: wrect,
                                            start_zone: tz,
                                            start_scale: cur_scale,
                                            snapped_center_x: false,
                                            snapped_center_y: false,
                                        });
                                    }
                                }
                            }
                            // Free zone body move (only when dragging outside the control itself).
                            let z_resp = ui.interact(tz, ui.id().with(("tz_move", &w.id)), Sense::drag());
                            if z_resp.drag_started() {
                                if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
                                    if !wrect.expand(4.0).contains(ptr) {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.mobile_ui.drag_edit = Some(HudDragEdit {
                                            widget_id: w.id.clone(),
                                            kind: EditDragKind::Zone(ZoneDragEdge::Move),
                                            start_pointer: ptr,
                                            start_rect: wrect,
                                            start_zone: tz,
                                            start_scale: cur_scale,
                                            snapped_center_x: false,
                                            snapped_center_y: false,
                                        });
                                    }
                                }
                            }
                        }
                    }

                    // Widget selection frame & direct Move drag.
                    let stroke_col = if selected {
                        theme::select()
                    } else if pl.visible {
                        glass_ink(115)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 140, 120, 110)
                    };
                    p.rect_stroke(wrect.expand(2.0), 10.0, Stroke::new(if selected { 2.2 } else { 1.2 }, stroke_col), egui::StrokeKind::Outside);
                    if selected {
                        let tag_pos = Pos2::new(wrect.min.x, (wrect.min.y - 16.0).max(bounds[1]));
                        p.text(tag_pos, Align2::LEFT_TOP, &w.name, FontId::proportional(10.5), theme::select());
                    }

                    if !modal_blocking {
                        let m_resp = ui.interact(wrect.expand(4.0), ui.id().with(("move_w", &w.id)), Sense::click_and_drag());
                        if m_resp.clicked() || m_resp.drag_started() {
                            if self.mobile_ui.selected_widget_id.as_deref() != Some(w.id.as_str()) {
                                android_bridge::haptic(HapticKind::Tick);
                                self.mobile_ui.selected_widget_id = Some(w.id.clone());
                            }
                        }
                        if m_resp.drag_started() {
                            if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
                                self.mobile_ui.drag_edit = Some(HudDragEdit {
                                    widget_id: w.id.clone(),
                                    kind: EditDragKind::Move,
                                    start_pointer: ptr,
                                    start_rect: wrect,
                                    start_zone: Rect::NOTHING,
                                    start_scale: cur_scale,
                                    snapped_center_x: false,
                                    snapped_center_y: false,
                                });
                            }
                        }

                        // Bottom-right circular Scale handle on the selected widget!
                        if selected {
                            let s_pos = Pos2::new(wrect.max.x + 2.0, wrect.max.y + 2.0);
                            let s_rect = Rect::from_center_size(s_pos, Vec2::splat(26.0));
                            let s_resp = ui.interact(s_rect, ui.id().with(("scale_w", &w.id)), Sense::drag());
                            p.circle_filled(s_pos, 11.0, theme::accent());
                            p.circle_stroke(s_pos, 11.0, Stroke::new(1.5, Color32::WHITE));
                            rustudio_engine::ti::paint(p, Rect::from_center_size(s_pos, Vec2::splat(13.0)), "arrows-diagonal", Color32::WHITE);
                            if s_resp.drag_started() {
                                if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
                                    android_bridge::haptic(HapticKind::Click);
                                    self.mobile_ui.drag_edit = Some(HudDragEdit {
                                        widget_id: w.id.clone(),
                                        kind: EditDragKind::Scale,
                                        start_pointer: ptr,
                                        start_rect: wrect,
                                        start_zone: Rect::NOTHING,
                                        start_scale: cur_scale,
                                        snapped_center_x: false,
                                        snapped_center_y: false,
                                    });
                                }
                            }
                        }
                    }
                }

                // Process active direct-manipulation drag/scale/zone resize.
                if let Some(mut de) = self.mobile_ui.drag_edit.take() {
                    let down = ctx.input(|i| i.pointer.primary_down());
                    if down {
                        if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
                            let delta = ptr - de.start_pointer;
                            let is_joy = de.widget_id == "joystick";
                            let is_alt = de.widget_id == "altitude";
                            match de.kind {
                                EditDragKind::Move => {
                                    let mut nx = de.start_rect.min.x + delta.x;
                                    let mut ny = de.start_rect.min.y + delta.y;
                                    // Snap to 8dp grid for bars; smooth/grid for gizmos.
                                    if !is_joy && !is_alt {
                                        nx = (nx / 8.0).round() * 8.0;
                                        ny = (ny / 8.0).round() * 8.0;
                                    }
                                    // Magnetic center snap!
                                    let cx_target = screen.center().x - de.start_rect.width() * 0.5;
                                    let cy_target = (bounds[1] + bounds[3] - de.start_rect.height()) * 0.5;
                                    let snap_cx = (nx - cx_target).abs() < 12.0;
                                    let snap_cy = (ny - cy_target).abs() < 12.0;
                                    if snap_cx {
                                        nx = cx_target;
                                        if !de.snapped_center_x {
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                    }
                                    if snap_cy {
                                        ny = cy_target;
                                        if !de.snapped_center_y {
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                    }
                                    de.snapped_center_x = snap_cx;
                                    de.snapped_center_y = snap_cy;
                                    if is_joy || is_alt {
                                        let w = de.start_rect.width();
                                        let h = de.start_rect.height();
                                        let cx = (nx + w * 0.5).clamp(fly_vp.min.x, fly_vp.max.x);
                                        let cy = (ny + h * 0.5).clamp(fly_vp.min.y, fly_vp.max.y);
                                        let nx_norm = ((cx - fly_vp.min.x) / fly_vp.width().max(1.0)).clamp(0.0, 1.0);
                                        let ny_norm = ((cy - fly_vp.min.y) / fly_vp.height().max(1.0)).clamp(0.0, 1.0);
                                        let ov = fly_cfg.profile_mut(true, portrait);
                                        if is_joy {
                                            ov.joy_pos_x = Some(nx_norm);
                                            ov.joy_pos_y = Some(ny_norm);
                                        } else {
                                            ov.alt_pos_x = Some(nx_norm);
                                            ov.alt_pos_y = Some(ny_norm);
                                        }
                                        fly_cfg_dirty = true;
                                    }
                                    if let Some(w) = self.mobile_ui.layout.widget_mut(&de.widget_id) {
                                        let pl_mut = w.placement_mut(portrait);
                                        pl_mut.set_from_top_left(
                                            bounds,
                                            [nx, ny],
                                            [de.start_rect.width(), de.start_rect.height()],
                                        );
                                        if snap_cx {
                                            pl_mut.anchor_h = rustudio_core::mobile_layout::AnchorH::Center;
                                            pl_mut.offset_x = 0.0;
                                        } else if pl_mut.anchor_h == rustudio_core::mobile_layout::AnchorH::Center {
                                            pl_mut.offset_x = (nx + de.start_rect.width() * 0.5) - screen.center().x;
                                        }
                                    }
                                }
                                EditDragKind::Scale => {
                                    let d = (delta.x + delta.y) * 0.006;
                                    let next = if is_joy || is_alt {
                                        (de.start_scale + d).clamp(0.20, 8.0)
                                    } else {
                                        (de.start_scale + d).clamp(0.35, 3.0)
                                    };
                                    let snapped = (next * 20.0).round() / 20.0;
                                    if is_joy {
                                        fly_cfg.profile_mut(true, portrait).joy_scale = Some(snapped);
                                        fly_cfg_dirty = true;
                                    } else if is_alt {
                                        fly_cfg.profile_mut(true, portrait).alt_scale = Some(snapped);
                                        fly_cfg_dirty = true;
                                    }
                                    if let Some(w) = self.mobile_ui.layout.widget_mut(&de.widget_id) {
                                        w.placement_mut(portrait).scale = snapped;
                                    }
                                }
                                EditDragKind::Zone(edge) => {
                                    let next_r = apply_zone_drag(de.start_zone, edge, delta, fly_vp);
                                    let next_z = rect_to_fly_zone(next_r, fly_vp);
                                    let ov = fly_cfg.profile_mut(true, portrait);
                                    if is_joy {
                                        ov.joy_zone = Some(next_z);
                                    } else if is_alt {
                                        ov.alt_zone = Some(next_z);
                                    }
                                    fly_cfg_dirty = true;
                                }
                            }
                        }
                        self.mobile_ui.drag_edit = Some(de);
                    } else {
                        fly_cfg_flush = true;
                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                    }
                }
            });

        // 2. Top Customizer Action Bar (positioned cleanly below the top-row widgets
        //    so users can freely grab and move Top Bar / Tools Bar / Play Pill!).
        let top_y = screen.min.y + insets[1].max(6.0) + if portrait { 94.0 } else { 48.0 };
        egui::Area::new(egui::Id::new("mobile_customizer_topbar"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, top_y))
            .show(ctx, |ui| {
                glass_frame(Margin::symmetric(8, 5), 16, 0.96).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                        let chip = |ui: &mut egui::Ui, lbl: &str, fill: Color32| {
                            ui.add(
                                egui::Button::new(RichText::new(lbl).size(11.5).color(theme::text_on(fill)).strong())
                                    .fill(fill)
                                    .corner_radius(10.0),
                            )
                            .clicked()
                        };
                        let neutral = glass_ink(20);
                        if chip(ui, "+ Bar", neutral) {
                            android_bridge::haptic(HapticKind::Click);
                            let id = self.mobile_ui.layout.next_custom_id("bar");
                            self.mobile_ui.layout.widgets.push(rustudio_core::mobile_layout::HudWidget {
                                id: id.clone(),
                                name: "Custom Bar".into(),
                                kind: WidgetKind::Bar {
                                    horizontal_landscape: true,
                                    horizontal_portrait: true,
                                    show_labels_portrait: false,
                                    only_when_selected: false,
                                    items: vec![
                                        MenuItem::Action { action: MobileAction::Duplicate },
                                        MenuItem::Action { action: MobileAction::CycleSnapStep },
                                        MenuItem::Action { action: MobileAction::ToggleGrid },
                                    ],
                                },
                                landscape: WidgetPlacement::new(rustudio_core::mobile_layout::AnchorH::Center, rustudio_core::mobile_layout::AnchorV::Center, 0.0, 0.0),
                                portrait: WidgetPlacement::new(rustudio_core::mobile_layout::AnchorH::Center, rustudio_core::mobile_layout::AnchorV::Center, 0.0, 0.0),
                                opacity: 0.88,
                                removable: true,
                            });
                            self.mobile_ui.layout.sanitize();
                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                            self.mobile_ui.selected_widget_id = Some(id.clone());
                            self.mobile_ui.editing_items_widget_id = Some(id);
                        }
                        if chip(ui, "+ Dropdown", neutral) {
                            android_bridge::haptic(HapticKind::Click);
                            let id = self.mobile_ui.layout.next_custom_id("ddbar");
                            let dd_id = format!("dd_{id}");
                            self.mobile_ui.layout.widgets.push(rustudio_core::mobile_layout::HudWidget {
                                id: id.clone(),
                                name: "Dropdown".into(),
                                kind: WidgetKind::Bar {
                                    horizontal_landscape: true,
                                    horizontal_portrait: true,
                                    show_labels_portrait: false,
                                    only_when_selected: false,
                                    items: vec![MenuItem::Dropdown {
                                        id: dd_id.clone(),
                                        label: "Quick".into(),
                                        icon: "sparkles".into(),
                                        items: vec![
                                            MobileAction::Insert,
                                            MobileAction::Duplicate,
                                            MobileAction::Group,
                                            MobileAction::ToggleGrid,
                                        ],
                                    }],
                                },
                                landscape: WidgetPlacement::new(rustudio_core::mobile_layout::AnchorH::Center, rustudio_core::mobile_layout::AnchorV::Center, 0.0, 0.0),
                                portrait: WidgetPlacement::new(rustudio_core::mobile_layout::AnchorH::Center, rustudio_core::mobile_layout::AnchorV::Center, 0.0, 0.0),
                                opacity: 0.88,
                                removable: true,
                            });
                            self.mobile_ui.layout.sanitize();
                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                            self.mobile_ui.selected_widget_id = Some(id.clone());
                            self.mobile_ui.editing_items_widget_id = Some(id);
                            self.mobile_ui.editing_dropdown_id = Some(dd_id);
                        }
                        if chip(ui, "Presets", neutral) {
                            android_bridge::haptic(HapticKind::Tick);
                            self.mobile_ui.show_presets_modal = true;
                        }
                        if chip(ui, "Share / Import", Color32::from_rgb(76, 86, 175)) {
                            android_bridge::haptic(HapticKind::Tick);
                            self.mobile_ui.show_share_modal = true;
                            self.mobile_ui.share_status = None;
                        }
                        if chip(ui, "Reset", Color32::from_rgba_unmultiplied(190, 66, 62, 180)) {
                            android_bridge::haptic(HapticKind::Heavy);
                            self.mobile_ui.layout_undo = Some(self.mobile_ui.layout.clone());
                            // Keep Desktop UI's independent movement gizmo config intact.
                            let saved_desktop_fly = self.mobile_ui.layout.desktop_fly.clone();
                            self.mobile_ui.layout = MobileLayoutConfig::default_ergonomic();
                            self.mobile_ui.layout.desktop_fly = saved_desktop_fly;
                            self.mobile_ui.play_pill_pos = None;
                            *fly_cfg.profile_mut(true, portrait) =
                                rustudio_core::rustudio_settings::FlyGizmoOverrides::default();
                            fly_cfg_dirty = true;
                            fly_cfg_flush = true;
                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                        }
                        if chip(ui, "Done", theme::success()) {
                            android_bridge::haptic(HapticKind::Click);
                            self.mobile_ui.customize_mode = false;
                            self.mobile_ui.selected_widget_id = None;
                            self.mobile_ui.drag_edit = None;
                            fly_cfg_flush = true;
                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                        }
                    });
                });
            });

        // 3. Selected Widget Inspector Strip (bottom center, compact).
        if let Some(sel_id) = self.mobile_ui.selected_widget_id.clone() {
            if let Some(w_clone) = self.mobile_ui.layout.widget(&sel_id).cloned() {
                let bottom_y = insets[3].max(8.0);
                let is_joy = matches!(w_clone.kind, WidgetKind::Joystick { .. });
                let is_alt = matches!(w_clone.kind, WidgetKind::AltitudePad { .. });
                egui::Area::new(egui::Id::new("mobile_customizer_inspector"))
                    .order(egui::Order::Tooltip)
                    .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -bottom_y))
                    .show(ctx, |ui| {
                        glass_frame(Margin::symmetric(10, 6), 16, 0.96).show(ui, |ui| {
                            ui.set_max_width((screen.width() - 24.0).clamp(240.0, 560.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                let pl = w_clone.placement(portrait);
                                ui.label(RichText::new(&w_clone.name).size(12.0).strong().color(theme::select()));

                                if is_joy || is_alt {
                                    let ov = fly_cfg.profile_mut(true, portrait);
                                    let mut sc = if is_joy {
                                        ov.joy_scale.unwrap_or(pl.scale)
                                    } else {
                                        ov.alt_scale.unwrap_or(pl.scale)
                                    } * 100.0;
                                    ui.label(RichText::new("Size").size(11.0).color(theme::text_dim()));
                                    if ui
                                        .add(egui::DragValue::new(&mut sc).range(20.0..=800.0).speed(1.5).suffix("%").fixed_decimals(0))
                                        .changed()
                                    {
                                        let s = (sc / 100.0).clamp(0.20, 8.0);
                                        if is_joy {
                                            ov.joy_scale = Some(s);
                                        } else {
                                            ov.alt_scale = Some(s);
                                        }
                                        fly_cfg_dirty = true;
                                        fly_cfg_flush = true;
                                    }
                                    let mut op = if is_joy {
                                        ov.joy_opacity.unwrap_or(w_clone.opacity)
                                    } else {
                                        ov.alt_opacity.unwrap_or(w_clone.opacity)
                                    } * 100.0;
                                    ui.label(RichText::new("Alpha").size(11.0).color(theme::text_dim()));
                                    if ui
                                        .add(egui::DragValue::new(&mut op).range(0.0..=100.0).speed(1.0).suffix("%").fixed_decimals(0))
                                        .changed()
                                    {
                                        let o = (op / 100.0).clamp(0.0, 1.0);
                                        if is_joy {
                                            ov.joy_opacity = Some(o);
                                        } else {
                                            ov.alt_opacity = Some(o);
                                        }
                                        fly_cfg_dirty = true;
                                        fly_cfg_flush = true;
                                    }
                                } else {
                                    ui.label(RichText::new(format!("{:.0}%", pl.scale * 100.0)).size(11.0).color(theme::text_dim()));
                                }

                                if matches!(w_clone.kind, WidgetKind::Bar { .. }) {
                                    if ui.small_button("Edit Items").clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.mobile_ui.editing_items_widget_id = Some(sel_id.clone());
                                        self.mobile_ui.editing_dropdown_id = None;
                                    }
                                    if ui.small_button("H / V").clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        if let Some(w) = self.mobile_ui.layout.widget_mut(&sel_id) {
                                            if let WidgetKind::Bar { horizontal_landscape, horizontal_portrait, .. } = &mut w.kind {
                                                if portrait {
                                                    *horizontal_portrait = !*horizontal_portrait;
                                                } else {
                                                    *horizontal_landscape = !*horizontal_landscape;
                                                }
                                            }
                                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                        }
                                    }
                                }

                                if let WidgetKind::Joystick { dynamic, .. } = w_clone.kind {
                                    if ui.small_button(if dynamic { "Dynamic: ON" } else { "Dynamic: OFF" }).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        if let Some(w) = self.mobile_ui.layout.widget_mut(&sel_id) {
                                            if let WidgetKind::Joystick { dynamic: d, .. } = &mut w.kind {
                                                *d = !*d;
                                            }
                                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                        }
                                    }
                                    let classic_on = rustudio_core::rustudio_settings::classic_thumbstick();
                                    if ui.small_button(if classic_on { "Classic: ON" } else { "Classic: OFF" }).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        rustudio_core::rustudio_settings::set_classic_thumbstick(!classic_on);
                                    }
                                }

                                if let WidgetKind::AltitudePad { horizontal, .. } = w_clone.kind {
                                    if ui.small_button(if horizontal { "Layout: Row" } else { "Layout: Col" }).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        if let Some(w) = self.mobile_ui.layout.widget_mut(&sel_id) {
                                            if let WidgetKind::AltitudePad { horizontal: h, .. } = &mut w.kind {
                                                *h = !*h;
                                            }
                                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                        }
                                    }
                                }

                                if ui.small_button(if pl.visible { "Hide" } else { "Show" }).clicked() {
                                    android_bridge::haptic(HapticKind::Tick);
                                    if let Some(w) = self.mobile_ui.layout.widget_mut(&sel_id) {
                                        w.placement_mut(portrait).visible = !pl.visible;
                                        self.mobile_ui.layout.sanitize();
                                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                    }
                                }

                                if !is_joy && !is_alt && ui.small_button(format!("Alpha {:.0}%", w_clone.opacity * 100.0)).clicked() {
                                    android_bridge::haptic(HapticKind::Tick);
                                    if let Some(w) = self.mobile_ui.layout.widget_mut(&sel_id) {
                                        w.opacity = if w.opacity > 0.85 {
                                            0.55
                                        } else if w.opacity > 0.65 {
                                            0.95
                                        } else {
                                            0.75
                                        };
                                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                    }
                                }

                                if w_clone.removable && ui.small_button(RichText::new("Delete").color(theme::error())).clicked() {
                                    android_bridge::haptic(HapticKind::Heavy);
                                    self.mobile_ui.layout.widgets.retain(|w| w.id != sel_id);
                                    self.mobile_ui.selected_widget_id = None;
                                    android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                }
                            });

                            // Independent Zone W / H / X / Y controls for Joystick & Altitude Pad.
                            if is_joy || is_alt {
                                let zkey = if is_joy { "joystick_zone" } else { "altitude_zone" };
                                let cur_z_rect = self
                                    .mobile_ui
                                    .widget_rects
                                    .get(zkey)
                                    .copied()
                                    .unwrap_or_else(|| {
                                        self.mobile_ui
                                            .widget_rects
                                            .get(&sel_id)
                                            .copied()
                                            .unwrap_or(fly_vp)
                                            .expand(12.0)
                                            .intersect(fly_vp)
                                    });
                                let ov = fly_cfg.profile_mut(true, portrait);
                                let cur_z = if is_joy {
                                    ov.joy_zone.unwrap_or_else(|| rect_to_fly_zone(cur_z_rect, fly_vp))
                                } else {
                                    ov.alt_zone.unwrap_or_else(|| rect_to_fly_zone(cur_z_rect, fly_vp))
                                };
                                let mut zw = cur_z.w * 100.0;
                                let mut zh = cur_z.h * 100.0;
                                let mut zx = cur_z.x * 100.0;
                                let mut zy = cur_z.y * 100.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                                    ui.label(RichText::new("Zone").size(11.0).color(Color32::from_rgb(80, 230, 138)));
                                    ui.label(RichText::new("W").size(10.5).color(theme::text_dim()));
                                    let rw = ui.add(egui::DragValue::new(&mut zw).range(2.0..=100.0).speed(0.5).suffix("%").fixed_decimals(0));
                                    ui.label(RichText::new("H").size(10.5).color(theme::text_dim()));
                                    let rh = ui.add(egui::DragValue::new(&mut zh).range(2.0..=100.0).speed(0.5).suffix("%").fixed_decimals(0));
                                    ui.label(RichText::new("X").size(10.5).color(theme::text_dim()));
                                    let rx = ui.add(egui::DragValue::new(&mut zx).range(0.0..=100.0).speed(0.5).suffix("%").fixed_decimals(0));
                                    ui.label(RichText::new("Y").size(10.5).color(theme::text_dim()));
                                    let ry = ui.add(egui::DragValue::new(&mut zy).range(0.0..=100.0).speed(0.5).suffix("%").fixed_decimals(0));
                                    if rw.changed() || rh.changed() || rx.changed() || ry.changed() {
                                        let next = rustudio_core::rustudio_settings::FlyZoneRect {
                                            x: zx / 100.0,
                                            y: zy / 100.0,
                                            w: zw / 100.0,
                                            h: zh / 100.0,
                                        }
                                        .sanitized();
                                        if is_joy {
                                            ov.joy_zone = Some(next);
                                        } else {
                                            ov.alt_zone = Some(next);
                                        }
                                        fly_cfg_dirty = true;
                                        fly_cfg_flush = true;
                                    }
                                    if ui.small_button("Reset Zone").clicked() {
                                        if is_joy {
                                            ov.joy_zone = None;
                                        } else {
                                            ov.alt_zone = None;
                                        }
                                        fly_cfg_dirty = true;
                                        fly_cfg_flush = true;
                                    }
                                });
                            }
                        });
                    });
            }
        }

        if fly_cfg_dirty {
            if fly_cfg_flush {
                rustudio_core::rustudio_settings::set_fly_gizmos_settings(fly_cfg);
            } else {
                rustudio_core::rustudio_settings::set_fly_gizmos_settings_unflushed(fly_cfg);
            }
        } else if fly_cfg_flush {
            rustudio_core::rustudio_settings::flush();
        }
    }

    fn mobile_items_editor_modal(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let Some(wid) = self.mobile_ui.editing_items_widget_id.clone() else {
            return;
        };
        let modal_w = (screen.width() - insets[0] - insets[2] - 24.0).clamp(280.0, 440.0);
        let modal_h = (screen.height() - insets[1] - insets[3] - 48.0).clamp(260.0, 500.0);
        let mut close = false;
        let mut changed = false;

        egui::Area::new(egui::Id::new("mobile_items_editor_modal"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                glass_frame(Margin::same(12), 16, 0.98).show(ui, |ui| {
                    ui.set_min_size(Vec2::new(modal_w - 24.0, modal_h - 24.0));
                    ui.set_max_size(Vec2::new(modal_w - 24.0, modal_h - 24.0));

                    let Some(w) = self.mobile_ui.layout.widget_mut(&wid) else {
                        close = true;
                        return;
                    };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Edit Menu:").size(13.5).strong());
                        ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(140.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_pill(ui, "x", 24.0, false, theme::text(), "Close").clicked() {
                                close = true;
                            }
                            if ui.button("Done").clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.separator();

                    let WidgetKind::Bar { items, .. } = &mut w.kind else {
                        close = true;
                        return;
                    };

                    // If editing a specific dropdown inside this bar, show its inner action editor!
                    if let Some(dd_id) = self.mobile_ui.editing_dropdown_id.clone() {
                        if let Some(MenuItem::Dropdown { label, icon, items: ditems, .. }) = items
                            .iter_mut()
                            .find(|it| matches!(it, MenuItem::Dropdown { id, .. } if *id == dd_id))
                        {
                            ui.horizontal(|ui| {
                                if ui.small_button("< Back to Bar").clicked() {
                                    self.mobile_ui.editing_dropdown_id = None;
                                }
                                ui.label(RichText::new("Dropdown:").strong());
                                if ui.add(egui::TextEdit::singleline(label).desired_width(110.0)).changed() {
                                    changed = true;
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Icon:").small().weak());
                                for &ic in ALLOWED_CUSTOM_ICONS.iter().take(10) {
                                    if icon_pill(ui, ic, 24.0, icon == ic, theme::text(), ic).clicked() {
                                        *icon = ic.to_string();
                                        changed = true;
                                    }
                                }
                            });
                            ui.separator();
                            egui::ScrollArea::vertical().max_height(modal_h - 170.0).show(ui, |ui| {
                                ui.label(RichText::new("Dropdown Items:").size(12.0).strong());
                                let mut move_up = None;
                                let mut move_dn = None;
                                let mut rem = None;
                                for (idx, act) in ditems.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        ui.label(act.label());
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if icon_pill(ui, "x", 22.0, false, theme::error(), "Remove").clicked() { rem = Some(idx); }
                                            if idx + 1 < ditems.len() && icon_pill(ui, "chevron-down", 22.0, false, theme::text(), "Move Down").clicked() { move_dn = Some(idx); }
                                            if idx > 0 && icon_pill(ui, "chevron-up", 22.0, false, theme::text(), "Move Up").clicked() { move_up = Some(idx); }
                                        });
                                    });
                                }
                                if let Some(i) = move_up { ditems.swap(i, i - 1); changed = true; }
                                if let Some(i) = move_dn { ditems.swap(i, i + 1); changed = true; }
                                if let Some(i) = rem { ditems.remove(i); changed = true; }

                                ui.separator();
                                ui.label(RichText::new("Tap to Add Action:").size(12.0).strong());
                                ui.horizontal_wrapped(|ui| {
                                    for &act in MobileAction::ALL {
                                        if ui.small_button(format!("+ {}", act.label())).clicked() {
                                            if !ditems.contains(&act) {
                                                ditems.push(act);
                                                changed = true;
                                                android_bridge::haptic(HapticKind::Tick);
                                            }
                                        }
                                    }
                                });
                            });
                            if changed {
                                self.mobile_ui.layout.sanitize();
                                android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                            }
                            return;
                        } else {
                            self.mobile_ui.editing_dropdown_id = None;
                        }
                    }

                    // Main bar items list + Add Action / New Dropdown / Separator.
                    egui::ScrollArea::vertical().max_height(modal_h - 110.0).show(ui, |ui| {
                        ui.label(RichText::new("Current Items (reorder or remove):").size(12.0).strong());
                        let mut move_up = None;
                        let mut move_dn = None;
                        let mut rem = None;
                        let mut open_dd = None;
                        for (idx, it) in items.iter().enumerate() {
                            ui.horizontal(|ui| {
                                match it {
                                    MenuItem::Action { action } => {
                                        ui.label(format!("• {}", action.label()));
                                    }
                                    MenuItem::Dropdown { id, label, items: d, .. } => {
                                        ui.label(RichText::new(format!("Dropdown: {} ({} items)", label, d.len())).color(theme::select()));
                                        if ui.small_button("Edit").clicked() {
                                            open_dd = Some(id.clone());
                                        }
                                    }
                                    MenuItem::Separator => {
                                        ui.weak("--- Separator ---");
                                    }
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if icon_pill(ui, "x", 22.0, false, theme::error(), "Remove").clicked() { rem = Some(idx); }
                                    if idx + 1 < items.len() && icon_pill(ui, "chevron-down", 22.0, false, theme::text(), "Move Down").clicked() { move_dn = Some(idx); }
                                    if idx > 0 && icon_pill(ui, "chevron-up", 22.0, false, theme::text(), "Move Up").clicked() { move_up = Some(idx); }
                                });
                            });
                        }
                        if let Some(i) = move_up { items.swap(i, i - 1); changed = true; }
                        if let Some(i) = move_dn { items.swap(i, i + 1); changed = true; }
                        if let Some(i) = rem { items.remove(i); changed = true; }
                        if let Some(id) = open_dd { self.mobile_ui.editing_dropdown_id = Some(id); }

                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui.button("+ New Dropdown").clicked() {
                                let dd_id = format!("dd_{}", items.len() + 1);
                                items.push(MenuItem::Dropdown {
                                    id: dd_id.clone(),
                                    label: "Menu".into(),
                                    icon: "layout-grid".into(),
                                    items: vec![MobileAction::Duplicate, MobileAction::Group],
                                });
                                self.mobile_ui.editing_dropdown_id = Some(dd_id);
                                changed = true;
                                android_bridge::haptic(HapticKind::Click);
                            }
                            if ui.button("+ Separator").clicked() {
                                items.push(MenuItem::Separator);
                                changed = true;
                                android_bridge::haptic(HapticKind::Tick);
                            }
                        });

                        ui.add_space(6.0);
                        ui.label(RichText::new("Add Action:").size(12.0).strong());
                        let cats = ["Tools", "Edit", "Panels", "Camera", "Studio"];
                        ui.horizontal_wrapped(|ui| {
                            for (ci, c) in cats.iter().enumerate() {
                                if ui.selectable_label(self.mobile_ui.add_action_category == ci, *c).clicked() {
                                    self.mobile_ui.add_action_category = ci;
                                }
                            }
                        });
                        let active_cat = cats[self.mobile_ui.add_action_category.min(cats.len() - 1)];
                        ui.horizontal_wrapped(|ui| {
                            for &act in MobileAction::ALL.iter().filter(|a| a.category() == active_cat) {
                                if ui.small_button(format!("+ {}", act.label())).clicked() {
                                    items.push(MenuItem::Action { action: act });
                                    changed = true;
                                    android_bridge::haptic(HapticKind::Tick);
                                }
                            }
                        });
                    });
                });
            });

        if changed {
            self.mobile_ui.layout.sanitize();
            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
        }
        if close {
            self.mobile_ui.editing_items_widget_id = None;
            self.mobile_ui.editing_dropdown_id = None;
        }
    }

    fn mobile_presets_modal(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let w = (screen.width() - insets[0] - insets[2] - 32.0).clamp(260.0, 380.0);
        let mut close = false;
        egui::Area::new(egui::Id::new("mobile_presets_modal"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                glass_frame(Margin::same(12), 16, 0.98).show(ui, |ui| {
                    ui.set_width(w - 24.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Starter Layout Presets").size(14.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.separator();
                    for &preset in LayoutPreset::ALL {
                        let btn = egui::Button::new(
                            RichText::new(format!("{}\n{}", preset.name(), preset.description())).size(12.0).color(theme::text()),
                        )
                        .fill(glass_ink(12))
                        .corner_radius(10.0);
                        if ui.add_sized([w - 28.0, 48.0], btn).clicked() {
                            android_bridge::haptic(HapticKind::Click);
                            self.mobile_ui.layout_undo = Some(self.mobile_ui.layout.clone());
                            let saved_desktop_fly = self.mobile_ui.layout.desktop_fly.clone();
                            self.mobile_ui.layout = preset.build();
                            self.mobile_ui.layout.desktop_fly = saved_desktop_fly;
                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                            close = true;
                        }
                        ui.add_space(4.0);
                    }
                });
            });
        if close {
            self.mobile_ui.show_presets_modal = false;
        }
    }

    fn mobile_share_modal(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let w = (screen.width() - insets[0] - insets[2] - 24.0).clamp(280.0, 440.0);
        let max_h = (screen.height() - insets[1] - insets[3] - 48.0).clamp(280.0, 480.0);
        let mut close = false;

        egui::Area::new(egui::Id::new("mobile_share_modal"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                glass_frame(Margin::same(12), 16, 0.98).show(ui, |ui| {
                    ui.set_width(w - 24.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Export & Safe Import Layout").size(14.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.separator();

                    egui::ScrollArea::vertical().max_height(max_h - 60.0).show(ui, |ui| {
                        // Export section
                        ui.label(RichText::new("Export & Share").size(12.5).strong().color(theme::select()));
                        ui.horizontal(|ui| {
                            ui.label("Name:");
                            ui.add(egui::TextEdit::singleline(&mut self.mobile_ui.layout.name).desired_width(150.0));
                        });
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Copy Share Code").clicked() {
                                match self.mobile_ui.layout.encode_share_code() {
                                    Ok(code) => {
                                        ctx.copy_text(code.clone());
                                        android_bridge::clipboard_set(&code);
                                        android_bridge::haptic(HapticKind::Double);
                                        self.mobile_ui.share_status = Some(format!("Copied RSTUI1 share code ({} chars)!", code.len()));
                                    }
                                    Err(e) => self.mobile_ui.share_status = Some(e),
                                }
                            }
                            if ui.button("Share…").clicked() {
                                match self.mobile_ui.layout.encode_share_code() {
                                    Ok(code) => {
                                        let shared = android_bridge::share_text(&self.mobile_ui.layout.name, &code);
                                        ctx.copy_text(code.clone());
                                        android_bridge::clipboard_set(&code);
                                        android_bridge::haptic(HapticKind::Double);
                                        self.mobile_ui.share_status = Some(if shared {
                                            "Opened system Share Sheet & copied code!".into()
                                        } else {
                                            "Copied RSTUI1 share code to clipboard!".into()
                                        });
                                    }
                                    Err(e) => self.mobile_ui.share_status = Some(e),
                                }
                            }
                            if ui.button("Save JSON").clicked() {
                                match self.mobile_ui.layout.to_json_pretty() {
                                    Ok(json) => {
                                        #[cfg(target_arch = "wasm32")]
                                        {
                                            ctx.copy_text(json.clone());
                                            android_bridge::clipboard_set(&json);
                                            android_bridge::haptic(HapticKind::Click);
                                            self.mobile_ui.share_status = Some("Copied pretty JSON to clipboard!".into());
                                        }
                                        #[cfg(not(target_arch = "wasm32"))]
                                        {
                                            let safe_name: String = self
                                                .mobile_ui
                                                .layout
                                                .name
                                                .chars()
                                                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                                                .take(24)
                                                .collect();
                                            let out = rustudio_core::paths::config()
                                                .join("rustudio")
                                                .join(format!("{safe_name}.rustudio-ui.json"));
                                            if let Some(parent) = out.parent() {
                                                let _ = std::fs::create_dir_all(parent);
                                            }
                                            if std::fs::write(&out, json).is_ok() {
                                                android_bridge::haptic(HapticKind::Click);
                                                self.mobile_ui.share_status = Some(format!("Saved to {}", out.display()));
                                            } else {
                                                self.mobile_ui.share_status = Some("Failed to write JSON file.".into());
                                            }
                                        }
                                    }
                                    Err(e) => self.mobile_ui.share_status = Some(e),
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.separator();

                        // Safe Import section
                        ui.label(RichText::new("Import Someone's Layout (Safe, Pure Data)").size(12.5).strong().color(theme::success()));
                        ui.label(RichText::new("Imports only validated UI actions & positions — zero scripts or code.").size(11.0).weak());
                        ui.add(
                            egui::TextEdit::multiline(&mut self.mobile_ui.share_import_text)
                                .desired_rows(3)
                                .desired_width(w - 32.0)
                                .hint_text("Paste RSTUI1:... share code or JSON here"),
                        );
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Paste Clipboard").clicked() {
                                if let Some(clip) = android_bridge::clipboard_get() {
                                    self.mobile_ui.share_import_text = clip;
                                    self.mobile_ui.share_preview = Some(MobileLayoutConfig::decode_import(&self.mobile_ui.share_import_text));
                                    android_bridge::haptic(HapticKind::Tick);
                                }
                            }
                            if ui.button("Preview Import").clicked() {
                                self.mobile_ui.share_preview = Some(MobileLayoutConfig::decode_import(&self.mobile_ui.share_import_text));
                                android_bridge::haptic(HapticKind::Tick);
                            }
                            if self.mobile_ui.layout_undo.is_some() && ui.button("Revert Previous").clicked() {
                                if let Some(prev) = self.mobile_ui.layout_undo.take() {
                                    self.mobile_ui.layout = prev;
                                    android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                    android_bridge::haptic(HapticKind::Click);
                                    self.mobile_ui.share_status = Some("Reverted to your previous layout.".into());
                                }
                            }
                        });

                        if let Some(preview_res) = self.mobile_ui.share_preview.clone() {
                            ui.add_space(4.0);
                            match preview_res {
                                Ok(prev) => {
                                    Frame::new()
                                        .fill(Color32::from_rgba_unmultiplied(30, 68, 48, 160))
                                        .corner_radius(10.0)
                                        .inner_margin(Margin::same(8))
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(format!("Verified Safe: \"{}\"", prev.layout.name)).strong().color(Color32::WHITE));
                                            ui.label(RichText::new(format!(
                                                "{} bars · {} custom dropdowns · {} actions",
                                                prev.bar_count, prev.dropdown_count, prev.action_count
                                            )).size(11.5).color(theme::text()));
                                            if prev.skipped_items > 0 || prev.clamped_fields > 0 {
                                                ui.label(RichText::new(format!(
                                                    "Sanitized: {} unknown items skipped, {} values clamped.",
                                                    prev.skipped_items, prev.clamped_fields
                                                )).size(11.0).color(theme::warn()));
                                            }
                                            if ui.add(
                                                egui::Button::new(RichText::new("Apply Imported Layout").color(theme::text_on(theme::accent())).strong())
                                                    .fill(theme::accent())
                                                    .corner_radius(8.0),
                                            ).clicked() {
                                                self.mobile_ui.layout_undo = Some(self.mobile_ui.layout.clone());
                                                let saved_desktop_fly = self.mobile_ui.layout.desktop_fly.clone();
                                                self.mobile_ui.layout = prev.layout;
                                                self.mobile_ui.layout.desktop_fly = saved_desktop_fly;
                                                android_bridge::set_haptics_enabled(self.mobile_ui.layout.haptics_enabled);
                                                android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                                android_bridge::haptic(HapticKind::Double);
                                                self.mobile_ui.share_status = Some("Imported layout applied! (Tap Revert Previous anytime.)".into());
                                                self.mobile_ui.share_preview = None;
                                            }
                                        });
                                }
                                Err(err) => {
                                    ui.label(RichText::new(format!("Error: {err}")).color(theme::error()).size(12.0));
                                }
                            }
                        }

                        if let Some(ref st) = self.mobile_ui.share_status {
                            ui.add_space(4.0);
                            ui.label(RichText::new(st).size(11.5).color(theme::success()));
                        }
                    });
                });
            });
        if close {
            self.mobile_ui.show_share_modal = false;
        }
    }

    fn mobile_active_drawer(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4], ime_h: f32, portrait: bool) {
        let ease = ease_out_cubic(self.mobile_ui.anims.drawer);
        let Some(drawer) = self.mobile_ui.open_drawer.or(self.mobile_ui.anims.last_drawer) else {
            return;
        };
        if ease <= 0.005 {
            return;
        }

        let ime_open = ime_h > 40.0;
        let recently_shown =
            android_bridge::keyboard_recently_shown(std::time::Duration::from_millis(450));
        let blurred = if recently_shown {
            let _ = android_bridge::take_input_blurred();
            false
        } else {
            android_bridge::take_input_blurred()
        };
        let assistant_just_focused = drawer == MobileDrawer::Assistant
            && ctx
                .data(|d| {
                    d.get_temp::<u64>(egui::Id::new(crate::assistant::ui::ASSISTANT_FOCUS_FRAME_KEY))
                })
                .is_some_and(|f| self.game.frame_no <= f.saturating_add(3));
        let dom_script_focused =
            drawer == MobileDrawer::Scripts && crate::script_editor::web_dom::is_focused();
        let dismissed_keyboard =
            ((self.mobile_ui.was_ime_open && !ime_open) || blurred)
                && !recently_shown
                && !self.props.editing_just_opened(self.game.frame_no)
                && !assistant_just_focused
                && !dom_script_focused;
        if dismissed_keyboard {
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                let foc = ctx.memory(|m| m.focused());
                rustudio_core::android_telemetry::push(
                    "ime",
                    &format!(
                        "drawer_dismiss drawer={drawer:?} was_ime={} ime_h={ime_h:.0} blurred={blurred} foc={foc:?}",
                        self.mobile_ui.was_ime_open,
                    ),
                );
            }
            let keep_script_selection_focus = drawer == MobileDrawer::Scripts
                && (self.mobile_ui.script_touch_select
                    || self
                        .mobile_ui
                        .active_script
                        .is_some_and(|r| self.script_has_selection(ctx, r)));
            if keep_script_selection_focus {
                self.mobile_ui.script_ime_suppressed = true;
            } else {
                ctx.memory_mut(|m| {
                    if let Some(focused_id) = m.focused() {
                        m.surrender_focus(focused_id);
                    }
                });
            }
            android_bridge::hide_keyboard_now();
        }
        self.mobile_ui.was_ime_open = ime_open;
        let scripts_browsing = drawer == MobileDrawer::Scripts
            && (self.mobile_ui.open_scripts.is_empty() || self.mobile_ui.scripts_browser_open);
        let scripts_typing_ime =
            drawer == MobileDrawer::Scripts && !scripts_browsing && (ime_open || dom_script_focused);
        let assistant_typing_ime = drawer == MobileDrawer::Assistant && ime_open;
        let scripts_expanded = drawer == MobileDrawer::Scripts
            && (self.mobile_ui.scripts_fullscreen || scripts_typing_ime);
        let wide_bottom = drawer.is_wide_bottom_in_landscape();
        let wide_expanded = wide_bottom && self.mobile_ui.wide_drawer_fullscreen;
        let bee_mini = drawer == MobileDrawer::BeeAnimate
            && self
                .plugins
                .native()
                .find(crate::bee_animate::host::PLUGIN_ID)
                .and_then(|h| {
                    h.plugin
                        .as_any()
                        .downcast_ref::<crate::bee_animate::host::BeeAnimatePlugin>()
                })
                .is_some_and(|b| b.extras.collapse_mode == crate::bee_animate::CollapseMode::MiniBar);
        let ime_gap = if scripts_typing_ime { 2.0 } else { 6.0 };
        let drawer_rect = if portrait {
            let safe_top = screen.min.y
                + insets[1].max(2.0)
                + if scripts_expanded || wide_expanded { 2.0 } else { 48.0 };
            let dock_top = self
                .mobile_ui
                .widget_rects
                .get("drawers")
                .filter(|r| r.width() > r.height() && r.max.y > screen.max.y - insets[3] - 120.0)
                .map(|r| r.min.y - 6.0)
                .unwrap_or(screen.max.y - insets[3].max(8.0) - 58.0);
            let bottom = if ime_open {
                (screen.max.y - ime_h - ime_gap).max(safe_top + 110.0)
            } else {
                dock_top.max(safe_top + 180.0)
            };
            let top = if bee_mini {
                (bottom - 94.0).max(safe_top)
            } else if scripts_expanded || wide_expanded {
                safe_top
            } else {
                let frac = if wide_bottom { 0.48 } else { 0.44 };
                let h = (screen.height() * frac).clamp(160.0, 440.0);
                (bottom - h).max(safe_top)
            };
            Rect::from_min_max(
                Pos2::new(screen.min.x + insets[0].max(4.0), top),
                Pos2::new(screen.max.x - insets[2].max(4.0), bottom),
            )
        } else if wide_bottom {
            let safe_top = screen.min.y
                + insets[1].max(2.0)
                + if wide_expanded { 2.0 } else { 46.0 };
            let left = screen.min.x + insets[0].max(6.0);
            let right_dock_reserve = if wide_expanded {
                0.0
            } else {
                self.mobile_ui
                    .widget_rects
                    .get("drawers")
                    .map(|r| (screen.max.x - insets[2].max(4.0) - r.min.x + 8.0).clamp(52.0, 80.0))
                    .unwrap_or(62.0)
            };
            let right = (screen.max.x - insets[2].max(6.0) - right_dock_reserve).max(left + 260.0);
            let bottom = if ime_open {
                (screen.max.y - ime_h - 6.0).max(safe_top + 96.0)
            } else {
                (screen.max.y - insets[3].max(8.0)).max(safe_top + 160.0)
            };
            let top = if bee_mini {
                (bottom - 92.0).max(safe_top)
            } else if wide_expanded {
                safe_top
            } else {
                let h = ((screen.height() - ime_h) * 0.46).clamp(180.0, 340.0);
                (bottom - h).max(safe_top)
            };
            Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, bottom))
        } else {
            let avail_w = (screen.width() - insets[0].max(4.0) - insets[2].max(4.0)).max(240.0);
            let w = if scripts_expanded {
                avail_w
            } else {
                self.mobile_ui.landscape_drawer_width(screen.width()).min(avail_w)
            };
            let top = screen.min.y
                + insets[1].max(2.0)
                + if scripts_expanded || assistant_typing_ime || ime_open { 2.0 } else { 46.0 };
            let bottom = if ime_open {
                (screen.max.y - ime_h - ime_gap).max(top + 84.0)
            } else {
                (screen.max.y - insets[3].max(8.0)).max(top + 160.0)
            };
            Rect::from_min_max(
                Pos2::new(screen.max.x - insets[2].max(4.0) - w, top),
                Pos2::new(screen.max.x - insets[2].max(4.0), bottom),
            )
        };
        // Lock drawer geometry while a finger or mouse button is held down (and
        // on the release frame where buffered taps deliver clicks) so transient
        // `ime_open` changes mid-tap never snap the drawer out from under a click.
        let pointer_down = ctx.input(|i| {
            i.any_touches() || i.pointer.any_down() || i.pointer.any_released()
        });
        let drawer_rect = if pointer_down {
            if let Some((ld, lp, ls, lr)) = self.mobile_ui.locked_drawer_rect {
                if ld == drawer && lp == portrait && ls == screen {
                    lr
                } else {
                    self.mobile_ui.locked_drawer_rect = Some((drawer, portrait, screen, drawer_rect));
                    drawer_rect
                }
            } else {
                self.mobile_ui.locked_drawer_rect = Some((drawer, portrait, screen, drawer_rect));
                drawer_rect
            }
        } else {
            self.mobile_ui.locked_drawer_rect = None;
            drawer_rect
        };
        let compact_script_chrome = (drawer == MobileDrawer::Scripts
            && !scripts_browsing
            && (ime_open || drawer_rect.height() < 260.0))
            || (assistant_typing_ime && drawer_rect.height() < 260.0)
            || (ime_open && drawer_rect.height() < 230.0);
        let slide_off = if portrait || wide_bottom {
            Vec2::new(0.0, (1.0 - ease) * (drawer_rect.height() * 0.45 + 32.0))
        } else {
            Vec2::new((1.0 - ease) * (drawer_rect.width() * 0.45 + 32.0), 0.0)
        };

        // Keep LayerId/Order stable across IME open/close so TextEdits inside the
        // drawer never lose focus when the mobile soft keyboard animates in or out.
        let area_pos = drawer_rect.min + slide_off;
        let is_fullscreen_sheet = scripts_expanded || wide_expanded;
        let mut rendered_sheet_rect = Rect::NOTHING;
        egui::Area::new(egui::Id::new("mobile_drawer_sheet"))
            .order(if drawer == MobileDrawer::Scripts || wide_expanded {
                egui::Order::Foreground
            } else {
                egui::Order::Middle
            })
            .fixed_pos(area_pos)
            .default_size(drawer_rect.size())
            .constrain(false)
            .interactable(self.mobile_ui.open_drawer.is_some())
            .sense(if self.mobile_ui.open_drawer.is_some() { Sense::click_and_drag() } else { Sense::hover() })
            .show(ctx, |ui| {
                ui.multiply_opacity(ease.powf(0.75));
                // Strictly lock the Area's allocated bounds to `drawer_rect.size()`
                // so a wide child inside any drawer (e.g. Output filter bar) can never
                // inflate `AreaState.size` or steal taps from the right-side Panels Dock.
                let (sheet_rect, _) = ui.allocate_exact_size(drawer_rect.size(), Sense::hover());
                rendered_sheet_rect = sheet_rect;
                let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(sheet_rect));
                child_ui.set_clip_rect(sheet_rect);
                let ui = &mut child_ui;
                ui.set_min_size(drawer_rect.size());
                ui.set_max_size(drawer_rect.size());
                let frame_pad: i8 = if compact_script_chrome { 4 } else { 8 };
                Frame::new()
                    .fill(if is_fullscreen_sheet {
                        glass_surface(255)
                    } else {
                        glass_surface(245)
                    })
                    .stroke(glass_border())
                    .corner_radius(CornerRadius::same(if compact_script_chrome { 10 } else { 14 }))
                    .inner_margin(Margin::same(frame_pad))
                    .show(ui, |ui| {
                        let inner = drawer_rect.size() - Vec2::splat(f32::from(frame_pad) * 2.0);
                        ui.set_width(inner.x.max(120.0));
                        ui.set_max_width(inner.x.max(120.0));
                        ui.set_min_height(inner.y.max(64.0));
                        ui.set_max_height(inner.y.max(64.0));

                        let mut script_header_keep_focus = false;
                        if !compact_script_chrome {
                        ui.horizontal(|ui| {
                            if drawer == MobileDrawer::Explorer
                                && self.explorer.multi_select
                                && !self.game.doc.selection.is_empty()
                            {
                                ui.label(
                                    RichText::new(format!("{} ({})", drawer.title(), self.game.doc.selection.len()))
                                        .size(13.5)
                                        .strong()
                                        .color(theme::text()),
                                );
                            } else {
                                ui.label(RichText::new(drawer.title()).size(13.5).strong().color(theme::text()));
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                    if drawer == MobileDrawer::Controller {
                                        self.device_sim.controller = false;
                                    }
                                    self.mobile_ui.open_drawer = None;
                                    self.mobile_ui.wide_drawer_fullscreen = false;
                                    self.mobile_ui.anim_split_view = false;
                                }
                                if wide_bottom {
                                    let icon = if self.mobile_ui.wide_drawer_fullscreen { "minimize" } else { "maximize" };
                                    let tip = if self.mobile_ui.wide_drawer_fullscreen { "Restore Size" } else { "Fullscreen" };
                                    if icon_pill(ui, icon, 26.0, self.mobile_ui.wide_drawer_fullscreen, theme::text(), tip).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.mobile_ui.wide_drawer_fullscreen = !self.mobile_ui.wide_drawer_fullscreen;
                                        self.mobile_ui.layout.wide_drawer_fullscreen = self.mobile_ui.wide_drawer_fullscreen;
                                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                    }
                                    if drawer == MobileDrawer::Anim {
                                        if icon_pill(
                                            ui,
                                            "layout-columns",
                                            26.0,
                                            self.mobile_ui.anim_split_view,
                                            theme::text(),
                                            "Split View (hides UI, compact editor + centered 3D view)",
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.mobile_ui.anim_split_view = true;
                                            self.mobile_ui.wide_drawer_fullscreen = false;
                                            self.focus_anim_target();
                                        }
                                        if icon_pill(
                                            ui,
                                            "arrow-forward-up",
                                            26.0,
                                            false,
                                            theme::text(),
                                            "Redo Animation Edit",
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.anim_history_step(false);
                                        }
                                        if icon_pill(
                                            ui,
                                            "arrow-back-up",
                                            26.0,
                                            false,
                                            theme::text(),
                                            "Undo Animation Edit",
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.anim_history_step(true);
                                        }
                                        let (cur_tool, cur_world) = self.anim_dragger_state();
                                        if icon_pill(
                                            ui,
                                            "world",
                                            26.0,
                                            cur_world,
                                            theme::text(),
                                            if cur_world {
                                                "Space: World (tap for Local)"
                                            } else {
                                                "Space: Local (tap for World)"
                                            },
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.toggle_anim_world_space();
                                        }
                                        if icon_pill(
                                            ui,
                                            "arrows-move",
                                            26.0,
                                            cur_tool == crate::anim_editor::state::ToolMode::Move,
                                            theme::text(),
                                            "Move Joint (R)",
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.set_anim_dragger_tool(crate::anim_editor::state::ToolMode::Move);
                                        }
                                        if icon_pill(
                                            ui,
                                            "rotate-clockwise-2",
                                            26.0,
                                            cur_tool == crate::anim_editor::state::ToolMode::Rotate,
                                            theme::text(),
                                            "Rotate Joint (R)",
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.set_anim_dragger_tool(crate::anim_editor::state::ToolMode::Rotate);
                                        }
                                    }
                                }
                                if drawer == MobileDrawer::Scripts {
                                    let icon = if self.mobile_ui.scripts_fullscreen { "minimize" } else { "maximize" };
                                    let tip = if self.mobile_ui.scripts_fullscreen { "Restore Size" } else { "Fullscreen" };
                                    let fs_resp = icon_pill(ui, icon, 26.0, self.mobile_ui.scripts_fullscreen, theme::text(), tip);
                                    if fs_resp.is_pointer_button_down_on() || fs_resp.clicked() {
                                        script_header_keep_focus = true;
                                    }
                                    if fs_resp.clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.mobile_ui.scripts_fullscreen = !self.mobile_ui.scripts_fullscreen;
                                        self.mobile_ui.layout.scripts_fullscreen = self.mobile_ui.scripts_fullscreen;
                                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                    }
                                    if !scripts_browsing {
                                        let sel_tip = if self.mobile_ui.script_touch_select {
                                            "Text Select Mode (On — drag to highlight, 2nd finger scrolls)"
                                        } else {
                                            "Scroll Mode (drag to scroll, tap to edit)"
                                        };
                                        let sel_resp = icon_pill(
                                            ui,
                                            "cursor-text",
                                            26.0,
                                            self.mobile_ui.script_touch_select,
                                            theme::text(),
                                            sel_tip,
                                        );
                                        if sel_resp.is_pointer_button_down_on() || sel_resp.clicked() {
                                            script_header_keep_focus = true;
                                        }
                                        if sel_resp.clicked() {
                                            android_bridge::haptic(HapticKind::Tick);
                                            let was_select = self.mobile_ui.script_touch_select;
                                            self.mobile_ui.script_touch_select = !self.mobile_ui.script_touch_select;
                                            if self.mobile_ui.script_touch_select {
                                                self.mobile_ui.script_ime_suppressed = false;
                                                android_bridge::hide_keyboard_now();
                                            } else if was_select && !ime_open {
                                                // Turning off Text Select mode keeps the active selection
                                                // highlighted without unexpectedly popping up the keyboard.
                                                self.mobile_ui.script_ime_suppressed = true;
                                            }
                                        }
                                    }
                                    if !self.mobile_ui.open_scripts.is_empty() {
                                        let browse_tip = if self.mobile_ui.scripts_browser_open {
                                            "Back to Script"
                                        } else {
                                            "Browse Scripts"
                                        };
                                        if icon_pill(
                                            ui,
                                            "list-tree",
                                            26.0,
                                            self.mobile_ui.scripts_browser_open,
                                            theme::text(),
                                            browse_tip,
                                        )
                                        .clicked()
                                        {
                                            android_bridge::haptic(HapticKind::Tick);
                                            self.mobile_ui.scripts_browser_open = !self.mobile_ui.scripts_browser_open;
                                            self.mobile_ui.script_ime_suppressed = false;
                                        }
                                    }
                                }
                                if drawer == MobileDrawer::Output {
                                    let has_sel = self.output_view.has_selection();
                                    let copy_tip = if has_sel { "Copy Selection" } else { "Copy All Output" };
                                    if icon_pill(ui, "copy", 26.0, has_sel, theme::text(), copy_tip).clicked() {
                                        let text = self
                                            .output_view
                                            .selected_text(&self.game.log)
                                            .unwrap_or_else(|| {
                                                self.game
                                                    .log
                                                    .iter()
                                                    .map(|l| l.text.as_str())
                                                    .collect::<Vec<_>>()
                                                    .join("\n")
                                            });
                                        if !text.is_empty() {
                                            android_bridge::haptic(HapticKind::Click);
                                            android_bridge::clipboard_set(&text);
                                            ctx.copy_text(text);
                                            self.info(if has_sel { "Copied selection" } else { "Copied output" });
                                        }
                                    }
                                    let sel_tip = if self.output_view.touch_select {
                                        "Text Select Mode (On — drag to highlight)"
                                    } else {
                                        "Text Select Mode (Off — drag to scroll)"
                                    };
                                    if icon_pill(
                                        ui,
                                        "cursor-text",
                                        26.0,
                                        self.output_view.touch_select,
                                        theme::text(),
                                        sel_tip,
                                    )
                                    .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.output_view.touch_select = !self.output_view.touch_select;
                                    }
                                }
                                #[cfg(any(target_os = "android", target_os = "ios"))]
                                if matches!(
                                    drawer,
                                    MobileDrawer::Output
                                        | MobileDrawer::Properties
                                        | MobileDrawer::Explorer
                                ) {
                                    if icon_pill(ui, "keyboard", 26.0, false, theme::text(), "Show Keyboard").clicked() {
                                        android_bridge::show_keyboard_now();
                                    }
                                }
                                if drawer == MobileDrawer::Explorer {
                                    let multi_tip = if self.explorer.multi_select {
                                        "Multi-Select (On — tap rows or drag left third)"
                                    } else {
                                        "Multi-Select (Off)"
                                    };
                                    if icon_pill(
                                        ui,
                                        "list-check",
                                        26.0,
                                        self.explorer.multi_select,
                                        theme::text(),
                                        multi_tip,
                                    )
                                    .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.explorer.multi_select = !self.explorer.multi_select;
                                    }
                                    let has_sel = !self.game.doc.selection.is_empty();
                                    let has_paste = self.has_paste_data();
                                    let paste_into_ok = has_paste && has_sel;
                                    let dim = theme::text().gamma_multiply(0.35);
                                    if ui
                                        .add_enabled_ui(paste_into_ok, |ui| {
                                            icon_pill(
                                                ui,
                                                "clipboard-plus",
                                                26.0,
                                                false,
                                                if paste_into_ok { theme::text() } else { dim },
                                                "Paste Into Selected",
                                            )
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.ui_action(ctx, "paste_into");
                                        self.show_mobile_toast(
                                            "clipboard-plus",
                                            "Pasted Into",
                                            ActionToastTone::Neutral,
                                        );
                                    }
                                    if ui
                                        .add_enabled_ui(has_paste, |ui| {
                                            icon_pill(
                                                ui,
                                                "clipboard",
                                                26.0,
                                                false,
                                                if has_paste { theme::text() } else { dim },
                                                "Paste",
                                            )
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.ui_action(ctx, "paste");
                                        self.show_mobile_toast(
                                            "clipboard",
                                            "Pasted",
                                            ActionToastTone::Neutral,
                                        );
                                    }
                                    if ui
                                        .add_enabled_ui(has_sel, |ui| {
                                            icon_pill(
                                                ui,
                                                "copy",
                                                26.0,
                                                false,
                                                if has_sel { theme::text() } else { dim },
                                                "Copy",
                                            )
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.ui_action(ctx, "copy");
                                        self.show_mobile_toast(
                                            "copy",
                                            "Copied",
                                            ActionToastTone::Neutral,
                                        );
                                    }
                                }
                                if drawer == MobileDrawer::Plugins {
                                    let manage_btn = egui::Button::new(
                                        RichText::new("Manage…").size(11.5).color(theme::text_on(theme::accent())).strong(),
                                    )
                                    .fill(theme::accent())
                                    .corner_radius(8.0);
                                    if ui.add_sized([68.0, 24.0], manage_btn).clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.ui_action(ctx, "manage_plugins");
                                    }
                                }
                            });
                        });
                        ui.separator();
                        }

                        let body_rect = ui.available_rect_before_wrap();
                        // Explicit ID independent of `ui.next_auto_id_salt` so collapsing
                        // the drawer header (`compact_script_chrome`) when the soft keyboard
                        // opens never shifts child `TextEdit` IDs and drops focus/IME.
                        ui.scope_builder(
                            egui::UiBuilder::new()
                                .id(egui::Id::new(("mobile_drawer_body", drawer as u8)))
                                .max_rect(body_rect),
                            |ui| {
                            ui.set_clip_rect(body_rect);
                            match drawer {
                                MobileDrawer::Explorer => self.explorer_ui(ui),
                                MobileDrawer::Properties => self.properties_ui(ui),
                                MobileDrawer::Output => {
                                    let cmd_h = 34.0;
                                    let out_h = (ui.available_height() - cmd_h - 6.0).max(60.0);
                                    ui.allocate_ui(Vec2::new(ui.available_width(), out_h), |ui| {
                                        self.output_ui(ui);
                                    });
                                    ui.separator();
                                    ui.horizontal(|ui| {
                                        let te = ui.add_sized(
                                            [ui.available_width() - 48.0, 26.0],
                                            egui::TextEdit::singleline(&mut self.mobile_ui.cmd_input)
                                                .id(egui::Id::new("mobile_output_cmd"))
                                                .hint_text("Run Luau command…"),
                                        );
                                        let submit = (te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                                            || ui.button("Run").clicked();
                                        if submit {
                                            let code = std::mem::take(&mut self.mobile_ui.cmd_input);
                                            self.run_command_bar_luau(&code);
                                        }
                                    });
                                }
                                MobileDrawer::Toolbox => self.toolbox_ui(ui),
                                MobileDrawer::Terrain => self.terrain_editor_ui(ui),
                                MobileDrawer::Scripts => self.mobile_scripts_body(
                                    ui,
                                    compact_script_chrome,
                                    ime_open,
                                    script_header_keep_focus,
                                ),
                                MobileDrawer::Anim => {
                                    self.native_plugin_render_widget(
                                        crate::anim_editor::host::PLUGIN_ID,
                                        ui,
                                    );
                                }
                                MobileDrawer::BeeAnimate => {
                                    self.native_plugin_render_widget(
                                        crate::bee_animate::host::PLUGIN_ID,
                                        ui,
                                    );
                                }
                                MobileDrawer::Plugins => self.mobile_plugins_body(ctx, ui),
                                MobileDrawer::Assets => self.asset_manager_ui(ui),
                                MobileDrawer::Assistant => self.assistant_ui(ui),
                                MobileDrawer::Rigs => self.character_builder_drawer_ui(ctx, ui),
                                MobileDrawer::Profiler => {
                                    let rect = ui.available_rect_before_wrap();
                                    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                                    c.set_clip_rect(rect);
                                    let p = self
                                        .profiler
                                        .get_or_insert_with(rustudio_profiler_ui::ProfilerWindow::new);
                                    p.can_open_scripts = true;
                                    p.show(&mut c);
                                    if let Some((path, line)) = p.take_open_script() {
                                        self.open_script_named(&path, line);
                                    }
                                    ui.allocate_rect(rect, egui::Sense::hover());
                                }
                                MobileDrawer::Controller => self.controller_emulator_ui(ui),
                            }
                        });
                });
            });
        if rendered_sheet_rect.is_positive() {
            self.mobile_ui.widget_rects.insert("mobile_drawer_sheet".into(), rendered_sheet_rect);
        }
    }

    fn mobile_plugins_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut pending_action: Option<&str> = None;
        let mut pending_click: Option<Ref> = None;
        let mut pending_close_widget: Option<u32> = None;
        let mut deactivate_active = false;

        // Top quick-action bar: Manage Plugins, Import Plugin (Web), Save Local, Publish.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            let pill = |ui: &mut egui::Ui, label: &str, primary: bool| -> bool {
                let btn = egui::Button::new(
                    RichText::new(label)
                        .size(11.5)
                        .color(if primary { theme::text_on(theme::accent()) } else { theme::text() })
                        .strong(),
                )
                .fill(if primary {
                    theme::accent()
                } else {
                    glass_ink(14)
                })
                .corner_radius(8.0);
                ui.add(btn).clicked()
            };
            if pill(ui, "Manage Plugins", true) {
                pending_action = Some("manage_plugins");
            }
            #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
            if pill(ui, "Import Local…", false) {
                pending_action = Some("plugins_folder");
            }
            if pill(ui, "Save Local", false) {
                pending_action = Some("save_local_plugin");
            }
            if pill(ui, "Publish", false) {
                pending_action = Some("publish_plugin");
            }
        });

        if let Some((msg, is_err)) = self.plugin_store.ui.import_status.clone() {
            ui.add_space(4.0);
            let tint = if is_err { theme::error() } else { theme::success() };
            Frame::new()
                .fill(tint.gamma_multiply(0.18))
                .stroke(Stroke::new(1.0, tint.gamma_multiply(0.60)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(msg).size(11.5).color(tint)).wrap());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").clicked() {
                                self.plugin_store.ui.import_status = None;
                            }
                        });
                    });
                });
        }

        if let Some(_active_id) = self.plugins.active_plugin() {
            ui.add_space(4.0);
            Frame::new()
                .fill(theme::accent().gamma_multiply(0.22))
                .stroke(Stroke::new(1.0, theme::accent().gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Plugin tool active").size(11.5).color(Color32::WHITE).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Deactivate").clicked() {
                                deactivate_active = true;
                            }
                        });
                    });
                });
        }

        let anim_slot = self.native_plugin_slot(crate::anim_editor::host::PLUGIN_ID);
        let bee_slot = self.native_plugin_slot(crate::bee_animate::host::PLUGIN_ID);
        let active_widgets: Vec<_> = self
            .active_plugin_widget_slots()
            .into_iter()
            .filter(|(slot, _, _)| Some(*slot) != anim_slot && Some(*slot) != bee_slot)
            .collect();
        let groups = self.visible_plugin_groups();
        let installed_count = self.plugin_store.store.list().len();

        ui.add_space(4.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Open plugin DockWidgetPluginGui windows list (quick close).
            if !active_widgets.is_empty() {
                ui.label(RichText::new("OPEN PLUGIN PANELS").size(10.5).color(theme::text_dim()).strong());
                ui.add_space(2.0);
                for (slot_idx, title, _) in &active_widgets {
                    Frame::new()
                        .fill(glass_ink(10))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(title).size(12.0).color(theme::text()));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if icon_pill(ui, "x", 22.0, false, theme::text_dim(), "Close Panel").clicked() {
                                        pending_close_widget = Some(*slot_idx);
                                    }
                                });
                            });
                        });
                    ui.add_space(3.0);
                }
                ui.separator();
            }

            if groups.is_empty() {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    let icon_rect = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover()).0;
                    rustudio_engine::ti::paint(ui.painter(), icon_rect, "puzzle", theme::text_dim());
                    ui.add_space(6.0);
                    let msg = if installed_count > 0 {
                        format!("{installed_count} plugin(s) installed, no active toolbar buttons.")
                    } else {
                        "No plugin toolbars loaded yet.".into()
                    };
                    ui.label(RichText::new(msg).size(12.5).color(theme::text()).strong());
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Install Creator Store plugins or import local .rbxm / .rbxmx / .lua / .luau plugin files.")
                            .size(11.5)
                            .color(theme::text_dim()),
                    );
                    ui.add_space(8.0);
                    let open_btn = egui::Button::new(
                        RichText::new("Open Plugin Management").size(12.5).color(theme::text_on(theme::accent())).strong(),
                    )
                    .fill(theme::accent())
                    .corner_radius(9.0);
                    if ui.add_sized([210.0, 34.0], open_btn).clicked() {
                        pending_action = Some("manage_plugins");
                    }
                    #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
                    {
                        ui.add_space(6.0);
                        let imp_btn = egui::Button::new(
                            RichText::new("Import Local Plugin…").size(12.5).color(theme::text()).strong(),
                        )
                        .fill(glass_ink(16))
                        .corner_radius(9.0);
                        if ui.add_sized([210.0, 34.0], imp_btn).clicked() {
                            pending_action = Some("plugins_folder");
                        }
                    }
                });
                return;
            }

            let hidden = self.viewport_hidden();
            let avail_w = ui.available_width().max(180.0);
            let cols = ((avail_w / 82.0).floor() as usize).clamp(2, 6);
            let tile_w = ((avail_w - (cols.saturating_sub(1) as f32) * 6.0) / cols as f32).clamp(64.0, 112.0);
            let tile_h = 62.0;

            for g in &groups {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&g.name).size(12.0).color(theme::text()).strong());
                    if !g.plugin_name.is_empty() && g.plugin_name != g.name {
                        ui.label(RichText::new(&g.plugin_name).size(10.5).color(theme::text_dim()));
                    }
                });
                ui.add_space(3.0);

                for row in g.buttons.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        for b in row {
                            let usable = b.enabled && (!hidden || b.clickable_when_viewport_hidden);
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(tile_w, tile_h),
                                if usable { Sense::click() } else { Sense::hover() },
                            );
                            let bg = if b.active {
                                theme::accent().gamma_multiply(0.35)
                            } else if usable && resp.hovered() {
                                glass_ink(22)
                            } else {
                                glass_ink(11)
                            };
                            let stroke = if b.active {
                                Stroke::new(1.5, theme::accent())
                            } else {
                                Stroke::new(1.0, glass_ink(18))
                            };
                            let painter = ui.painter();
                            painter.rect_filled(rect, CornerRadius::same(10), bg);
                            painter.rect_stroke(rect, CornerRadius::same(10), stroke, egui::StrokeKind::Inside);

                            let dim = |c: Color32| if usable { c } else { c.gamma_multiply(0.42) };
                            let icon_box = Rect::from_center_size(
                                Pos2::new(rect.center().x, rect.min.y + 20.0),
                                Vec2::splat(28.0),
                            );
                            self.paint_plugin_icon(ctx, painter, icon_box, &b.icon, dim(Color32::WHITE), dim(theme::text()));

                            let mut label = b.label.trim().to_string();
                            if label.is_empty() {
                                label = b.id.clone();
                            }
                            if label.chars().count() > 13 {
                                label = label.chars().take(12).collect::<String>() + "…";
                            }
                            painter.text(
                                Pos2::new(rect.center().x, rect.max.y - 12.0),
                                Align2::CENTER_CENTER,
                                label,
                                egui::FontId::proportional(10.5),
                                dim(if b.active { Color32::WHITE } else { theme::text() }),
                            );

                            let tip = if b.tooltip.trim().is_empty() {
                                b.label.as_str()
                            } else {
                                b.tooltip.as_str()
                            };
                            let resp = if !tip.is_empty() { resp.on_hover_text(tip) } else { resp };
                            if usable && resp.clicked() {
                                pending_click = Some(b.r);
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
                ui.add_space(4.0);
            }
        });

        if deactivate_active {
            android_bridge::haptic(HapticKind::Tick);
            if let Some(id) = self.plugins.active_plugin() {
                self.plugins.trigger(crate::plugin_host::Trigger::Deactivate(id));
            }
        }
        if let Some(slot_idx) = pending_close_widget {
            android_bridge::haptic(HapticKind::Tick);
            self.plugin_widget_close(slot_idx);
        }
        if let Some(r) = pending_click {
            android_bridge::haptic(HapticKind::Tick);
            self.mobile_ui.open_drawer = None;
            self.plugin_fire(r, "Click");
        }
        if let Some(act) = pending_action {
            android_bridge::haptic(HapticKind::Tick);
            self.ui_action(ctx, act);
        }
    }

    /// Renders active plugin `DockWidgetPluginGui` and native plugin widgets as
    /// touch-friendly, screen-constrained floating windows while Mobile UI is active.
    pub fn mobile_plugin_widgets_ui(&mut self, ctx: &egui::Context) {
        let screen = ctx.content_rect();
        let insets = crate::android_bridge::safe_insets_for(ctx);
        self.game.native_safe_insets = crate::android_bridge::play_safe_insets_for(ctx);
        let safe = Rect::from_min_max(
            Pos2::new(screen.min.x + insets[0].max(6.0), screen.min.y + insets[1].max(6.0) + 42.0),
            Pos2::new(
                (screen.max.x - insets[2].max(6.0)).max(screen.min.x + 220.0),
                (screen.max.y - insets[3].max(8.0)).max(screen.min.y + 200.0),
            ),
        );
        let active = self.active_plugin_widget_slots();
        let anim_slot = self.native_plugin_slot(crate::anim_editor::host::PLUGIN_ID);
        let bee_slot = self.native_plugin_slot(crate::bee_animate::host::PLUGIN_ID);
        let mut still_open = std::collections::HashSet::new();
        let mut to_close = Vec::new();
        let max_w = (safe.width() - 8.0).max(200.0);
        let max_h = (safe.height() - 8.0).max(160.0);

        let anim_open = !self.game.is_playing() && self.mobile_ui.open_drawer == Some(MobileDrawer::Anim);
        let bee_open = !self.game.is_playing() && self.mobile_ui.open_drawer == Some(MobileDrawer::BeeAnimate);
        if anim_open {
            if let Some(slot) = anim_slot {
                still_open.insert(slot);
            }
        }
        if bee_open {
            if let Some(slot) = bee_slot {
                still_open.insert(slot);
            }
        }

        for (slot_idx, title, pref) in active {
            // Animation Editor & BeeAnimate render inside their mobile drawers when in Mobile UI.
            if Some(slot_idx) == anim_slot || Some(slot_idx) == bee_slot {
                continue;
            }
            let mut open = true;
            let landscape = screen.width() > screen.height();
            let is_wide_panel = pref[0] >= 480.0 && pref[0] > pref[1] * 1.35;
            let def_w = if is_wide_panel {
                (safe.width() - 12.0).min(pref[0].max(360.0)).min(max_w)
            } else {
                pref[0].max(280.0).min(max_w)
            };
            let def_h = if is_wide_panel && landscape {
                pref[1].max(160.0).min((max_h * 0.48).max(160.0)).min(max_h)
            } else {
                pref[1].max(320.0).min(max_h)
            };
            let def_pos = if is_wide_panel {
                Pos2::new(
                    safe.min.x + ((safe.width() - def_w) * 0.5).max(4.0),
                    (safe.max.y - def_h - 4.0).max(safe.min.y),
                )
            } else if landscape {
                // Dock side panels near the left edge so the 3D viewport center
                // stays unobstructed for plugins like Brushtool.
                Pos2::new(
                    safe.min.x + 8.0,
                    safe.min.y + ((safe.height() - def_h) * 0.35).max(4.0),
                )
            } else {
                Pos2::new(
                    safe.min.x + ((safe.width() - def_w) * 0.5).max(4.0),
                    (safe.max.y - def_h - 12.0).max(safe.min.y + 4.0),
                )
            };
            egui::Window::new(title)
                .id(egui::Id::new(("mobile_plugin_widget", slot_idx)))
                .open(&mut open)
                .collapsible(true)
                .resizable(true)
                .default_pos(def_pos)
                .default_size([def_w, def_h])
                .min_size([180.0f32.min(max_w), 120.0f32.min(max_h)])
                .max_size([max_w, max_h])
                .constrain_to(safe)
                .show(ctx, |ui| {
                    self.plugin_widget_ui(ui, slot_idx);
                });
            if open {
                still_open.insert(slot_idx);
            } else {
                to_close.push(slot_idx);
            }
        }

        for slot_idx in to_close {
            self.plugin_widget_close(slot_idx);
        }
        self.plugin_ui_note_open(|t| matches!(t, crate::app::Tab::Plugin(n) if still_open.contains(n)));
        self.plugins
            .native_mut()
            .set_widget_open(crate::anim_editor::host::PLUGIN_ID, anim_open);
        self.plugins
            .native_mut()
            .note_widget_open(crate::anim_editor::host::PLUGIN_ID, anim_open);
        self.plugins
            .native_mut()
            .set_widget_open(crate::bee_animate::host::PLUGIN_ID, bee_open);
        self.plugins
            .native_mut()
            .note_widget_open(crate::bee_animate::host::PLUGIN_ID, bee_open);
        self.plugin_drag_tick(ctx);
    }

    fn mobile_insert_new_script(&mut self, class: &str) {
        let root = self.game.doc.dom.root_ref();
        let find_service = |name: &str| -> Option<Ref> {
            self.game
                .doc
                .dom
                .root()
                .children()
                .iter()
                .copied()
                .find(|&c| self.game.doc.class_of(c).as_deref() == Some(name))
        };
        let parent = match class {
            "LocalScript" => find_service("StarterPlayer")
                .and_then(|sp| {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(sp)
                        .and_then(|i| {
                            i.children().iter().copied().find(|&c| {
                                self.game.doc.class_of(c).as_deref() == Some("StarterPlayerScripts")
                            })
                        })
                })
                .or_else(|| find_service("StarterGui"))
                .or_else(|| self.game.doc.workspace())
                .unwrap_or(root),
            "ModuleScript" => find_service("ReplicatedStorage")
                .or_else(|| find_service("ServerStorage"))
                .or_else(|| self.game.doc.workspace())
                .unwrap_or(root),
            _ => find_service("ServerScriptService")
                .or_else(|| self.game.doc.workspace())
                .unwrap_or(root),
        };
        let before: std::collections::HashSet<Ref> = self
            .game
            .doc
            .dom
            .get_by_ref(parent)
            .map(|i| i.children().iter().copied().collect())
            .unwrap_or_default();
        self.insert_class(class, parent);
        let created = self.game.doc.dom.get_by_ref(parent).and_then(|i| {
            i.children()
                .iter()
                .rev()
                .copied()
                .find(|c| !before.contains(c))
        });
        if let Some(r) = created {
            if !self.mobile_ui.open_scripts.contains(&r) {
                self.mobile_ui.open_scripts.push(r);
            }
            self.mobile_ui.active_script = Some(r);
            self.mobile_ui.scripts_browser_open = false;
        }
    }

    fn mobile_scripts_browser(&mut self, ui: &mut egui::Ui) {
        struct ScriptRow {
            r: Ref,
            name: String,
            class: String,
            service: String,
            rel_path: String,
            lines: usize,
            is_open: bool,
            is_active: bool,
        }

        let root_ref = self.game.doc.dom.root_ref();
        let mut all_scripts: Vec<ScriptRow> = Vec::new();
        let mut count_server = 0usize;
        let mut count_local = 0usize;
        let mut count_module = 0usize;

        for inst in self.game.doc.dom.descendants_of(root_ref) {
            let cls = inst.class.as_str();
            if !matches!(cls, "Script" | "LocalScript" | "ModuleScript") {
                continue;
            }
            match cls {
                "Script" => count_server += 1,
                "LocalScript" => count_local += 1,
                "ModuleScript" => count_module += 1,
                _ => {}
            }
            let r = inst.referent();
            let mut chain: Vec<String> = Vec::new();
            let mut cur = inst.parent();
            while cur != root_ref && cur != Ref::none() {
                if let Some(p) = self.game.doc.dom.get_by_ref(cur) {
                    chain.push(p.name.clone());
                    cur = p.parent();
                } else {
                    break;
                }
            }
            chain.reverse();
            let service = chain
                .first()
                .cloned()
                .unwrap_or_else(|| "DataModel".into());
            let rel_path = if chain.len() > 1 {
                chain[1..].join(" / ")
            } else {
                String::new()
            };
            let lines = match inst.properties.get(&rbx_dom_weak::ustr("Source")) {
                Some(rbx_types::Variant::String(s)) => s.split('\n').count().max(1),
                _ => 1,
            };
            all_scripts.push(ScriptRow {
                r,
                name: inst.name.clone(),
                class: cls.to_string(),
                service,
                rel_path,
                lines,
                is_open: self.mobile_ui.open_scripts.contains(&r),
                is_active: self.mobile_ui.active_script == Some(r),
            });
        }

        // Top row: optional Back to active script + Search input + Clear
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if let Some(active) = self.mobile_ui.active_script {
                let back_lbl = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(active)
                    .map(|i| format!("← {}", i.name))
                    .unwrap_or_else(|| "← Editor".into());
                let btn = egui::Button::new(
                    RichText::new(back_lbl).size(11.5).color(theme::text_on(theme::accent())).strong(),
                )
                .fill(theme::accent())
                .corner_radius(7.0);
                if ui.add(btn).clicked() {
                    android_bridge::haptic(HapticKind::Tick);
                    self.mobile_ui.scripts_browser_open = false;
                }
            }
            let has_query = !self.mobile_ui.scripts_search.is_empty();
            let search_w = (ui.available_width() - if has_query { 28.0 } else { 2.0 }).max(80.0);
            ui.add_sized(
                [search_w, 26.0],
                egui::TextEdit::singleline(&mut self.mobile_ui.scripts_search)
                    .id(egui::Id::new("mobile_scripts_search"))
                    .hint_text("Search scripts or path…"),
            );
            if has_query && icon_pill(ui, "x", 24.0, false, theme::text_dim(), "Clear search").clicked() {
                self.mobile_ui.scripts_search.clear();
            }
        });

        ui.add_space(4.0);

        // Class filter pills + "+ New" script menu
        let total_count = all_scripts.len();
        let mut insert_kind: Option<&'static str> = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
            egui::ScrollArea::horizontal()
                .id_salt("mobile_scripts_filter_bar")
                .max_width((ui.available_width() - 62.0).max(80.0))
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let (s_icon, s_col) = crate::class_icons::icon_for("Script");
                        let (l_icon, l_col) = crate::class_icons::icon_for("LocalScript");
                        let (m_icon, m_col) = crate::class_icons::icon_for("ModuleScript");
                        let filters: [(u8, Option<&'static str>, String, Color32); 4] = [
                            (0, None, format!("All ({total_count})"), theme::accent()),
                            (1, Some(s_icon), format!("Script ({count_server})"), s_col),
                            (2, Some(l_icon), format!("Local ({count_local})"), l_col),
                            (3, Some(m_icon), format!("Module ({count_module})"), m_col),
                        ];
                        for (id, icon_opt, label, accent) in filters {
                            let sel = self.mobile_ui.scripts_filter == id;
                            let fill = if sel {
                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 58)
                            } else {
                                glass_ink(12)
                            };
                            let stroke = if sel {
                                Stroke::new(1.0, accent)
                            } else {
                                Stroke::new(1.0, glass_ink(18))
                            };
                            let text_col = if sel { Color32::WHITE } else { theme::text_dim() };
                            let resp = if let Some(ic) = icon_opt {
                                let mut job = egui::text::LayoutJob::default();
                                if let Some((ch, fam)) = rustudio_engine::ti::glyph(ic) {
                                    job.append(
                                        &ch.to_string(),
                                        0.0,
                                        egui::TextFormat {
                                            font_id: FontId::new(12.0, fam),
                                            color: accent,
                                            ..Default::default()
                                        },
                                    );
                                    job.append(
                                        " ",
                                        0.0,
                                        egui::TextFormat {
                                            font_id: FontId::proportional(11.0),
                                            color: text_col,
                                            ..Default::default()
                                        },
                                    );
                                }
                                job.append(
                                    &label,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(11.0),
                                        color: text_col,
                                        ..Default::default()
                                    },
                                );
                                ui.add(
                                    egui::Button::new(job)
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(7.0),
                                )
                            } else {
                                ui.add(
                                    egui::Button::new(
                                        RichText::new(label).size(11.0).color(text_col),
                                    )
                                    .fill(fill)
                                    .stroke(stroke)
                                    .corner_radius(7.0),
                                )
                            };
                            if resp.clicked() {
                                android_bridge::haptic(HapticKind::Tick);
                                self.mobile_ui.scripts_filter = id;
                            }
                        }
                    });
                });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button(
                    RichText::new("+ New").size(11.0).color(Color32::WHITE).strong(),
                    |ui| {
                        if ui.button("Server Script (ServerScriptService)").clicked() {
                            insert_kind = Some("Script");
                            ui.close();
                        }
                        if ui.button("LocalScript (StarterPlayerScripts)").clicked() {
                            insert_kind = Some("LocalScript");
                            ui.close();
                        }
                        if ui.button("ModuleScript (ReplicatedStorage)").clicked() {
                            insert_kind = Some("ModuleScript");
                            ui.close();
                        }
                    },
                );
            });
        });
        if let Some(kind) = insert_kind {
            android_bridge::haptic(HapticKind::Click);
            self.mobile_insert_new_script(kind);
            return;
        }

        ui.separator();

        // Filter & sort scripts cleanly by service, then path, then name
        let q = self.mobile_ui.scripts_search.trim().to_ascii_lowercase();
        let filter = self.mobile_ui.scripts_filter;
        all_scripts.retain(|s| {
            let class_ok = match filter {
                1 => s.class == "Script",
                2 => s.class == "LocalScript",
                3 => s.class == "ModuleScript",
                _ => true,
            };
            if !class_ok {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            s.name.to_ascii_lowercase().contains(&q)
                || s.service.to_ascii_lowercase().contains(&q)
                || s.rel_path.to_ascii_lowercase().contains(&q)
        });
        let service_rank = |svc: &str| -> u8 {
            match svc {
                "ServerScriptService" => 0,
                "ReplicatedStorage" => 1,
                "StarterPlayer" => 2,
                "StarterGui" => 3,
                "Workspace" => 4,
                "ServerStorage" => 5,
                "StarterPack" => 6,
                "ReplicatedFirst" => 7,
                _ => 8,
            }
        };
        all_scripts.sort_by(|a, b| {
            service_rank(&a.service)
                .cmp(&service_rank(&b.service))
                .then_with(|| a.service.cmp(&b.service))
                .then_with(|| a.rel_path.to_ascii_lowercase().cmp(&b.rel_path.to_ascii_lowercase()))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        if all_scripts.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(if total_count == 0 {
                        "No scripts in this place yet."
                    } else {
                        "No scripts match your filter."
                    })
                    .size(12.5)
                    .color(theme::text_dim()),
                );
                if total_count == 0 {
                    ui.add_space(6.0);
                    if ui.button("+ Insert Server Script").clicked() {
                        self.mobile_insert_new_script("Script");
                    }
                }
            });
            return;
        }

        let mut pick: Option<Ref> = None;
        egui::ScrollArea::vertical()
            .id_salt("mobile_scripts_browser_scroll")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                let mut last_service = String::new();
                for s in &all_scripts {
                    if s.service != last_service {
                        if !last_service.is_empty() {
                            ui.add_space(6.0);
                        }
                        last_service = s.service.clone();
                        let (svc_icon, svc_col) = crate::class_icons::icon_for(&s.service);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                            rustudio_engine::ti::paint(ui.painter(), ir, svc_icon, svc_col);
                            ui.label(
                                RichText::new(&s.service)
                                    .size(10.5)
                                    .strong()
                                    .color(theme::text_dim()),
                            );
                        });
                    }
                    let (icon_name, icon_col) = crate::class_icons::icon_for(&s.class);
                    let row_h = if s.rel_path.is_empty() { 34.0 } else { 42.0 };
                    let row_w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(row_w, row_h), Sense::click());
                    let bg = if s.is_active {
                        Color32::from_rgba_unmultiplied(
                            theme::accent().r(),
                            theme::accent().g(),
                            theme::accent().b(),
                            42,
                        )
                    } else if resp.hovered() {
                        glass_ink(18)
                    } else {
                        glass_ink(8)
                    };
                    let stroke = if s.is_active {
                        Stroke::new(1.0, theme::accent())
                    } else {
                        Stroke::new(1.0, glass_ink(14))
                    };
                    ui.painter().rect(rect, 8.0, bg, stroke, egui::StrokeKind::Inside);

                    // Left colored script class icon (matching Explorer)
                    let badge_rect = Rect::from_center_size(
                        Pos2::new(rect.min.x + 17.0, rect.center().y),
                        Vec2::splat(18.0),
                    );
                    rustudio_engine::ti::paint(ui.painter(), badge_rect, icon_name, icon_col);

                    // Right metadata (line count + open dot)
                    let meta = format!("{} ln", s.lines);
                    let meta_galley = ui.painter().layout_no_wrap(
                        meta,
                        FontId::proportional(10.5),
                        theme::text_dim(),
                    );
                    let right_pad = 10.0;
                    let meta_x = rect.max.x - right_pad - meta_galley.size().x;
                    ui.painter().galley(
                        Pos2::new(meta_x, rect.center().y - meta_galley.size().y * 0.5),
                        meta_galley,
                        theme::text_dim(),
                    );
                    if s.is_open {
                        ui.painter().circle_filled(
                            Pos2::new(meta_x - 8.0, rect.center().y),
                            3.0,
                            theme::accent(),
                        );
                    }

                    // Script name + optional container path
                    let text_left = badge_rect.max.x + 8.0;
                    let text_right = (meta_x - if s.is_open { 16.0 } else { 8.0 }).max(text_left + 40.0);
                    let text_clip = Rect::from_min_max(
                        Pos2::new(text_left, rect.min.y),
                        Pos2::new(text_right, rect.max.y),
                    );
                    let tp = ui.painter().with_clip_rect(text_clip);
                    if s.rel_path.is_empty() {
                        tp.text(
                            Pos2::new(text_left, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &s.name,
                            FontId::proportional(12.5),
                            theme::text(),
                        );
                    } else {
                        tp.text(
                            Pos2::new(text_left, rect.min.y + 13.0),
                            egui::Align2::LEFT_CENTER,
                            &s.name,
                            FontId::proportional(12.5),
                            theme::text(),
                        );
                        tp.text(
                            Pos2::new(text_left, rect.min.y + 29.0),
                            egui::Align2::LEFT_CENTER,
                            &s.rel_path,
                            FontId::proportional(10.5),
                            theme::text_dim(),
                        );
                    }

                    if resp.clicked() {
                        pick = Some(s.r);
                    }
                }
            });

        if let Some(r) = pick {
            android_bridge::haptic(HapticKind::Tick);
            if !self.mobile_ui.open_scripts.contains(&r) {
                self.mobile_ui.open_scripts.push(r);
            }
            self.mobile_ui.active_script = Some(r);
            self.mobile_ui.scripts_browser_open = false;
            android_bridge::hide_keyboard_now();
        }
    }

    /// Renders the unified, thumb-friendly Script Editor bottom toolbar directly
    /// above the soft keyboard (and docked at the bottom edge of the script view
    /// when the keyboard is hidden). Replaces the native iOS/iPadOS keyboard bar
    /// across phones and tablets in both portrait and landscape orientations.
    pub(crate) fn render_script_bottom_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        toolbar_rect: Rect,
        active: Option<Ref>,
        ime_open: bool,
    ) -> ScriptBottomToolbarOutcome {
        let mut outcome = ScriptBottomToolbarOutcome::default();
        let (can_undo, can_redo) = active
            .map(|r| self.script_undo_redo_state(ui.ctx(), r))
            .unwrap_or((false, false));
        let has_selection = active
            .map(|r| self.script_has_selection(ui.ctx(), r))
            .unwrap_or(false);

        let bar_h = toolbar_rect.height();
        let btn_h = (bar_h - 8.0).clamp(28.0, 36.0);
        let tight_w = toolbar_rect.width() < 730.0 && toolbar_rect.width() >= 560.0;
        let is_dark = mobile_is_dark();

        // Elevated glass surface strip with crisp top hairline.
        let p = ui.painter();
        p.rect_filled(toolbar_rect, 0.0, glass_ink(7));
        p.line_segment(
            [
                Pos2::new(toolbar_rect.min.x, toolbar_rect.min.y),
                Pos2::new(toolbar_rect.max.x, toolbar_rect.min.y),
            ],
            Stroke::new(1.0, theme::divider()),
        );

        let kb_btn_w = if tight_w { 36.0 } else { 40.0 };
        let right_pad = 4.0;
        let div_gap = 9.0;
        let right_section_w = kb_btn_w + div_gap + right_pad;
        let rail_rect = Rect::from_min_max(
            Pos2::new(toolbar_rect.min.x + 4.0, toolbar_rect.min.y + 1.0),
            Pos2::new(
                (toolbar_rect.max.x - right_section_w).max(toolbar_rect.min.x + 40.0),
                toolbar_rect.max.y,
            ),
        );
        let div_x = rail_rect.max.x + 4.0;
        let cy = toolbar_rect.center().y;
        p.line_segment(
            [
                Pos2::new(div_x, cy - btn_h * 0.30),
                Pos2::new(div_x, cy + btn_h * 0.30),
            ],
            Stroke::new(1.0, theme::divider()),
        );
        let kb_rect = Rect::from_center_size(
            Pos2::new(div_x + 5.0 + kb_btn_w * 0.5, cy),
            Vec2::new(kb_btn_w, btn_h),
        );

        let paint_icon_btn = |ui: &mut egui::Ui,
                              rect: Rect,
                              resp: &egui::Response,
                              icon: &str,
                              enabled: bool,
                              elevated: bool| {
            let fill = if !enabled {
                glass_ink(6)
            } else if resp.is_pointer_button_down_on() {
                glass_ink(38)
            } else if resp.hovered() {
                glass_ink(28)
            } else if elevated {
                glass_ink(19)
            } else {
                glass_ink(14)
            };
            let stroke_col = if enabled { glass_ink(24) } else { glass_ink(10) };
            let rp = ui.painter();
            rp.rect(
                rect,
                CornerRadius::same(8),
                fill,
                Stroke::new(1.0, stroke_col),
                egui::StrokeKind::Inside,
            );
            let icon_col = if enabled {
                theme::text()
            } else {
                theme::text_dim().gamma_multiply(0.55)
            };
            let ic_sz = (btn_h * 0.52).clamp(15.0, 19.0);
            rustudio_engine::ti::paint(
                rp,
                Rect::from_center_size(rect.center(), Vec2::splat(ic_sz)),
                icon,
                icon_col,
            );
        };

        let mut rail_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("mobile_script_bottom_rail")
                .max_rect(rail_rect),
        );
        rail_ui.set_clip_rect(rail_rect);

        let scroll_out = egui::ScrollArea::horizontal()
            .id_salt("mobile_script_toolbar")
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .auto_shrink([false, false])
            .max_width(rail_rect.width())
            .max_height(rail_rect.height())
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(&mut rail_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(if tight_w { 3.5 } else { 4.5 }, 0.0);

                    let icon_w = if tight_w { 33.0 } else { 36.0 };
                    let draw_sep = |ui: &mut egui::Ui| {
                        let (sr, _) =
                            ui.allocate_exact_size(Vec2::new(5.0, btn_h), Sense::hover());
                        ui.painter().line_segment(
                            [
                                Pos2::new(sr.center().x, sr.center().y - btn_h * 0.28),
                                Pos2::new(sr.center().x, sr.center().y + btn_h * 0.28),
                            ],
                            Stroke::new(1.0, theme::divider()),
                        );
                    };

                    // Group 1: Undo / Redo
                    let (ur, undo_resp) =
                        ui.allocate_exact_size(Vec2::new(icon_w, btn_h), Sense::click());
                    paint_icon_btn(ui, ur, &undo_resp, "arrow-back-up", can_undo, false);
                    let undo_resp = if ui.input(|i| i.has_touch_screen()) {
                        undo_resp
                    } else {
                        undo_resp.on_hover_text("Undo")
                    };
                    if undo_resp.is_pointer_button_down_on() || undo_resp.clicked() {
                        outcome.touched = true;
                    }
                    if undo_resp.clicked() && can_undo {
                        if let Some(r) = active {
                            android_bridge::haptic(HapticKind::Tick);
                            self.script_mobile_action(
                                ui.ctx(),
                                r,
                                crate::script_editor::ScriptMobileAction::Undo,
                            );
                        }
                    }

                    let (rr, redo_resp) =
                        ui.allocate_exact_size(Vec2::new(icon_w, btn_h), Sense::click());
                    paint_icon_btn(ui, rr, &redo_resp, "arrow-forward-up", can_redo, false);
                    let redo_resp = if ui.input(|i| i.has_touch_screen()) {
                        redo_resp
                    } else {
                        redo_resp.on_hover_text("Redo")
                    };
                    if redo_resp.is_pointer_button_down_on() || redo_resp.clicked() {
                        outcome.touched = true;
                    }
                    if redo_resp.clicked() && can_redo {
                        if let Some(r) = active {
                            android_bridge::haptic(HapticKind::Tick);
                            self.script_mobile_action(
                                ui.ctx(),
                                r,
                                crate::script_editor::ScriptMobileAction::Redo,
                            );
                        }
                    }

                    draw_sep(ui);

                    // Group 2: Large, tactile Luau quick-insert keycaps
                    let key_pad_x = if tight_w { 7.5 } else { 9.5 };
                    for (lbl, txt, back, is_symbol, min_w) in [
                        ("Tab", "\t", 0usize, false, if tight_w { 42.0 } else { 46.0 }),
                        ("()", "()", 1, true, if tight_w { 38.0 } else { 42.0 }),
                        ("{}", "{}", 1, true, if tight_w { 38.0 } else { 42.0 }),
                        ("\"\"", "\"\"", 1, true, if tight_w { 38.0 } else { 42.0 }),
                        ("=", " = ", 0, true, if tight_w { 35.0 } else { 38.0 }),
                        (":", ":", 0, true, if tight_w { 35.0 } else { 38.0 }),
                        ("local", "local ", 0, false, if tight_w { 48.0 } else { 52.0 }),
                        ("end", "end\n", 0, false, if tight_w { 42.0 } else { 46.0 }),
                    ] {
                        let font = if is_symbol {
                            FontId::monospace(14.5)
                        } else {
                            FontId::monospace(13.0)
                        };
                        let galley =
                            ui.painter().layout_no_wrap(lbl.to_string(), font, theme::text());
                        let w = (galley.size().x + key_pad_x * 2.0).max(min_w);
                        let (kr, resp) =
                            ui.allocate_exact_size(Vec2::new(w, btn_h), Sense::click());
                        let fill = if resp.is_pointer_button_down_on() {
                            glass_ink(42)
                        } else if resp.hovered() {
                            glass_ink(31)
                        } else {
                            glass_ink(21)
                        };
                        let kp = ui.painter();
                        kp.rect(
                            kr,
                            CornerRadius::same(8),
                            fill,
                            Stroke::new(1.0, glass_ink(30)),
                            egui::StrokeKind::Inside,
                        );
                        // Subtle bottom keycap lip for tactile depth on dark glass.
                        if is_dark {
                            kp.line_segment(
                                [
                                    Pos2::new(kr.min.x + 6.0, kr.max.y - 1.0),
                                    Pos2::new(kr.max.x - 6.0, kr.max.y - 1.0),
                                ],
                                Stroke::new(1.0, Color32::from_black_alpha(95)),
                            );
                        }
                        kp.galley(
                            Pos2::new(
                                kr.center().x - galley.size().x * 0.5,
                                kr.center().y - galley.size().y * 0.5,
                            ),
                            galley,
                            theme::text(),
                        );
                        if resp.is_pointer_button_down_on() || resp.clicked() {
                            outcome.touched = true;
                        }
                        if resp.clicked() {
                            android_bridge::haptic(HapticKind::Tick);
                            if let Some(r) = active {
                                self.script_mobile_action(
                                    ui.ctx(),
                                    r,
                                    crate::script_editor::ScriptMobileAction::InsertWithOffset(
                                        txt, back,
                                    ),
                                );
                            } else {
                                android_bridge::push_ime_text(txt.to_string());
                            }
                        }
                    }

                    draw_sep(ui);

                    // Group 3: Select All / Copy / Cut / Paste
                    let pill_pad_x = if tight_w { 7.0 } else { 9.0 };
                    let mut action_pill =
                        |ui: &mut egui::Ui, lbl: &str, highlight: bool, min_w: f32| -> bool {
                            let galley = ui.painter().layout_no_wrap(
                                lbl.to_string(),
                                FontId::proportional(12.5),
                                theme::text(),
                            );
                            let w = (galley.size().x + pill_pad_x * 2.0).max(min_w);
                            let (pr, resp) =
                                ui.allocate_exact_size(Vec2::new(w, btn_h), Sense::click());
                            let acc = theme::accent();
                            let (fill, stroke_col) = if highlight {
                                let a = if resp.is_pointer_button_down_on() {
                                    96
                                } else if resp.hovered() {
                                    68
                                } else {
                                    46
                                };
                                (
                                    Color32::from_rgba_unmultiplied(acc.r(), acc.g(), acc.b(), a),
                                    Color32::from_rgba_unmultiplied(acc.r(), acc.g(), acc.b(), 165),
                                )
                            } else {
                                let f = if resp.is_pointer_button_down_on() {
                                    glass_ink(36)
                                } else if resp.hovered() {
                                    glass_ink(26)
                                } else {
                                    glass_ink(14)
                                };
                                (f, glass_ink(22))
                            };
                            let pp = ui.painter();
                            pp.rect(
                                pr,
                                CornerRadius::same(8),
                                fill,
                                Stroke::new(1.0, stroke_col),
                                egui::StrokeKind::Inside,
                            );
                            pp.galley(
                                Pos2::new(
                                    pr.center().x - galley.size().x * 0.5,
                                    pr.center().y - galley.size().y * 0.5,
                                ),
                                galley,
                                theme::text(),
                            );
                            if resp.is_pointer_button_down_on() || resp.clicked() {
                                outcome.touched = true;
                            }
                            resp.clicked()
                        };

                    if action_pill(ui, "All", false, if tight_w { 34.0 } else { 38.0 }) {
                        if let Some(r) = active {
                            android_bridge::haptic(HapticKind::Tick);
                            self.script_mobile_action(
                                ui.ctx(),
                                r,
                                crate::script_editor::ScriptMobileAction::SelectAll,
                            );
                        }
                    }
                    if action_pill(ui, "Copy", has_selection, if tight_w { 44.0 } else { 48.0 }) {
                        if let Some(r) = active {
                            if let Some(txt) = self.script_mobile_action(
                                ui.ctx(),
                                r,
                                crate::script_editor::ScriptMobileAction::Copy,
                            ) {
                                android_bridge::haptic(HapticKind::Click);
                                android_bridge::clipboard_set(&txt);
                                ui.ctx().copy_text(txt);
                            }
                        }
                    }
                    if action_pill(ui, "Cut", has_selection, if tight_w { 38.0 } else { 42.0 }) {
                        if let Some(r) = active {
                            if let Some(txt) = self.script_mobile_action(
                                ui.ctx(),
                                r,
                                crate::script_editor::ScriptMobileAction::Cut,
                            ) {
                                android_bridge::haptic(HapticKind::Click);
                                android_bridge::clipboard_set(&txt);
                                ui.ctx().copy_text(txt);
                            }
                        }
                    }
                    if action_pill(ui, "Paste", false, if tight_w { 46.0 } else { 50.0 }) {
                        if let Some(r) = active {
                            if let Some(clip) = android_bridge::clipboard_get() {
                                if !clip.is_empty() {
                                    android_bridge::haptic(HapticKind::Click);
                                    self.script_mobile_action(
                                        ui.ctx(),
                                        r,
                                        crate::script_editor::ScriptMobileAction::Insert(&clip),
                                    );
                                }
                            }
                        }
                    }
                });
            });

        // Subtle horizontal scroll fade indicators when buttons overflow on narrow portrait screens.
        let max_scroll_x = (scroll_out.content_size.x - scroll_out.inner_rect.width()).max(0.0);
        if max_scroll_x > 2.0 {
            let fade_base = glass_surface(255);
            let fp = ui.painter().with_clip_rect(rail_rect);
            if scroll_out.state.offset.x > 2.0 {
                for (step, a) in [(0.0_f32, 180u8), (5.0, 100), (10.0, 40)] {
                    let band = Rect::from_min_max(
                        Pos2::new(rail_rect.min.x + step, rail_rect.min.y + 2.0),
                        Pos2::new(rail_rect.min.x + step + 5.0, rail_rect.max.y - 2.0),
                    );
                    fp.rect_filled(
                        band,
                        0.0,
                        Color32::from_rgba_unmultiplied(fade_base.r(), fade_base.g(), fade_base.b(), a),
                    );
                }
            }
            if scroll_out.state.offset.x < max_scroll_x - 2.0 {
                for (step, a) in [(0.0_f32, 180u8), (5.0, 100), (10.0, 40)] {
                    let band = Rect::from_min_max(
                        Pos2::new(rail_rect.max.x - step - 5.0, rail_rect.min.y + 2.0),
                        Pos2::new(rail_rect.max.x - step, rail_rect.max.y - 2.0),
                    );
                    fp.rect_filled(
                        band,
                        0.0,
                        Color32::from_rgba_unmultiplied(fade_base.r(), fade_base.g(), fade_base.b(), a),
                    );
                }
            }
        }

        // Right-pinned Keyboard Hide / Show toggle (always reachable without scrolling).
        let kb_id = ui.id().with("mobile_script_kb_toggle");
        let kb_resp = ui.interact(kb_rect, kb_id, Sense::click());
        let kb_icon = if ime_open { "keyboard-hide" } else { "keyboard-show" };
        paint_icon_btn(ui, kb_rect, &kb_resp, kb_icon, true, ime_open);
        let kb_resp = if ui.input(|i| i.has_touch_screen()) {
            kb_resp
        } else {
            kb_resp.on_hover_text(if ime_open { "Hide Keyboard" } else { "Show Keyboard" })
        };
        if kb_resp.clicked() {
            android_bridge::haptic(HapticKind::Tick);
            if ime_open {
                outcome.dismissed_keyboard = true;
                android_bridge::hide_keyboard_now();
                ui.ctx().output_mut(|o| o.ime = None);
                if let Some(r) = active {
                    let ed_id = egui::Id::new(("script_text", r));
                    if has_selection {
                        self.mobile_ui.script_ime_suppressed = true;
                        ui.ctx().memory_mut(|m| m.request_focus(ed_id));
                        let f = ui.ctx().cumulative_frame_nr();
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(
                                egui::Id::new(crate::script_editor::SCRIPT_IME_SUPPRESSED_FRAME_KEY),
                                f,
                            );
                        });
                    } else {
                        self.mobile_ui.script_ime_suppressed = false;
                        ui.ctx().memory_mut(|m| {
                            if let Some(foc) = m.focused() {
                                m.surrender_focus(foc);
                            }
                        });
                    }
                }
            } else {
                outcome.opened_keyboard = true;
                outcome.touched = true;
                self.mobile_ui.script_touch_select = false;
                self.mobile_ui.script_ime_suppressed = false;
                if self.uses_script_dom() {
                    crate::script_editor::web_dom::exec_command("focus", None);
                } else if let Some(r) = active {
                    ui.ctx().memory_mut(|m| m.request_focus(egui::Id::new(("script_text", r))));
                }
                android_bridge::show_keyboard_now();
                let ime_r = toolbar_rect;
                ui.ctx().output_mut(|o| {
                    if o.ime.is_none() {
                        o.ime = Some(egui::output::IMEOutput {
                            rect: ime_r,
                            cursor_rect: ime_r,
                            should_interrupt_composition: false,
                            purpose: egui::IMEPurpose::Normal,
                        });
                    }
                });
            }
        } else if !ime_open && kb_resp.is_pointer_button_down_on() {
            outcome.touched = true;
        }

        if !outcome.dismissed_keyboard
            && ui.ctx().input(|i| {
                (i.pointer.any_down() || i.pointer.any_released())
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|pt| rail_rect.contains(pt))
            })
        {
            outcome.touched = true;
        }

        outcome
    }

    fn mobile_scripts_body(
        &mut self,
        ui: &mut egui::Ui,
        compact_chrome: bool,
        ime_open: bool,
        header_keep_focus: bool,
    ) {
        if self.mobile_ui.open_scripts.is_empty() || self.mobile_ui.scripts_browser_open {
            self.mobile_ui.script_ime_suppressed = false;
            self.mobile_scripts_browser(ui);
            return;
        }

        // Tell the iOS/iPadOS bridge to hide the native keyboard accessory bar
        // because Rustudio renders its own richer script toolbar directly above it.
        let frame_nr = ui.ctx().cumulative_frame_nr();
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                egui::Id::new(crate::script_editor::SCRIPT_CUSTOM_ACCESSORY_FRAME_KEY),
                frame_nr,
            );
        });

        let mut close_one = None;
        let mut keep_script_focus = header_keep_focus;

        if compact_chrome {
            // Single clean top bar (Browse + full-width scrollable tabs +
            // Fullscreen / Select Mode / Close) — all editing controls live in
            // the larger bottom bar right above the keyboard.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let browse_btn =
                    icon_pill(ui, "list-tree", 24.0, false, theme::text(), "Browse Scripts");
                if browse_btn.clicked() {
                    android_bridge::haptic(HapticKind::Tick);
                    self.mobile_ui.scripts_browser_open = true;
                    self.mobile_ui.script_ime_suppressed = false;
                }
                let controls_w = 84.0;
                let tabs_max_w = (ui.available_width() - controls_w).max(60.0);
                egui::ScrollArea::horizontal()
                    .id_salt("mobile_script_tabs_compact")
                    .auto_shrink([false, true])
                    .max_width(tabs_max_w)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            let open_list = self.mobile_ui.open_scripts.clone();
                            for r in open_list {
                                let (name, cls) = self
                                    .game
                                    .doc
                                    .dom
                                    .get_by_ref(r)
                                    .map(|i| (i.name.clone(), i.class.as_str().to_string()))
                                    .unwrap_or_else(|| ("Script".into(), "Script".into()));
                                let (ic, ic_col) = crate::class_icons::icon_for(&cls);
                                let sel = self.mobile_ui.active_script == Some(r);
                                let mut job = egui::text::LayoutJob::default();
                                if let Some((ch, fam)) = rustudio_engine::ti::glyph(ic) {
                                    job.append(
                                        &ch.to_string(),
                                        0.0,
                                        egui::TextFormat {
                                            font_id: FontId::new(12.5, fam),
                                            color: ic_col,
                                            ..Default::default()
                                        },
                                    );
                                    job.append(
                                        " ",
                                        0.0,
                                        egui::TextFormat {
                                            font_id: FontId::proportional(12.0),
                                            color: if sel { Color32::WHITE } else { theme::text() },
                                            ..Default::default()
                                        },
                                    );
                                }
                                job.append(
                                    &name,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(12.0),
                                        color: if sel { Color32::WHITE } else { theme::text() },
                                        ..Default::default()
                                    },
                                );
                                let tab_resp = ui.selectable_label(sel, job);
                                if tab_resp.clicked() {
                                    self.mobile_ui.active_script = Some(r);
                                    self.mobile_ui.script_ime_suppressed = false;
                                }
                                if icon_pill(ui, "x", 18.0, false, theme::text_dim(), "Close Script")
                                    .clicked()
                                {
                                    close_one = Some(r);
                                }
                            }
                        });
                    });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if icon_pill(ui, "x", 24.0, false, theme::text(), "Close").clicked() {
                        self.mobile_ui.open_drawer = None;
                        self.mobile_ui.script_ime_suppressed = false;
                    }
                    let sel_tip = if self.mobile_ui.script_touch_select {
                        "Text Select Mode (On — drag to highlight, 2nd finger scrolls)"
                    } else {
                        "Scroll Mode (drag to scroll, tap to edit)"
                    };
                    let sel_resp = icon_pill(
                        ui,
                        "cursor-text",
                        24.0,
                        self.mobile_ui.script_touch_select,
                        theme::text(),
                        sel_tip,
                    );
                    if sel_resp.is_pointer_button_down_on() || sel_resp.clicked() {
                        keep_script_focus = true;
                    }
                    if sel_resp.clicked() {
                        android_bridge::haptic(HapticKind::Tick);
                        let was_select = self.mobile_ui.script_touch_select;
                        self.mobile_ui.script_touch_select = !self.mobile_ui.script_touch_select;
                        if self.mobile_ui.script_touch_select {
                            self.mobile_ui.script_ime_suppressed = false;
                            android_bridge::hide_keyboard_now();
                        } else if was_select && !ime_open {
                            self.mobile_ui.script_ime_suppressed = true;
                        }
                    }
                    let fs_icon = if self.mobile_ui.scripts_fullscreen {
                        "minimize"
                    } else {
                        "maximize"
                    };
                    let fs_resp = icon_pill(
                        ui,
                        fs_icon,
                        24.0,
                        self.mobile_ui.scripts_fullscreen,
                        theme::text(),
                        "Toggle Fullscreen",
                    );
                    if fs_resp.is_pointer_button_down_on() || fs_resp.clicked() {
                        keep_script_focus = true;
                    }
                    if fs_resp.clicked() {
                        android_bridge::haptic(HapticKind::Tick);
                        self.mobile_ui.scripts_fullscreen = !self.mobile_ui.scripts_fullscreen;
                        self.mobile_ui.layout.scripts_fullscreen = self.mobile_ui.scripts_fullscreen;
                        android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                    }
                });
            });
        } else {
            egui::ScrollArea::horizontal()
                .id_salt("mobile_script_tabs")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let open_list = self.mobile_ui.open_scripts.clone();
                        for r in open_list {
                            let (name, cls) = self
                                .game
                                .doc
                                .dom
                                .get_by_ref(r)
                                .map(|i| (i.name.clone(), i.class.as_str().to_string()))
                                .unwrap_or_else(|| ("Script".into(), "Script".into()));
                            let (ic, ic_col) = crate::class_icons::icon_for(&cls);
                            let sel = self.mobile_ui.active_script == Some(r);
                            let mut job = egui::text::LayoutJob::default();
                            if let Some((ch, fam)) = rustudio_engine::ti::glyph(ic) {
                                job.append(
                                    &ch.to_string(),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::new(13.0, fam),
                                        color: ic_col,
                                        ..Default::default()
                                    },
                                );
                                job.append(
                                    " ",
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(12.5),
                                        color: if sel { Color32::WHITE } else { theme::text() },
                                        ..Default::default()
                                    },
                                );
                            }
                            job.append(
                                &name,
                                0.0,
                                egui::TextFormat {
                                    font_id: FontId::proportional(12.5),
                                    color: if sel { Color32::WHITE } else { theme::text() },
                                    ..Default::default()
                                },
                            );
                            if ui.selectable_label(sel, job).clicked() {
                                self.mobile_ui.active_script = Some(r);
                                self.mobile_ui.script_ime_suppressed = false;
                            }
                            if icon_pill(ui, "x", 20.0, false, theme::text_dim(), "Close Script")
                                .clicked()
                            {
                                close_one = Some(r);
                            }
                        }
                    });
                });
        }
        if let Some(r) = close_one {
            self.mobile_ui.open_scripts.retain(|x| *x != r);
            self.live_script_closed(r);
            if self.mobile_ui.active_script == Some(r) {
                self.mobile_ui.active_script = self.mobile_ui.open_scripts.first().copied();
                self.mobile_ui.script_ime_suppressed = false;
            }
        }

        let active = self.mobile_ui.active_script;
        if !compact_chrome {
            ui.separator();
        } else {
            ui.add_space(2.0);
        }

        // Always dock the unified quick-action & Luau keycap toolbar at the bottom
        // edge right above the soft keyboard across all orientations and devices.
        let avail = ui.available_rect_before_wrap();
        let (editor_rect, toolbar_rect) = crate::script_editor::script_bottom_toolbar_split(avail);

        // Render the bottom toolbar BEFORE `script_tab_ui` so snippet/Tab/Undo/
        // Copy/Cut/Paste taps apply on the exact same frame with zero lag.
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("mobile_script_bottom_toolbar")
                .max_rect(toolbar_rect),
        );
        bar_ui.set_clip_rect(toolbar_rect);
        let bar_outcome =
            self.render_script_bottom_toolbar(&mut bar_ui, toolbar_rect, active, ime_open);

        if let Some(r) = self.mobile_ui.active_script {
            ui.scope_builder(
                egui::UiBuilder::new()
                    .id(ui.id().with(("mobile_script_tab", r)))
                    .max_rect(editor_rect),
                |ui| {
                    ui.set_clip_rect(editor_rect);
                    self.script_tab_ui(ui, r);
                },
            );
        }
        ui.advance_cursor_after_rect(avail);

        // Re-assert focus AFTER `script_tab_ui` so `TextEdit`'s `clicked_elsewhere()`
        // on pointer-down/up over the bottom toolbar or top-right Select/Fullscreen
        // buttons cannot surrender focus, drop the selection, or dismiss the keyboard.
        if (bar_outcome.touched || keep_script_focus) && !bar_outcome.dismissed_keyboard {
            if self.uses_script_dom() {
                crate::script_editor::web_dom::exec_command("focus", None);
            } else if let Some(r) = active {
                ui.ctx().memory_mut(|m| m.request_focus(egui::Id::new(("script_text", r))));
                if !self.mobile_ui.script_touch_select && !self.mobile_ui.script_ime_suppressed {
                    android_bridge::keep_keyboard_alive();
                    let ime_r = editor_rect;
                    ui.ctx().output_mut(|o| {
                        if o.ime.is_none() {
                            o.ime = Some(egui::output::IMEOutput {
                                rect: ime_r,
                                cursor_rect: ime_r,
                                should_interrupt_composition: false,
                                purpose: egui::IMEPurpose::Normal,
                            });
                        }
                    });
                } else {
                    ui.ctx().output_mut(|o| o.ime = None);
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(
                            egui::Id::new(crate::script_editor::SCRIPT_IME_SUPPRESSED_FRAME_KEY),
                            frame_nr,
                        );
                    });
                }
                ui.ctx().request_repaint();
            }
        }
    }

    fn mobile_menu_sheet(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let ease = ease_out_cubic(self.mobile_ui.anims.menu);
        if ease <= 0.005 {
            return;
        }
        let panel_w = (screen.width() - insets[0] - insets[2] - 16.0).clamp(268.0, 336.0);
        let inner_w = panel_w - 20.0;
        let pos = Pos2::new(
            screen.min.x + insets[0].max(8.0),
            screen.min.y + insets[1].max(6.0) + 46.0 - (1.0 - ease) * 16.0,
        );
        let max_h = (screen.height() - insets[1] - insets[3] - 132.0).max(160.0);
        let tab_pos_anim = self.mobile_ui.anims.menu_tab_pos;
        let t_haptics = self.mobile_ui.anims.toggle_haptics;
        let t_double = self.mobile_ui.anims.toggle_double_tap;
        let t_long = self.mobile_ui.anims.toggle_long_press;
        let t_vcursor = self.mobile_ui.anims.toggle_virtual_cursor;
        let t_vkeyboard = self.mobile_ui.anims.toggle_virtual_keyboard;
        let t_classic = self.mobile_ui.anims.toggle_classic_thumbstick;
        let t_rot_lock = self.mobile_ui.anims.toggle_rotation_lock;

        let menu_tile = |ui: &mut egui::Ui, w: f32, h: f32, icon: &str, label: &str| -> bool {
            let enabled = ui.is_enabled();
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
            let fill = if !enabled {
                glass_ink(8)
            } else if resp.is_pointer_button_down_on() {
                glass_ink(26)
            } else if resp.hovered() {
                glass_ink(18)
            } else {
                glass_ink(11)
            };
            let p = ui.painter();
            p.rect_filled(r, CornerRadius::same(9), fill);
            let icon_r = Rect::from_center_size(Pos2::new(r.min.x + 17.0, r.center().y), Vec2::splat(16.0));
            rustudio_engine::ti::paint(p, icon_r, icon, theme::text());
            let font = FontId::proportional(13.0);
            let text_x = r.min.x + 31.0;
            let max_text_w = (r.max.x - text_x - 6.0).max(20.0);
            let galley = p.layout_no_wrap(label.to_string(), font.clone(), theme::text());
            let text = if galley.size().x <= max_text_w {
                label.to_string()
            } else {
                let mut s = label.to_string();
                while !s.is_empty() {
                    s.pop();
                    let cand = format!("{s}…");
                    if p.layout_no_wrap(cand.clone(), font.clone(), theme::text()).size().x <= max_text_w {
                        break;
                    }
                }
                format!("{s}…")
            };
            p.text(
                Pos2::new(text_x, r.center().y),
                Align2::LEFT_CENTER,
                text,
                font,
                theme::text(),
            );
            enabled && resp.clicked()
        };

        let menu_toggle = |ui: &mut egui::Ui, w: f32, label: &str, val: &mut bool, anim_t: f32| -> bool {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
            let clicked = resp.clicked();
            if clicked {
                *val = !*val;
                android_bridge::haptic(HapticKind::Tick);
            }
            let p = ui.painter();
            let fill = if resp.hovered() {
                glass_ink(16)
            } else {
                glass_ink(10)
            };
            p.rect_filled(r, CornerRadius::same(9), fill);
            p.text(
                Pos2::new(r.min.x + 11.0, r.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(13.5),
                theme::text(),
            );
            let sw = Rect::from_center_size(Pos2::new(r.max.x - 28.0, r.center().y), Vec2::new(40.0, 22.0));
            let sw_fill = lerp_color(
                glass_ink(28),
                theme::success(),
                anim_t,
            );
            p.rect_filled(sw, CornerRadius::same(11), sw_fill);
            let knob_x = sw.min.x + 11.0 + (sw.width() - 22.0) * anim_t.clamp(0.0, 1.0);
            p.circle_filled(Pos2::new(knob_x, sw.center().y), 8.5, theme::text_on(sw_fill));
            clicked
        };

        let section_hdr = |ui: &mut egui::Ui, text: &str| {
            ui.label(
                RichText::new(text)
                    .size(10.5)
                    .strong()
                    .color(theme::text_dim()),
            );
        };

        egui::Area::new(egui::Id::new("mobile_menu_sheet"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .interactable(self.mobile_ui.menu_open)
            .sense(if self.mobile_ui.menu_open { Sense::click_and_drag() } else { Sense::hover() })
            .show(ctx, |ui| {
                ui.multiply_opacity(ease);
                Frame::new()
                    .fill(glass_surface(250))
                    .stroke(glass_border())
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(inner_w);
                        // Header: elided place title + close button.
                        let dirty = if self.game.doc.dirty() { " •" } else { "" };
                        let title_full = format!("{}{dirty}", self.game.doc.title);
                        let mut close_header = false;
                        ui.horizontal(|ui| {
                            let title_w = (inner_w - 34.0).max(80.0);
                            let (tr, _) = ui.allocate_exact_size(Vec2::new(title_w, 26.0), Sense::hover());
                            let font = FontId::proportional(13.5);
                            let p = ui.painter();
                            let galley = p.layout_no_wrap(title_full.clone(), font.clone(), theme::text());
                            let shown_title = if galley.size().x <= title_w {
                                title_full
                            } else {
                                let mut s = title_full;
                                while !s.is_empty() {
                                    s.pop();
                                    let cand = format!("{s}…");
                                    if p.layout_no_wrap(cand, font.clone(), theme::text()).size().x <= title_w {
                                        break;
                                    }
                                }
                                format!("{s}…")
                            };
                            p.text(
                                Pos2::new(tr.min.x + 2.0, tr.center().y),
                                Align2::LEFT_CENTER,
                                shown_title,
                                font,
                                theme::text(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                    close_header = true;
                                }
                            });
                        });
                        if close_header {
                            self.mobile_ui.menu_open = false;
                        }
                        ui.add_space(4.0);

                        // 3-tab segmented control with smooth gliding active pill
                        Frame::new()
                            .fill(glass_ink(10))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(3))
                            .show(ui, |ui| {
                                let bar_w = (inner_w - 6.0).max(180.0);
                                let tab_gap = 4.0;
                                let tab_w = ((bar_w - tab_gap * 2.0) / 3.0).floor().max(60.0);
                                let (bar_r, _) = ui.allocate_exact_size(Vec2::new(bar_w, 28.0), Sense::hover());
                                // Gliding blue indicator pill
                                let pill_x = bar_r.min.x + tab_pos_anim.clamp(0.0, 2.0) * (tab_w + tab_gap);
                                let pill_r = Rect::from_min_size(Pos2::new(pill_x, bar_r.min.y), Vec2::new(tab_w, 28.0));
                                ui.painter().rect_filled(pill_r, CornerRadius::same(8), theme::accent());
                                for (idx, (tab, label)) in [
                                    (MobileMenuTab::Place, "Place"),
                                    (MobileMenuTab::Controls, "Controls"),
                                    (MobileMenuTab::Display, "Display"),
                                ]
                                .into_iter()
                                .enumerate()
                                {
                                    let tr = Rect::from_min_size(
                                        Pos2::new(bar_r.min.x + idx as f32 * (tab_w + tab_gap), bar_r.min.y),
                                        Vec2::new(tab_w, 28.0),
                                    );
                                    let resp = ui.interact(tr, ui.id().with(("mob_menu_tab", idx)), Sense::click());
                                    let dist = (tab_pos_anim - idx as f32).abs().clamp(0.0, 1.0);
                                    let col = lerp_color(theme::text_on(theme::accent()), theme::text_dim(), dist);
                                    ui.painter().text(
                                        tr.center(),
                                        Align2::CENTER_CENTER,
                                        label,
                                        FontId::proportional(13.0),
                                        col,
                                    );
                                    if resp.clicked() {
                                        android_bridge::haptic(HapticKind::Tick);
                                        self.mobile_ui.menu_tab = tab;
                                    }
                                }
                            });
                        ui.add_space(6.0);

                        egui::ScrollArea::vertical()
                            .id_salt("mobile_menu_scroll")
                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                            .max_height(max_h)
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                let mut action: Option<&str> = None;
                                let mut close = false;
                                let mut enter_custom = false;
                                let mut save_selection_to_roblox = false;
                                let gap = 6.0;
                                let col_w = ((inner_w - gap) / 2.0).floor().max(110.0);

                                match self.mobile_ui.menu_tab {
                                    MobileMenuTab::Place => {
                                        let th = 32.0;
                                        let edit = !self.game.is_playing();
                                        let can_cloud = edit
                                            && self.game.doc.kind
                                                == rustudio_core::doc::DocKind::Place;
                                        section_hdr(ui, "FILE");
                                        ui.add_enabled_ui(edit, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = gap;
                                                if menu_tile(ui, col_w, th, "home", "Start Page") {
                                                    action = Some("close_place");
                                                    close = true;
                                                }
                                                if menu_tile(ui, col_w, th, "file-plus", "New Place") {
                                                    action = Some("new");
                                                    close = true;
                                                }
                                            });
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = gap;
                                                if menu_tile(ui, col_w, th, "folder-open", "Open File…") {
                                                    action = Some("open");
                                                    close = true;
                                                }
                                                #[cfg(target_arch = "wasm32")]
                                                if menu_tile(ui, col_w, th, "building-castle", "Castle Template") {
                                                    if let Some(castle) = rustudio_core::assets::read_studio_file("templates/castle.rbxl") {
                                                        self.open_bytes("Castle", &castle);
                                                        self.game.doc.clear_history();
                                                    }
                                                    close = true;
                                                }
                                                #[cfg(not(target_arch = "wasm32"))]
                                                if menu_tile(ui, col_w, th, "cloud-download", "Open Roblox…") {
                                                    action = Some("open_roblox");
                                                    close = true;
                                                }
                                            });
                                        });

                                        ui.add_space(3.0);
                                        section_hdr(ui, "SAVE & PUBLISH");
                                        ui.add_enabled_ui(edit, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = gap;
                                                if menu_tile(ui, col_w, th, "device-floppy", "Save") {
                                                    action = Some("save");
                                                    close = true;
                                                }
                                                if menu_tile(ui, col_w, th, "file-export", "Save As…") {
                                                    action = Some("save_as");
                                                    close = true;
                                                }
                                            });
                                        });
                                        ui.add_enabled_ui(can_cloud, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = gap;
                                                if menu_tile(ui, col_w, th, "cloud-upload", "Save Roblox") {
                                                    action = Some("save_roblox");
                                                    close = true;
                                                }
                                                if menu_tile(ui, col_w, th, "upload", "Publish") {
                                                    action = Some("publish");
                                                    close = true;
                                                }
                                            });
                                            if self.can_direct_publish_cloud() {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = gap;
                                                    if menu_tile(ui, col_w, th, "cloud-upload", "Save Roblox As…") {
                                                        action = Some("save_roblox_as");
                                                        close = true;
                                                    }
                                                    if menu_tile(ui, col_w, th, "upload", "Publish As…") {
                                                        action = Some("publish_as");
                                                        close = true;
                                                    }
                                                });
                                            }
                                        });
                                        let has_sel = !self.game.doc.selection.is_empty();
                                        ui.add_enabled_ui(has_sel, |ui| {
                                            if menu_tile(ui, inner_w, th, "cloud-upload", "Save Selection to Roblox…") {
                                                save_selection_to_roblox = true;
                                                close = true;
                                            }
                                        });

                                        ui.add_space(3.0);
                                        section_hdr(ui, "STUDIO");
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            ui.add_enabled_ui(!self.game.is_playing(), |ui| {
                                                if menu_tile(ui, col_w, th, "movie", "Animation Editor") {
                                                    self.mobile_ui.open_drawer = Some(MobileDrawer::Anim);
                                                    close = true;
                                                }
                                            });
                                            if menu_tile(ui, col_w, th, "user-plus", "Rig Builder") {
                                                self.mobile_ui.open_drawer = Some(MobileDrawer::Rigs);
                                                self.chars.open = false;
                                                close = true;
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            if menu_tile(ui, col_w, th, "puzzle", "Plugins") {
                                                self.mobile_ui.open_drawer = Some(MobileDrawer::Plugins);
                                                close = true;
                                            }
                                            if menu_tile(ui, col_w, th, "plug", "Manage Plugins") {
                                                action = Some("manage_plugins");
                                                close = true;
                                            }
                                        });
                                        #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            if menu_tile(ui, inner_w, th, "file-plus", "Import Local Plugin (.rbxm / .lua)…") {
                                                action = Some("plugins_folder");
                                                close = true;
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            if menu_tile(ui, col_w, th, "adjustments", "Game Settings") {
                                                action = Some("experience_settings");
                                                close = true;
                                            }
                                            if menu_tile(ui, col_w, th, "settings", "Studio Settings") {
                                                action = Some("studio_settings");
                                                close = true;
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            if menu_tile(ui, inner_w, th, "user", "Avatar Settings") {
                                                action = Some("avatar_settings");
                                                close = true;
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            let dev_label = if self.device_sim.shown { "Device Sim (On)" } else { "Device Simulator" };
                                            if menu_tile(ui, col_w, th, "device-mobile", dev_label) {
                                                action = Some("device_simulator");
                                                close = true;
                                            }
                                            let pad_label = if self.device_sim.controller { "Controller (On)" } else { "Controller" };
                                            if menu_tile(ui, col_w, th, "rs-virtual-controller", pad_label) {
                                                action = Some("device_controller");
                                                close = true;
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = gap;
                                            let mcp_label = if self.mcp.wanted() { "MCP Server (On)" } else { "MCP Server" };
                                            if menu_tile(ui, col_w, th, "terminal", mcp_label) {
                                                self.mcp.panel_open = true;
                                                close = true;
                                            }
                                            if menu_tile(ui, col_w, th, "users", "Collaborate") {
                                                self.cloud.live_collaborators_open = true;
                                                close = true;
                                            }
                                        });
                                    }
                                    MobileMenuTab::Controls => {
                                        section_hdr(ui, "TOUCH");
                                        let mut layout_dirty = false;
                                        if menu_toggle(ui, inner_w, "Haptic Feedback", &mut self.mobile_ui.layout.haptics_enabled, t_haptics) {
                                            android_bridge::set_haptics_enabled(self.mobile_ui.layout.haptics_enabled);
                                            layout_dirty = true;
                                        }
                                        if menu_toggle(ui, inner_w, "Double-Tap to Focus", &mut self.mobile_ui.layout.double_tap_focus, t_double) {
                                            layout_dirty = true;
                                        }
                                        if menu_toggle(ui, inner_w, "Long-Press Quick Menu", &mut self.mobile_ui.layout.long_press_menu, t_long) {
                                            layout_dirty = true;
                                        }
                                        let mut vc_on = rustudio_core::rustudio_settings::virtual_mouse_enabled();
                                        if menu_toggle(ui, inner_w, "Virtual Mouse", &mut vc_on, t_vcursor) {
                                            rustudio_core::rustudio_settings::set_virtual_mouse_enabled(vc_on);
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut vk_on = self.mobile_ui.virtual_keyboard.enabled;
                                        if menu_toggle(ui, inner_w, "Virtual Keyboard", &mut vk_on, t_vkeyboard) {
                                            self.mobile_ui.virtual_keyboard.set_enabled(vk_on);
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut classic_on = rustudio_core::rustudio_settings::classic_thumbstick();
                                        if menu_toggle(ui, inner_w, "Classic Thumbstick", &mut classic_on, t_classic) {
                                            rustudio_core::rustudio_settings::set_classic_thumbstick(classic_on);
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        if layout_dirty {
                                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                        }

                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            section_hdr(ui, "GRID SNAP (STUDS)");
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                let on = self.game.snap_move;
                                                let lbl = if on { "On" } else { "Off" };
                                                let pill = egui::Button::new(
                                                    RichText::new(lbl)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(if on { theme::text_on(theme::success()) } else { theme::text_dim() }),
                                                )
                                                .fill(if on {
                                                    theme::success()
                                                } else {
                                                    glass_ink(16)
                                                })
                                                .corner_radius(CornerRadius::same(10));
                                                if ui.add_sized([42.0, 22.0], pill).clicked() {
                                                    self.game.snap_move = !self.game.snap_move;
                                                    self.ui.layout_dirty = true;
                                                    android_bridge::haptic(HapticKind::Tick);
                                                }
                                            });
                                        });
                                        let step_w = ((inner_w - 4.0 * (SNAP_STEPS.len() as f32 - 1.0)) / SNAP_STEPS.len() as f32)
                                            .floor()
                                            .max(40.0);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            for &s in SNAP_STEPS {
                                                let sel = self.game.snap_move && (self.game.move_inc - s).abs() < 0.05;
                                                let lbl = if s < 1.0 { format!("{s}") } else { format!("{s:.0}") };
                                                let btn = egui::Button::new(
                                                    RichText::new(lbl)
                                                        .size(13.0)
                                                        .strong()
                                                        .color(if sel { theme::text_on(theme::accent()) } else { theme::text() }),
                                                )
                                                .fill(if sel {
                                                    theme::accent()
                                                } else {
                                                    glass_ink(11)
                                                })
                                                .corner_radius(CornerRadius::same(8));
                                                    if ui.add_sized([step_w, 34.0], btn).clicked() {
                                                    self.game.move_inc = s;
                                                    self.game.snap_move = true;
                                                    self.ui.layout_dirty = true;
                                                    android_bridge::haptic(HapticKind::Tick);
                                                }
                                            }
                                        });

                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            section_hdr(ui, "ROTATE SNAP (DEGREES)");
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                let on = self.game.snap_rotate;
                                                let lbl = if on { "On" } else { "Off" };
                                                let pill = egui::Button::new(
                                                    RichText::new(lbl)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(if on { theme::text_on(theme::success()) } else { theme::text_dim() }),
                                                )
                                                .fill(if on { theme::success() } else { glass_ink(16) })
                                                .corner_radius(CornerRadius::same(10));
                                                if ui.add_sized([42.0, 22.0], pill).clicked() {
                                                    self.game.snap_rotate = !self.game.snap_rotate;
                                                    self.ui.layout_dirty = true;
                                                    android_bridge::haptic(HapticKind::Tick);
                                                }
                                            });
                                        });
                                        const ROT_STEPS: &[f32] = &[5.0, 15.0, 30.0, 45.0, 90.0];
                                        let rot_w = ((inner_w - 4.0 * (ROT_STEPS.len() as f32 - 1.0)) / ROT_STEPS.len() as f32)
                                            .floor()
                                            .max(40.0);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            for &deg in ROT_STEPS {
                                                let sel = self.game.snap_rotate && (self.game.rotate_inc - deg).abs() < 0.25;
                                                let btn = egui::Button::new(
                                                    RichText::new(format!("{deg:.0}°"))
                                                        .size(12.5)
                                                        .strong()
                                                        .color(if sel { theme::text_on(theme::accent()) } else { theme::text() }),
                                                )
                                                .fill(if sel { theme::accent() } else { glass_ink(11) })
                                                .corner_radius(CornerRadius::same(8));
                                                if ui.add_sized([rot_w, 32.0], btn).clicked() {
                                                    self.game.rotate_inc = deg;
                                                    self.game.snap_rotate = true;
                                                    self.ui.layout_dirty = true;
                                                    android_bridge::haptic(HapticKind::Tick);
                                                }
                                            }
                                        });

                                        ui.add_space(6.0);
                                        section_hdr(ui, "GIZMOS & DRAGGING");
                                        let loc_t = if self.game.local_space { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Local Space", &mut self.game.local_space, loc_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let col_t = if self.collisions { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Collisions", &mut self.collisions, col_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let join_t = if self.join_surfaces { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Join Surfaces", &mut self.join_surfaces, join_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut bbox_handles = crate::studio_settings::flag(
                                            "Studio",
                                            "Use Bounding Box Move Handles",
                                            false,
                                        );
                                        let bb_t = if bbox_handles { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Bounding Box Move Handles", &mut bbox_handles, bb_t) {
                                            crate::studio_settings::set(
                                                "Studio",
                                                "Use Bounding Box Move Handles",
                                                crate::studio_settings::Val::Bool(bbox_handles),
                                            );
                                            crate::studio_settings::flush();
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                    }
                                    MobileMenuTab::Display => {
                                        // Primary CTA: Customize HUD layout (edit mode only)
                                        let can_customize = !self.game.is_playing();
                                        let (cr, cresp) = ui.allocate_exact_size(
                                            Vec2::new(inner_w, 34.0),
                                            if can_customize { Sense::click() } else { Sense::hover() },
                                        );
                                        let cfill = if can_customize {
                                            theme::accent()
                                        } else {
                                            glass_ink(14)
                                        };
                                        let cfg_fg = if can_customize {
                                            theme::text_on(cfill)
                                        } else {
                                            theme::text_dim()
                                        };
                                        ui.painter().rect_filled(cr, CornerRadius::same(9), cfill);
                                        let ic = Rect::from_center_size(Pos2::new(cr.min.x + 18.0, cr.center().y), Vec2::splat(16.0));
                                        rustudio_engine::ti::paint(ui.painter(), ic, "layout-grid", cfg_fg);
                                        ui.painter().text(
                                            Pos2::new(cr.min.x + 34.0, cr.center().y),
                                            Align2::LEFT_CENTER,
                                            "Customize UI & Share Layout",
                                            FontId::proportional(13.5),
                                            cfg_fg,
                                        );
                                        if can_customize && cresp.clicked() {
                                            enter_custom = true;
                                            close = true;
                                        }

                                        ui.add_space(4.0);
                                        section_hdr(ui, "ORIENTATION");
                                        let cur_ori = android_bridge::orientation_mode();
                                        let mut rot_locked = cur_ori == 3;
                                        if menu_toggle(ui, inner_w, "Rotation Lock", &mut rot_locked, t_rot_lock) {
                                            let next_mode = if rot_locked { 3 } else { 0 };
                                            rustudio_core::rustudio_settings::set_rotation_lock_mode(next_mode);
                                            android_bridge::set_orientation(next_mode);
                                            self.ui.layout_dirty = true;
                                        }
                                        ui.add_space(2.0);
                                        let ori_w = ((inner_w - 8.0) / 3.0).floor().max(72.0);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            for (mode, lbl) in [(0u8, "Auto"), (1u8, "Landscape"), (2u8, "Portrait")] {
                                                let active = cur_ori == mode;
                                                let btn = egui::Button::new(
                                                    RichText::new(lbl)
                                                        .size(12.5)
                                                        .strong()
                                                        .color(if active { theme::text_on(theme::accent()) } else { theme::text() }),
                                                )
                                                .fill(if active {
                                                    theme::accent()
                                                } else {
                                                    glass_ink(11)
                                                })
                                                .corner_radius(CornerRadius::same(8));
                                                if ui.add_sized([ori_w, 30.0], btn).clicked() {
                                                    android_bridge::haptic(HapticKind::Tick);
                                                    rustudio_core::rustudio_settings::set_rotation_lock_mode(mode);
                                                    android_bridge::set_orientation(mode);
                                                    self.ui.layout_dirty = true;
                                                }
                                            }
                                        });

                                        ui.add_space(4.0);
                                        section_hdr(ui, "3D RESOLUTION");
                                        let cur_res = rustudio_core::rustudio_settings::performance_value("resolution");
                                        let res_opts = [("25", "25%"), ("33", "33%"), ("50", "50%"), ("75", "75%"), ("100", "100%")];
                                        let res_w = ((inner_w - 4.0 * (res_opts.len() as f32 - 1.0)) / res_opts.len() as f32)
                                            .floor()
                                            .max(44.0);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            for (id, lbl) in res_opts {
                                                let active = cur_res == id;
                                                let btn = egui::Button::new(
                                                    RichText::new(lbl)
                                                        .size(12.0)
                                                        .strong()
                                                        .color(if active { theme::text_on(theme::accent()) } else { theme::text() }),
                                                )
                                                .fill(if active {
                                                    theme::accent()
                                                } else {
                                                    glass_ink(11)
                                                })
                                                .corner_radius(CornerRadius::same(8));
                                                if ui.add_sized([res_w, 30.0], btn).clicked() {
                                                    android_bridge::haptic(HapticKind::Tick);
                                                    let res_def = if cfg!(any(target_os = "android", target_os = "ios")) { "50" } else { "100" };
                                                    rustudio_core::rustudio_settings::set_choice("resolution", id, res_def);
                                                    rustudio_core::rustudio_settings::flush();
                                                }
                                            }
                                        });

                                        ui.add_space(4.0);
                                        section_hdr(ui, "GRAPHICS");
                                        let q_mode = rustudio_core::rustudio_settings::performance_value("quality");
                                        let d_mode = rustudio_core::rustudio_settings::performance_value("detail");
                                        let cur_gfx = if q_mode == "automatic" {
                                            "auto"
                                        } else {
                                            match d_mode {
                                                "low" => "low",
                                                "medium" => "med",
                                                _ => "high",
                                            }
                                        };
                                        let gfx_opts = [("auto", "Auto"), ("low", "Low"), ("med", "Med"), ("high", "High")];
                                        let gfx_w = ((inner_w - 4.0 * 3.0) / 4.0).floor().max(52.0);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            for (id, lbl) in gfx_opts {
                                                let active = cur_gfx == id;
                                                let btn = egui::Button::new(
                                                    RichText::new(lbl)
                                                        .size(12.0)
                                                        .strong()
                                                        .color(if active { theme::text_on(theme::accent()) } else { theme::text() }),
                                                )
                                                .fill(if active {
                                                    theme::accent()
                                                } else {
                                                    glass_ink(11)
                                                })
                                                .corner_radius(CornerRadius::same(8));
                                                if ui.add_sized([gfx_w, 30.0], btn).clicked() {
                                                    android_bridge::haptic(HapticKind::Tick);
                                                    let q_def = if cfg!(target_os = "ios") {
                                                        "manual"
                                                    } else if rustudio_core::rustudio_settings::weak_gpu() {
                                                        "automatic"
                                                    } else {
                                                        "manual"
                                                    };
                                                    let sh_def = if cfg!(any(target_os = "ios", target_os = "android")) { "reduced" } else { "full" };
                                                    let ssao_def = if cfg!(any(target_os = "ios", target_os = "android")) { "off" } else { "on" };
                                                    let gr_def = if cfg!(any(target_os = "ios", target_os = "android")) { "reduced" } else { "full" };
                                                    match id {
                                                        "auto" => {
                                                            rustudio_core::rustudio_settings::set_choice("quality", "automatic", q_def);
                                                        }
                                                        "low" => {
                                                            rustudio_core::rustudio_settings::set_choice("quality", "manual", q_def);
                                                            rustudio_core::rustudio_settings::set_choice("detail", "low", "high");
                                                            rustudio_core::rustudio_settings::set_choice("shadows", "off", sh_def);
                                                            rustudio_core::rustudio_settings::set_choice("ssao", "off", ssao_def);
                                                            rustudio_core::rustudio_settings::set_choice("bloom", "off", "on");
                                                            rustudio_core::rustudio_settings::set_choice("grass", "off", gr_def);
                                                        }
                                                        "med" => {
                                                            rustudio_core::rustudio_settings::set_choice("quality", "manual", q_def);
                                                            rustudio_core::rustudio_settings::set_choice("detail", "medium", "high");
                                                            rustudio_core::rustudio_settings::set_choice("shadows", "reduced", sh_def);
                                                            rustudio_core::rustudio_settings::set_choice("ssao", "off", ssao_def);
                                                            rustudio_core::rustudio_settings::set_choice("bloom", "off", "on");
                                                            rustudio_core::rustudio_settings::set_choice("grass", "reduced", gr_def);
                                                        }
                                                        _ => {
                                                            rustudio_core::rustudio_settings::set_choice("quality", "manual", q_def);
                                                            rustudio_core::rustudio_settings::set_choice("detail", "high", "high");
                                                            rustudio_core::rustudio_settings::set_choice("shadows", "full", sh_def);
                                                            rustudio_core::rustudio_settings::set_choice("ssao", "off", ssao_def);
                                                            rustudio_core::rustudio_settings::set_choice("bloom", "on", "on");
                                                            rustudio_core::rustudio_settings::set_choice("grass", "full", gr_def);
                                                        }
                                                    }
                                                    rustudio_core::rustudio_settings::flush();
                                                }
                                            }
                                        });

                                        if cfg!(target_os = "ios") {
                                            use rustudio_core::rustudio_settings as rs;
                                            let opt = rs::opt("ios_full_pbr");
                                            let high = rs::inactive(opt).is_none();
                                            let locked = rs::overridden_by(opt).is_some();
                                            let mut enabled = rs::ios_full_pbr();
                                            let t = if enabled { 1.0 } else { 0.0 };
                                            ui.add_enabled_ui(high && !locked, |ui| {
                                                if menu_toggle(ui, inner_w, opt.label, &mut enabled, t) {
                                                    rs::set_choice(opt.key, if enabled { "on" } else { "off" }, "off");
                                                    rs::flush();
                                                }
                                            });
                                            let hint = if !high {
                                                "Choose High to use Full PBR."
                                            } else if locked {
                                                "Full PBR is set by the environment."
                                            } else {
                                                "Detailed materials and lighting. Uses more GPU power."
                                            };
                                            ui.label(RichText::new(hint).size(11.0).color(theme::text_dim()));
                                        }

                                        ui.add_space(4.0);
                                        section_hdr(ui, "UI SCALE");
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            let step_btn = |lbl: &str| {
                                                egui::Button::new(RichText::new(lbl).size(16.0).strong().color(theme::text()))
                                                    .fill(glass_ink(14))
                                                    .corner_radius(CornerRadius::same(8))
                                            };
                                            if ui.add_sized([44.0, 30.0], step_btn("−")).clicked() {
                                                android_bridge::haptic(HapticKind::Tick);
                                                self.ui.zoom = (self.ui.zoom - 0.08).clamp(0.60, 1.50);
                                                self.ui.sync_zoom_for_mode(true);
                                                self.ui.layout_dirty = true;
                                            }
                                            let show_reset = (self.ui.zoom - 1.0).abs() > 0.02;
                                            let mid_w = (inner_w - 44.0 * 2.0 - 12.0 - if show_reset { 62.0 } else { 0.0 }).max(60.0);
                                            let (mr, _) = ui.allocate_exact_size(Vec2::new(mid_w, 30.0), Sense::hover());
                                            ui.painter().rect_filled(mr, CornerRadius::same(8), glass_ink(8));
                                            ui.painter().text(
                                                mr.center(),
                                                Align2::CENTER_CENTER,
                                                format!("{:.0}%", self.ui.zoom * 100.0),
                                                FontId::proportional(13.5),
                                                theme::text(),
                                            );
                                            if ui.add_sized([44.0, 30.0], step_btn("+")).clicked() {
                                                android_bridge::haptic(HapticKind::Tick);
                                                self.ui.zoom = (self.ui.zoom + 0.08).clamp(0.60, 1.50);
                                                self.ui.sync_zoom_for_mode(true);
                                                self.ui.layout_dirty = true;
                                            }
                                            if show_reset {
                                                let rbtn = egui::Button::new(RichText::new("Reset").size(12.5).color(theme::text()))
                                                    .fill(glass_ink(14))
                                                    .corner_radius(CornerRadius::same(8));
                                                if ui.add_sized([56.0, 30.0], rbtn).clicked() {
                                                    android_bridge::haptic(HapticKind::Tick);
                                                    self.ui.zoom = 1.0;
                                                    self.ui.sync_zoom_for_mode(true);
                                                    self.ui.layout_dirty = true;
                                                }
                                            }
                                        });

                                        ui.add_space(5.0);
                                        let lbl_t = if self.mobile_ui.layout.show_tool_labels { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Tool & Dock Labels", &mut self.mobile_ui.layout.show_tool_labels, lbl_t) {
                                            android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                                        }

                                        ui.add_space(6.0);
                                        section_hdr(ui, "GIZMOS & OVERLAYS");
                                        let mut gui_on = self.starter_gui_shown();
                                        let gui_t = if gui_on { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show UI (StarterGui)", &mut gui_on, gui_t) {
                                            self.set_starter_gui_shown(gui_on);
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let cd_t = if self.show_constraint_details { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Constraint & Attachment Details", &mut self.show_constraint_details, cd_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let w_t = if self.show_welds { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Welds", &mut self.show_welds, w_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let ot_t = if self.draw_constraints_on_top { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Draw Constraints On Top", &mut self.draw_constraints_on_top, ot_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut lg_on = crate::studio_settings::flag("Studio", "Show Light Guides", true);
                                        let lg_t = if lg_on { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Light Guides", &mut lg_on, lg_t) {
                                            crate::studio_settings::set(
                                                "Studio",
                                                "Show Light Guides",
                                                crate::studio_settings::Val::Bool(lg_on),
                                            );
                                            crate::studio_settings::flush();
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let grid_t = if self.show_grid { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Grid", &mut self.show_grid, grid_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let wf_t = if self.show_wireframe { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Wireframe Rendering", &mut self.show_wireframe, wf_t) {
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut bb_on = crate::studio_settings::flag("RenderSettings", "ShowBoundingBoxes", false);
                                        let bb_t = if bb_on { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Bounding Boxes", &mut bb_on, bb_t) {
                                            crate::studio_settings::set(
                                                "RenderSettings",
                                                "ShowBoundingBoxes",
                                                crate::studio_settings::Val::Bool(bb_on),
                                            );
                                            crate::studio_settings::flush();
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut anc_on = crate::studio_settings::flag("PhysicsSettings", "AreAnchorsShown", false);
                                        let anc_t = if anc_on { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Anchors", &mut anc_on, anc_t) {
                                            crate::studio_settings::set(
                                                "PhysicsSettings",
                                                "AreAnchorsShown",
                                                crate::studio_settings::Val::Bool(anc_on),
                                            );
                                            crate::studio_settings::flush();
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let vs_t = if self.ui.show_view_selector { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show View Selector", &mut self.ui.show_view_selector, vs_t) {
                                            self.ui.layout_dirty = true;
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut vc_disp = rustudio_core::rustudio_settings::virtual_mouse_enabled();
                                        if menu_toggle(ui, inner_w, "Virtual Mouse", &mut vc_disp, t_vcursor) {
                                            rustudio_core::rustudio_settings::set_virtual_mouse_enabled(vc_disp);
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let mut vk_disp = self.mobile_ui.virtual_keyboard.enabled;
                                        if menu_toggle(ui, inner_w, "Virtual Keyboard", &mut vk_disp, t_vkeyboard) {
                                            self.mobile_ui.virtual_keyboard.set_enabled(vk_disp);
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                        let pc_t = if self.part_comments.visible { 1.0 } else { 0.0 };
                                        if menu_toggle(ui, inner_w, "Show Part Comments", &mut self.part_comments.visible, pc_t) {
                                            android_bridge::haptic(HapticKind::Tick);
                                        }

                                        ui.add_space(6.0);
                                        section_hdr(ui, "DEBUG LOGGING");
                                        #[cfg(target_arch = "wasm32")]
                                        {
                                            let mut dbg_on = crate::debug_report::web_is_enabled();
                                            let dbg_t = if dbg_on { 1.0 } else { 0.0 };
                                            if self.ui.debug_report.tag.is_empty() {
                                                let saved_tag = crate::debug_report::web_get_tag();
                                                if !saved_tag.is_empty() {
                                                    self.ui.debug_report.tag = saved_tag;
                                                }
                                            }
                                            if menu_toggle(ui, inner_w, "Debug Logging", &mut dbg_on, dbg_t) {
                                                android_bridge::haptic(HapticKind::Tick);
                                                crate::debug_report::web_set_config(dbg_on, &self.ui.debug_report.tag);
                                            }
                                            ui.add_space(3.0);
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new("Tag").size(12.0).color(theme::text_dim()));
                                                let te = ui.add(
                                                    egui::TextEdit::singleline(&mut self.ui.debug_report.tag)
                                                        .desired_width((inner_w - 38.0).max(110.0))
                                                        .hint_text("optional username"),
                                                );
                                                if te.changed() {
                                                    let clean = rustudio_core::log::sanitize_tag(&self.ui.debug_report.tag);
                                                    if clean != self.ui.debug_report.tag {
                                                        self.ui.debug_report.tag = clean;
                                                    }
                                                    crate::debug_report::web_set_config(dbg_on, &self.ui.debug_report.tag);
                                                }
                                            });
                                            let sid = crate::debug_report::web_get_sid();
                                            if dbg_on && !sid.is_empty() {
                                                ui.add_space(3.0);
                                                ui.horizontal(|ui| {
                                                    ui.label(RichText::new("Session ID:").size(12.0).color(theme::text_dim()));
                                                    ui.label(
                                                        RichText::new(&sid)
                                                            .monospace()
                                                            .size(12.0)
                                                            .color(theme::select()),
                                                    );
                                                    let copy_btn = egui::Button::new(RichText::new("Copy ID").size(11.5).color(Color32::WHITE))
                                                        .fill(glass_ink(16))
                                                        .corner_radius(CornerRadius::same(7));
                                                    if ui.add_sized([62.0, 26.0], copy_btn).clicked() {
                                                        android_bridge::haptic(HapticKind::Tick);
                                                        ctx.copy_text(sid.clone());
                                                        android_bridge::clipboard_set(&sid);
                                                    }
                                                });
                                            }
                                            ui.add_space(3.0);
                                            let btn_w = ((inner_w - 6.0) / 2.0).floor().max(96.0);
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                let copy_logs_btn = egui::Button::new(RichText::new("Copy Logs").size(12.0).color(theme::text()))
                                                    .fill(glass_ink(14))
                                                    .corner_radius(CornerRadius::same(8));
                                                if ui.add_sized([btn_w, 30.0], copy_logs_btn).clicked() {
                                                    android_bridge::haptic(HapticKind::Tick);
                                                    crate::debug_report::web_copy_logs();
                                                }
                                                let flush_btn = egui::Button::new(RichText::new("Send Snapshot").size(12.0).color(theme::text()))
                                                    .fill(glass_ink(14))
                                                    .corner_radius(CornerRadius::same(8))
                                                    .min_size(Vec2::new(btn_w, 30.0));
                                                if ui.add_enabled(dbg_on, flush_btn).clicked() {
                                                    android_bridge::haptic(HapticKind::Tick);
                                                    crate::debug_report::web_flush_now();
                                                }
                                            });
                                            ui.add_space(3.0);
                                            if menu_tile(ui, inner_w, 32.0, "terminal", "Debug Report & Preview…") {
                                                action = Some("debug_report");
                                                close = true;
                                            }
                                        }
                                        #[cfg(not(target_arch = "wasm32"))]
                                        {
                                            let mut dbg_on = crate::debug_report::is_debug_logging_enabled();
                                            let dbg_t = if dbg_on { 1.0 } else { 0.0 };
                                            if menu_toggle(ui, inner_w, "Verbose Debug Logging", &mut dbg_on, dbg_t) {
                                                android_bridge::haptic(HapticKind::Tick);
                                                crate::debug_report::set_debug_logging_enabled(dbg_on, None);
                                            }
                                            ui.add_space(3.0);
                                            if menu_tile(ui, inner_w, 32.0, "terminal", "Send Debug Report…") {
                                                action = Some("debug_report");
                                                close = true;
                                            }
                                            #[cfg(not(target_os = "ios"))]
                                            {
                                                ui.add_space(3.0);
                                                if menu_tile(ui, inner_w, 32.0, "download", "Check for Updates") {
                                                    action = Some("check_updates");
                                                    close = true;
                                                }
                                            }
                                            ui.add_space(3.0);
                                            if menu_tile(ui, inner_w, 32.0, "sparkles", "Setup Wizard…") {
                                                action = Some("setup_screen");
                                                close = true;
                                            }
                                        }

                                        ui.add_space(5.0);
                                        if menu_tile(ui, inner_w, 34.0, "device-desktop", "Switch to Desktop UI") {
                                            ctx.options_mut(|o| {
                                                o.input_options.max_click_dist = if cfg!(any(target_os = "ios", target_os = "android")) { 20.0 } else { 6.0 };
                                            });
                                            rustudio_core::rustudio_settings::set_mobile_ui(false);
                                            close = true;
                                        }
                                    }
                                }

                                if enter_custom {
                                    android_bridge::haptic(HapticKind::Heavy);
                                    self.enter_customize_mode();
                                }
                                if save_selection_to_roblox {
                                    android_bridge::haptic(HapticKind::Click);
                                    self.save_selection_to_roblox();
                                }
                                if let Some(a) = action {
                                    self.ui_action(ctx, a);
                                }
                                if close {
                                    self.mobile_ui.menu_open = false;
                                }
                            });
                    });
            });
    }

    fn mobile_insert_sheet(&mut self, ctx: &egui::Context, screen: Rect, insets: [f32; 4]) {
        let ease = ease_out_cubic(self.mobile_ui.anims.insert);
        if ease <= 0.005 {
            return;
        }
        let w = 244.0;
        let pos = Pos2::new(
            (screen.max.x - insets[2].max(8.0) - w).max(screen.min.x + 8.0),
            screen.min.y + insets[1].max(6.0) + 46.0 - (1.0 - ease) * 16.0,
        );
        egui::Area::new(egui::Id::new("mobile_insert_sheet"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .interactable(self.mobile_ui.insert_open)
            .sense(if self.mobile_ui.insert_open { Sense::click_and_drag() } else { Sense::hover() })
            .show(ctx, |ui| {
                ui.multiply_opacity(ease);
                Frame::new()
                    .fill(glass_surface(248))
                    .stroke(glass_border())
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(w - 20.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Insert Object").size(13.0).strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_pill(ui, "x", 26.0, false, theme::text(), "Close").clicked() {
                                    self.mobile_ui.insert_open = false;
                                }
                            });
                        });
                        ui.separator();
                        let items = [
                            ("Part", "Part"),
                            ("Wedge", "WedgePart"),
                            ("Spawn", "SpawnLocation"),
                            ("Model", "Model"),
                            ("Folder", "Folder"),
                            ("Script", "Script"),
                            ("LocalScript", "LocalScript"),
                            ("ModuleScript", "ModuleScript"),
                            ("PointLight", "PointLight"),
                            ("ScreenGui", "ScreenGui"),
                        ];
                        let mut picked = None;
                        egui::Grid::new("mobile_insert_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 6.0))
                            .show(ui, |ui| {
                                for (idx, (label, cls)) in items.iter().enumerate() {
                                    let b = egui::Button::new(RichText::new(*label).size(12.5).color(theme::text()))
                                        .fill(glass_ink(14))
                                        .corner_radius(8.0);
                                    if ui.add_sized([104.0, 32.0], b).clicked() {
                                        picked = Some(*cls);
                                    }
                                    if idx % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                        if let Some(cls) = picked {
                            android_bridge::haptic(HapticKind::Click);
                            let find_svc = |name: &str| {
                                self.game
                                    .doc
                                    .dom
                                    .root()
                                    .children()
                                    .iter()
                                    .copied()
                                    .find(|&c| self.game.doc.class_of(c).as_deref() == Some(name))
                            };
                            let parent = match cls {
                                "ScreenGui" => find_svc("StarterGui"),
                                "Script" => self.game.doc.selection.first().copied().or_else(|| find_svc("ServerScriptService")),
                                "LocalScript" => self.game.doc.selection.first().copied().or_else(|| find_svc("StarterPlayer")),
                                "ModuleScript" => self.game.doc.selection.first().copied().or_else(|| find_svc("ReplicatedStorage")),
                                "PointLight" => self.game.doc.selection.first().copied().or_else(|| self.game.doc.workspace()),
                                _ => self.game.doc.workspace(),
                            }
                            .or_else(|| self.game.doc.workspace())
                            .unwrap_or_else(|| self.game.doc.dom.root_ref());
                            self.insert_class(cls, parent);
                            self.mobile_ui.insert_open = false;
                        }
                    });
            });
    }
}

/// Result returned by [`Editor::render_script_bottom_toolbar`] so callers can
/// keep editor focus/IME alive across button taps or honor keyboard dismissal.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ScriptBottomToolbarOutcome {
    pub touched: bool,
    pub dismissed_keyboard: bool,
    pub opened_keyboard: bool,
}

#[cfg(test)]
mod tests {
    use super::{compute_dock_paging, resolve_widget_top_left, safe_bounds};
    use egui::{Pos2, Rect};
    use rustudio_core::mobile_layout::{AnchorH, AnchorV, WidgetPlacement};

    #[test]
    fn centered_widgets_align_to_screen_center_with_asymmetric_notch_insets() {
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(932.0, 430.0));
        // Landscape iPhone with Dynamic Island on the left only (59dp left, 0dp right).
        let insets = [59.0, 0.0, 0.0, 21.0];
        let bounds = safe_bounds(screen, insets, 0.0);
        let pl = WidgetPlacement::new(AnchorH::Center, AnchorV::Bottom, 0.0, 10.0);
        let bar_w = 340.0;
        let [x, _] = resolve_widget_top_left(&pl, screen, bounds, 0.0, [bar_w, 40.0]);
        assert!(((x + bar_w * 0.5) - screen.center().x).abs() < 0.01);

        // When a 320dp right drawer is open, center within the remaining viewport.
        let drawer_w = 320.0;
        let bounds_with_drawer = safe_bounds(screen, insets, drawer_w);
        let [x_d, _] = resolve_widget_top_left(&pl, screen, bounds_with_drawer, drawer_w, [bar_w, 40.0]);
        let expected_cx = (screen.max.x - drawer_w) * 0.5;
        assert!(((x_d + bar_w * 0.5) - expected_cx).abs() < 0.01);
    }

    #[test]
    fn dock_paging_splits_on_phones_and_expands_on_tablets_or_zoomed_out_scale() {
        // Standard landscape phone (~390dp height -> 294dp available, 36dp stride):
        // fits 7 slots -> 6 items + switcher across 2 pages for 12 drawers.
        let (per_page, pages, switcher) = compute_dock_paging(12, 294.0, 36.0, 12.0);
        assert!(switcher);
        assert_eq!(per_page, 6);
        assert_eq!(pages, 2);

        // Zoomed-out scale on same phone (smaller 28dp stride):
        // lets more entries fit per page before wrapping.
        let (zoomed_per_page, zoomed_pages, zoomed_sw) = compute_dock_paging(12, 294.0, 28.0, 12.0);
        assert!(zoomed_sw);
        assert!(zoomed_per_page > per_page);
        assert_eq!(zoomed_pages, 2);

        // Tablet / desktop display (~640dp available, 38dp stride):
        // all 12 entries fit directly and the switcher hides completely.
        let (tab_per_page, tab_pages, tab_sw) = compute_dock_paging(12, 640.0, 38.0, 12.0);
        assert!(!tab_sw);
        assert_eq!(tab_per_page, 12);
        assert_eq!(tab_pages, 1);

        // Portrait phone (~366dp width, 49dp tab stride):
        // fits 7 slots -> 6 items + switcher across 2 clean pages for 12 drawers.
        let (port_per_page, port_pages, port_sw) = compute_dock_paging(12, 366.0, 49.0, 12.0);
        assert!(port_sw);
        assert_eq!(port_per_page, 6);
        assert_eq!(port_pages, 2);
    }

    #[test]
    fn top_tools_bar_scroller_span_and_bounds_fit_phones_and_tablets() {
        use super::{compute_tools_bar_content_span, compute_tools_scroll_max_inner_w, TOOL_SETTINGS_ITEM_COUNT};
        use rustudio_core::mobile_layout::{MenuItem, MobileAction};

        let items = vec![
            MenuItem::Action { action: MobileAction::ToolSelect },
            MenuItem::Action { action: MobileAction::ToolMove },
            MenuItem::Action { action: MobileAction::ToolScale },
            MenuItem::Action { action: MobileAction::ToolRotate },
            MenuItem::Action { action: MobileAction::ToolTransform },
            MenuItem::Separator,
            MenuItem::Action { action: MobileAction::BoxSelect },
            MenuItem::Action { action: MobileAction::GridSnap },
            MenuItem::Action { action: MobileAction::Focus },
            MenuItem::Action { action: MobileAction::ToggleFlyPad },
        ];
        // 9 actions + 1 separator + 1 divider + 8 tool settings = 19 elements, 18 gaps.
        let expected_w = (9 + TOOL_SETTINGS_ITEM_COUNT) as f32 * 38.0 + 2.0 * 1.0 + 18.0 * 2.0;
        let content_w = compute_tools_bar_content_span(&items, true, true, 38.0, 37.0, 30.0, 2.0);
        assert!((content_w - expected_w).abs() < 0.01);

        // Landscape phone (852x393): tools stays clear of play_pill (left edge at 596).
        let land_screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(852.0, 393.0));
        let land_bounds = safe_bounds(land_screen, [0.0; 4], 0.0);
        let land_pl = WidgetPlacement::new(AnchorH::Left, AnchorV::Top, 128.0, 6.0);
        let land_max = compute_tools_scroll_max_inner_w(&land_pl, false, land_bounds, Some(596.0), false, 12.0);
        // tools_left = 4 + 128 = 132, right_limit = 596 - 10 = 586, avail_outer = 454, inner = 442.
        assert!((land_max - 442.0).abs() < 0.01);
        assert!(land_max < content_w, "landscape phone should scroll instead of overlapping Play");

        // Portrait phone (393x852): centered row-2 bar stays inside safe bounds aligned with top row.
        let port_screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(393.0, 852.0));
        let port_bounds = safe_bounds(port_screen, [0.0; 4], 0.0);
        let port_pl = WidgetPlacement::new(AnchorH::Center, AnchorV::Top, 0.0, 48.0);
        let port_max = compute_tools_scroll_max_inner_w(&port_pl, true, port_bounds, None, false, 12.0);
        // port_bounds span = 385, avail_outer = 369, inner = 357.
        assert!((port_max - 357.0).abs() < 0.01);
        assert!(port_max < content_w, "portrait phone should scroll cleanly within screen width");

        // Wide tablet/desktop (1280x720): all tools + tool settings fit without scrolling.
        let tab_screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(1280.0, 720.0));
        let tab_bounds = safe_bounds(tab_screen, [0.0; 4], 0.0);
        let tab_max = compute_tools_scroll_max_inner_w(&land_pl, false, tab_bounds, Some(1024.0), false, 12.0);
        assert!(tab_max >= content_w, "wide screen should fit all tools + settings directly");
    }

    #[test]
    fn explicit_drawer_body_id_keeps_text_focus_when_compact_ime_chrome_collapses() {
        let ctx = egui::Context::default();
        let mut text = String::new();

        let mut run = |compact_chrome: bool, request_focus: bool| {
            let mut has_focus = false;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                if !compact_chrome {
                    ui.horizontal(|ui| {
                        ui.label("Toolbox");
                    });
                    ui.separator();
                }
                let body_rect = ui.available_rect_before_wrap();
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .id(egui::Id::new(("mobile_drawer_body", super::MobileDrawer::Toolbox as u8)))
                        .max_rect(body_rect),
                    |ui| {
                        if !compact_chrome {
                            ui.horizontal(|ui| {
                                ui.label("Creator Store");
                            });
                        }
                        let row_id = ui.id().with("tb_search_row");
                        let edit_id = ui.id().with("tb_search_edit");
                        ui.scope_builder(egui::UiBuilder::new().id(row_id), |ui| {
                            ui.horizontal(|ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut text)
                                        .id(edit_id)
                                        .hint_text("Search"),
                                );
                                if request_focus {
                                    resp.request_focus();
                                }
                                has_focus = resp.has_focus();
                            });
                        });
                    },
                );
            });
            out.textures_delta.clear();
            (has_focus, out.platform_output.ime.is_some())
        };

        // Frame 1: IME closed (`compact_chrome = false`), tap focuses Search.
        let _ = run(false, true);
        // Frame 2: Search is focused with IME closed.
        let (f2, ime2) = run(false, false);
        assert!(f2 && ime2, "expected Search to be focused before IME opens");
        // Frame 3: Android soft keyboard opens -> compact chrome hides both headers.
        // Focus and IME must survive untouched so Android does not dismiss the keyboard.
        let (f3, ime3) = run(true, false);
        assert!(f3, "Search TextEdit lost focus when compact IME chrome collapsed headers");
        assert!(ime3, "PlatformOutput::ime dropped when compact IME chrome collapsed headers");
    }

    #[test]
    fn text_edit_keeps_focus_when_layout_shifts_between_press_and_release() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let edit_id = egui::Id::new("mid_tap_shift_text_edit");
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut run = |y_offset: f32, events: Vec<egui::Event>, time: f64| {
            let mut has_focus = false;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            raw.focused = true;
            let mut out = ctx.run_ui(raw, |ui| {
                let r = Rect::from_min_size(Pos2::new(500.0, y_offset), egui::vec2(200.0, 28.0));
                let resp = ui.put(
                    r,
                    egui::TextEdit::singleline(&mut text)
                        .id(edit_id)
                        .hint_text("Search"),
                );
                has_focus = resp.has_focus();
            });
            out.textures_delta.clear();
            (has_focus, out.platform_output.ime.is_some())
        };

        // Frame 1: initial layout at y=180.
        let _ = run(180.0, vec![], 0.0);
        // Frame 2: finger presses down on the TextEdit at (560, 194).
        let press_pos = Pos2::new(560.0, 194.0);
        let (f2, _) = run(
            180.0,
            vec![
                egui::Event::PointerMoved(press_pos),
                egui::Event::PointerButton {
                    pos: press_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.05,
        );
        assert!(f2, "TextEdit must gain focus on press");

        // Frame 3: keyboard/compact layout shifts the TextEdit up to y=40 before release!
        // Finger releases at the original press position (560, 194). Focus must survive.
        let (f3, ime3) = run(
            40.0,
            vec![egui::Event::PointerButton {
                pos: press_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            0.12,
        );
        assert!(f3, "TextEdit must NOT surrender focus when layout shifted between press and release");
        assert!(ime3, "PlatformOutput::ime must remain active after mid-tap shift");
    }

    #[test]
    fn two_finger_tap_undo_recognizes_quick_tap_and_rejects_drags_holds_and_single_taps() {
        use super::TwoFingerTapUndo;
        let t1 = egui::TouchId(1);
        let t2 = egui::TouchId(2);
        let t3 = egui::TouchId(3);
        let p1 = Pos2::new(120.0, 200.0);
        let p2 = Pos2::new(220.0, 200.0);

        // Quick 2-finger tap (slight stagger + slight natural finger roll) fires on final lift.
        let mut g = TwoFingerTapUndo::default();
        g.on_start(t1, p1, 1.00);
        g.on_start(t2, p2, 1.04);
        g.on_move(t1, p1 + egui::vec2(6.0, -4.0));
        assert!(!g.on_end(t1, false, 1.14));
        assert!(g.on_end(t2, false, 1.16));

        // Single-finger tap must not fire.
        g.on_start(t1, p1, 2.00);
        assert!(!g.on_end(t1, false, 2.08));

        // 2-finger drag/pinch (>22dp drift) must not fire.
        g.on_start(t1, p1, 3.00);
        g.on_start(t2, p2, 3.02);
        g.on_move(t2, p2 + egui::vec2(30.0, 0.0));
        assert!(!g.on_end(t1, false, 3.12));
        assert!(!g.on_end(t2, false, 3.14));

        // Slow 2-finger hold (>300ms) must not fire.
        g.on_start(t1, p1, 4.00);
        g.on_start(t2, p2, 4.02);
        assert!(!g.on_end(t1, false, 4.35));
        assert!(!g.on_end(t2, false, 4.38));

        // 3-finger tap must not fire.
        g.on_start(t1, p1, 5.00);
        g.on_start(t2, p2, 5.02);
        g.on_start(t3, Pos2::new(320.0, 200.0), 5.04);
        assert!(!g.on_end(t1, false, 5.10));
        assert!(!g.on_end(t2, false, 5.11));
        assert!(!g.on_end(t3, false, 5.12));

        // Staggered 2nd finger (>180ms after 1st) must not fire.
        g.on_start(t1, p1, 6.00);
        g.on_start(t2, p2, 6.22);
        assert!(!g.on_end(t1, false, 6.25));
        assert!(!g.on_end(t2, false, 6.26));

        // Cancelled touch must not fire.
        g.on_start(t1, p1, 7.00);
        g.on_start(t2, p2, 7.02);
        assert!(!g.on_end(t1, true, 7.08));
        assert!(!g.on_end(t2, false, 7.10));
    }

    #[test]
    fn action_toast_anim_fades_in_holds_fades_out_and_expires() {
        use super::action_toast_anim;
        let (op_in, dy_in) = action_toast_anim(0.04, 1.55).expect("fading in");
        assert!(op_in > 0.0 && op_in < 1.0);
        assert!(dy_in < 0.0);

        let (op_hold, dy_hold) = action_toast_anim(0.50, 1.55).expect("holding");
        assert!((op_hold - 1.0).abs() < 1e-6);
        assert!(dy_hold.abs() < 1e-6);

        let (op_out, dy_out) = action_toast_anim(1.42, 1.55).expect("fading out");
        assert!(op_out > 0.0 && op_out < 1.0);
        assert!(dy_out < 0.0);

        assert!(action_toast_anim(1.55, 1.55).is_none());
    }

    #[test]
    fn thumbstick_curve_turbo_clamp_and_spring_back() {
        use super::{evaluate_thumbstick, step_thumbstick_spring};
        use egui::Vec2;
        let r = 60.0;
        // Inside micro-jitter epsilon -> zero movement
        let micro = evaluate_thumbstick(Vec2::new(0.5, 0.0), r);
        assert_eq!(micro.magnitude, 0.0);
        assert!(!micro.turbo);

        // Mid-range push -> smooth proportional curve between 0 and 1
        let half = evaluate_thumbstick(Vec2::new(r * 0.5, 0.0), r);
        assert!(half.magnitude > 0.2 && half.magnitude < 0.4, "got {}", half.magnitude);
        assert!(!half.turbo);

        // Rim push -> magnitude == 1.0
        let rim = evaluate_thumbstick(Vec2::new(0.0, -r), r);
        assert!((rim.magnitude - 1.0).abs() < 1e-4);
        assert!(!rim.turbo);

        // Past rim -> smooth turbo up to 2.5x and visual knob clamped to 1.10 * r
        let far = evaluate_thumbstick(Vec2::new(r * 2.5, 0.0), r);
        assert!(far.turbo);
        assert!((far.magnitude - 2.5).abs() < 1e-4);
        assert!((far.knob_offset.length() - r * 1.10).abs() < 1e-3);

        // Spring-back converges smoothly to zero
        let mut vis = Vec2::new(50.0, -30.0);
        for _ in 0..40 {
            let (next, _) = step_thumbstick_spring(vis, Vec2::ZERO, 1.0 / 60.0);
            vis = next;
        }
        assert!(vis.length() < 0.25, "expected converged near zero, got {vis:?}");
    }

    #[test]
    fn classic_thumbstick_matches_roblox_touch_thumbstick_math_and_sprites() {
        use super::{
            decode_touch_controls_sheet_sprites, evaluate_classic_thumbstick,
            synthesize_classic_outer_image, synthesize_classic_stick_image,
            CLASSIC_THUMBSTICK_DEADZONE,
        };
        use egui::Vec2;

        let max_len = 60.0; // thumbstickSize = 120, maxLength = 60

        // Inside 0.05 radial deadzone -> zero movement, knob follows pointer directly.
        let inside = evaluate_classic_thumbstick(Vec2::new(max_len * 0.04, 0.0), max_len);
        assert_eq!(inside.magnitude, 0.0);
        assert_eq!(inside.dir, Vec2::ZERO);
        assert!(!inside.turbo);
        assert!((inside.knob_offset.x - max_len * 0.04).abs() < 1e-4);

        // Linear scaled radial deadzone: (mag - 0.05) / (1.0 - 0.05)
        let mid = evaluate_classic_thumbstick(Vec2::new(max_len * 0.525, 0.0), max_len);
        let expected_mid = (0.525 - CLASSIC_THUMBSTICK_DEADZONE) / (1.0 - CLASSIC_THUMBSTICK_DEADZONE);
        assert!((mid.magnitude - expected_mid).abs() < 1e-4);
        assert!((mid.dir.x - 1.0).abs() < 1e-5);
        assert!(!mid.turbo);

        // Past rim -> magnitude clamped to 1.0 (no turbo!), knob center clamped to exact maxLength = pad_r.
        let far = evaluate_classic_thumbstick(Vec2::new(0.0, -max_len * 2.5), max_len);
        assert!((far.magnitude - 1.0).abs() < 1e-5);
        assert!(!far.turbo);
        assert!((far.knob_offset.length() - max_len).abs() < 1e-4);
        assert!((far.knob_offset.y + max_len).abs() < 1e-4);

        // Procedural 1:1 fallback sprites match exact Roblox TouchControlsSheet rect sizes.
        let outer = synthesize_classic_outer_image();
        assert_eq!(outer.size, [220, 220]);
        assert_eq!(outer.pixels[0].a(), 0); // transparent corner
        assert_eq!(outer.pixels[110 * 220 + 110].a(), 0); // transparent center
        assert!(outer.pixels[110 * 220 + 214].a() > 200); // solid metallic outer ring

        let stick = synthesize_classic_stick_image();
        assert_eq!(stick.size, [111, 111]);
        assert_eq!(stick.pixels[0].a(), 0); // transparent corner
        let center_a = stick.pixels[55 * 111 + 55].a();
        assert!((70..=115).contains(&center_a), "stick center alpha={center_a}");

        // If Roblox Studio's TouchControlsSheet.png is installed locally, verify exact decode & crop.
        if let Some(bytes) = rustudio_core::assets::read_local_bytes(
            "rbxasset://textures/ui/TouchControlsSheet.png",
            None,
        ) {
            let (so, ss) = decode_touch_controls_sheet_sprites(&bytes).expect("decode TouchControlsSheet");
            assert_eq!(so.size, [220, 220]);
            assert_eq!(ss.size, [111, 111]);
        }
    }

    #[test]
    fn activation_zone_drag_resizes_width_height_independently_and_moves_freely() {
        use super::{apply_zone_drag, fly_zone_to_rect, rect_to_fly_zone, ZoneDragEdge};
        use egui::Vec2;

        let vp = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1000.0, 600.0));
        let start = Rect::from_min_size(Pos2::new(120.0, 400.0), Vec2::new(200.0, 200.0));

        // East edge drag changes ONLY width (even when pointer moves vertically too).
        let wider = apply_zone_drag(start, ZoneDragEdge::East, Vec2::new(350.0, -180.0), vp);
        assert!((wider.width() - 550.0).abs() < 1e-3);
        assert!((wider.height() - 200.0).abs() < 1e-3);
        assert!((wider.min.x - start.min.x).abs() < 1e-3);

        // North edge drag changes ONLY height (even when pointer moves horizontally too).
        let taller = apply_zone_drag(start, ZoneDragEdge::North, Vec2::new(220.0, -250.0), vp);
        assert!((taller.width() - 200.0).abs() < 1e-3);
        assert!((taller.height() - 450.0).abs() < 1e-3);
        assert!((taller.max.y - start.max.y).abs() < 1e-3);

        // NorthEast corner drag resizes width and height independently without 120dp cap.
        let corner = apply_zone_drag(start, ZoneDragEdge::NorthEast, Vec2::new(600.0, -300.0), vp);
        assert!((corner.width() - 800.0).abs() < 1e-3);
        assert!((corner.height() - 500.0).abs() < 1e-3);

        // Move drag repositions anywhere inside the viewport (not locked to bottom-left).
        let moved = apply_zone_drag(start, ZoneDragEdge::Move, Vec2::new(700.0, -320.0), vp);
        assert!((moved.min.x - 820.0).abs() < 1e-3);
        assert!((moved.min.y - 80.0).abs() < 1e-3);
        assert!((moved.width() - 200.0).abs() < 1e-3);
        assert!((moved.height() - 200.0).abs() < 1e-3);

        // Round-trip through normalized FlyZoneRect preserves full viewport coordinates.
        let z = rect_to_fly_zone(moved, vp);
        let back = fly_zone_to_rect(z, vp);
        assert!((back.min.x - moved.min.x).abs() < 1e-2);
        assert!((back.min.y - moved.min.y).abs() < 1e-2);
        assert!((back.width() - moved.width()).abs() < 1e-2);
        assert!((back.height() - moved.height()).abs() < 1e-2);
    }

    #[test]
    fn dynamic_thumbstick_matches_roblox_playtest_corescript_1to1() {
        use super::{
            decode_touch_controls_sheet_v2_disc, evaluate_dynamic_thumbstick,
            layout_dynamic_middle_images, synthesize_dynamic_thumbstick_disc,
            DynamicThumbstickMetrics, DynamicThumbstickState, DYNAMIC_THUMBSTICK_MIDDLE_ALPHAS,
        };
        use egui::{Pos2, Vec2};

        // 1:1 phone metrics (`scaleFactor = 1`, `outerRingSize = 74`).
        let m = DynamicThumbstickMetrics::from_outer_ring_size(74.0);
        assert!((m.thumbstick_size - 45.0).abs() < 1e-4);
        assert!((m.thumbstick_ring_size - 20.0).abs() < 1e-4);
        assert!((m.middle_size - 10.0).abs() < 1e-4);
        assert!((m.middle_spacing - 14.0).abs() < 1e-4);
        assert!((m.radius_of_dead_zone - 2.0).abs() < 1e-4);
        assert!((m.radius_of_max_speed - 20.0).abs() < 1e-4);

        // Inside deadzone (< 2 px) -> zero movement, unclamped knob offset.
        let dead = evaluate_dynamic_thumbstick(Vec2::new(1.5, 0.0), &m);
        assert_eq!(dead.magnitude, 0.0);
        assert_eq!(dead.dir, Vec2::ZERO);
        assert!((dead.knob_offset.x - 1.5).abs() < 1e-5);

        // Mid-speed (10 px / 20 px = 0.50).
        let mid = evaluate_dynamic_thumbstick(Vec2::new(10.0, 0.0), &m);
        assert!((mid.magnitude - 0.5).abs() < 1e-4);
        assert!((mid.dir.x - 1.0).abs() < 1e-5);

        // Past max speed (120 px) -> magnitude clamped to 1.0, endImage stays unclamped at finger!
        let far = evaluate_dynamic_thumbstick(Vec2::new(0.0, -120.0), &m);
        assert!((far.magnitude - 1.0).abs() < 1e-5);
        assert!((far.knob_offset.y + 120.0).abs() < 1e-4);

        // LayoutMiddleImages: 7 trailing dots spaced back from endPos with exact alphas.
        let dots = layout_dynamic_middle_images(Pos2::new(100.0, 200.0), Pos2::new(260.0, 200.0), &m);
        for (i, dot) in dots.iter().enumerate() {
            let (pos, sz, alpha) = dot.expect("dot visible at 160px drag");
            assert!((alpha - DYNAMIC_THUMBSTICK_MIDDLE_ALPHAS[i]).abs() < 1e-5);
            assert!(sz > 0.0 && sz <= m.middle_size + 1e-4);
            assert!(pos.x < 260.0);
        }

        // First-touch morph (0.5s Quad Out) and fade-out (0.15s Quad InOut).
        let mut st = DynamicThumbstickState::default();
        assert!(st.is_first_touch);
        assert_eq!(st.first_touch_morph(), 0.0);
        assert!((st.start_disc_size(&m) - m.outer_ring_size).abs() < 1e-4);
        st.on_touch_began(Pos2::new(100.0, 200.0), false);
        assert!(!st.is_first_touch);
        // Once the finger drags (`touch_moved`), no origin bubble may paint over the trailing dots.
        st.on_touch_moved(Pos2::new(100.0, 200.0), Pos2::new(140.0, 200.0));
        assert!(st.touch_moved);
        assert_eq!(st.start_disc_size(&m), 0.0);
        st.step(0.25);
        assert!(st.first_touch_morph() > 0.7);
        assert!(st.fade_alpha > 0.99);
        assert_eq!(st.start_disc_size(&m), 0.0);
        st.on_touch_ended();
        assert_eq!(st.start_disc_size(&m), 0.0);
        st.step(0.20);
        assert!(st.fade_alpha < 0.01);

        // Procedural fallback matches TouchControlsSheetV2.png (1, 1, 144, 144) profile.
        let disc = synthesize_dynamic_thumbstick_disc();
        assert_eq!(disc.size, [144, 144]);
        assert_eq!(disc.pixels[0].a(), 0); // transparent corner
        assert_eq!(disc.pixels[72 * 144 + 72].a(), 128); // translucent white interior
        assert_eq!(disc.pixels[72 * 144 + (72 + 65)].r(), 0); // dark inner groove
        assert_eq!(disc.pixels[72 * 144 + (72 + 70)].a(), 128); // white outer rim

        // If Studio's TouchControlsSheetV2.png is installed locally, verify exact decode & crop.
        if let Some(bytes) = rustudio_core::assets::read_local_bytes(
            "rbxasset://textures/ui/Input/TouchControlsSheetV2.png",
            None,
        ) {
            let cropped =
                decode_touch_controls_sheet_v2_disc(&bytes).expect("decode TouchControlsSheetV2");
            assert_eq!(cropped.size, [144, 144]);
        }
    }

    #[test]
    fn script_bottom_toolbar_docks_flush_at_bottom_above_keyboard() {
        use crate::script_editor::script_bottom_toolbar_split;
        use egui::{Pos2, Rect};

        // Typical portrait phone script area above soft keyboard (390x420 dp).
        let avail = Rect::from_min_max(Pos2::new(8.0, 36.0), Pos2::new(398.0, 456.0));
        let (editor, toolbar) = script_bottom_toolbar_split(avail);
        assert_eq!(editor.min, avail.min);
        assert_eq!(toolbar.max, avail.max);
        assert_eq!(editor.max.y, toolbar.min.y);
        assert!((toolbar.height() - 44.0).abs() < 1e-4);
        assert!(editor.height() > 350.0);

        // Typical landscape phone above soft keyboard without native accessory (~840x195 dp).
        let land = Rect::from_min_max(Pos2::new(8.0, 30.0), Pos2::new(848.0, 225.0));
        let (e_land, t_land) = script_bottom_toolbar_split(land);
        assert_eq!(e_land.max.y, t_land.min.y);
        assert!((t_land.height() - 44.0).abs() < 1e-4);
        assert!(e_land.height() >= 150.0);

        // Cramped height still reserves at least 44dp for code and keeps rects disjoint.
        let tight = Rect::from_min_max(Pos2::new(8.0, 36.0), Pos2::new(398.0, 118.0));
        let (e_tight, t_tight) = script_bottom_toolbar_split(tight);
        assert!(e_tight.height() >= 44.0);
        assert_eq!(e_tight.max.y, t_tight.min.y);
        assert!(t_tight.height() >= 32.0);
    }
}
