//! GUI drawing and input: ScreenGui, SurfaceGui and BillboardGui with their
//! GuiObjects (Frame, TextLabel/Button/Box, ImageLabel/Button, ScrollingFrame,
//! CanvasGroup, ViewportFrame) and modifiers (UIListLayout, UIGridLayout,
//! UIPadding, UIScale, UIAspectRatioConstraint, UISizeConstraint,
//! UITextSizeConstraint, UICorner, UIGradient, UIStroke), following the public
//! Roblox docs and measured against Roblox Studio (offline Studio; see docs/MECHANICS.md).
//!
//! Every GUI is laid out in its own canvas (pixels), turned into egui shapes,
//! tessellated, clipped in canvas space, and only then mapped to the screen:
//! straight for ScreenGuis, through the 3D camera for SurfaceGuis (so a
//! tilted panel is drawn in perspective) and BillboardGuis. Fonts are Studio's
//! own font files from the content folder (fonts/families/*.json).
//!
//! gui_walk.rs lays out and draws one GUI; gui_input.rs places GUIs on the
//! screen and handles the mouse and keyboard.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::epaint::{Mesh, Vertex};
use egui::{Color32, FontFamily, Pos2, Rect, TextureHandle};
use glam::Vec3;
use rbx_dom_weak::types::{Ref, Variant};

use rustudio_core::assets::{AssetStore, Fetch};
use rustudio_render::camera::Camera;
use rustudio_core::doc::{self, Document};
use rustudio_core::mech;
use rustudio_render::scene::{enum_u32, f32_of};

/// GUI image decodes running or waiting to upload at once; a further image
/// waits for a slot (estimate).
const GUI_DECODES_IN_FLIGHT: usize = 16;

#[path = "gui_input.rs"]
mod input;
pub use input::InlineEditResult;
#[path = "gui_message.rs"]
mod message;
#[path = "gui_walk.rs"]
mod walk;
pub(crate) use walk::padded as read_padding;
#[path = "gui_fx.rs"]
mod fx;
#[path = "gui_canvas_gpu.rs"]
mod canvas_gpu;
#[path = "gui_adorn.rs"]
mod adorn;
#[path = "gui_textbox.rs"]
pub mod textbox;

/// Where a GuiObject ended up (the values scripts read as AbsolutePosition /
/// AbsoluteSize / AbsoluteRotation), plus its text's size (TextBounds).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuiBox {
    pub pos: [f32; 2],
    pub size: [f32; 2],
    pub rot: f32,
    pub text: Option<[f32; 2]>,
    /// Whether a text object's full layout fits inside its padded box (TextFits).
    pub text_fits: bool,
    /// A ScrollingFrame's canvas (CanvasSize / AutomaticCanvasSize), pixels;
    /// for a UIGridLayout, its AbsoluteCellCount.
    pub canvas: Option<[f32; 2]>,
    /// A ScrollingFrame's AbsoluteWindowSize, pixels;
    /// for a UIGridLayout, its AbsoluteCellSize.
    pub window: Option<[f32; 2]>,
    /// How that canvas was made, so the scroll range can be worked out again
    /// from CanvasSize before the next layout (a glide re-reads it each frame).
    pub canvas_fit: Option<CanvasFit>,
}

/// A ScrollingFrame's layout facts behind `GuiBox::canvas`: the canvas is
/// max(CanvasSize.Scale x parent_content + Offset x scale, floor).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CanvasFit {
    /// The parent's content size that CanvasSize.Scale multiplies.
    pub basis: [f32; 2],
    /// The least canvas (frame less active scrollbar insets, or AutomaticCanvasSize content).
    pub floor: [f32; 2],
    /// The UI scale CanvasSize offsets were multiplied by.
    pub scale: f32,
}

impl GuiBox {
    /// The canvas a ScrollingFrame would get now with CanvasSize `cs`
    /// (scale x, offset x, scale y, offset y), at its last laid-out size.
    pub fn canvas_for(&self, cs: [f32; 4]) -> Option<[f32; 2]> {
        let f = self.canvas_fit?;
        Some([
            (cs[0] * f.basis[0] + cs[1] * f.scale).max(f.floor[0]),
            (cs[2] * f.basis[1] + cs[3] * f.scale).max(f.floor[1]),
        ])
    }
}

/// What the viewport's GUI and the client's scripts tell each other between
/// frames (crates/rustudio-engine/src/domains/gui_input.rs): which TextBox has the keyboard, what
/// is hovered / pressed (GuiObject.GuiState), which images have loaded
/// (ImageLabel.IsLoaded), and the focus changes each side asked for. One
/// play client per process, so one of these.
pub(crate) fn fallback_topbar_inset(width: f32, chat: bool) -> crate::ltypes::LRect {
    crate::ltypes::LRect {
        min: glam::Vec2::new(mech::gui_topbar_left(chat).min(width), 0.0),
        max: glam::Vec2::new(width, mech::GUI_TOP_INSET),
    }
}

/// Control point published from Luau `Path2D:SetControlPoints` for GUI rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Path2DPointData {
    /// `[x_scale, x_offset, y_scale, y_offset]`
    pub pos: [f32; 4],
    pub left: [f32; 4],
    pub right: [f32; 4],
}

#[derive(Default)]
pub struct GuiShare {
    /// The TextBox typing goes to (both sides keep this up to date).
    pub focus: Option<Ref>,
    /// Scripts' CaptureFocus (Some) / ReleaseFocus (None) for the viewport.
    pub focus_req: Vec<Option<Ref>>,
    /// The player's clicks / Enter / Esc changing focus, for the scripts to
    /// fire Focused / FocusLost in Studio's order: (box, gained, enter
    /// pressed, the mouse button and GUI position that caused it).
    pub focus_events: Vec<(Ref, bool, bool, Option<(u8, f32, f32)>)>,
    /// Live 1-based CursorPosition / SelectionStart mirrored between UI and Luau.
    pub tb_cursor: HashMap<Ref, i32>,
    pub tb_sel: HashMap<Ref, i32>,
    /// Script writes to TextBox.CursorPosition / SelectionStart for the UI to pick up.
    pub tb_script_sel: Vec<(Ref, Option<i32>, Option<i32>)>,
    /// Initial 1-based caret position from a mouse click that focused a TextBox.
    pub tb_focus_click: Option<(Ref, usize)>,
    pub hovered: HashSet<Ref>,
    pub pressed: Option<Ref>,
    /// Image content ids decoded for drawing.
    pub loaded: HashSet<String>,
    /// Mouse button presses / releases over the view this frame, in order:
    /// (button, down, a GUI object took it).
    pub mouse_edges: Vec<(u8, bool, bool)>,
    /// Mouse buttons held over the view (1, 2, 3).
    pub buttons: [bool; 3],
    /// True while a touch finger is actively dragging a `Draggable` / `UIDragDetector` GUI object.
    pub touch_dragging: bool,
    /// Mouse/touch drags of Draggable objects / UIDragDetectors for the scripts:
    /// (object, 0 begin / 1 move / 2 end, GUI x, y).
    pub drags: Vec<(Ref, u8, f32, f32)>,
    /// The 3D view's texture and where it was drawn this frame (UIBlur).
    pub scene: Option<(egui::TextureId, Rect)>,
    /// ParticleEmitter2D:Emit(n) / Clear() from the scripts (n = 0: clear).
    pub p2d: Vec<(Ref, u32)>,
    /// GuiService's inspect menu (game_menu.rs draws it): None closed.
    pub inspect: Option<InspectView>,
    /// The player closed it (back arrow / Esc) since the scripts last looked.
    pub inspect_closed: bool,
    /// UIPageLayout scroll: (page it leaves, page it goes to, tween alpha, direction -1/0/+1).
    pub pages: HashMap<Ref, (Ref, Ref, f32, i8)>,
    /// Bumped whenever `pages` changes so cached ScreenGuis re-walk.
    pub pages_rev: u64,
    /// Mouse-wheel or touch-swipe page turns queued by the viewport UI for
    /// `UIPageLayout`s: `(layout_ref, delta -1/+1, is_touch)`.
    pub page_scrolls: Vec<(Ref, i8, bool)>,
    /// Path2D control points published by scripts, keyed by Path2D instance Ref.
    pub path2d: HashMap<Ref, Vec<Path2DPointData>>,
    /// Bumped whenever `path2d` changes so cached ScreenGuis re-walk.
    pub path2d_rev: u64,
    /// Custom child order computed by Luau `UIGridStyleLayout:SetCustomSortFunction`.
    pub custom_sorts: HashMap<Ref, Vec<Ref>>,
    /// Bumped whenever `custom_sorts` changes so cached ScreenGuis re-walk.
    pub custom_sorts_rev: u64,
    /// Effective styled properties applied by StyleSheets per document id,
    /// isolated from DOM `Instance.properties` so scripts read own/default
    /// values from `inst[k]` while layout & painting read the styled values
    /// and concurrent documents (Edit / Server / Client) never clobber one another.
    pub styled_by_doc: rustc_hash::FxHashMap<u64, Arc<StyledPropMap>>,
    /// Maps a presentation mirror document id (from `RenderSnapshot::apply`) to
    /// the live source document id whose `styled_by_doc` entry it displays.
    pub styled_doc_alias: rustc_hash::FxHashMap<u64, u64>,
    /// Bumped whenever `styled_by_doc` or `styled_doc_alias` changes so cached ScreenGuis re-walk.
    pub styled_rev: u64,
    pub adorn_hot: bool,
    /// ... and it is a Handles / ArcHandles: the press is processed
    /// (UserInputService gameProcessed, no PluginMouse Button1Down: Studio,
    /// checks/plugins/widgets/captures/studio-core.txt). A HandleAdornment
    /// (Model Reflect's plane marker under the cursor) leaves it unprocessed.
    pub adorn_handles: bool,
    /// A CoreGui menu is open (`GuiService:SetMenuIsOpen` / inspect menu).
    pub core_menu_open: bool,
    /// Keyboard / gamepad selection cursor is visible (hidden on mouse input).
    pub selection_visible: bool,
    /// `UserGameSettings.UiNavigationKeyBindEnabled == false` disables `\` toggle.
    pub ui_nav_toggle_disabled: bool,
    /// Pending window fullscreen change requested by `UserGameSettings.Fullscreen`.
    pub fullscreen_req: Option<bool>,
    /// Pending MicroProfiler toggle requested by `UserGameSettings.OnScreenProfilerEnabled`.
    pub microprofiler_req: Option<bool>,
    /// Client `UserGameSettings.SavedQualityLevel` (0 = Automatic, 1..=10 = Manual).
    pub saved_quality: Option<u8>,
    /// Fallback TopBar Roblox logo clicked: toggle the in-game pause menu.
    pub toggle_pause_menu_req: bool,
    /// Fallback TopBar Emotes item clicked: toggle the emote wheel.
    pub toggle_emotes_req: bool,
    /// Emote error toast message (e.g. "You can't use Emotes right now.").
    pub emote_notice: Option<String>,
}

/// What the inspect menu shows: "<name>'s Avatar", the Robux total of
/// what's for sale, and the worn items (name, price or None off sale);
/// `loading` until the lookups come back.
#[derive(Clone, Debug, Default)]
pub struct InspectView {
    pub title: String,
    pub robux: i64,
    pub items: Vec<(String, Option<i64>)>,
    pub loading: bool,
    pub scroll: f32,
}

/// Three GUI channels: 0 the game's (the Play client and the viewport's
/// GUIs, and the Play client's plugin widgets: one DataModel, one focused
/// TextBox), 1 the edit DataModel's plugins (their dock widgets and
/// CoreGui, src/plugin_host/widgets_ui.rs), 2 the Play server's plugin
/// widgets. `share()` reads the channel this thread selected with
/// `share_channel`; the plugin host selects 1 while the edit VM runs and
/// while plugin GUIs are drawn.
pub fn share() -> std::sync::MutexGuard<'static, GuiShare> {
    static S: std::sync::OnceLock<[std::sync::Mutex<GuiShare>; 3]> = std::sync::OnceLock::new();
    let ch = SHARE_CHANNEL.with(|c| c.get()) as usize;
    S.get_or_init(Default::default)[ch.min(2)].lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    static SHARE_CHANNEL: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Selects this thread's GUI channel (see `share`) until the guard drops.
pub fn share_channel(ch: u8) -> ShareChannel {
    ShareChannel(SHARE_CHANNEL.with(|c| c.replace(ch)))
}

pub struct ShareChannel(u8);

impl Drop for ShareChannel {
    fn drop(&mut self) {
        let was = self.0;
        SHARE_CHANNEL.with(|c| c.set(was));
    }
}

/// Isolated StyleSheet-applied property values per instance Ref.
pub type StyledPropMap = rustc_hash::FxHashMap<Ref, rustc_hash::FxHashMap<rbx_dom_weak::Ustr, Variant>>;

static STYLED_REV: [std::sync::atomic::AtomicU64; 3] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];
static HAS_STYLED: [std::sync::atomic::AtomicBool; 3] = [
    std::sync::atomic::AtomicBool::new(false),
    std::sync::atomic::AtomicBool::new(false),
    std::sync::atomic::AtomicBool::new(false),
];

thread_local! {
    /// `(doc_id, styled_rev, snapshot)` for the document currently entered on this thread.
    static ACTIVE_STYLED: std::cell::RefCell<Option<(u64, u64, Arc<StyledPropMap>)>> = const { std::cell::RefCell::new(None) };
    /// Fast-path cache for `alias_styled_doc` on the presentation thread: `(channel, mirror_id, source_id)`.
    static LAST_STYLED_ALIAS: std::cell::Cell<(u8, u64, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
}
/// RAII guard installing the active `GuiShare::styled_by_doc` snapshot for
/// `doc_id` on this thread (zero-lock when unstyled or already entered at the current rev).
pub(crate) struct StyledGuard {
    prev: Option<Option<(u64, u64, Arc<StyledPropMap>)>>,
}

impl Drop for StyledGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            ACTIVE_STYLED.with(|c| *c.borrow_mut() = prev);
        }
    }
}

/// Binds the current channel's styled-property snapshot for `doc_id` while the
/// returned guard lives. Re-entrant calls for the same `(doc_id, styled_rev)` are no-ops.
#[inline]
pub(crate) fn enter_styled(doc_id: u64) -> StyledGuard {
    use std::sync::atomic::Ordering;
    let ch = (SHARE_CHANNEL.with(|c| c.get()) as usize).min(2);
    if !HAS_STYLED[ch].load(Ordering::Acquire) {
        let need_clear = ACTIVE_STYLED.with(|c| c.borrow().is_some());
        if !need_clear {
            return StyledGuard { prev: None };
        }
        let prev = ACTIVE_STYLED.with(|c| c.borrow_mut().take());
        return StyledGuard { prev: Some(prev) };
    }
    let cur_rev = STYLED_REV[ch].load(Ordering::Acquire);
    let already = ACTIVE_STYLED.with(|c| c.borrow().as_ref().is_some_and(|(id, rev, _)| *id == doc_id && *rev == cur_rev));
    if already {
        return StyledGuard { prev: None };
    }
    let snap = {
        let sh = share();
        let eff_id = sh.styled_doc_alias.get(&doc_id).copied().unwrap_or(doc_id);
        sh.styled_by_doc
            .get(&eff_id)
            .filter(|m| !m.is_empty())
            .map(|m| (sh.styled_rev, m.clone()))
    };
    let next = snap.map(|(rev, m)| (doc_id, rev, m));
    let prev = ACTIVE_STYLED.with(|c| std::mem::replace(&mut *c.borrow_mut(), next));
    StyledGuard { prev: Some(prev) }
}

/// Associates a presentation mirror document (`mirror_doc_id`) with the live
/// source document (`source_doc_id`) so `enter_styled(mirror_doc_id)` reads the
/// source document's StyleSheet overlay without copying it per snapshot.
pub fn alias_styled_doc(mirror_doc_id: u64, source_doc_id: u64) {
    use std::sync::atomic::Ordering;
    if mirror_doc_id == source_doc_id {
        return;
    }
    let ch = SHARE_CHANNEL.with(|c| c.get()).min(2);
    if LAST_STYLED_ALIAS.with(|c| c.get()) == (ch, mirror_doc_id, source_doc_id) {
        return;
    }
    let mut sh = share();
    if sh.styled_doc_alias.get(&mirror_doc_id).copied() != Some(source_doc_id) {
        sh.styled_doc_alias.insert(mirror_doc_id, source_doc_id);
        if sh.styled_by_doc.contains_key(&source_doc_id) {
            sh.styled_rev = sh.styled_rev.wrapping_add(1).max(1);
            STYLED_REV[ch as usize].store(sh.styled_rev, Ordering::Release);
        }
    }
    LAST_STYLED_ALIAS.with(|c| c.set((ch, mirror_doc_id, source_doc_id)));
}

/// Releases any retained StyleSheet overrides for a finished document so stopped
/// Play sessions do not accumulate entries in `GuiShare::styled_by_doc`.
pub fn clear_styled_doc(doc_id: u64) {
    use std::sync::atomic::Ordering;
    let ch = (SHARE_CHANNEL.with(|c| c.get()) as usize).min(2);
    LAST_STYLED_ALIAS.with(|c| {
        let (_, m, s) = c.get();
        if m == doc_id || s == doc_id {
            c.set((0, 0, 0));
        }
    });
    let mut sh = share();
    let removed_props = sh.styled_by_doc.remove(&doc_id).is_some();
    let prev_aliases = sh.styled_doc_alias.len();
    sh.styled_doc_alias.retain(|&m, &mut s| m != doc_id && s != doc_id);
    if removed_props || sh.styled_doc_alias.len() != prev_aliases {
        sh.styled_rev = sh.styled_rev.wrapping_add(1).max(1);
        let has = !sh.styled_by_doc.is_empty();
        let rev = sh.styled_rev;
        HAS_STYLED[ch].store(has, Ordering::Release);
        STYLED_REV[ch].store(rev, Ordering::Release);
        ACTIVE_STYLED.with(|c| {
            let mut slot = c.borrow_mut();
            if slot.as_ref().is_some_and(|(id, _, _)| *id == doc_id) {
                *slot = None;
            }
        });
    }
}
/// Applies a batch of styled-property sets and deletions for `doc_id` into
/// `GuiShare` and bumps `styled_rev` so layout and painting re-walk.
pub(crate) fn update_styled_props(
    doc_id: u64,
    sets: &[(Ref, rbx_dom_weak::Ustr, Variant)],
    dels: &[(Ref, Option<rbx_dom_weak::Ustr>)],
) {
    use std::sync::atomic::Ordering;
    if sets.is_empty() && dels.is_empty() {
        return;
    }
    let ch = (SHARE_CHANNEL.with(|c| c.get()) as usize).min(2);
    let mut sh = share();
    let entry = sh.styled_by_doc.entry(doc_id).or_default();
    let map = Arc::make_mut(entry);
    for &(r, key) in dels {
        match key {
            Some(k) => {
                if let Some(m) = map.get_mut(&r) {
                    m.remove(&k);
                    if m.is_empty() {
                        map.remove(&r);
                    }
                }
            }
            None => {
                map.remove(&r);
            }
        }
    }
    for (r, k, v) in sets {
        map.entry(*r).or_default().insert(*k, v.clone());
    }
    let doc_has = !map.is_empty();
    let doc_snap = if doc_has {
        sh.styled_by_doc.get(&doc_id).cloned()
    } else {
        sh.styled_by_doc.remove(&doc_id);
        None
    };
    sh.styled_rev = sh.styled_rev.wrapping_add(1).max(1);
    let has = !sh.styled_by_doc.is_empty();
    let rev = sh.styled_rev;
    HAS_STYLED[ch].store(has, Ordering::Release);
    STYLED_REV[ch].store(rev, Ordering::Release);
    // Refresh any active thread-local snapshot for this document immediately.
    let next = doc_snap.map(|m| (doc_id, rev, m));
    ACTIVE_STYLED.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.as_ref().is_some_and(|(id, _, _)| *id == doc_id) {
            *slot = next;
        }
    });
}

fn variant_matches_default(own: &Variant, def: &Variant) -> bool {
    if own == def {
        return true;
    }
    match (own, def) {
        (Variant::Float32(a), Variant::Float64(b)) => (*a as f64 - *b).abs() <= 1e-5,
        (Variant::Float64(a), Variant::Float32(b)) => (*a - *b as f64).abs() <= 1e-5,
        (Variant::Color3(a), Variant::Color3uint8(b)) => {
            (a.r - b.r as f32 / 255.0).abs() <= 0.004
                && (a.g - b.g as f32 / 255.0).abs() <= 0.004
                && (a.b - b.b as f32 / 255.0).abs() <= 0.004
        }
        (Variant::Color3uint8(a), Variant::Color3(b)) => {
            (a.r as f32 / 255.0 - b.r).abs() <= 0.004
                && (a.g as f32 / 255.0 - b.g).abs() <= 0.004
                && (a.b as f32 / 255.0 - b.b).abs() <= 0.004
        }
        (Variant::Content(a), Variant::ContentId(b)) => a.as_uri().unwrap_or("") == b.as_str(),
        (Variant::ContentId(a), Variant::Content(b)) => a.as_str() == b.as_uri().unwrap_or(""),
        (Variant::Content(a), Variant::String(b)) => a.as_uri().unwrap_or("") == b.as_str(),
        (Variant::String(a), Variant::Content(b)) => a.as_str() == b.as_uri().unwrap_or(""),
        (Variant::ContentId(a), Variant::String(b)) => a.as_str() == b.as_str(),
        (Variant::String(a), Variant::ContentId(b)) => a.as_str() == b.as_str(),
        _ => false,
    }
}

fn styled_content_twin(name: &str) -> Option<&'static str> {
    match name {
        "Image" => Some("ImageContent"),
        "HoverImage" => Some("HoverImageContent"),
        "PressedImage" => Some("PressedImageContent"),
        "TopImage" => Some("TopImageContent"),
        "MidImage" => Some("MidImageContent"),
        "BottomImage" => Some("BottomImageContent"),
        _ => None,
    }
}

fn own_prop_overrides(inst: &rbx_dom_weak::Instance, name: &str) -> bool {
    let check = |prop_name: &str| -> bool {
        let Some(k) = rbx_dom_weak::Ustr::from_existing(prop_name) else {
            return false;
        };
        let Some(own_v) = inst.properties.get(&k) else {
            return false;
        };
        let def = doc::class_default(inst.class.as_str(), prop_name)
            .or_else(|| (prop_name == "Enabled").then_some(Variant::Bool(true)));
        match def {
            Some(def_v) => !variant_matches_default(own_v, &def_v),
            None => true,
        }
    };
    if check(name) {
        return true;
    }
    if let Some(twin) = styled_content_twin(name) {
        if check(twin) {
            return true;
        }
    }
    if name == "FontFace" && check("Font") {
        return true;
    }
    false
}

/// Looks up an active StyleSheet override for `(r, name)` if `r`'s own DOM
/// property is unset or at its class default.
#[inline]
pub(crate) fn styled_override(d: &Document, r: Ref, name: &str) -> Option<Variant> {
    ACTIVE_STYLED.with(|cell| {
        let borrow = cell.borrow();
        let (doc_id, _, map) = borrow.as_ref()?;
        if *doc_id != d.id {
            return None;
        }
        let props = map.get(&r)?;
        let styled_v = rbx_dom_weak::Ustr::from_existing(name)
            .and_then(|k| props.get(&k))
            .or_else(|| {
                styled_content_twin(name)
                    .and_then(rbx_dom_weak::Ustr::from_existing)
                    .and_then(|k| props.get(&k))
            })?;
        let inst = d.dom.get_by_ref(r)?;
        if own_prop_overrides(inst, name) {
            return None;
        }
        Some(styled_v.clone())
    })
}

/// Effective property read for GUI layout & painting: returns the StyleSheet
/// styled value when active and not overridden by a non-default own property,
/// otherwise falls back to `d.prop(r, name)`.
#[inline]
pub(crate) fn eff_prop(d: &Document, r: Ref, name: &str) -> Option<Variant> {
    if let Some(v) = styled_override(d, r, name) {
        return Some(v);
    }
    d.prop(r, name)
}

/// Whether `(r, name)` has either an explicit DOM property or an active styled value.
#[inline]
pub(crate) fn has_eff_prop(d: &Document, r: Ref, name: &str) -> bool {
    if d.dom
        .get_by_ref(r)
        .is_some_and(|i| rbx_dom_weak::Ustr::from_existing(name).is_some_and(|k| i.properties.contains_key(&k)))
    {
        return true;
    }
    styled_override(d, r, name).is_some()
}

/// Something for the game to hear about (fired on the client).
#[derive(Debug, Clone)]
pub enum GuiEvent {
    /// Instance, event name, arguments.
    Fire(Ref, &'static str, Vec<GuiArg>),
    /// A TextBox's text typed by the player.
    SetText(Ref, String),
    /// A TextBox edit/navigation commit with Roblox's exact signal ordering
    /// (all fields updated first, then CursorPosition -> SelectionStart -> Text).
    TextBoxUpdate {
        r: Ref,
        text: Option<String>,
        cursor: Option<i32>,
        selection: Option<i32>,
    },
    /// GuiService.SelectedObject moved by keyboard navigation.
    Select(Option<Ref>),
    /// GuiService.SelectedCoreObject moved by keyboard navigation.
    SelectCore(Option<Ref>),
    /// GuiObject.GuiState may have changed (hover / press / focus transition).
    GuiStateChanged(Ref),
    /// ScrollingFrame.CanvasPosition moved by the wheel (pixels).
    Scroll(Ref, [f32; 2]),
    /// ScrollingFrame.CanvasPosition dragged directly by a touch finger (pixels).
    TouchScroll(Ref, [f32; 2]),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TouchScrollMode {
    Content,
    ThumbY(f32),
    ThumbX(f32),
    PageSwipe { pl: Ref, vertical: bool },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TouchScroll {
    pub sf: Ref,
    pub start: Pos2,
    pub last: Pos2,
    pub dragging: bool,
    pub mode: TouchScrollMode,
}

#[derive(Debug, Clone)]
pub enum GuiArg {
    /// An InputObject: mouse button (1/2, 0 = none), began, position.
    Input {
        button: u8,
        began: bool,
        x: f32,
        y: f32,
    },
    #[allow(dead_code)]
    Bool(bool),
    Num(f64),
    /// A finger's InputObject (mouse-as-touch on a simulated device): the
    /// same object UserInputService's Touch events carry. State 0 Begin,
    /// 1 Change, 2 End.
    Touch {
        id: u32,
        state: u8,
        x: f32,
        y: f32,
    },
    /// Array of Vector2 positions for `GuiObject.TouchTap(touchPositions)`.
    TouchPositions(Vec<[f32; 2]>),
}

/// Cached layout of a drawn `TextBox` so pointer clicks, double-clicks, and drags
/// can hit-test exact glyph positions on the UI thread.
#[derive(Clone)]
pub(super) struct TextBoxLayout {
    pub galley: Arc<egui::Galley>,
    /// Text origin in canvas space (already includes horizontal scroll `-scroll_x`).
    pub text_origin: Pos2,
    /// Screen origin of the containing `ScreenGui` (None for world GUIs).
    pub screen_origin: Option<Pos2>,
    aff: walk::Aff,
    pub is_placeholder: bool,
    pub text: String,
}

/// An interactive object, in screen space, in draw order.
#[derive(Debug, Clone)]
struct Hit {
    r: Ref,
    quad: [Pos2; 4],
    clip: Option<[Pos2; 4]>,
    /// Clamped per-corner radii `[TL, TR, BR, BL]` in local canvas pixels (for rounded hit-testing).
    corner: [f32; 4],
    /// Unrotated local canvas rect (paired with `inv_aff` when `corner` has non-zero radii).
    local_rect: Rect,
    /// Inverse transform from screen space back to local canvas space (for rounded hit-testing).
    inv_aff: Option<walk::Aff>,
    button: bool,
    textbox: bool,
    /// Sinks clicks (Active, buttons, text boxes).
    sink: bool,
    scrolling: bool,
    /// ScrollingFrame: vertical scrollbar sits on the left (`VerticalScrollBarPosition == Left`).
    scroll_left: bool,
    /// ScrollingFrame: scaled scrollbar thickness in screen pixels.
    scroll_thickness: f32,
    /// `(layout_ref, wheel_enabled, touch_enabled, vertical_fill)`.
    page_layout: Option<(Ref, bool, bool, bool)>,
    drag: bool,
    painted: bool,
}

enum Img {
    Ready {
        handle: TextureHandle,
        size: [usize; 2],
        base_bytes: usize,
        mip_bytes: usize,
        last_used: u64,
        editable: bool,
    },
    Failed,
}

enum FxImg {
    Ready {
        handle: TextureHandle,
        bytes: usize,
        last_used: u64,
    },
    Failed,
}

/// An image's pixels and its mip levels (`half_image` each), or None when
/// it doesn't decode.
type DecodedImage = (String, Option<(egui::ColorImage, Vec<egui::ColorImage>)>);

/// Box-filter downscale decoded RGBA8 pixels by powers of two until both
/// dimensions fit within `max_dim` (avoids exhausting VRAM on 2 GiB GPUs when
/// a place has hundreds of 1024²/2048² particle or BillboardGui images).
fn downscale_rgba(mut img: rustudio_core::texture::Rgba, max_dim: u32) -> rustudio_core::texture::Rgba {
    let (mut cw, mut ch) = (img.width, img.height);
    if (cw <= max_dim && ch <= max_dim) || img.pixels.len() != (cw as usize) * (ch as usize) * 4 {
        return img;
    }
    let mut cur = img.pixels;
    while (cw > max_dim || ch > max_dim) && (cw > 1 || ch > 1) {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                let mut acc = [0u32; 4];
                for dy in 0..2 {
                    let sy = (y * 2 + dy).min(ch - 1);
                    for dx in 0..2 {
                        let sx = (x * 2 + dx).min(cw - 1);
                        let o = ((sy * cw + sx) * 4) as usize;
                        for c in 0..4 {
                            acc[c] += cur[o + c] as u32;
                        }
                    }
                }
                let o = ((y * nw + x) * 4) as usize;
                for c in 0..4 {
                    next[o + c] = ((acc[c] + 2) / 4) as u8;
                }
            }
        }
        (cw, ch, cur) = (nw, nh, next);
    }
    img.width = cw;
    img.height = ch;
    img.pixels = cur;
    img
}

fn decode_gui_image(bytes: &[u8], max_dim: u32, max_mips: usize) -> Option<(egui::ColorImage, Vec<egui::ColorImage>)> {
    // Keep GUI spritesheets crisp up to 512px on mobile AND preserve the
    // original image dimensions in `source_size` so `ImageRectOffset`,
    // `ImageRectSize`, and 9-slice `SliceCenter` stay aligned even when
    // downsampled or compacted.
    let (decoded, [orig_w, orig_h]) = rustudio_core::texture::decode_with_orig_size(bytes, 512).ok()?;
    let img = downscale_rgba(decoded, max_dim);
    let size = [img.width as usize, img.height as usize];
    let mut base = egui::ColorImage::from_rgba_unmultiplied(size, &img.pixels);
    base.source_size = egui::vec2(orig_w as f32, orig_h as f32);
    let mut levels = Vec::new();
    let mut cur = base.clone();
    while levels.len() < max_mips && (cur.size[0] >= 8 || cur.size[1] >= 8) {
        cur = half_image(&cur);
        levels.push(cur.clone());
    }
    Some((base, levels))
}

/// Decodes an image for 3D effects (particles, sparkles, beams, trails) as
/// straight (unpremultiplied) RGBA8. Studio's ParticleCustomFS,
/// ParticleCurveCrazySparklesFS and TrailFSLight sample unpremultiplied texels
/// and premultiply (or split RGB/A) in the fragment shader after filtering.
fn decode_fx_image(bytes: &[u8], max_dim: u32) -> Option<egui::ColorImage> {
    let img = downscale_rgba(rustudio_core::texture::decode(bytes).ok()?, max_dim);
    let size = [img.width as usize, img.height as usize];
    // `Color32::from_rgba_premultiplied` stores the four bytes untouched so
    // wgpu uploads and mipmaps straight RGBA8 without egui premultiplication.
    let pixels = img
        .pixels
        .chunks_exact(4)
        .map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]))
        .collect();
    Some(egui::ColorImage {
        size,
        source_size: egui::vec2(size[0] as f32, size[1] as f32),
        pixels,
    })
}

/// Runs `job` on the GUI image decode threads (two, started on first use).
#[cfg(not(target_arch = "wasm32"))]
fn decode_off_thread(job: Box<dyn FnOnce() + Send>) {
    use std::sync::{mpsc, Mutex, OnceLock};
    type Job = Box<dyn FnOnce() + Send>;
    static POOL: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..2 {
            let rx = rx.clone();
            let _ = std::thread::Builder::new().name(format!("gui-decode-{i}")).spawn(move || loop {
                let job = rx.lock().ok().and_then(|r| r.recv().ok());
                let Some(job) = job else { return };
                let _p = rustudio_core::profiler::scope("gui_image_decode", rustudio_core::profiler::Cat::Assets);
                job();
            });
        }
        Mutex::new(tx)
    });
    if let Ok(tx) = pool.lock() {
        let _ = tx.send(job);
    }
}

#[cfg(target_arch = "wasm32")]
fn decode_off_thread(job: Box<dyn FnOnce() + Send>) {
    job();
}

/// GUI state kept between frames (textures, fonts, hover, focus).
/// Seconds clock for TextBox blink, double-click, and key-repeat timing:
/// follows simulated time under `--fixed-dt`, otherwise `egui`'s monotonic input time.
pub(super) fn ui_time(ctx: &egui::Context) -> f64 {
    rustudio_core::sim_clock::seconds().unwrap_or_else(|| ctx.input(|i| i.time))
}

/// A simulated device's screen (Device Simulator): the view's GUI is laid
/// out in device points, its whole screen `screen` around the safe area the
/// view's rect is, and drawn `scale` window points per device point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeviceFrame {
    pub screen: Rect,
    pub scale: f32,
}

#[derive(Default)]
pub struct Gui {
    /// Where the game's mouse is when it isn't the pointer: the middle of
    /// the view while LockCenter holds the cursor (mouse_lock::game_pointer).
    pub pointer_override: Option<Pos2>,
    /// The simulated device the view's GUI is laid out on, and the map from
    /// window points to its points for the pointer (`Gui::input`).
    pub device: Option<DeviceFrame>,
    pub pointer_map: Option<egui::emath::TSTransform>,
    /// Mouse-as-touch: the finger the pointer is (its touch id). The GUI
    /// then gets Touch InputObjects, no hover, and no right button or wheel.
    pub touch_id: Option<u32>,
    /// Per-finger pressed GUI target `(ref, is_button)` for real multi-touch input (`Gui::input_touches`).
    pub(crate) touch_pressed: HashMap<u32, (Ref, bool)>,
    /// Per-finger active touch-scroll state on a `ScrollingFrame` (`Gui::input_touches`).
    pub(crate) touch_scroll: HashMap<u32, TouchScroll>,
    /// Per-finger active touch-drag state `(object_ref, start_pos, moved_past_slop)`
    /// for `Draggable` / `UIDragDetector` objects (`Gui::input_touches`).
    pub(crate) touch_dragging: HashMap<u32, (Ref, Pos2, bool)>,
    /// The inset input positions are measured below (InputObject.Position,
    /// MouseEnter's x, y): None, the game's top bar (GUI_TOP_INSET); a
    /// plugin widget's or the edit viewport's CoreGui: 0.
    pub input_inset: Option<f32>,
    /// Whether Roblox's chat button is on the top bar (the Chat CoreGui):
    /// where the bar's free area — GuiService.TopbarInset, and a ScreenGui
    /// with ScreenInsets TopbarSafeInsets — starts (`mech::gui_topbar_left`).
    /// Set by the view before each draw; None reads as on (Roblox's default).
    pub topbar_chat: Option<bool>,
    /// Free rectangle published by the client CoreScripts, in viewport pixels.
    pub topbar_inset: Option<crate::ltypes::LRect>,
    /// Hide Play Core UI (`CoreGui`: topbar, leaderboard, chat, backpack, …)
    /// while keeping game UI (`PlayerGui` and world GUIs) visible.
    pub hide_core_gui: bool,
    /// SurfaceGui / BillboardGui triangles (AlwaysOnTop false) for the
    /// renderer's depth-tested pass, by egui texture (round 23).
    pub world_batches: Vec<rustudio_render::world_gui::GuiBatch>,
    /// Recycled `GuiBatch` vertex/index allocations reused across frames.
    pub(crate) world_batch_pool: Vec<rustudio_render::world_gui::GuiBatch>,
    /// ViewportFrames (drawn by the renderer, vf_render.rs): each one's
    /// render size from its last walk, the texture the renderer drew it
    /// into (`set_vf_textures`), the one that walk composited, and the
    /// frames drawn this frame (walked or from a kept GUI).
    vf_size: HashMap<Ref, [u32; 2]>,
    vf_tex: HashMap<Ref, (egui::TextureId, [u32; 2])>,
    vf_walked: HashMap<Ref, Option<egui::TextureId>>,
    vf_live: HashSet<Ref>,
    images: HashMap<String, Img>,
    /// Nearest-neighbor GPU handles for `ResampleMode::Pixelated` images.
    images_nearest: HashMap<String, TextureHandle>,
    /// Decoded CPU pixels kept for `ResampleMode::Pixelated` and `CanvasGroup` offscreen compositing.
    images_cpu: HashMap<String, Arc<egui::ColorImage>>,
    /// TextureId → image id reverse lookup for `CanvasGroup` CPU rasterization.
    tex_to_id: HashMap<egui::TextureId, String>,
    /// Cached offscreen composited textures for `CanvasGroup` instances (CPU fallback / world GUIs).
    canvas_groups: HashMap<Ref, TextureHandle>,
    /// CPU pixel mirrors of composited `CanvasGroup` textures (for nested CPU `CanvasGroup`s).
    canvas_group_cpu: HashMap<egui::TextureId, Arc<egui::ColorImage>>,
    /// Persistent GPU offscreen render targets for ScreenGui `CanvasGroup` instances.
    gpu_canvas_groups: HashMap<Ref, canvas_gpu::GpuCanvasTarget>,
    /// Reverse lookup `TextureId -> CanvasGroup Ref` for bottom-up GPU pass scheduling.
    gpu_canvas_by_tex: HashMap<egui::TextureId, Ref>,
    /// Images being decoded off the main thread (`texture`), the channel
    /// their pixels come back on, and decoded ones waiting for their upload.
    images_decoding: HashSet<String>,
    image_decode: Option<(std::sync::mpsc::Sender<DecodedImage>, std::sync::mpsc::Receiver<DecodedImage>)>,
    images_ready: std::collections::VecDeque<DecodedImage>,
    /// Straight (unpremultiplied) RGBA textures for 3D effects (`fx_texture`).
    fx_images: HashMap<String, FxImg>,
    fx_images_decoding: HashSet<String>,
    fx_image_decode: Option<(
        std::sync::mpsc::Sender<(String, Option<egui::ColorImage>)>,
        std::sync::mpsc::Receiver<(String, Option<egui::ColorImage>)>,
    )>,
    fx_images_ready: std::collections::VecDeque<(String, Option<egui::ColorImage>)>,
    /// Estimated GPU bytes uploaded into egui for GUI + 3D effect textures.
    gui_vram_bytes: usize,
    /// Logged once when `gui_vram_bytes` hits `gpu_caps::gui_vram_budget()`.
    gui_vram_warned: bool,
    /// Frame counter for LRU eviction of unused GUI / FX textures.
    vram_frame: u64,
    /// Last `gpu_health::oom_epoch()` reacted to by reclaiming optional VRAM.
    last_oom_epoch: u64,
    /// Last `AssetStore::retry_epoch()` observed; advancing clears stale `Img::Failed` / `FxImg::Failed`.
    last_retry_epoch: u64,
    /// EditableImage textures (runtime/editable.rs) by id without the
    /// generation: the generation shown (updated in place when it moves on).
    editable_gens: HashMap<String, u64>,
    /// Smaller copies of each GUI image (halving, premultiplied box filter):
    /// egui-wgpu makes no mipmaps, Roblox samples GUI images with them, so a
    /// 256 px icon drawn at 48 px was point-sampled (Laser Tag's ammo and
    /// hotbar icons). `mip` picks one by the drawn minification.
    mips: HashMap<String, Vec<egui::TextureHandle>>,
    /// Font file → egui family name, once added to egui.
    fonts: HashMap<String, String>,
    /// Last `FONT_RESET_GEN` observed by `self.fonts` (cleared when `set_fonts` wipes dynamic families).
    fonts_reset_gen: u64,
    fonts_failed: HashSet<String>,
    /// The document `preload_faces` last ran for.
    faces_preloaded: Option<u64>,
    /// egui font size per Roblox TextSize, by family.
    em_ratio: HashMap<String, f32>,
    /// TextScaled sizes and reusable measurements of their size probes.
    text_fit: walk::TextFitCache,
    hits: Vec<Hit>,
    /// Layout of everything drawn last frame. Kept from frame to frame: a
    /// GUI walked again replaces its own entries (`layout_from`), one no
    /// longer drawn takes them away; `layout_changed` tells the game.
    pub layout: HashMap<Ref, GuiBox>,
    layout_from: rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    layout_roots: Vec<Ref>,
    /// Each drawn ScreenGui's place among ScreenGuis of its DisplayOrder:
    /// counted up when it is first drawn (it came into the PlayerGui or
    /// CoreGui, or was enabled again), the latest on top.
    screen_seq: HashMap<Ref, u64>,
    next_screen_seq: u64,
    layout_changed: bool,
    hovered: HashSet<Ref>,
    pressed: Option<(Ref, u8)>,
    /// Whether the pointer was over a sinking GuiObject on the last `input` call.
    last_over_sink: bool,
    /// Whether the mouse wheel was over a sinking / scrolling GuiObject on the last `input` call.
    last_wheel_sunk: bool,
    /// The object being dragged with the left button.
    dragging: Option<(Ref, Pos2, bool)>,
    /// Desktop mouse scrollbar thumb drag: `(sf_ref, is_horizontal, start_canvas_axis, start_pointer)`.
    pub(crate) mouse_scroll_drag: Option<(Ref, bool, f32, Pos2)>,
    /// ParticleEmitter2D particles (gui_fx.rs).
    p2d: HashMap<Ref, fx::Emitter>,
    p2d_clock: Option<rustudio_core::time::Instant>,
    p2d_dt: f32,
    pub focus: Option<Ref>,
    /// Live editing cursor (1-based UTF-8 byte offset, or -1 unfocused) & selection anchor.
    tb_cursor: i32,
    tb_sel: i32,
    /// Horizontal scroll offset (canvas px) per unwrapped TextBox.
    tb_scroll: HashMap<Ref, f32>,
    /// Last laid-out glyph geometry per drawn TextBox (for mouse click/drag hit-testing).
    tb_layouts: HashMap<Ref, TextBoxLayout>,
    /// TextBox currently being drag-selected with the left mouse button.
    tb_selecting: Option<Ref>,
    /// Last click inside a TextBox for double-click word selection (`egui` input time in seconds).
    tb_last_click: Option<(Ref, f64, Pos2)>,
    /// Caret blink anchor in `egui` input time (reset on every edit/navigation).
    tb_blink: f64,
    /// Active IME preedit composition string shown inline at the focused TextBox caret.
    pub(crate) ime_preedit: String,
    /// Per-TextBox vertical scroll offset (px) for multiline TextBoxes.
    pub(crate) tb_scroll_y: HashMap<Ref, f32>,
    /// Per-ScrollingFrame inertial coast velocity `([vx, vy] px/s, last_time_s)`.
    pub(crate) scroll_inertia: HashMap<Ref, ([f32; 2], f64)>,
    /// Last quantized gamepad thumbstick direction `(dx, dy)` for UI navigation edges.
    pub pad_nav_stick: (i8, i8),
    /// Last focused `Ref` that published `PlatformOutput::ime` (detects focus
    /// switches so `should_interrupt_composition` clears stale mobile/IME buffers).
    tb_ime_last_focus: Option<Ref>,
    /// `egui` input time (seconds) when the current `TextBox` or inline text edit
    /// gained focus (guards against stale browser blur events on the opening frames).
    tb_focus_at: f64,
    /// True when the currently focused `TextBox` gained focus programmatically via
    /// Lua `CaptureFocus()` rather than from a direct user tap/click.
    tb_script_focus: bool,
    /// When true (Edit mode / Plugin GUIs), programmatic `TextBox:CaptureFocus()`
    /// never opens the OS virtual keyboard on touch devices — only direct user
    /// taps on a visible `TextBox` do. Prevents plugins (e.g. Eclipse Animator)
    /// from popping the Android/iOS keyboard on every limb/part click.
    pub suppress_script_ime: bool,
    /// Internal clipboard mirror (synced alongside OS clipboard via `ctx.copy_text`,
    /// also enables headless Ctrl+C/X/V).
    tb_clipboard: String,
    /// Held navigation/delete key for synthetic key repeat when OS repeats aren't sent
    /// (e.g. headless harness holds). `(key, mods, pressed_at, last_repeat, saw_os_repeat)`.
    tb_held_key: Option<(egui::Key, egui::Modifiers, f64, f64, bool)>,
    /// The character of the last key pressed and when (gui_input.rs
    /// `keyboard`): a script's CaptureFocus from that key's InputBegan must
    /// not receive its text, which can arrive a frame or two later (IME).
    last_key_char: Option<(String, rustudio_core::time::Instant)>,
    /// That character, to drop once if it arrives right after the focus.
    swallow: Option<(String, rustudio_core::time::Instant)>,
    pub events: Vec<GuiEvent>,
    /// Per-instance mirror of `share().focus_events` so unit tests do not race
    /// with parallel runtime tests draining the process-global queue.
    #[cfg(test)]
    test_focus_events: Vec<(Ref, bool, bool, Option<(u8, f32, f32)>)>,
    /// The last button clicked (the self-test reads it).
    pub last_click: Option<Ref>,
    /// Shapes drawn last frame (the self-test counts them).
    pub drawn: usize,
    /// SurfaceGuis / BillboardGuis under Workspace, in tree order (kept by
    /// `sync_roots`), for the document `roots_doc`.
    world_roots: Vec<Ref>,
    world_roots_set: HashSet<Ref>,
    /// Humanoids under Workspace (kept by `sync_roots`), for native overhead
    /// nameplates and health bars.
    humanoid_roots: Vec<Ref>,
    humanoid_roots_set: HashSet<Ref>,
    /// Handle adornments under Workspace (gui_adorn.rs).
    adorn_roots: HashSet<Ref>,
    /// Projected 2D screen bounding boxes of visible adornments drawn this
    /// frame (used for immediate touch hit-testing of plugin 3D gizmos on
    /// frame 1 before mobile camera look-touch claims the finger).
    pub(crate) adorn_screen_rects: Vec<Rect>,
    /// True once the viewport has collected depth-tested 3D adornments for GPU `AdornPass`,
    /// so the 2D `egui` adornment pass skips overdrawing `AlwaysOnTop = false` 3D shapes.
    pub(crate) depth_tested_adorn_gpu: bool,
    /// When true (`Roots::CoreGui`), 2D ScreenGui shapes are held aside in
    /// `deferred_screen` so the viewport can paint Studio's 3D gizmos and
    /// ViewCube underneath CoreGui ScreenGuis, then call `flush_deferred_screen`.
    pub defer_screen_shapes: bool,
    pub(crate) deferred_screen: Vec<egui::Shape>,
    pub(crate) deferred_clip: Option<Rect>,
    pub(crate) deferred_atlas_h: usize,
    /// Single-finger touch-scroll state for `ScrollingFrame`s inside Edit-mode
    /// `CoreGui` and `DockWidgetPluginGui` (`input_pointer`).
    pub(crate) pointer_touch_scroll: Option<(u64, TouchScroll)>,
    /// Overlay egui layers (such as the idle mobile Fly joystick zone) that
    /// yield pointer/touch events to painted/interactive `CoreGui` controls
    /// directly underneath them.
    pub pass_through_layers: Vec<egui::LayerId>,
    /// Adornments under the LocalPlayer's PlayerGui (`adorn_pg_of`), kept
    /// from the journal; their tree order once asked for (None: stale).
    adorn_pg: HashSet<Ref>,
    adorn_pg_of: Option<Ref>,
    adorn_pg_order: Option<Vec<Ref>>,
    roots_doc: u64,
    /// face_file per (family, weight, italic), with when it was looked up.
    faces: HashMap<(String, u32, bool), (Option<String>, rustudio_core::time::Instant)>,
    /// Each GUI root's layout from its last walk (for frames it is skipped).
    root_boxes: rustc_hash::FxHashMap<Ref, Vec<(Ref, GuiBox)>>,
    /// ScreenGuis drawn as they were last frame (gui_input.rs `RootCache`).
    cache: rustc_hash::FxHashMap<Ref, input::RootCache>,
    /// Model billboard anchors, invalidated through the document journal.
    billboard_model_centers: HashMap<Ref, Option<Vec3>>,
    /// Workspace SurfaceGuis' own placement properties (gui_input.rs
    /// `SurfaceSpec`), invalidated through the document journal.
    surface_specs: rustc_hash::FxHashMap<Ref, input::SurfaceSpec>,
    /// Each placed SurfaceSpec's corners for its host part's last CFrame and
    /// Size (gui_input.rs `SurfaceGeo`): recomputed when those change.
    surface_geo: rustc_hash::FxHashMap<Ref, Option<input::SurfaceGeo>>,
    /// Each drawn root's own ZIndexBehavior and ClipsDescendants (gui_input.rs
    /// `RootProps`), dropped with `surface_specs` by the journal.
    root_props: rustc_hash::FxHashMap<Ref, input::RootProps>,
    /// Reads from archived canvases can outlive the active walk's ownership.
    billboard_archive_owner: rustc_hash::FxHashMap<Ref, Ref>,
    /// Recent exact canvas layouts for each billboard.
    billboard_canvases: rustc_hash::FxHashMap<Ref, input::BillboardArchive>,
    /// Monotonic counter for LRU eviction of `billboard_canvases`.
    billboard_archive_tick: u64,
    /// What a cached ScreenGui's walk read → that ScreenGui: instances whose
    /// properties it read (`cache_owner`) and whose children it listed
    /// (`cache_kids`); per ScreenGui, both lists, to drop them again. A
    /// hidden menu's own changes (Place E animates its hidden Index menu every
    /// frame) touch nothing a walk read, so they leave the cache alone.
    /// (`cache_owner`: read instance → its GUI and the object whose walk
    /// read it.)
    cache_owner: rustc_hash::FxHashMap<Ref, (Ref, Ref, u32)>,
    /// Bumped per `cache_own`: which walk last read an instance.
    own_gen: u32,
    cache_kids: rustc_hash::FxHashMap<Ref, Ref>,
    cache_owned: rustc_hash::FxHashMap<Ref, (Vec<(Ref, Ref)>, Vec<Ref>)>,
    /// The current walk's reads (see `cache_owner`): (instance, reader).
    walk_reads: Vec<(Ref, Ref)>,
    walk_kids: Vec<Ref>,
    /// Each root's last walk's item, hit and box counts: its next walk's
    /// lists start that large (a lobby GUI walked every frame grew its
    /// replayed items by doubling, copying them about twice more).
    walk_sizes: rustc_hash::FxHashMap<Ref, [usize; 3]>,
    /// Active rotated clip half-planes (`[nx, ny, d]`, canvas space) while walking
    /// inside a rotated `ClipsDescendants` / `CanvasGroup` / `ScrollingFrame`.
    rot_clips: Vec<[f32; 3]>,
    rot_clips_arc: Option<Arc<[[f32; 3]]>>,
    /// The CoreGui roots as listed, kept from the journal (input::CorePlan).
    core_plan: Option<input::CorePlan>,
    /// Each drawn GuiObject's output from its last walk (gui_walk.rs
    /// `Memo`), replayed while its inputs are the same and no mark touched
    /// it or anything under it: Studio's per-node LayoutDirty /
    /// ViewportDirty bits.
    memo: rustc_hash::FxHashMap<Ref, walk::Memo>,
    memo_frames: u32,
    /// RUSTUDIO_GUI_CACHE_VERIFY's second walk: no memo is used.
    memo_off: bool,
    /// This frame's objects drawn from memos / walked (bench).
    memo_hits: u64,
    memo_walks: u64,
    /// What the cached outputs were drawn with besides the document.
    cache_with: input::CacheWith,
    /// Set while walking when something drawn depends on more than the
    /// document (an image still loading, a caret, particles, the 3D view
    /// behind a UIBlur…): that GUI is walked again next frame.
    no_cache: Option<&'static str>,
    /// Images the current walk drew without (still downloading, decoding,
    /// or waiting for a decode slot), with the object that asked for each.
    walk_waits: Vec<(String, Ref)>,
    /// The object `Walk::object_memo` is walking, for `walk_waits`.
    walk_cur: Option<Ref>,
    /// Image id → the GUIs and objects drawn without it. They are kept as
    /// drawn and walked again when it lands (`wake_image_waiters`): a GUI
    /// was walked again every frame while any of its images loaded (a
    /// leaderboard of thumbnails, 14-17 ms a frame until all were in).
    image_waiters: HashMap<String, Vec<(Ref, Ref)>>,
    /// RUSTUDIO_GUI_CACHE_WHY: the mark that dropped a kept GUI.
    cache_why: HashMap<Ref, String>,
    /// ViewportFrames the current walk drew.
    walk_vfs: Vec<Ref>,
    /// Resolved ViewportFrame targets drawn in the current walk (for memo replay).
    walk_vf_meta: Vec<(Ref, [u32; 2], egui::TextureId)>,
    /// Cached per-Folder check for whether a Folder subtree contains any GuiObject,
    /// keyed by `(doc.id, doc.tree_revision)`. Lets `gui_children` skip script-only
    /// folders such as `CoreGui.RobloxGui.Modules` (2,250+ ModuleScripts) in O(1).
    folder_has_gui_rev: (u64, u64),
    folder_has_gui: rustc_hash::FxHashMap<Ref, bool>,
    messages: message::LegacyMessages,
    /// Last `GuiShare::pages_rev` seen by `cache_check`, and the active
    /// `UIPageLayout` refs from that revision.
    pages_rev: u64,
    last_pages: Vec<Ref>,
    /// Last `GuiShare::path2d_rev`, `custom_sorts_rev`, and `styled_rev` seen by `cache_check`.
    path2d_rev: u64,
    custom_sorts_rev: u64,
    styled_rev: u64,
}

/// Everything a draw needs from the editor.
pub struct DrawIn<'a> {
    pub render_state: Option<&'a egui_wgpu::RenderState>,
    pub doc: &'a Document,
    pub cam: &'a Camera,
    pub rect: Rect,
    pub store: &'a mut AssetStore,
    pub doc_dir: Option<&'a std::path::Path>,
    /// Play (the LocalPlayer's PlayerGui) or edit (StarterGui).
    pub playing: bool,
    /// Fixed-step replays resolve layout synchronously so measured bounds
    /// and captured frames don't depend on the host's clock.
    pub fixed_step: bool,
    /// Which GUIs: the view's (above), or the edit DataModel's plugin GUIs.
    pub roots: Roots,
}

/// The GUIs a `Gui` draws.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Roots {
    /// The game's: PlayerGui / StarterGui ScreenGuis, Workspace's
    /// SurfaceGuis / BillboardGuis, adornments while playing.
    #[default]
    View,
    /// What plugins put in CoreGui (ScreenGuis, BillboardGuis /
    /// SurfaceGuis, handle adornments), over the edit viewport.
    CoreGui,
    /// One DockWidgetPluginGui filling the rect (its panel's content).
    Widget(Ref),
}

// ------------------------------------------------------------------ helpers

fn udim2(d: &Document, r: Ref, name: &str) -> [f32; 4] {
    match eff_prop(d, r, name) {
        Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
        _ => [0.0; 4],
    }
}

fn udim(d: &Document, r: Ref, name: &str) -> [f32; 2] {
    match eff_prop(d, r, name) {
        Some(Variant::UDim(u)) => [u.scale, u.offset as f32],
        _ => [0.0; 2],
    }
}

/// A UISizeConstraint bound times the UIScale above it. MaxSize defaults to
/// infinity, and infinity × a UIScale of 0 (a GUI tweened in from nothing)
/// is NaN, which `f32::clamp` panics on: an infinite bound stays infinite.
pub(crate) fn constraint_bound(bound: f32, scale: f32) -> f32 {
    if bound.is_infinite() { bound } else { bound * scale }
}

fn vec2(d: &Document, r: Ref, name: &str, default: [f32; 2]) -> [f32; 2] {
    match eff_prop(d, r, name) {
        Some(Variant::Vector2(v)) => [v.x, v.y],
        _ => default,
    }
}

/// AnchorPoint as layout places by it: each component clamped to [0, 1]; the
/// property keeps what was set [verified: Roblox client screenshot, a
/// crosshair pip with AnchorPoint (2, 1) placed as with (1, 1);
/// measured in a 0.747 client].
pub(crate) fn anchor_point(d: &Document, r: Ref) -> [f32; 2] {
    let [x, y] = vec2(d, r, "AnchorPoint", [0.0, 0.0]);
    [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]
}

fn color(d: &Document, r: Ref, name: &str, default: [f32; 3]) -> [f32; 3] {
    match eff_prop(d, r, name) {
        Some(Variant::Color3(c)) => [c.r, c.g, c.b],
        Some(Variant::Color3uint8(c)) => {
            [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
        }
        _ => default,
    }
}

fn num(d: &Document, r: Ref, name: &str, default: f32) -> f32 {
    f32_of(eff_prop(d, r, name)).unwrap_or(default)
}

fn boolp(d: &Document, r: Ref, name: &str, default: bool) -> bool {
    match eff_prop(d, r, name) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

fn text_prop(d: &Document, r: Ref, name: &str) -> String {
    match eff_prop(d, r, name) {
        Some(Variant::String(s)) => s,
        Some(Variant::ContentId(c)) => c.as_str().to_string(),
        Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
        _ => String::new(),
    }
}

fn rgba(c: [f32; 3], alpha: f32) -> Color32 {
    let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(to(c[0]), to(c[1]), to(c[2]), to(alpha))
}

fn children(d: &Document, r: Ref) -> Vec<Ref> {
    d.dom
        .get_by_ref(r)
        .map(|i| i.children().to_vec())
        .unwrap_or_default()
}

/// The first enabled child of a class (UI modifiers).
fn child_of_class(d: &Document, r: Ref, class: &str) -> Option<Ref> {
    d.dom.get_by_ref(r)?.children().iter().copied()
        .find(|c| d.class_of(*c).is_some_and(|k| k == class) && boolp(d, *c, "Enabled", true))
}

fn name_of(d: &Document, r: Ref) -> String {
    d.dom
        .get_by_ref(r)
        .map(|i| i.name.clone())
        .unwrap_or_default()
}

/// Gradient colour and transparency at t (0..1) along a UIGradient.
fn sample_gradient(d: &Document, g: Ref, t: f32) -> ([f32; 3], f32) {
    sample_seqs(&eff_prop(d, g, "Color"), &eff_prop(d, g, "Transparency"), t)
}

/// Colour and transparency at t (0..1) of a UIGradient's Color and
/// Transparency (read once by the caller).
fn sample_seqs(color: &Option<Variant>, transparency: &Option<Variant>, t: f32) -> ([f32; 3], f32) {
    let t = t.clamp(0.0, 1.0);
    let c = match color {
        Some(Variant::ColorSequence(seq)) if !seq.keypoints.is_empty() => {
            let k = &seq.keypoints;
            let mut out = [k[0].color.r, k[0].color.g, k[0].color.b];
            for w in k.windows(2) {
                if t >= w[0].time && t <= w[1].time {
                    let f = if w[1].time > w[0].time {
                        (t - w[0].time) / (w[1].time - w[0].time)
                    } else {
                        0.0
                    };
                    out = [
                        w[0].color.r + (w[1].color.r - w[0].color.r) * f,
                        w[0].color.g + (w[1].color.g - w[0].color.g) * f,
                        w[0].color.b + (w[1].color.b - w[0].color.b) * f,
                    ];
                }
            }
            if t > k[k.len() - 1].time {
                let l = &k[k.len() - 1].color;
                out = [l.r, l.g, l.b];
            }
            out
        }
        _ => [1.0, 1.0, 1.0],
    };
    let a = match transparency {
        Some(Variant::NumberSequence(seq)) if !seq.keypoints.is_empty() => {
            let k = &seq.keypoints;
            let mut out = k[0].value;
            for w in k.windows(2) {
                if t >= w[0].time && t <= w[1].time {
                    let f = if w[1].time > w[0].time {
                        (t - w[0].time) / (w[1].time - w[0].time)
                    } else {
                        0.0
                    };
                    out = w[0].value + (w[1].value - w[0].value) * f;
                }
            }
            if t > k[k.len() - 1].time {
                out = k[k.len() - 1].value;
            }
            out
        }
        _ => 0.0,
    };
    (c, a)
}

/// Pixel-space UIGradient basis for `rect`: `(center, unit_dir, full_length_px)`.
/// Projects along the true geometric angle `rot` in pixel space, scaled so the
/// gradient span `[0, 1]` crosses the rectangle's bounding edge along `rot`.
fn grad_basis(rect: Rect, rot: f32, offset: [f32; 2]) -> (Pos2, egui::Vec2, f32) {
    let w = rect.width().max(1e-3);
    let h = rect.height().max(1e-3);
    let (s, c) = rot.sin_cos();
    let dir = egui::vec2(c, s);
    let diag_sin = h / w.hypot(h);
    let half_len = if s.abs() <= diag_sin {
        0.5 * w / c.abs().max(1e-6)
    } else {
        0.5 * h / s.abs().max(1e-6)
    };
    let center = rect.center() + egui::vec2(offset[0] * w, offset[1] * h);
    (center, dir, (2.0 * half_len).max(1e-3))
}

/// A UIGradient over a rect, owned (sampled into a table), for text glyphs
/// and stroke paths whose colour callbacks outlive the walk's borrow.
#[derive(Clone)]
struct GradLut {
    lut: Arc<Vec<([f32; 3], f32)>>,
    center: Pos2,
    dir: egui::Vec2,
    inv_len: f32,
}

impl GradLut {
    const STEPS: usize = 256;
    fn new(d: &Document, g: Ref, rect: Rect) -> GradLut {
        let rot = num(d, g, "Rotation", 0.0).to_radians();
        let offset = vec2(d, g, "Offset", [0.0, 0.0]);
        let (center, dir, full_len) = grad_basis(rect, rot, offset);
        GradLut {
            lut: Arc::new((0..Self::STEPS).map(|i| sample_gradient(d, g, i as f32 / (Self::STEPS - 1) as f32)).collect()),
            center,
            dir,
            inv_len: 1.0 / full_len,
        }
    }
    fn at(&self, p: Pos2) -> ([f32; 3], f32) {
        let dp = p - self.center;
        let t = ((dp.x * self.dir.x + dp.y * self.dir.y) * self.inv_len + 0.5).clamp(0.0, 1.0);
        self.lut[(t * (Self::STEPS - 1) as f32).round() as usize]
    }
    /// A premultiplied colour times the gradient at p.
    fn tint(&self, p: Pos2, c: Color32) -> Color32 {
        let (g, t) = self.at(p);
        let k = 1.0 - t;
        let m = |x: u8, f: f32| (x as f32 * f * k).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgba_premultiplied(m(c.r(), g[0]), m(c.g(), g[1]), m(c.b(), g[2]), m(c.a(), 1.0))
    }
}

/// A copy of a laid-out galley drawn at `pos` with every vertex colour
/// replaced by `f(screen position, colour)` (UIGradient over text).
fn recolor_galley(
    galley: &Arc<egui::Galley>,
    pos: Pos2,
    color_glyph_override: Option<Color32>,
    f: impl Fn(Pos2, Color32) -> Color32,
) -> Arc<egui::Galley> {
    let mut g = (**galley).clone();
    for pr in &mut g.rows {
        let off = pos.to_vec2() + pr.pos.to_vec2();
        let row = Arc::make_mut(&mut pr.row);
        let color_starts = &row.visuals.color_glyph_vertex_starts;
        for (vi, v) in row.visuals.mesh.vertices.iter_mut().enumerate() {
            let is_color = !color_starts.is_empty()
                && color_starts
                    .iter()
                    .any(|&s| vi >= s as usize && vi < s as usize + 4);
            if is_color {
                if let Some(ov) = color_glyph_override {
                    v.color = ov;
                }
            } else {
                v.color = f(v.pos + off, v.color);
            }
        }
    }
    Arc::new(g)
}

/// Applies a `Grad` (`UIGradient`) to a laid-out galley, slicing glyph triangles
/// along every interior gradient stop in `grad.cuts` so sharp `NumberSequence`
/// / `ColorSequence` transitions (e.g. liquid-fill text masks) stay razor-sharp
/// instead of blurring across glyph quad corners.
fn recolor_galley_grad(galley: &Arc<egui::Galley>, pos: Pos2, grad: &Grad) -> Arc<egui::Galley> {
    let mut g = (**galley).clone();
    for pr in &mut g.rows {
        let off = pos.to_vec2() + pr.pos.to_vec2();
        let row = Arc::make_mut(&mut pr.row);
        let color_starts = &row.visuals.color_glyph_vertex_starts;
        let is_color_vert = |vi: usize| -> bool {
            !color_starts.is_empty() && color_starts.iter().any(|&s| vi >= s as usize && vi < s as usize + 4)
        };
        let mesh = &mut row.visuals.mesh;
        let needs_slice = grad.cuts.len() > 2 && {
            let mut any = false;
            for tri in mesh.indices.chunks_exact(3) {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                if is_color_vert(i0) {
                    continue;
                }
                let (Some(a), Some(b), Some(c)) = (mesh.vertices.get(i0), mesh.vertices.get(i1), mesh.vertices.get(i2)) else {
                    continue;
                };
                let (ta, tb, tc) = (grad.t(a.pos + off), grad.t(b.pos + off), grad.t(c.pos + off));
                let (lo, hi) = (ta.min(tb).min(tc), ta.max(tb).max(tc));
                let first = grad.cuts.partition_point(|&k| k <= lo + 1e-4);
                if first < grad.cuts.len() && grad.cuts[first] < hi - 1e-4 {
                    any = true;
                    break;
                }
            }
            any
        };
        if !needs_slice {
            for (vi, v) in mesh.vertices.iter_mut().enumerate() {
                if !is_color_vert(vi) {
                    v.color = grad.tint(v.pos + off, v.color);
                }
            }
            continue;
        }
        let mut out = Mesh::with_texture(mesh.texture_id);
        out.vertices.reserve(mesh.vertices.len());
        out.indices.reserve(mesh.indices.len());
        let mut new_color_starts: Vec<u32> = Vec::with_capacity(color_starts.len());
        let mut shared: Vec<Option<u32>> = vec![None; mesh.vertices.len()];
        let mut pieces: Vec<Vec<Vertex>> = Vec::new();
        let mut next: Vec<Vec<Vertex>> = Vec::new();
        for &s in color_starts {
            let su = s as usize;
            if su + 4 <= mesh.vertices.len() {
                let new_start = out.vertices.len() as u32;
                new_color_starts.push(new_start);
                for k in 0..4 {
                    shared[su + k] = Some(new_start + k as u32);
                    out.vertices.push(mesh.vertices[su + k]);
                }
            }
        }
        for tri in mesh.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if is_color_vert(i0) {
                if let (Some(a), Some(b), Some(c)) = (shared[i0], shared[i1], shared[i2]) {
                    out.indices.extend_from_slice(&[a, b, c]);
                }
                continue;
            }
            let (Some(a), Some(b), Some(c)) = (mesh.vertices.get(i0), mesh.vertices.get(i1), mesh.vertices.get(i2)) else {
                continue;
            };
            let (ta, tb, tc) = (grad.t(a.pos + off), grad.t(b.pos + off), grad.t(c.pos + off));
            let (lo, hi) = (ta.min(tb).min(tc), ta.max(tb).max(tc));
            let first = grad.cuts.partition_point(|&k| k <= lo + 1e-4);
            let end = grad.cuts.partition_point(|&k| k < hi - 1e-4).max(first);
            let inside = &grad.cuts[first..end];
            if inside.is_empty() {
                for &i in tri {
                    let idx = i as usize;
                    let o = *shared[idx].get_or_insert_with(|| {
                        let mut v = mesh.vertices[idx];
                        v.color = grad.tint(v.pos + off, v.color);
                        out.vertices.push(v);
                        out.vertices.len() as u32 - 1
                    });
                    out.indices.push(o);
                }
                continue;
            }
            pieces.clear();
            pieces.push(vec![*a, *b, *c]);
            for &cut in inside {
                next.clear();
                for poly in &pieces {
                    let ts: Vec<f32> = poly.iter().map(|v| grad.t(v.pos + off)).collect();
                    if ts.iter().all(|&t| t >= cut) || ts.iter().all(|&t| t <= cut) {
                        next.push(poly.clone());
                        continue;
                    }
                    let (mut below, mut above) = (Vec::new(), Vec::new());
                    for k in 0..poly.len() {
                        let j = (k + 1) % poly.len();
                        if ts[k] <= cut {
                            below.push(poly[k]);
                        }
                        if ts[k] >= cut {
                            above.push(poly[k]);
                        }
                        if (ts[k] < cut) != (ts[j] < cut) && ts[k] != cut && ts[j] != cut {
                            let (p, q, tp, tq) = if (poly[k].pos.x, poly[k].pos.y) <= (poly[j].pos.x, poly[j].pos.y) {
                                (&poly[k], &poly[j], ts[k], ts[j])
                            } else {
                                (&poly[j], &poly[k], ts[j], ts[k])
                            };
                            let v = lerp_vertex(p, q, (cut - tp) / (tq - tp));
                            below.push(v);
                            above.push(v);
                        }
                    }
                    for side in [below, above] {
                        if side.len() >= 3 {
                            next.push(side);
                        }
                    }
                }
                std::mem::swap(&mut pieces, &mut next);
            }
            for poly in &pieces {
                let base = out.vertices.len() as u32;
                for v in poly {
                    let mut tv = *v;
                    tv.color = grad.tint(tv.pos + off, tv.color);
                    out.vertices.push(tv);
                }
                for k in 1..poly.len() as u32 - 1 {
                    out.indices.extend_from_slice(&[base, base + k, base + k + 1]);
                }
            }
        }
        *mesh = out;
        row.visuals.color_glyph_vertex_starts = new_color_starts;
    }
    Arc::new(g)
}
/// A UIGradient over a rect: point → (colour, transparency).
struct Grad {
    color: Option<Variant>,
    transparency: Option<Variant>,
    center: Pos2,
    dir: egui::Vec2,
    inv_len: f32,
    /// Where the colour or transparency can bend: every keypoint time, and
    /// 0 and 1 (past them the sequence is held). Between two of these both
    /// are linear in t, so a mesh cut along them is exact (`Grad::mesh`);
    /// spans where both change are cut finer (`Grad::new`).
    cuts: Vec<f32>,
}

impl Grad {
    fn new(d: &Document, g: Ref, rect: Rect) -> Grad {
        let rot = num(d, g, "Rotation", 0.0).to_radians();
        let offset = vec2(d, g, "Offset", [0.0, 0.0]);
        let (center, dir, full_len) = grad_basis(rect, rot, offset);
        let (color, transparency) = (eff_prop(d, g, "Color"), eff_prop(d, g, "Transparency"));
        let mut cuts = vec![0.0, 1.0];
        if let Some(Variant::ColorSequence(s)) = &color {
            cuts.extend(s.keypoints.iter().map(|k| k.time));
        }
        if let Some(Variant::NumberSequence(s)) = &transparency {
            cuts.extend(s.keypoints.iter().map(|k| k.time));
        }
        cuts.retain(|t| (0.0..=1.0).contains(t));
        cuts.sort_by(f32::total_cmp);
        cuts.dedup();
        // Where colour and transparency both change between two cuts, the
        // premultiplied colour the GPU interpolates (their product) is
        // quadratic in t, not linear: cut that span into n so the error,
        // dc * da / (4 n^2), stays under one 8-bit step, but no finer than
        // a pixel apart.
        let px_per_t = full_len;
        let mut fine = Vec::with_capacity(cuts.len());
        for w in cuts.windows(2) {
            fine.push(w[0]);
            let ((c0, a0), (c1, a1)) = (sample_seqs(&color, &transparency, w[0]), sample_seqs(&color, &transparency, w[1]));
            let dc = (0..3).map(|i| (c1[i] - c0[i]).abs()).fold(0.0, f32::max);
            let q = dc * (a1 - a0).abs();
            let n = ((q * 255.0 / 4.0).sqrt().ceil()).min(((w[1] - w[0]) * px_per_t).ceil()).max(1.0) as usize;
            fine.extend((1..n).map(|i| w[0] + (w[1] - w[0]) * i as f32 / n as f32));
        }
        fine.extend(cuts.last());
        Grad {
            color,
            transparency,
            center,
            dir,
            inv_len: 1.0 / full_len,
            cuts: fine,
        }
    }
    /// The gradient position at p (unclamped; 0..1 across the gradient).
    fn t(&self, p: Pos2) -> f32 {
        let dp = p - self.center;
        (dp.x * self.dir.x + dp.y * self.dir.y) * self.inv_len + 0.5
    }
    fn at(&self, p: Pos2) -> ([f32; 3], f32) {
        sample_seqs(&self.color, &self.transparency, self.t(p))
    }
    /// A premultiplied colour multiplied by the gradient at `p`.
    fn tint(&self, p: Pos2, c: Color32) -> Color32 {
        let (g, t) = self.at(p);
        let k = 1.0 - t;
        let m = |x: u8, f: f32| (x as f32 * f * k).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgba_premultiplied(m(c.r(), g[0]), m(c.g(), g[1]), m(c.b(), g[2]), m(c.a(), 1.0))
    }
    /// `m` (drawn in white, its vertex alpha the coverage: 0 on an
    /// anti-aliased fringe) coloured by `col` under this gradient. Vertex
    /// colours are interpolated linearly, so the triangles are first cut
    /// along every line where t crosses a keypoint: a hard step (a health
    /// bar cut by a 0.001-wide transparency step) stays a hard step instead
    /// of blurring across the whole triangle, and a narrow peak between
    /// two vertices isn't lost.
    fn mesh(&self, m: Mesh, col: &dyn Fn(Pos2) -> Color32) -> Mesh {
        self.mesh_with(m, |v| {
            let c = col(v.pos);
            let k = v.color.a() as f32 / 255.0;
            let s = |x: u8| (x as f32 * k).round() as u8;
            Vertex {
                pos: v.pos,
                uv: v.uv,
                color: Color32::from_rgba_premultiplied(s(c.r()), s(c.g()), s(c.b()), s(c.a())),
            }
        })
    }
    /// Modulates an already-coloured premultiplied mesh by `tint`, `alpha`,
    /// and this gradient, cutting triangles at gradient keypoints so steps
    /// stay sharp while preserving each vertex's own RGB and alpha (e.g. a
    /// black silhouette `ViewportFrame` inside a `CanvasGroup`).
    fn modulate_mesh(&self, m: Mesh, tint: [f32; 3], alpha: f32) -> Mesh {
        self.mesh_with(m, |v| {
            let (gc, gt) = self.at(v.pos);
            let a = (alpha * (1.0 - gt)).clamp(0.0, 1.0);
            let r = (v.color.r() as f32 * tint[0] * gc[0] * a).round().clamp(0.0, 255.0) as u8;
            let g = (v.color.g() as f32 * tint[1] * gc[1] * a).round().clamp(0.0, 255.0) as u8;
            let b = (v.color.b() as f32 * tint[2] * gc[2] * a).round().clamp(0.0, 255.0) as u8;
            let ca = (v.color.a() as f32 * a).round().clamp(0.0, 255.0) as u8;
            Vertex {
                pos: v.pos,
                uv: v.uv,
                color: Color32::from_rgba_premultiplied(r, g, b, ca),
            }
        })
    }
    fn mesh_with(&self, m: Mesh, paint: impl Fn(&Vertex) -> Vertex) -> Mesh {
        let mut out = Mesh::with_texture(m.texture_id);
        // Most triangles cross no cut: they keep their shared vertices,
        // each coloured once.
        let ts: Vec<f32> = m.vertices.iter().map(|v| self.t(v.pos)).collect();
        let mut shared: Vec<Option<u32>> = vec![None; m.vertices.len()];
        let mut pieces: Vec<Vec<Vertex>> = Vec::new();
        let mut next: Vec<Vec<Vertex>> = Vec::new();
        for tri in m.indices.chunks_exact(3) {
            let (Some(a), Some(b), Some(c)) = (
                m.vertices.get(tri[0] as usize),
                m.vertices.get(tri[1] as usize),
                m.vertices.get(tri[2] as usize),
            ) else { continue };
            let [ta, tb, tc] = [0, 1, 2].map(|i| ts[tri[i] as usize]);
            let (lo, hi) = (ta.min(tb).min(tc), ta.max(tb).max(tc));
            // The cuts strictly inside the triangle's span (sorted).
            let first = self.cuts.partition_point(|&k| k <= lo);
            let inside = &self.cuts[first..self.cuts.partition_point(|&k| k < hi).max(first)];
            if inside.is_empty() {
                for &i in tri {
                    let o = *shared[i as usize].get_or_insert_with(|| {
                        out.vertices.push(paint(&m.vertices[i as usize]));
                        out.vertices.len() as u32 - 1
                    });
                    out.indices.push(o);
                }
                continue;
            }
            pieces.clear();
            pieces.push(vec![*a, *b, *c]);
            for &cut in inside {
                next.clear();
                for poly in &pieces {
                    let ts: Vec<f32> = poly.iter().map(|v| self.t(v.pos)).collect();
                    if ts.iter().all(|&t| t >= cut) || ts.iter().all(|&t| t <= cut) {
                        next.push(poly.clone());
                        continue;
                    }
                    let (mut below, mut above) = (Vec::new(), Vec::new());
                    for k in 0..poly.len() {
                        let j = (k + 1) % poly.len();
                        if ts[k] <= cut {
                            below.push(poly[k]);
                        }
                        if ts[k] >= cut {
                            above.push(poly[k]);
                        }
                        if (ts[k] < cut) != (ts[j] < cut) && ts[k] != cut && ts[j] != cut {
                            // Interpolate from the same end whichever triangle
                            // owns the edge, so neighbours meet without a crack.
                            let (p, q, tp, tq) = if (poly[k].pos.x, poly[k].pos.y) <= (poly[j].pos.x, poly[j].pos.y) {
                                (&poly[k], &poly[j], ts[k], ts[j])
                            } else {
                                (&poly[j], &poly[k], ts[j], ts[k])
                            };
                            let v = lerp_vertex(p, q, (cut - tp) / (tq - tp));
                            below.push(v);
                            above.push(v);
                        }
                    }
                    for side in [below, above] {
                        if side.len() >= 3 {
                            next.push(side);
                        }
                    }
                }
                std::mem::swap(&mut pieces, &mut next);
            }
            for poly in &pieces {
                let base = out.vertices.len() as u32;
                out.vertices.extend(poly.iter().map(&paint));
                for k in 1..poly.len() as u32 - 1 {
                    out.indices.extend_from_slice(&[base, base + k, base + k + 1]);
                }
            }
        }
        out
    }
}

/// Quarter-circle unit `(cos, sin)` samples from `0°` to `90°` inclusive (`n + 1` points),
/// cached once per segment count so rounded outlines do zero trig in the hot path.
fn quarter_arc(n: usize) -> &'static [(f32, f32)] {
    use std::sync::OnceLock;
    fn build(n: usize) -> Vec<(f32, f32)> {
        (0..=n)
            .map(|k| {
                if k == 0 {
                    (1.0, 0.0)
                } else if k == n {
                    (0.0, 1.0)
                } else {
                    let a = std::f32::consts::FRAC_PI_2 * k as f32 / n as f32;
                    (a.cos(), a.sin())
                }
            })
            .collect()
    }
    match n {
        4 => { static T: OnceLock<Vec<(f32, f32)>> = OnceLock::new(); T.get_or_init(|| build(4)) }
        8 => { static T: OnceLock<Vec<(f32, f32)>> = OnceLock::new(); T.get_or_init(|| build(8)) }
        12 => { static T: OnceLock<Vec<(f32, f32)>> = OnceLock::new(); T.get_or_init(|| build(12)) }
        16 => { static T: OnceLock<Vec<(f32, f32)>> = OnceLock::new(); T.get_or_init(|| build(16)) }
        24 => { static T: OnceLock<Vec<(f32, f32)>> = OnceLock::new(); T.get_or_init(|| build(24)) }
        _ => { static T: OnceLock<Vec<(f32, f32)>> = OnceLock::new(); T.get_or_init(|| build(32)) }
    }
}

/// Number of arc segments per quadrant for corner radius `r` (keeps chord sagitta < ~0.12 px).
fn corner_segments(r: f32) -> usize {
    if r <= 2.0 {
        4
    } else if r <= 6.0 {
        8
    } else if r <= 16.0 {
        12
    } else if r <= 36.0 {
        16
    } else if r <= 80.0 {
        24
    } else {
        32
    }
}

/// Clamp per-corner radii `[TL, TR, BR, BL]` proportionally so adjacent corner
/// arcs never overlap on `rect`.
pub(crate) fn clamp_corner_radii(rect: Rect, radii: [f32; 4]) -> [f32; 4] {
    let w = rect.width().max(0.0);
    let h = rect.height().max(0.0);
    if w <= 0.0 || h <= 0.0 {
        return [0.0; 4];
    }
    let out = radii.map(|v| v.max(0.0));
    let mut s = 1.0f32;
    for (sum, dim) in [
        (out[0] + out[1], w),
        (out[1] + out[2], h),
        (out[2] + out[3], w),
        (out[3] + out[0], h),
    ] {
        if sum > dim && sum > 0.0 {
            s = s.min(dim / sum);
        }
    }
    out.map(|v| v * s)
}

/// Signed distance (negative inside, positive outside) to a rounded rectangle
/// with clamped per-corner radii `[TL, TR, BR, BL]`.
pub(crate) fn rounded_rect_sdf(rect: Rect, radii: [f32; 4], p: Pos2) -> f32 {
    let r = clamp_corner_radii(rect, radii);
    let c = rect.center();
    let half = rect.size() * 0.5;
    let rel = p - c;
    let rad = if rel.x < 0.0 {
        if rel.y < 0.0 { r[0] } else { r[3] }
    } else if rel.y < 0.0 {
        r[1]
    } else {
        r[2]
    };
    let q = egui::vec2(rel.x.abs() - half.x + rad, rel.y.abs() - half.y + rad);
    q.x.max(0.0).hypot(q.y.max(0.0)) + q.x.max(q.y).min(0.0) - rad
}

/// A rounded rectangle's deduplicated clockwise boundary with exact outward normals,
/// supporting individual per-corner radii `[TL, TR, BR, BL]`.
fn rounded_path_radii(rect: Rect, radii: [f32; 4]) -> Vec<(Pos2, egui::Vec2)> {
    let r = clamp_corner_radii(rect, radii);
    if r.iter().all(|&v| v < 0.5) {
        return vec![
            (rect.left_top(), egui::vec2(-1.0, -1.0)),
            (rect.right_top(), egui::vec2(1.0, -1.0)),
            (rect.right_bottom(), egui::vec2(1.0, 1.0)),
            (rect.left_bottom(), egui::vec2(-1.0, 1.0)),
        ];
    }
    let (l, t, ri, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let (w, h) = (rect.width(), rect.height());
    let mut pts = Vec::with_capacity(68);

    // Q0: top-left, 180° -> 270° (normal: (-c, -s))
    if r[0] < 0.5 {
        pts.push((Pos2::new(l, t), egui::vec2(-1.0, -1.0)));
    } else {
        let n = corner_segments(r[0]);
        let arc = quarter_arc(n);
        let c0 = Pos2::new(l + r[0], t + r[0]);
        let flat_top = w > r[0] + r[1] + 1e-3;
        let end0 = if flat_top || r[1] < 0.5 { n + 1 } else { n };
        for &(co, si) in &arc[..end0] {
            let normal = egui::vec2(-co, -si);
            pts.push((c0 + normal * r[0], normal));
        }
    }
    // Q1: top-right, 270° -> 360° (normal: (s, -c))
    if r[1] < 0.5 {
        pts.push((Pos2::new(ri, t), egui::vec2(1.0, -1.0)));
    } else {
        let n = corner_segments(r[1]);
        let arc = quarter_arc(n);
        let c1 = Pos2::new(ri - r[1], t + r[1]);
        let flat_right = h > r[1] + r[2] + 1e-3;
        let end1 = if flat_right || r[2] < 0.5 { n + 1 } else { n };
        for &(co, si) in &arc[..end1] {
            let normal = egui::vec2(si, -co);
            pts.push((c1 + normal * r[1], normal));
        }
    }
    // Q2: bottom-right, 0° -> 90° (normal: (c, s))
    if r[2] < 0.5 {
        pts.push((Pos2::new(ri, b), egui::vec2(1.0, 1.0)));
    } else {
        let n = corner_segments(r[2]);
        let arc = quarter_arc(n);
        let c2 = Pos2::new(ri - r[2], b - r[2]);
        let flat_bottom = w > r[2] + r[3] + 1e-3;
        let end2 = if flat_bottom || r[3] < 0.5 { n + 1 } else { n };
        for &(co, si) in &arc[..end2] {
            let normal = egui::vec2(co, si);
            pts.push((c2 + normal * r[2], normal));
        }
    }
    // Q3: bottom-left, 90° -> 180° (normal: (-s, c))
    if r[3] < 0.5 {
        pts.push((Pos2::new(l, b), egui::vec2(-1.0, 1.0)));
    } else {
        let n = corner_segments(r[3]);
        let arc = quarter_arc(n);
        let c3 = Pos2::new(l + r[3], b - r[3]);
        let flat_left = h > r[3] + r[0] + 1e-3;
        let end3 = if flat_left || r[0] < 0.5 { n + 1 } else { n };
        for &(co, si) in &arc[..end3] {
            let normal = egui::vec2(-si, co);
            pts.push((c3 + normal * r[3], normal));
        }
    }
    pts
}

/// A rounded rectangle's deduplicated clockwise boundary with uniform radius.
fn rounded_path(rect: Rect, radius: f32) -> Vec<(Pos2, egui::Vec2)> {
    rounded_path_radii(rect, [radius; 4])
}

/// A filled convex polygon as a mesh, coloured per point (no feathering; used for
/// axis-aligned sharp rectangles and borders).
fn fill_mesh(pts: &[Pos2], col: &dyn Fn(Pos2) -> Color32) -> Mesh {
    let mut m = Mesh::default();
    if pts.len() < 3 {
        return m;
    }
    let c =
        (pts.iter().fold(egui::Vec2::ZERO, |a, p| a + p.to_vec2()) / pts.len() as f32).to_pos2();
    m.vertices.push(Vertex {
        pos: c,
        uv: egui::epaint::WHITE_UV,
        color: col(c),
    });
    for p in pts {
        m.vertices.push(Vertex {
            pos: *p,
            uv: egui::epaint::WHITE_UV,
            color: col(*p),
        });
    }
    let n = pts.len() as u32;
    for i in 0..n {
        m.indices.extend_from_slice(&[0, 1 + i, 1 + (i + 1) % n]);
    }
    m
}

/// Filled rounded rectangle with 1-pixel anti-aliased feathering along its boundary
/// and individual per-corner radii `[TL, TR, BR, BL]`.
fn fill_rounded_aa_mesh_radii(
    rect: Rect,
    radii: [f32; 4],
    feather: f32,
    uv: Option<Rect>,
    tex: egui::TextureId,
    col: &dyn Fn(Pos2) -> Color32,
    center_vertex: bool,
) -> Mesh {
    let mut m = Mesh::with_texture(tex);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return m;
    }
    let path = rounded_path_radii(rect, radii);
    let n = path.len();
    if n < 3 {
        return m;
    }
    let uv_at = |p: Pos2| match uv {
        Some(u) => {
            let fx = ((p.x - rect.left()) / rect.width().max(1e-6)).clamp(0.0, 1.0);
            let fy = ((p.y - rect.top()) / rect.height().max(1e-6)).clamp(0.0, 1.0);
            Pos2::new(u.left() + u.width() * fx, u.top() + u.height() * fy)
        }
        None => egui::epaint::WHITE_UV,
    };
    if feather <= 0.0 {
        if center_vertex {
            let c = rect.center();
            m.vertices.push(Vertex { pos: c, uv: uv_at(c), color: col(c) });
            for &(p, _) in &path {
                m.vertices.push(Vertex { pos: p, uv: uv_at(p), color: col(p) });
            }
            let nu = n as u32;
            for i in 0..nu {
                m.indices.extend_from_slice(&[0, 1 + i, 1 + (i + 1) % nu]);
            }
        } else {
            for &(p, _) in &path {
                m.vertices.push(Vertex { pos: p, uv: uv_at(p), color: col(p) });
            }
            for i in 2..n as u32 {
                m.indices.extend_from_slice(&[0, i - 1, i]);
            }
        }
        return m;
    }

    let half = 0.5 * feather;
    let in_d = half.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let has_center = center_vertex;
    m.vertices.reserve(2 * n + usize::from(has_center));
    m.indices.reserve(3 * (n * 3));

    if has_center {
        let c = rect.center();
        m.vertices.push(Vertex { pos: c, uv: uv_at(c), color: col(c) });
    }
    let base = m.vertices.len() as u32;
    for &(p, normal) in &path {
        let p_in = p - normal * in_d;
        let p_out = p + normal * half;
        m.vertices.push(Vertex { pos: p_in, uv: uv_at(p_in), color: col(p_in) });
        m.vertices.push(Vertex { pos: p_out, uv: uv_at(p_out), color: Color32::TRANSPARENT });
    }

    let nu = n as u32;
    if has_center {
        for i in 0..nu {
            let next = (i + 1) % nu;
            m.indices.extend_from_slice(&[0, base + i * 2, base + next * 2]);
        }
    } else {
        for i in 2..nu {
            m.indices.extend_from_slice(&[base, base + (i - 1) * 2, base + i * 2]);
        }
    }
    // Anti-aliasing outer fringe (inner opaque -> outer transparent).
    for i in 0..nu {
        let next = (i + 1) % nu;
        let i_in = base + i * 2;
        let i_out = i_in + 1;
        let n_in = base + next * 2;
        let n_out = n_in + 1;
        m.indices.extend_from_slice(&[i_in, i_out, n_out, i_in, n_out, n_in]);
    }
    m
}

/// Filled rounded rectangle with uniform radius and 1-pixel anti-aliased feathering.
fn fill_rounded_aa_mesh(
    rect: Rect,
    radius: f32,
    feather: f32,
    uv: Option<Rect>,
    tex: egui::TextureId,
    col: &dyn Fn(Pos2) -> Color32,
    center_vertex: bool,
) -> Mesh {
    fill_rounded_aa_mesh_radii(rect, [radius; 4], feather, uv, tex, col, center_vertex)
}

/// Anti-aliased closed ring around `rect`, outside it by `thickness`, with
/// concentric rounded corners (per-corner radii `[TL, TR, BR, BL]`).
fn stroke_rounded_aa_mesh_radii(
    rect: Rect,
    corner: Option<[f32; 4]>,
    thickness: f32,
    feather: f32,
    col: &dyn Fn(Pos2) -> Color32,
) -> Mesh {
    let mut m = Mesh::default();
    if thickness <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return m;
    }
    let clamped = corner
        .map(|c| clamp_corner_radii(rect, c))
        .unwrap_or([0.0; 4]);
    let mid_rect = rect.expand(thickness * 0.5);
    let mid_r = clamped.map(|r| if r >= 0.5 { r + thickness * 0.5 } else { 0.0 });
    let path = rounded_path_radii(mid_rect, mid_r);
    let n = path.len();
    if n < 3 {
        return m;
    }
    let nu = n as u32;
    let half_th = thickness * 0.5;
    let half_f = 0.5 * feather.max(0.0);

    if feather > 0.0 && thickness <= feather {
        // Sub-pixel thin stroke: fade opacity linearly instead of collapsing geometry.
        let opacity = (thickness / feather).clamp(0.0, 1.0);
        m.vertices.reserve(3 * n);
        m.indices.reserve(12 * n);
        for &(p, normal) in &path {
            let p_in = p - normal * feather;
            let p_out = p + normal * feather;
            let c = col(p).gamma_multiply(opacity);
            m.vertices.push(Vertex { pos: p_in, uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
            m.vertices.push(Vertex { pos: p, uv: egui::epaint::WHITE_UV, color: c });
            m.vertices.push(Vertex { pos: p_out, uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
        }
        for i in 0..nu {
            let next = (i + 1) % nu;
            let a = i * 3;
            let b = next * 3;
            m.indices.extend_from_slice(&[
                a, a + 1, b + 1, a, b + 1, b,
                a + 1, a + 2, b + 2, a + 1, b + 2, b + 1,
            ]);
        }
    } else if feather > 0.0 {
        // 4 concentric rings: inner AA -> inner solid -> outer solid -> outer AA.
        m.vertices.reserve(4 * n);
        m.indices.reserve(18 * n);
        for &(p, normal) in &path {
            let p0 = p - normal * (half_th + half_f);
            let p1 = p - normal * (half_th - half_f);
            let p2 = p + normal * (half_th - half_f);
            let p3 = p + normal * (half_th + half_f);
            m.vertices.push(Vertex { pos: p0, uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
            m.vertices.push(Vertex { pos: p1, uv: egui::epaint::WHITE_UV, color: col(p1) });
            m.vertices.push(Vertex { pos: p2, uv: egui::epaint::WHITE_UV, color: col(p2) });
            m.vertices.push(Vertex { pos: p3, uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
        }
        for i in 0..nu {
            let next = (i + 1) % nu;
            let a = i * 4;
            let b = next * 4;
            m.indices.extend_from_slice(&[
                a, a + 1, b + 1, a, b + 1, b,
                a + 1, a + 2, b + 2, a + 1, b + 2, b + 1,
                a + 2, a + 3, b + 3, a + 2, b + 3, b + 2,
            ]);
        }
    } else {
        m.vertices.reserve(2 * n);
        m.indices.reserve(6 * n);
        for &(p, normal) in &path {
            let p_in = p - normal * half_th;
            let p_out = p + normal * half_th;
            m.vertices.push(Vertex { pos: p_in, uv: egui::epaint::WHITE_UV, color: col(p_in) });
            m.vertices.push(Vertex { pos: p_out, uv: egui::epaint::WHITE_UV, color: col(p_out) });
        }
        for i in 0..nu {
            let next = (i + 1) % nu;
            let a = i * 2;
            let b = next * 2;
            m.indices.extend_from_slice(&[a, a + 1, b + 1, a, b + 1, b]);
        }
    }
    m
}

/// Anti-aliased closed ring around `rect` with uniform corner radius.
fn stroke_rounded_aa_mesh(
    rect: Rect,
    corner: Option<f32>,
    thickness: f32,
    feather: f32,
    col: &dyn Fn(Pos2) -> Color32,
) -> Mesh {
    stroke_rounded_aa_mesh_radii(rect, corner.map(|c| [c; 4]), thickness, feather, col)
}

/// UIStroke.LineJoinMode: how a border stroke's corners are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StrokeJoin {
    Round,
    Bevel,
    Miter,
}

impl StrokeJoin {
    /// From Enum.LineJoinMode (Round 0, Bevel 1, Miter 2).
    pub(crate) fn from_enum(v: u32) -> StrokeJoin {
        match v {
            1 => StrokeJoin::Bevel,
            2 => StrokeJoin::Miter,
            _ => StrokeJoin::Round,
        }
    }
}

/// `r` with a negative width or height collapsed onto its centre line.
fn collapse_inverted(r: Rect) -> Rect {
    let (cx, cy) = (r.center().x, r.center().y);
    let (x0, x1) = if r.min.x <= r.max.x { (r.min.x, r.max.x) } else { (cx, cx) };
    let (y0, y1) = if r.min.y <= r.max.y { (r.min.y, r.max.y) } else { (cy, cy) };
    Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1))
}

/// One edge of a border stroke's band, supporting individual per-corner radii
/// and bevel chamfers `[TL, TR, BR, BL]`. Every contour here is convex.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Contour {
    rect: Rect,
    chamfers: [f32; 4],
    radii: [f32; 4],
}

impl Contour {
    fn from_parts(r: Rect, radii: [f32; 4], chamfers: [f32; 4]) -> Contour {
        let rect = collapse_inverted(r);
        let sums = [0, 1, 2, 3].map(|q| radii[q].max(0.0) + chamfers[q].max(0.0));
        let clamped_sums = clamp_corner_radii(rect, sums);
        let mut out_r = [0.0; 4];
        let mut out_c = [0.0; 4];
        for q in 0..4 {
            if sums[q] > 0.0 {
                let s = (clamped_sums[q] / sums[q]).min(1.0);
                out_r[q] = radii[q].max(0.0) * s;
                out_c[q] = chamfers[q].max(0.0) * s;
            }
        }
        Contour { rect, chamfers: out_c, radii: out_r }
    }
    fn bounds(&self) -> Rect {
        self.rect
    }
    fn is_sharp_corner(&self, q: usize) -> bool {
        self.chamfers[q] <= 0.0 && self.radii[q] <= 0.0
    }
    fn max_corner(&self) -> f32 {
        (0..4).fold(0.0f32, |m, q| m.max(self.radii[q]).max(self.chamfers[q]))
    }
    /// The contour's point whose outward normal is `u`, in quadrant `q`
    /// (`0=TL, 1=TR, 2=BR, 3=BL`, corner toward `sign`).
    fn at(&self, q: usize, sign: egui::Vec2, u: egui::Vec2, horizontal: bool) -> Pos2 {
        let rad = self.radii[q];
        let ch = self.chamfers[q];
        let inset = rad + ch;
        let c = Pos2::new(
            if sign.x < 0.0 { self.rect.min.x + inset } else { self.rect.max.x - inset },
            if sign.y < 0.0 { self.rect.min.y + inset } else { self.rect.max.y - inset },
        );
        let v = if horizontal {
            c + egui::vec2(sign.x * ch, 0.0)
        } else {
            c + egui::vec2(0.0, sign.y * ch)
        };
        v + u * rad
    }
}

/// The band a Border UIStroke covers around `rect` with per-corner radii
/// `[TL, TR, BR, BL]`, as its inner and outer contours.
fn stroke_band_radii(
    rect: Rect,
    corner: [f32; 4],
    th: f32,
    shift: f32,
    join: StrokeJoin,
    outside: bool,
) -> (Contour, Contour) {
    let (i, o) = (shift - th * 0.5, shift + th * 0.5);
    let r = clamp_corner_radii(rect, corner);
    let inner_rect = rect.expand(i);
    let outer_rect = rect.expand(o);
    let mut inner_r = [0.0; 4];
    let mut outer_r = [0.0; 4];
    let mut outer_ch = [0.0; 4];
    let sharp_e = o.clamp(0.0, th);
    for q in 0..4 {
        if r[q] >= 0.5 {
            inner_r[q] = (r[q] + i).max(0.0);
            if outside && join != StrokeJoin::Round {
                match join {
                    StrokeJoin::Bevel => {
                        outer_r[q] = inner_r[q];
                        outer_ch[q] = th;
                    }
                    StrokeJoin::Miter => {
                        outer_r[q] = inner_r[q];
                    }
                    StrokeJoin::Round => {
                        outer_r[q] = (r[q] + o).max(0.0);
                    }
                }
            } else {
                outer_r[q] = (r[q] + o).max(0.0);
            }
        } else {
            inner_r[q] = 0.0;
            match join {
                StrokeJoin::Round => outer_r[q] = sharp_e,
                StrokeJoin::Bevel => outer_ch[q] = sharp_e,
                StrokeJoin::Miter => {}
            }
        }
    }
    (
        Contour::from_parts(inner_rect, inner_r, [0.0; 4]),
        Contour::from_parts(outer_rect, outer_r, outer_ch),
    )
}

fn stroke_band(
    rect: Rect,
    corner: f32,
    th: f32,
    shift: f32,
    join: StrokeJoin,
    outside: bool,
) -> (Contour, Contour) {
    stroke_band_radii(rect, [corner; 4], th, shift, join, outside)
}

/// A UIStroke bordering a box, as drawn [verified: Studio 0.747
/// MultiBorderStrokeModifier::getScaledThickness, getTotalCenterLineShift,
/// strokeIsEnabledAndVisible].
struct BorderStroke {
    stroke: Ref,
    th: f32,
    /// The band's centre line, out from the box edge.
    shift: f32,
    join: StrokeJoin,
    /// Wholly outside the box: Outer, or Center with BorderOffset ≥ 0.
    outside: bool,
    z: i32,
    transparency: f32,
    color: [f32; 3],
}

impl BorderStroke {
    /// `s` around `rect` under a UIScale of `scale`; None when it draws nothing.
    fn read(d: &Document, s: Ref, rect: Rect, scale: f32) -> Option<BorderStroke> {
        let transparency = num(d, s, "Transparency", 0.0);
        let short = rect.width().min(rect.height());
        // StrokeSizingMode ScaledSize: Thickness is a fraction of the box's
        // shorter side; FixedSize: pixels, grown by UIScale.
        let per = if enum_u32(eff_prop(d, s, "StrokeSizingMode")).unwrap_or(0) == 1 { short } else { scale };
        let th = num(d, s, "Thickness", 1.0) * per;
        if !(th > 0.0) || transparency >= 1.0 {
            return None;
        }
        // BorderOffset: scale of the shorter side, offset in pixels grown by UIScale.
        let [k, px] = udim(d, s, "BorderOffset");
        let offset = k * short + px * scale;
        // BorderStrokePosition: Outer 0, Center 1, Inner 2.
        let (shift, outside) = match enum_u32(eff_prop(d, s, "BorderStrokePosition")).unwrap_or(0) {
            1 => (0.0, offset >= 0.0),
            2 => (-th * 0.5, false),
            _ => (th * 0.5, true),
        };
        Some(BorderStroke {
            stroke: s,
            th,
            shift: shift + offset,
            join: StrokeJoin::from_enum(enum_u32(eff_prop(d, s, "LineJoinMode")).unwrap_or(0)),
            outside,
            z: num(d, s, "ZIndex", 1.0) as i32,
            transparency,
            color: color(d, s, "Color", [0.0, 0.0, 0.0]),
        })
    }
}

/// The band between `inner` and `outer` as a mesh in `col`. Both contours
/// are sampled at the same outward normals, so each step is a quad.
/// Edges are feathered `feather` wide, except straight axis-aligned ones
/// when `crisp` (an unturned box: they sit on pixel edges, as fills do).
/// A band thinner than `feather` is drawn as a faded centre line.
fn stroke_band_mesh(inner: Contour, outer: Contour, feather: f32, crisp: bool, col: Color32) -> Mesh {
    let mut m = Mesh::default();
    let ob = outer.bounds();
    if ob.width() <= 0.0 || ob.height() <= 0.0 {
        return m;
    }
    let ib = inner.bounds();
    let hole = ib.width() > 0.0 && ib.height() > 0.0;
    let n = corner_segments(inner.max_corner().max(outer.max_corner()));
    let arc = quarter_arc(n);
    // Clockwise from the top-left corner: (quadrant, corner side, normal at arc
    // sample (cos, sin), whether the quadrant starts on a side edge).
    let quads: [(usize, egui::Vec2, fn(f32, f32) -> egui::Vec2, bool); 4] = [
        (0, egui::vec2(-1.0, -1.0), |c, s| egui::vec2(-c, -s), true),
        (1, egui::vec2(1.0, -1.0), |c, s| egui::vec2(s, -c), false),
        (2, egui::vec2(1.0, 1.0), |c, s| egui::vec2(c, s), true),
        (3, egui::vec2(-1.0, 1.0), |c, s| egui::vec2(-s, c), false),
    ];
    let mut samples: Vec<(Pos2, Pos2, egui::Vec2, usize)> = Vec::with_capacity(4 * (n + 2));
    for (q, sign, normal, starts_on_side) in quads {
        for (k, &(co, si)) in arc.iter().enumerate() {
            let u = normal(co, si);
            let mut push = |first: bool| {
                let side = first == starts_on_side;
                samples.push((inner.at(q, sign, u, side), outer.at(q, sign, u, side), u, q));
            };
            if 2 * k == n {
                push(true);
                push(false);
            } else {
                push(2 * k < n);
            }
        }
    }
    let half = |c: &Contour, q: usize, u: egui::Vec2| {
        let axis = u.x == 0.0 || u.y == 0.0;
        if crisp && (axis || c.is_sharp_corner(q)) { 0.0 } else { feather * 0.5 }
    };
    let th = samples.iter().map(|(a, b, _, _)| (*b - *a).length()).fold(f32::INFINITY, f32::min);
    let clear = Color32::TRANSPARENT;
    let rings: usize;
    if feather > 0.0 && th < feather {
        let fade = col.gamma_multiply((th / feather).clamp(0.0, 1.0));
        rings = 3;
        for &(a, b, u, _) in &samples {
            let mid = a + (b - a) * 0.5;
            for (p, c) in [(mid - u * feather * 0.5, clear), (mid, fade), (mid + u * feather * 0.5, clear)] {
                m.vertices.push(Vertex { pos: p, uv: egui::epaint::WHITE_UV, color: c });
            }
        }
    } else {
        rings = 4;
        for &(a, b, u, q) in &samples {
            let hi = if hole { half(&inner, q, u) } else { 0.0 };
            let ho = half(&outer, q, u);
            for (p, c) in [(a - u * hi, clear), (a + u * hi, col), (b - u * ho, col), (b + u * ho, clear)] {
                m.vertices.push(Vertex { pos: p, uv: egui::epaint::WHITE_UV, color: c });
            }
        }
    }
    let (count, w) = (samples.len() as u32, rings as u32);
    for s in 0..count {
        let (a, b) = (s * w, ((s + 1) % count) * w);
        for j in 0..w - 1 {
            m.indices.extend_from_slice(&[a + j, a + j + 1, b + j + 1, a + j, b + j + 1, b + j]);
        }
    }
    m
}

/// A textured quad with smooth anti-aliased per-corner rounded corners.
fn rounded_quad_mesh_radii(
    rect: Rect,
    uv: Rect,
    tex: egui::TextureId,
    col: &dyn Fn(Pos2) -> Color32,
    radii: [f32; 4],
    feather: f32,
) -> Mesh {
    fill_rounded_aa_mesh_radii(rect, radii, feather, Some(uv), tex, col, true)
}

/// A textured quad with smooth anti-aliased rounded corners (an image under a UICorner).
fn rounded_quad_mesh(
    rect: Rect,
    uv: Rect,
    tex: egui::TextureId,
    col: &dyn Fn(Pos2) -> Color32,
    radius: f32,
    feather: f32,
) -> Mesh {
    rounded_quad_mesh_radii(rect, uv, tex, col, [radius; 4], feather)
}

/// Clips a mesh's triangles to a rounded rectangle with per-corner radii
/// `[TL, TR, BR, BL]` (used for Slice/Tile images and Inset shadows with UICorner).
fn clip_mesh_rounded(m: Mesh, rect: Rect, radii: [f32; 4]) -> Mesh {
    let r = clamp_corner_radii(rect, radii);
    if r.iter().all(|&v| v < 0.5) {
        return clip_mesh(m, rect);
    }
    let m = clip_mesh(m, rect);
    if m.indices.is_empty() {
        return m;
    }
    // Precompute clockwise chord half-planes `(a, b)` for each rounded corner.
    let (l, t, ri, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let mut corner_planes: [Vec<(Pos2, Pos2)>; 4] = Default::default();
    let corner_boxes = [
        Rect::from_min_max(Pos2::new(l, t), Pos2::new(l + r[0], t + r[0])),
        Rect::from_min_max(Pos2::new(ri - r[1], t), Pos2::new(ri, t + r[1])),
        Rect::from_min_max(Pos2::new(ri - r[2], b - r[2]), Pos2::new(ri, b)),
        Rect::from_min_max(Pos2::new(l, b - r[3]), Pos2::new(l + r[3], b)),
    ];
    for q in 0..4 {
        if r[q] < 0.5 {
            continue;
        }
        let n = corner_segments(r[q]).min(12);
        let arc = quarter_arc(n);
        let pts: Vec<Pos2> = match q {
            0 => {
                let c = Pos2::new(l + r[0], t + r[0]);
                arc.iter().map(|&(co, si)| c + egui::vec2(-co, -si) * r[0]).collect()
            }
            1 => {
                let c = Pos2::new(ri - r[1], t + r[1]);
                arc.iter().map(|&(co, si)| c + egui::vec2(si, -co) * r[1]).collect()
            }
            2 => {
                let c = Pos2::new(ri - r[2], b - r[2]);
                arc.iter().map(|&(co, si)| c + egui::vec2(co, si) * r[2]).collect()
            }
            _ => {
                let c = Pos2::new(l + r[3], b - r[3]);
                arc.iter().map(|&(co, si)| c + egui::vec2(-si, co) * r[3]).collect()
            }
        };
        corner_planes[q] = pts.windows(2).map(|w| (w[0], w[1])).collect();
    }

    let mut out = Mesh::with_texture(m.texture_id);
    let mut poly: Vec<Vertex> = Vec::with_capacity(20);
    let mut next: Vec<Vertex> = Vec::with_capacity(20);
    for tri in m.indices.chunks_exact(3) {
        let (Some(va), Some(vb), Some(vc)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else { continue };
        let mut tb = Rect::from_two_pos(va.pos, vb.pos);
        tb.extend_with(vc.pos);
        let mut touches_any = false;
        for q in 0..4 {
            if !corner_planes[q].is_empty() && tb.intersects(corner_boxes[q]) {
                touches_any = true;
                break;
            }
        }
        if !touches_any {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(&[*va, *vb, *vc]);
            out.indices.extend_from_slice(&[base, base + 1, base + 2]);
            continue;
        }
        poly.clear();
        poly.extend_from_slice(&[*va, *vb, *vc]);
        for q in 0..4 {
            if corner_planes[q].is_empty() || !tb.intersects(corner_boxes[q]) {
                continue;
            }
            for &(pa, pb) in &corner_planes[q] {
                if poly.is_empty() {
                    break;
                }
                let e = pb - pa;
                let signed = |p: Pos2| e.x * (p.y - pa.y) - e.y * (p.x - pa.x);
                next.clear();
                let len = poly.len();
                for k in 0..len {
                    let a = &poly[k];
                    let b = &poly[(k + 1) % len];
                    let da = signed(a.pos);
                    let db = signed(b.pos);
                    if da >= -1e-5 {
                        next.push(*a);
                    }
                    if (da >= 0.0) != (db >= 0.0) && (da - db).abs() > 1e-7 {
                        let t = (da / (da - db)).clamp(0.0, 1.0);
                        next.push(lerp_vertex(a, b, t));
                    }
                }
                std::mem::swap(&mut poly, &mut next);
            }
        }
        if poly.len() >= 3 {
            let base = out.vertices.len() as u32;
            let n = poly.len() as u32;
            out.vertices.extend_from_slice(&poly);
            for k in 1..n - 1 {
                out.indices.extend_from_slice(&[base, base + k, base + k + 1]);
            }
        }
    }
    out
}

fn quad_mesh(
    rect: Rect,
    uv: Rect,
    tex: egui::TextureId,
    col: &dyn Fn(Pos2) -> Color32,
    steps: usize,
) -> Mesh {
    let mut m = Mesh::with_texture(tex);
    let n = steps.max(1);
    for j in 0..=n {
        for i in 0..=n {
            let (fx, fy) = (i as f32 / n as f32, j as f32 / n as f32);
            let p = Pos2::new(
                rect.left() + rect.width() * fx,
                rect.top() + rect.height() * fy,
            );
            let t = Pos2::new(uv.left() + uv.width() * fx, uv.top() + uv.height() * fy);
            m.vertices.push(Vertex {
                pos: p,
                uv: t,
                color: col(p),
            });
        }
    }
    let w = (n + 1) as u32;
    for j in 0..n as u32 {
        for i in 0..n as u32 {
            let a = j * w + i;
            m.indices
                .extend_from_slice(&[a, a + 1, a + w, a + 1, a + w + 1, a + w]);
        }
    }
    m
}

fn lerp_vertex(a: &Vertex, b: &Vertex, t: f32) -> Vertex {
    let c = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Vertex {
        pos: a.pos + (b.pos - a.pos) * t,
        uv: a.uv + (b.uv - a.uv) * t,
        color: Color32::from_rgba_premultiplied(
            c(a.color.r(), b.color.r()),
            c(a.color.g(), b.color.g()),
            c(a.color.b(), b.color.b()),
            c(a.color.a(), b.color.a()),
        ),
    }
}

/// The part of a SurfaceGui mesh (canvas space) in front of the camera:
/// each triangle cut (Sutherland–Hodgman) where `w`, a canvas point's
/// clip-space w, falls to `min_w`. A SurfaceGui's canvas lies on a plane,
/// so w is affine over it and the cut exact. A canvas reaching behind the
/// camera (one standing inside a booth of SurfaceGui walls) is drawn cut
/// at the near plane, as the GPU cuts any surface; it isn't dropped.
/// Borrowed back when every vertex is in front.
fn clip_mesh_front(m: &Mesh, w: impl Fn(Pos2) -> f32, min_w: f32) -> std::borrow::Cow<'_, Mesh> {
    use std::borrow::Cow;
    let ws: Vec<f32> = m.vertices.iter().map(|v| w(v.pos)).collect();
    if ws.iter().all(|w| *w >= min_w) {
        return Cow::Borrowed(m);
    }
    let mut out = Mesh::with_texture(m.texture_id);
    for tri in m.indices.chunks_exact(3) {
        let corner = |i: u32| m.vertices.get(i as usize).zip(ws.get(i as usize));
        let (Some(a), Some(b), Some(c)) = (corner(tri[0]), corner(tri[1]), corner(tri[2])) else { continue };
        // (one plane adds at most one vertex to a triangle)
        let mut poly = [Vertex::default(); 4];
        let mut len = 0;
        let tri = [a, b, c];
        for k in 0..3 {
            let ((va, &wa), (vb, &wb)) = (tri[k], tri[(k + 1) % 3]);
            if wa >= min_w {
                poly[len] = *va;
                len += 1;
            }
            if (wa >= min_w) != (wb >= min_w) {
                poly[len] = lerp_vertex(va, vb, (min_w - wa) / (wb - wa));
                len += 1;
            }
        }
        if len >= 3 {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(&poly[..len]);
            for k in 1..len as u32 - 1 {
                out.indices.extend_from_slice(&[base, base + k, base + k + 1]);
            }
        }
    }
    Cow::Owned(out)
}

/// Clips a mesh's triangles to a rect (Sutherland–Hodgman).
fn clip_mesh(m: Mesh, clip: Rect) -> Mesh {
    if m.vertices.iter().all(|v| clip.contains(v.pos)) {
        return m;
    }
    let mut out = Mesh::with_texture(m.texture_id);
    for tri in m.indices.chunks_exact(3) {
        let (Some(a), Some(b), Some(c)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else { continue };
        // Each of the four planes adds at most one vertex to a convex polygon.
        let mut poly = [Vertex::default(); 7];
        poly[..3].copy_from_slice(&[*a, *b, *c]);
        let mut len = 3;
        for (axis, val, ge) in [
            (0, clip.left(), true),
            (0, clip.right(), false),
            (1, clip.top(), true),
            (1, clip.bottom(), false),
        ] {
            if len == 0 {
                break;
            }
            let get = |v: &Vertex| if axis == 0 { v.pos.x } else { v.pos.y };
            let ins = |v: &Vertex| if ge { get(v) >= val } else { get(v) <= val };
            let mut next = [Vertex::default(); 7];
            let mut count = 0;
            for k in 0..len {
                let a = &poly[k];
                let b = &poly[(k + 1) % len];
                if ins(a) {
                    next[count] = *a;
                    count += 1;
                }
                if ins(a) != ins(b) {
                    next[count] = lerp_vertex(a, b, (val - get(a)) / (get(b) - get(a)));
                    count += 1;
                }
            }
            poly = next;
            len = count;
        }
        if len >= 3 {
            let base = out.vertices.len() as u32;
            let n = len as u32;
            out.vertices.extend_from_slice(&poly[..len]);
            for k in 1..n - 1 {
                out.indices
                    .extend_from_slice(&[base, base + k, base + k + 1]);
            }
        }
    }
    out
}

/// Clips a mesh's triangles against arbitrary canvas-space half-planes `[nx, ny, d]`
/// (`nx * x + ny * y + d >= 0` is inside), used for rotated `ClipsDescendants` / `CanvasGroup`s.
fn clip_mesh_planes(m: Mesh, planes: &[[f32; 3]]) -> Mesh {
    if planes.is_empty()
        || m.vertices
            .iter()
            .all(|v| planes.iter().all(|p| p[0] * v.pos.x + p[1] * v.pos.y + p[2] >= -1e-4))
    {
        return m;
    }
    let mut out = Mesh::with_texture(m.texture_id);
    let mut poly: Vec<Vertex> = Vec::with_capacity(8);
    let mut next: Vec<Vertex> = Vec::with_capacity(8);
    for tri in m.indices.chunks_exact(3) {
        let (Some(a), Some(b), Some(c)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else {
            continue;
        };
        poly.clear();
        poly.extend_from_slice(&[*a, *b, *c]);
        for &[nx, ny, d] in planes {
            if poly.is_empty() {
                break;
            }
            next.clear();
            let dist = |v: &Vertex| nx * v.pos.x + ny * v.pos.y + d;
            let len = poly.len();
            for k in 0..len {
                let va = &poly[k];
                let vb = &poly[(k + 1) % len];
                let da = dist(va);
                let db = dist(vb);
                let ia = da >= 0.0;
                let ib = db >= 0.0;
                if ia {
                    next.push(*va);
                }
                if ia != ib {
                    let denom = da - db;
                    let t = if denom.abs() > 1e-12 { (da / denom).clamp(0.0, 1.0) } else { 0.5 };
                    next.push(lerp_vertex(va, vb, t));
                }
            }
            std::mem::swap(&mut poly, &mut next);
        }
        if poly.len() >= 3 {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(&poly);
            for k in 1..poly.len() as u32 - 1 {
                out.indices.extend_from_slice(&[base, base + k, base + k + 1]);
            }
        }
    }
    out
}

/// Splits a SurfaceGui mesh (canvas space) where perspective would bend
/// its colours or texture: `screen` gives a canvas point's screen position
/// and clip-space w. Projection keeps straight edges straight, so a triangle
/// with one colour and one uv is exact as it is; any other is split until
/// screen-space interpolation is within `err` pixels of perspective-correct
/// (about edge × (w_max / w_min − 1) / 4), at most 5 times. Pieces that
/// fall wholly past one edge of `view` (screen) are dropped. A mesh whose
/// whole screen extent passes that test (no triangle in it can fail it)
/// comes back as it is.
///
/// The mesh is borrowed back when it needs no splitting; `projected` then
/// holds each vertex's screen position (as `screen` gives it), else it is
/// left empty.
fn subdivide<'a>(
    m: &'a Mesh,
    err: f32,
    view: Rect,
    screen: &dyn Fn(Pos2) -> Option<(Pos2, f32)>,
    projected: &mut Vec<Pos2>,
) -> std::borrow::Cow<'a, Mesh> {
    use std::borrow::Cow;
    projected.clear();
    {
        let (mut b, mut wlo, mut whi) = (Rect::NOTHING, f32::INFINITY, 0.0f32);
        let mut known = true;
        for v in &m.vertices {
            match screen(v.pos) {
                Some((p, w)) => {
                    projected.push(p);
                    b.extend_with(p);
                    wlo = wlo.min(w);
                    whi = whi.max(w);
                }
                None => {
                    known = false;
                    break;
                }
            }
        }
        // (Behind the camera in part: the caller drops the mesh anyway.)
        if !known {
            projected.clear();
            return Cow::Borrowed(m);
        }
        let screen = |p: Pos2| screen(p).map(|(p, w)| (p, w, ()));
        match subdivide_known(m, err, view, screen, b, wlo, whi, &mut Vec::new()) {
            None => Cow::Borrowed(m),
            Some(out) => {
                projected.clear();
                Cow::Owned(out)
            }
        }
    }
}

/// `subdivide` once every vertex is known to be in front of the camera,
/// with the screen bounds `b` of their projections and their least and
/// greatest clip-space w: None when the mesh needs no splitting. `screen`
/// may give something more with each projection (a world point): the
/// split mesh's vertices then get theirs in `seen`, in order (None: one
/// behind the camera).
#[allow(clippy::too_many_arguments)]
fn subdivide_known<X: Copy>(
    m: &Mesh,
    err: f32,
    view: Rect,
    screen: impl Fn(Pos2) -> Option<(Pos2, f32, X)>,
    b: Rect,
    wlo: f32,
    whi: f32,
    seen: &mut Vec<Option<(Pos2, X)>>,
) -> Option<Mesh> {
    seen.clear();
    if m.vertices.is_empty() || b.size().length() * (whi / wlo - 1.0) * 0.25 <= err {
        return None;
    }
    let flat = |a: &Vertex, b: &Vertex, c: &Vertex| {
        a.uv == b.uv && a.uv == c.uv && a.color == b.color && a.color == c.color
    };
    let tri_flat = |t: &[u32]| match (
        m.vertices.get(t[0] as usize),
        m.vertices.get(t[1] as usize),
        m.vertices.get(t[2] as usize),
    ) {
        (Some(a), Some(b), Some(c)) => flat(a, b, c),
        _ => true,
    };
    if m.indices.chunks_exact(3).all(tri_flat) {
        return None;
    }
    let mut out = Mesh::with_texture(m.texture_id);
    let mut stack: Vec<([Vertex; 3], u8)> = Vec::new();
    for tri in m.indices.chunks_exact(3) {
        let (Some(a), Some(b), Some(c)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else {
            continue;
        };
        stack.push(([*a, *b, *c], 0));
    }
    while let Some(([a, b, c], depth)) = stack.pop() {
        let on_screen = (screen(a.pos), screen(b.pos), screen(c.pos));
        if let (Some((pa, _, _)), Some((pb, _, _)), Some((pc, _, _))) = on_screen {
            let past = |f: &dyn Fn(Pos2) -> bool| f(pa) && f(pb) && f(pc);
            if past(&|p| p.x < view.min.x)
                || past(&|p| p.x > view.max.x)
                || past(&|p| p.y < view.min.y)
                || past(&|p| p.y > view.max.y)
            {
                continue;
            }
        }
        let done = depth >= 5
            || flat(&a, &b, &c)
            || match on_screen {
                (Some((pa, wa, _)), Some((pb, wb, _)), Some((pc, wc, _))) => {
                    let long = (pa - pb).length().max((pb - pc).length()).max((pc - pa).length());
                    let ratio = wa.max(wb).max(wc) / wa.min(wb).min(wc);
                    long * (ratio - 1.0) * 0.25 <= err
                }
                // Behind the camera: the caller drops the mesh anyway.
                _ => true,
            };
        if done {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(&[a, b, c]);
            out.indices.extend_from_slice(&[base, base + 1, base + 2]);
            let (sa, sb, sc) = on_screen;
            seen.extend([sa, sb, sc].map(|s| s.map(|(p, _, x)| (p, x))));
            continue;
        }
        let (ab, bc, ca) = (
            lerp_vertex(&a, &b, 0.5),
            lerp_vertex(&b, &c, 0.5),
            lerp_vertex(&c, &a, 0.5),
        );
        for t in [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]] {
            stack.push((t, depth + 1));
        }
    }
    Some(out)
}

fn point_in_quad(q: &[Pos2; 4], p: Pos2) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let c = (b - a).x * (p - a).y - (b - a).y * (p - a).x;
        if c.abs() < 1e-6 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    // A point in line with every edge only happens for a quad with no area
    // (a zero-size GuiObject, such as legacy chat's MessageMode button),
    // which takes no input in Roblox.
    sign != 0.0
}

fn point_in_hit(h: &Hit, p: Pos2) -> bool {
    if !point_in_quad(&h.quad, p) || !h.clip.is_none_or(|c| point_in_quad(&c, p)) {
        return false;
    }
    if h.corner.iter().any(|&r| r > 0.5) {
        if let Some(inv) = h.inv_aff {
            let lp = inv.apply(p);
            if rounded_rect_sdf(h.local_rect, h.corner, lp) > 0.0 {
                return false;
            }
        }
    }
    true
}

/// Slices a canvas-space mesh along `slices - 1` equally spaced vertical lines
/// across `[0, canvas_w]` so a curved SurfaceGui bends flat-colored quads cleanly
/// along its cylindrical arc without T-junctions.
fn slice_mesh_horizontal(m: &Mesh, canvas_w: f32, slices: usize) -> Mesh {
    if m.indices.is_empty() || slices <= 1 || canvas_w <= 1.0 {
        return m.clone();
    }
    let step = canvas_w / slices as f32;
    let mut out = Mesh::with_texture(m.texture_id);
    let mut tris: Vec<[Vertex; 3]> = Vec::new();
    let mut next: Vec<[Vertex; 3]> = Vec::new();
    for tri in m.indices.chunks_exact(3) {
        let (Some(&a), Some(&b), Some(&c)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else {
            continue;
        };
        let min_x = a.pos.x.min(b.pos.x).min(c.pos.x);
        let max_x = a.pos.x.max(b.pos.x).max(c.pos.x);
        let k0 = ((min_x / step).floor() as i32 + 1).max(1);
        let k1 = ((max_x / step).ceil() as i32 - 1).min(slices as i32 - 1);
        if k0 > k1 {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(&[a, b, c]);
            out.indices.extend_from_slice(&[base, base + 1, base + 2]);
            continue;
        }
        tris.clear();
        tris.push([a, b, c]);
        for k in k0..=k1 {
            let x_cut = k as f32 * step;
            next.clear();
            for &[v0, v1, v2] in &tris {
                let d0 = v0.pos.x - x_cut;
                let d1 = v1.pos.x - x_cut;
                let d2 = v2.pos.x - x_cut;
                let s0 = d0 >= 0.0;
                let s1 = d1 >= 0.0;
                let s2 = d2 >= 0.0;
                if (s0 && s1 && s2) || (!s0 && !s1 && !s2) {
                    next.push([v0, v1, v2]);
                    continue;
                }
                // Rotate vertices so `lone` is the unique side and `p1, p2` are the other side.
                let (lone, p1, p2, dl, d_p1, d_p2) = if s0 != s1 && s0 != s2 {
                    (v0, v1, v2, d0, d1, d2)
                } else if s1 != s0 && s1 != s2 {
                    (v1, v2, v0, d1, d2, d0)
                } else {
                    (v2, v0, v1, d2, d0, d1)
                };
                let t1 = (dl / (dl - d_p1)).clamp(0.0, 1.0);
                let t2 = (dl / (dl - d_p2)).clamp(0.0, 1.0);
                let i1 = lerp_vertex(&lone, &p1, t1);
                let i2 = lerp_vertex(&lone, &p2, t2);
                next.push([lone, i1, i2]);
                next.push([i1, p1, p2]);
                next.push([i1, p2, i2]);
            }
            std::mem::swap(&mut tris, &mut next);
        }
        for t in &tris {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(t);
            out.indices.extend_from_slice(&[base, base + 1, base + 2]);
        }
    }
    out
}

// ------------------------------------------------------------------ fonts

/// Enum.Font → (family file, weight, italic), as Font.fromEnum maps them
/// (Gotham is Montserrat in current Studio's content folder).
fn legacy_font(name: &str) -> (String, u32, bool) {
    let f = |fam: &str, w: u32, i: bool| (format!("rbxasset://fonts/families/{fam}.json"), w, i);
    match name {
        "Legacy" => f("LegacyArial", 400, false),
        "Arial" => f("Arimo", 400, false),
        "ArialBold" | "ArimoBold" => f("Arimo", 700, false),
        "SourceSans" => f("SourceSansPro", 400, false),
        "SourceSansBold" => f("SourceSansPro", 700, false),
        "SourceSansSemibold" => f("SourceSansPro", 600, false),
        "SourceSansLight" => f("SourceSansPro", 300, false),
        "SourceSansItalic" => f("SourceSansPro", 400, true),
        "Bodoni" => f("AccanthisADFStd", 400, false),
        "Garamond" => f("Guru", 400, false),
        "Cartoon" => f("ComicNeueAngular", 400, false),
        "Code" => f("Inconsolata", 400, false),
        "Highway" => f("HighwayGothic", 400, false),
        "SciFi" => f("Zekton", 400, false),
        "Arcade" => f("PressStart2P", 400, false),
        "Fantasy" => f("Balthazar", 400, false),
        "Antique" => f("RomanAntique", 400, false),
        "Gotham" => f("Montserrat", 400, false),
        "GothamMedium" | "GothamSemibold" => f("Montserrat", 500, false),
        "GothamBold" => f("Montserrat", 700, false),
        "GothamBlack" => f("Montserrat", 900, false),
        "BuilderSans" => f("BuilderSans", 400, false),
        "BuilderSansMedium" => f("BuilderSans", 500, false),
        "BuilderSansBold" => f("BuilderSans", 700, false),
        "BuilderSansExtraBold" => f("BuilderSans", 800, false),
        other => f(other, 400, false),
    }
}

fn weight_of(w: rbx_dom_weak::types::FontWeight) -> u32 {
    use rbx_dom_weak::types::FontWeight as W;
    match w {
        W::Thin => 100,
        W::ExtraLight => 200,
        W::Light => 300,
        W::Regular => 400,
        W::Medium => 500,
        W::SemiBold => 600,
        W::Bold => 700,
        W::ExtraBold => 800,
        W::Heavy => 900,
        _ => 400,
    }
}

/// How much bigger than its TextSize Studio draws the Legacy font (Arimo
/// from fonts/families/LegacyArial.json): a default TextLabel (Font Legacy,
/// TextSize 8) draws "row 1" 26 x 8 ink pixels in Studio's own capture
/// checks/plugins/widgets/captures/studio-wleft.png, Arimo at TextSize 12.
pub(crate) fn legacy_text_scale(font: &(String, u32, bool)) -> f32 {
    if font.0.ends_with("/LegacyArial.json") {
        rustudio_core::mech::GUI_LEGACY_TEXT_SCALE
    } else {
        1.0
    }
}

/// A text object's font: family file, weight, italic. FontFace wins when set;
/// a script that set the legacy Font enum gets that one.
fn font_of(d: &Document, r: Ref) -> (String, u32, bool) {
    let inst = d.dom.get_by_ref(r);
    let has = |n: &str| inst.is_some_and(|i| i.properties.contains_key(&rbx_dom_weak::ustr(n)));
    let face = || match eff_prop(d, r, "FontFace") {
        Some(Variant::Font(f)) => Some((
            // Studio writes Gotham (Font.Gotham*) as GothamSSm.json and
            // Arial as Arial.json, families its content doesn't have; it
            // draws Montserrat and Arimo for them, as the legacy fonts here
            // (`legacy_font`).
            crate::font_enum::drawn_family(&f.family),
            weight_of(f.weight),
            matches!(f.style, rbx_dom_weak::types::FontStyle::Italic),
        )),
        _ => None,
    };
    let legacy = || {
        let v = enum_u32(d.prop(r, "Font"))?;
        let name = doc::db()
            .enums
            .get("Font")?
            .items
            .iter()
            .find(|(_, val)| **val == v)
            .map(|(n, _)| n.to_string())?;
        Some(legacy_font(&name))
    };
    if styled_override(d, r, "FontFace").is_some() {
        if let Some(f) = face() {
            return f;
        }
    }
    if has("FontFace") {
        if let Some(f) = face() {
            return f;
        }
    }
    if has("Font") {
        if let Some(f) = legacy() {
            return f;
        }
    }
    face()
        .or_else(legacy)
        .unwrap_or_else(|| legacy_font("SourceSans"))
}

/// The face file for a family/weight/style: the nearest weight (same style
/// first) whose file is here or is a cloud asset still to download (Laser
/// Tag's Builder Mono, rbxassetid://16658246179, has only cloud faces: they
/// were never fetched, so its timer drew in the default font). `failed`
/// faces (download refused) are skipped for the nearest one here.
fn face_file(
    store: &mut AssetStore,
    family: &str,
    weight: u32,
    italic: bool,
    failed: &HashSet<String>,
) -> Option<String> {
    static FAMILIES: std::sync::Mutex<Option<HashMap<String, Vec<(u32, bool, String)>>>> =
        std::sync::Mutex::new(None);
    let mut g = FAMILIES.lock().ok()?;
    let map = g.get_or_insert_with(HashMap::new);
    if !map.contains_key(family) {
        let faces = match store.content(family, None) {
            Fetch::Ready(b) => serde_json::from_slice::<serde_json::Value>(&b)
                .ok()
                .and_then(|j| {
                    Some(
                        j.get("faces")?
                            .as_array()?
                            .iter()
                            .filter_map(|f| {
                                Some((
                                    f.get("weight")?.as_u64()? as u32,
                                    f.get("style")?.as_str()? == "italic",
                                    f.get("assetId")?.as_str()?.to_string(),
                                ))
                            })
                            .collect::<Vec<_>>(),
                    )
                }),
            _ => None,
        }
        .unwrap_or_default();
        map.insert(family.to_string(), faces);
    }
    let available = |id: &str| -> bool {
        if failed.contains(id) {
            false
        } else if id.starts_with("rbxasset://") {
            rustudio_core::studio_vfs::read_uri(id).is_some()
                || rustudio_core::assets::resolve(id, None).is_some_and(|p| p.is_file())
        } else {
            // here, or fetched by `family` (Pending until it arrives)
            rustudio_core::assets::asset_ref(id).is_some()
        }
    };
    let mut best: Option<(u32, &String)> = None;
    for (w, it, id) in map.get(family)? {
        if !available(id) {
            continue;
        }
        let cost = w.abs_diff(weight) + if *it != italic { 1000 } else { 0 };
        if best.is_none_or(|(c, _)| cost < c) {
            best = Some((cost, id));
        }
    }
    best.map(|(_, id)| id.clone())
}

/// Fonts for glyphs a game font lacks, matching Roblox Studio's fallback order:
/// Builder Sans & Source Sans Pro (for display fonts lacking Latin/symbols),
/// RobloxEmoji (Robux/Verified/Premium PUA), TwemojiMozilla (colour emoji,
/// before Arimo/CJK so emoji render in colour), Arimo (Hebrew/Cyrillic/Greek),
/// Studio's Noto UI script faces (Arabic, Bengali, Devanagari, Georgian,
/// Khmer, Myanmar, Sinhala, Thai), Studio's PlatformContent NotoSansCJK
/// (Chinese/Japanese/Korean) or OS CJK fallback, then system symbol fonts.
pub(crate) fn fallback_fonts() -> &'static [&'static [u8]] {
    static CACHE: std::sync::Mutex<Option<(u64, bool, &'static [&'static [u8]])>> = std::sync::Mutex::new(None);
    let vfs_gen = rustudio_core::studio_vfs::generation();
    let studio_ready = rustudio_core::default_scripts::studio_dir().is_some();
    if let Ok(guard) = CACHE.lock() {
        if let Some((g, sr, fonts)) = *guard {
            if g == vfs_gen && sr == studio_ready {
                return fonts;
            }
        }
    }

    let mut out: Vec<&'static [u8]> = Vec::new();
    let mut has_cjk = false;

    // 1. Virtual filesystem (Web / bundled Studio content): read content/fonts and
    //    PlatformContent/pc/fonts directly from studio_vfs.
    if rustudio_core::studio_vfs::is_loaded() {
        let base_names = [
            "content/fonts/BuilderSans-Regular.otf",
            "content/fonts/SourceSansPro-Regular.ttf",
            "content/fonts/RobloxEmoji.ttf",
            "content/fonts/TwemojiMozilla.ttf",
            "content/fonts/Arimo-Regular.ttf",
        ];
        for rel in base_names {
            if let Some(bytes) = rustudio_core::studio_vfs::read_studio(rel) {
                out.push(Box::leak(bytes.as_slice().to_vec().into_boxed_slice()));
            }
        }
        let mut scripts: Vec<String> = rustudio_core::studio_vfs::list_dir("content/fonts")
            .into_iter()
            .filter_map(|(name, is_dir)| {
                (!is_dir && (name.starts_with("NotoSans") || name.starts_with("NotoNaskh")))
                    .then_some(name)
            })
            .collect();
        scripts.sort();
        for name in scripts {
            if let Some(bytes) = rustudio_core::studio_vfs::read_studio(&format!("content/fonts/{name}")) {
                out.push(Box::leak(bytes.as_slice().to_vec().into_boxed_slice()));
            }
        }
        let mut cjk_vfs: Vec<String> = rustudio_core::studio_vfs::list_dir("PlatformContent/pc/fonts")
            .into_iter()
            .filter_map(|(name, is_dir)| (!is_dir && name.starts_with("NotoSansCJK")).then_some(name))
            .collect();
        cjk_vfs.sort();
        for name in cjk_vfs {
            if let Some(bytes) = rustudio_core::studio_vfs::read_studio(&format!("PlatformContent/pc/fonts/{name}")) {
                out.push(Box::leak(bytes.as_slice().to_vec().into_boxed_slice()));
                has_cjk = true;
            }
        }
    } else {
        let content = rustudio_core::assets::content_dir().join("fonts");
        let mut files: Vec<std::path::PathBuf> = [
            "BuilderSans-Regular.otf",
            "SourceSansPro-Regular.ttf",
            "RobloxEmoji.ttf",
            "TwemojiMozilla.ttf",
            "Arimo-Regular.ttf",
        ]
        .iter()
        .map(|f| content.join(f))
        .collect();
        let mut scripts: Vec<std::path::PathBuf> = std::fs::read_dir(&content)
            .map(|d| {
                d.flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("NotoSans") || n.starts_with("NotoNaskh"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        scripts.sort();
        files.extend(scripts);

        let studio_root = rustudio_core::default_scripts::studio_dir().or_else(|| {
            let c = rustudio_core::assets::content_dir();
            std::fs::canonicalize(&c)
                .unwrap_or(c)
                .parent()
                .map(|p| p.to_path_buf())
        });
        if let Some(studio) = studio_root {
            let pc_fonts = studio.join("PlatformContent/pc/fonts");
            let mut cjk_files: Vec<std::path::PathBuf> = std::fs::read_dir(&pc_fonts)
                .map(|d| {
                    d.flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.file_name()
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|n| n.starts_with("NotoSansCJK"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            cjk_files.sort();
            if cjk_files.is_empty() {
                let cjk = pc_fonts.join("NotoSansCJKjp-Regular.otf");
                if cjk.is_file() {
                    cjk_files.push(cjk);
                }
            }
            if !cjk_files.is_empty() {
                has_cjk = true;
                files.extend(cjk_files);
            }
        }

        // If Studio's PlatformContent CJK font isn't present, fall back to a
        // verified system CJK font so Chinese/Japanese/Korean text never renders as tofu.
        if !has_cjk {
            if let Some(cjk_sys) = rustudio_core::platform::cjk_fallback_font_file() {
                files.push(cjk_sys);
                has_cjk = true;
            }
        }

        #[cfg(any(target_os = "ios", target_os = "android"))]
        let mut sys_budget: u64 = 8 * 1024 * 1024;
        for p in rustudio_core::platform::fallback_font_files().iter().map(std::path::PathBuf::from) {
            #[cfg(any(target_os = "ios", target_os = "android"))]
            {
                let is_ttc = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("ttc") || e.eq_ignore_ascii_case("otc"));
                if is_ttc {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&p) else {
                    continue;
                };
                let len = meta.len();
                if len == 0 || len > 6 * 1024 * 1024 || len > sys_budget {
                    continue;
                }
                sys_budget -= len;
            }
            files.push(p);
        }
        let _ = has_cjk;
        for p in &files {
            if let Ok(b) = std::fs::read(p) {
                if !b.is_empty() {
                    out.push(Box::leak(b.into_boxed_slice()));
                }
            }
        }
    }

    let leaked: &'static [&'static [u8]] = Box::leak(out.into_boxed_slice());
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((vfs_gen, studio_ready, leaked));
    }
    leaked
}

/// Shared `FontData` for a fallback font with Roblox Studio's per-face
/// line-height normalization enabled.
pub(crate) fn fallback_font_data(bytes: &'static [u8]) -> egui::FontData {
    let mut tweak = egui::epaint::text::FontTweak::default();
    tweak.normalize_line_height = true;
    egui::FontData::from_static(bytes).tweak(tweak)
}

impl Gui {
    /// Faces that weren't there, looked for again once a second: true when
    /// one has turned up (what was drawn without it must be walked again).
    /// A GUI with text in a missing face (the test place's 200 NPC name tags)
    /// was walked every frame so that `family` would ask again.
    pub(crate) fn retry_missing_faces(&mut self, store: &mut AssetStore) -> bool {
        let due: Vec<(String, u32, bool)> = self
            .faces
            .iter()
            .filter(|(k, (p, at))| p.is_none() && at.elapsed().as_secs_f32() >= 1.0 && store.allows(&k.0))
            .map(|(k, _)| k.clone())
            .collect();
        let mut found = false;
        for key in due {
            let p = face_file(store, &key.0, key.1, key.2, &self.fonts_failed);
            found |= p.is_some();
            self.faces.insert(key, (p, rustudio_core::time::Instant::now()));
        }
        found
    }

    /// Adds every face the document's text objects name, once per
    /// document, so egui rebuilds its glyph atlas once for them instead of
    /// once per face as GUIs first show text in it (each rebuild re-walks
    /// every kept GUI: a game added faces 3–4 times during a round).
    pub(crate) fn preload_faces(&mut self, ctx: &egui::Context, store: &mut AssetStore, d: &Document) {
        if self.faces_preloaded == Some(d.id) {
            return;
        }
        self.faces_preloaded = Some(d.id);
        let _p = rustudio_core::bench::scope("gui_preload_faces");
        let mut seen = HashSet::new();
        for &top in d.dom.root().children() {
            let Some(svc) = d.dom.get_by_ref(top) else { continue };
            if !matches!(
                svc.class.as_str(),
                "Workspace"
                    | "StarterGui"
                    | "CoreGui"
                    | "Players"
                    | "ReplicatedFirst"
                    | "ReplicatedStorage"
                    | "PluginGuiService"
            ) {
                continue;
            }
            for inst in d.dom.descendants_of(top) {
                if matches!(inst.class.as_str(), "TextLabel" | "TextButton" | "TextBox") {
                    let font = font_of(d, inst.referent());
                    if seen.insert(font.clone()) {
                        self.family(ctx, store, &font);
                    }
                }
            }
        }
        self.no_cache = None;
    }

    /// The egui family for a font (Studio's file for the nearest available
    /// face); egui's default font until the file has been added (next frame).
    fn family(
        &mut self,
        ctx: &egui::Context,
        store: &mut AssetStore,
        font: &(String, u32, bool),
    ) -> FontFamily {
        // face_file stats every face's file: once per face, not per text
        // object per frame (60 µs each, most of Place B's GUI walk). A face
        // not here yet is looked for again a second later.
        if !store.allows(&font.0) {
            return FontFamily::Proportional;
        }
        let key = font.clone();
        let path = match self.faces.get(&key) {
            Some((p, at)) if p.is_some() || at.elapsed().as_secs_f32() < 1.0 => p.clone(),
            _ => {
                let p = face_file(store, &font.0, font.1, font.2, &self.fonts_failed);
                self.faces.insert(key, (p.clone(), rustudio_core::time::Instant::now()));
                p
            }
        };
        let Some(path) = path else {
            // (looked for again in a second, by `retry_missing_faces`: GUIs
            // drawn without it are kept until it turns up)
            return FontFamily::Proportional;
        };
        if !store.allows(&path) {
            return FontFamily::Proportional;
        }
        let reset_gen = FONT_RESET_GEN.load(std::sync::atomic::Ordering::Acquire);
        if self.fonts_reset_gen != reset_gen {
            self.fonts.clear();
            self.fonts_reset_gen = reset_gen;
        }
        if let Some(name) = self.fonts.get(&path) {
            let fam = FontFamily::Name(name.clone().into());
            let ready = ctx.fonts(|f| f.definitions().families.contains_key(&fam));
            if !ready { self.no_cache = Some("font not ready"); }
            return if ready { fam } else { FontFamily::Proportional };
        }
        if self.fonts_failed.contains(&path) {
            return FontFamily::Proportional;
        }
        let bytes = match store.content(&path, None) {
            Fetch::Ready(b) => b,
            Fetch::Pending => {
                self.no_cache = Some("font loading");
                return FontFamily::Proportional;
            }
            Fetch::Unavailable(_) => {
                // (the next lookup takes the nearest face that is here)
                self.faces.retain(|_, (p, _)| p.as_deref() != Some(path.as_str()));
                self.fonts_failed.insert(path);
                return FontFamily::Proportional;
            }
        };
        let name = format!("rbx:{path}");
        register_font_ligatures(&name, &bytes);
        let family = FontFamily::Name(name.clone().into());
        ctx.add_font(egui::epaint::text::FontInsert::new(
            &name,
            egui::FontData::from_owned(bytes.to_vec()),
            vec![egui::epaint::text::InsertFontFamily {
                family: family.clone(),
                priority: egui::epaint::text::FontPriority::Highest,
            }],
        ));
        // Glyphs the face lacks ("▶" in Sarpanch, emoji, CJK, Arabic, ...)
        // come from the shared fallback fonts after it, as Roblox's text falls
        // back. Sharing the fallback FontFace keys across families avoids
        // re-parsing large fonts (e.g. 16 MB NotoSansCJKjp, 1.3 MB Twemoji) per family.
        for (i, bytes) in fallback_fonts().iter().enumerate() {
            ctx.add_font(egui::epaint::text::FontInsert::new(
                &format!("rbx:fallback{i}"),
                fallback_font_data(bytes),
                vec![egui::epaint::text::InsertFontFamily {
                    family: family.clone(),
                    priority: egui::epaint::text::FontPriority::Lowest,
                }],
            ));
        }
        self.fonts.insert(path, name);
        text_fonts_changed();
        // (the face is used from the next frame)
        self.no_cache = Some("font added");
        FontFamily::Proportional
    }

    /// An egui font for a legacy Font enum name at a Roblox TextSize (the
    /// em mapping of gui_walk.rs `em_per_size`), for text the engine draws
    /// itself (the Backpack hotbar).
    fn core_font(
        &mut self,
        ctx: &egui::Context,
        store: &mut AssetStore,
        legacy: &str,
        text_size: f32,
    ) -> egui::FontId {
        let family = self.family(ctx, store, &legacy_font(legacy));
        let key = format!("{family:?}");
        let k = match self.em_ratio.get(&key) {
            Some(k) => *k,
            None => {
                let line = ctx.fonts_mut(|f| f.row_height(&egui::FontId::new(100.0, family.clone()))) / 100.0;
                let k = rustudio_core::mech::GUI_FONT_EM_PER_TEXT_SIZE / line.max(0.5);
                if matches!(family, FontFamily::Name(_)) {
                    self.em_ratio.insert(key, k);
                }
                k
            }
        };
        egui::FontId::new(text_size * k, family)
    }

    /// The Backpack hotbar as Roblox's CoreScript draws it (Studio 0.744
    /// ExtraContent/scripts/CoreScripts/Modules/BackpackScript.lua): ICON_SIZE
    /// 60 slots ICON_BUFFER 5 apart, centred in a 70 px bar on the bottom
    /// edge; slot BACKGROUND_COLOR 31,31,31 at slotFadeLocked 0.5; the
    /// Layout rectangles for `count` native hotbar slots inside `view`.
    /// Pure geometry shared by `draw_hotbar` and pre-touch hit-testing.
    pub fn hotbar_rects(view: Rect, count: usize) -> Vec<Rect> {
        if count == 0 {
            return Vec::new();
        }
        const ICON: f32 = 60.0;
        const BUFFER: f32 = 5.0;
        let n = count as f32;
        let bar_w = BUFFER + n * (ICON + BUFFER);
        let bar = Rect::from_min_size(
            Pos2::new(view.center().x - bar_w / 2.0, view.max.y - (ICON + 2.0 * BUFFER)),
            egui::vec2(bar_w, ICON + 2.0 * BUFFER),
        );
        let mut rects = Vec::with_capacity(count);
        for i in 0..count {
            // slot:Readjust: centered - ICON/2 + (ICON+BUFFER) * (index - (total/2 + 0.5))
            let factor = (i + 1) as f32 - (n / 2.0 + 0.5);
            let x = bar.min.x + bar_w / 2.0 - ICON / 2.0 + (ICON + BUFFER) * factor;
            rects.push(Rect::from_min_size(
                Pos2::new(x, bar.min.y + BUFFER),
                egui::vec2(ICON, ICON),
            ));
        }
        rects
    }

    /// TextureId image at 80 % (10 % in); the tool's name (SourceSans 14,
    /// wrapped) only when TextureId is empty; the slot number (SourceSans 14
    /// in a 15 % box at the top left); the equipped slot's four edge frames,
    /// SLOT_EQUIP_THICKNESS 0.1 of the slot, SLOT_EQUIP_COLOR 90,142,233, over
    /// the number. Slots are (name, TextureId, equipped); returns their rects.
    pub fn draw_hotbar(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        store: &mut AssetStore,
        doc_dir: Option<&std::path::Path>,
        view: Rect,
        slots: &[(String, String, bool)],
    ) -> Vec<Rect> {
        const ICON: f32 = 60.0;
        let rects = Self::hotbar_rects(view, slots.len());
        for (i, ((name, texture, equipped), &r)) in slots.iter().zip(&rects).enumerate() {
            painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(31, 31, 31, 128));
            let icon = (!texture.is_empty())
                .then(|| self.texture(ctx, store, doc_dir, texture))
                .flatten();
            if let Some((tex, [tw, th])) = icon {
                let minify = (tw as f32 / (ICON * 0.8)).min(th as f32 / (ICON * 0.8)) * ctx.pixels_per_point().recip();
                painter.image(
                    self.mip(texture, tex, minify),
                    Rect::from_min_size(r.min + egui::vec2(ICON * 0.1, ICON * 0.1), egui::vec2(ICON * 0.8, ICON * 0.8)),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                // Fall back to the tool name whenever TextureId is empty, still loading,
                // or failed to decode so hotbar slots never render completely blank.
                let font = self.core_font(ctx, store, "SourceSans", 14.0);
                let inner = r.shrink(1.0);
                let galley = ctx.fonts_mut(|f| f.layout(name.clone(), font, Color32::WHITE, inner.width()));
                let at = inner.center() - galley.size() / 2.0;
                painter.galley(at, galley, Color32::WHITE);
            }
            if i < 9 {
                let font = self.core_font(ctx, store, "SourceSans", 14.0);
                let b = Rect::from_min_size(r.min, egui::vec2(ICON * 0.15, ICON * 0.15));
                painter.text(b.center(), egui::Align2::CENTER_CENTER, format!("{}", i + 1), font, Color32::WHITE);
            }
            if *equipped {
                let t = ICON * 0.1;
                let c = Color32::from_rgb(90, 142, 233);
                for e in [
                    Rect::from_min_size(r.min, egui::vec2(t, ICON)),
                    Rect::from_min_size(r.min + egui::vec2(t, 0.0), egui::vec2(ICON - 2.0 * t, t)),
                    Rect::from_min_size(r.min + egui::vec2(ICON - t, 0.0), egui::vec2(t, ICON)),
                    Rect::from_min_size(r.min + egui::vec2(t, ICON - t), egui::vec2(ICON - 2.0 * t, t)),
                ] {
                    painter.rect_filled(e, 0.0, c);
                }
            }
        }
        rects
    }

    /// A game's mouse cursor image (UserInputService.MouseIcon / Mouse.Icon)
    /// drawn centred on the pointer at its own pixel size, as Roblox does.
    /// False while the image isn't loaded (the system cursor stays then).
    pub fn draw_cursor(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        store: &mut AssetStore,
        doc_dir: Option<&std::path::Path>,
        id: &str,
        at: Pos2,
    ) -> bool {
        let Some((tex, size)) = self.texture(ctx, store, doc_dir, id) else {
            return false;
        };
        let s = egui::vec2(size[0] as f32, size[1] as f32);
        painter.image(
            tex,
            crate::mouse_lock::icon_rect(at, s, ctx.pixels_per_point()),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        true
    }

    /// Advances the LRU frame clock and reclaims optional GUI/FX VRAM if a new
    /// GPU OOM event occurred elsewhere in the renderer.
    pub fn begin_vram_frame(&mut self) {
        self.vram_frame = self.vram_frame.saturating_add(1);
        self.sync_oom_pressure();
    }

    fn sync_oom_pressure(&mut self) -> bool {
        let epoch = rustudio_render::gpu_health::oom_epoch();
        if epoch != self.last_oom_epoch {
            self.last_oom_epoch = epoch;
            self.reclaim_vram(0, true);
            true
        } else {
            false
        }
    }

    /// Reclaims GUI/FX texture VRAM without disabling active particles, beams,
    /// trails, or visible GUIs:
    /// 1. Drops optional CPU-generated GUI mip chains (~25-33% of GUI VRAM).
    /// 2. Evicts least-recently-used cold textures not used this frame.
    /// 3. If still over budget, evicts oversized (> 64×64) textures so they
    ///    reload at compact resolution on next use.
    fn reclaim_vram(&mut self, needed_bytes: usize, force_oom_trim: bool) {
        let budget = rustudio_render::gpu_caps::gui_vram_budget();
        let over_budget = budget < usize::MAX && self.gui_vram_bytes.saturating_add(needed_bytes) > budget;
        if !force_oom_trim && !over_budget {
            return;
        }
        if over_budget && !self.gui_vram_warned {
            self.gui_vram_warned = true;
            rustudio_render::gpu_health::warn_gui_budget(self.gui_vram_bytes, budget);
        }
        let target = if budget == usize::MAX {
            usize::MAX
        } else if force_oom_trim {
            (budget * 3 / 4).saturating_sub(needed_bytes)
        } else {
            budget.saturating_sub(needed_bytes)
        };
        let mut freed = 0usize;
        let mut evicted_gui = false;

        // Pass 1: Drop optional GUI mipmap copies first (zero missing images).
        if !self.mips.is_empty() {
            evicted_gui = true;
            self.mips.clear();
            for img in self.images.values_mut() {
                if let Img::Ready { mip_bytes, .. } = img {
                    if *mip_bytes > 0 {
                        self.gui_vram_bytes = self.gui_vram_bytes.saturating_sub(*mip_bytes);
                        freed = freed.saturating_add(*mip_bytes);
                        *mip_bytes = 0;
                    }
                }
            }
        }

        // Pass 2: Evict least-recently-used cold textures (never those used on
        // the current frame, and never EditableImages).
        let need_evict = (budget < usize::MAX && self.gui_vram_bytes > target) || force_oom_trim;
        if need_evict {
            let cur = self.vram_frame;
            // When budget is unlimited (e.g. RUSTUDIO_GUI_VRAM_MB=0) but an OOM
            // happened, only evict textures idle for >= 120 frames (~2s).
            let max_last_used = if budget == usize::MAX {
                cur.saturating_sub(120)
            } else {
                cur.saturating_sub(1)
            };
            let mut candidates: Vec<(u64, usize, bool, String)> = Vec::new();
            for (k, v) in &self.images {
                if let Img::Ready { base_bytes, mip_bytes, last_used, editable, .. } = v {
                    if !*editable && *last_used <= max_last_used {
                        candidates.push((*last_used, base_bytes + mip_bytes, false, k.clone()));
                    }
                }
            }
            for (k, v) in &self.fx_images {
                if let FxImg::Ready { bytes, last_used, .. } = v {
                    if *last_used <= max_last_used {
                        candidates.push((*last_used, *bytes, true, k.clone()));
                    }
                }
            }
            // Oldest first; break ties by largest allocation first.
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
            for (_, bytes, is_fx, key) in candidates {
                if budget < usize::MAX && self.gui_vram_bytes <= target {
                    break;
                }
                if is_fx {
                    self.fx_images.remove(&key);
                } else {
                    evicted_gui = true;
                    self.images.remove(&key);
                    self.images_nearest.remove(&key);
                    self.images_cpu.remove(&key);
                    self.mips.remove(&key);
                }
                self.gui_vram_bytes = self.gui_vram_bytes.saturating_sub(bytes);
                freed = freed.saturating_add(bytes);
            }
        }

        // Pass 3: If STILL over budget (everything is active at once), evict
        // oversized (> 64×64) textures from earlier frames so they reload at
        // compact 64×64 (~16 KiB) resolution instead of stopping effects.
        const COMPACT_BYTES: usize = 64 * 64 * 4;
        if budget < usize::MAX && self.gui_vram_bytes > target {
            let mut oversized: Vec<(u64, usize, bool, String)> = Vec::new();
            for (k, v) in &self.images {
                if let Img::Ready { base_bytes, mip_bytes, last_used, editable, .. } = v {
                    let b = base_bytes + mip_bytes;
                    if !*editable && b > COMPACT_BYTES && *last_used < self.vram_frame {
                        oversized.push((*last_used, b, false, k.clone()));
                    }
                }
            }
            for (k, v) in &self.fx_images {
                if let FxImg::Ready { bytes, last_used, .. } = v {
                    if *bytes > COMPACT_BYTES && *last_used < self.vram_frame {
                        oversized.push((*last_used, *bytes, true, k.clone()));
                    }
                }
            }
            oversized.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            for (_, bytes, is_fx, key) in oversized {
                if self.gui_vram_bytes <= target {
                    break;
                }
                if is_fx {
                    self.fx_images.remove(&key);
                } else {
                    evicted_gui = true;
                    self.images.remove(&key);
                    self.images_nearest.remove(&key);
                    self.images_cpu.remove(&key);
                    self.mips.remove(&key);
                }
                self.gui_vram_bytes = self.gui_vram_bytes.saturating_sub(bytes);
                freed = freed.saturating_add(bytes);
            }
        }

        if evicted_gui {
            // Cached ScreenGui/BillboardGui meshes retain TextureIds of evicted
            // handles; clear caches so visible GUIs re-fetch fresh handles on
            // the next frame instead of drawing missing textures every frame.
            self.memo.clear();
            self.cache.clear();
            self.clear_billboard_canvases();
        }

        rustudio_render::gpu_health::note_vram_reclaimed("GUI/FX textures", freed);
    }

    fn compact_color_image(mut img: egui::ColorImage, max_dim: usize) -> egui::ColorImage {
        let orig_source_size = img.source_size;
        while (img.size[0] > max_dim || img.size[1] > max_dim) && (img.size[0] > 1 || img.size[1] > 1) {
            img = half_image(&img);
        }
        if orig_source_size.x >= 1.0 && orig_source_size.y >= 1.0 {
            img.source_size = orig_source_size;
        }
        img
    }

    /// Whether an image went through `texture` (GUI images and, since
    /// round 26, effect textures): loaded, failed, or never asked for (None).
    pub fn image_state(&self, id: &str) -> Option<Result<(), String>> {
        match self.images.get(id)? {
            Img::Ready { .. } => Some(Ok(())),
            Img::Failed => Some(Err("not decoded or unavailable".into())),
        }
    }

    /// An image as an egui texture (and its pixel size), loaded on first use.
    pub fn texture(
        &mut self,
        ctx: &egui::Context,
        store: &mut AssetStore,
        doc_dir: Option<&std::path::Path>,
        id: &str,
    ) -> Option<(egui::TextureId, [usize; 2])> {
        let now_frame = self.vram_frame;
        if let Some((base, gen)) = rustudio_core::editable_source::image_key(id) {
            // (EditableImage pixels change without a document mark)
            self.no_cache = Some("editable image");
            if self.editable_gens.get(base).is_some_and(|h| *h >= gen) {
                if let Some(Img::Ready { handle, size, last_used, .. }) = self.images.get_mut(base) {
                    *last_used = now_frame;
                    return Some((handle.id(), *size));
                }
            }
            let (now, img) = rustudio_core::editable_source::image_pixels(id)?;
            let size = [img.width as usize, img.height as usize];
            let new_bytes = size[0].saturating_mul(size[1]).saturating_mul(4);
            let color = egui::ColorImage::from_rgba_unmultiplied(size, &img.pixels);
            let opts = egui::TextureOptions::NEAREST;
            let out = match self.images.get_mut(base) {
                Some(Img::Ready { handle, size: s, base_bytes, last_used, .. }) => {
                    handle.set(color, opts);
                    *s = size;
                    self.gui_vram_bytes = self.gui_vram_bytes.saturating_sub(*base_bytes).saturating_add(new_bytes);
                    *base_bytes = new_bytes;
                    *last_used = now_frame;
                    (handle.id(), size)
                }
                _ => {
                    let handle = ctx.load_texture(format!("gui:{base}"), color, opts);
                    let out = (handle.id(), size);
                    self.gui_vram_bytes = self.gui_vram_bytes.saturating_add(new_bytes);
                    self.images.insert(
                        base.to_string(),
                        Img::Ready {
                            handle,
                            size,
                            base_bytes: new_bytes,
                            mip_bytes: 0,
                            last_used: now_frame,
                            editable: true,
                        },
                    );
                    out
                }
            };
            self.editable_gens.insert(base.to_string(), now.max(gen));
            return Some(out);
        }
        if !store.allows(id) {
            return None;
        }
        if self.images_decoding.contains(id) {
            self.poll_images(ctx);
        }
        if let Some(i) = self.images.get_mut(id) {
            return match i {
                Img::Ready { handle, size, last_used, .. } => {
                    *last_used = now_frame;
                    Some((handle.id(), *size))
                }
                Img::Failed => None,
            };
        }
        if self.images_decoding.contains(id) {
            self.wait_image(id);
            return None;
        }
        let _load = rustudio_core::bench::scope("gui_image_load");
        // Route through `store.texture_content` so TextureResolver handles
        // XML/binary Decal & Image redirects (Texture / TextureContent / ColorMap)
        // and properly wakes up aliased GUI entries once the target finishes downloading.
        let bytes = match store.texture_content(id, doc_dir) {
            Fetch::Ready(b) => b,
            Fetch::Pending => {
                self.wait_image(id);
                return None;
            }
            Fetch::Unavailable(_) => {
                self.images.insert(id.to_string(), Img::Failed);
                return None;
            }
        };
        self.sync_oom_pressure();
        let (max_dim, max_mips) = self.gui_image_limits();
        // Fixed-step runs decode here, so captures don't depend on the
        // host's timing; otherwise the decode and mip levels are made on
        // the decode threads and the image shows from the frame they land
        // (as while it downloads).
        if rustudio_core::sim_clock::on() {
            let decoded = decode_gui_image(&bytes, max_dim, max_mips);
            return self.finish_image(ctx, id, decoded);
        }
        if self.images_decoding.len() + self.images_ready.len() >= GUI_DECODES_IN_FLIGHT {
            self.wait_image(id);
            ctx.request_repaint();
            return None;
        }
        let (tx, _) = self.image_decode.get_or_insert_with(std::sync::mpsc::channel);
        let tx = tx.clone();
        let repaint = ctx.clone();
        let name = id.to_string();
        decode_off_thread(Box::new(move || {
            let decoded = decode_gui_image(&bytes, max_dim, max_mips);
            let _ = tx.send((name, decoded));
            repaint.request_repaint();
        }));
        self.images_decoding.insert(id.to_string());
        self.wait_image(id);
        None
    }

    /// The walk drew without image `id` (`image_waiters`).
    fn wait_image(&mut self, id: &str) {
        let at = (id.to_string(), self.walk_cur.unwrap_or_else(Ref::none));
        if !self.walk_waits.contains(&at) {
            self.walk_waits.push(at);
        }
    }

    fn gui_image_limits(&self) -> (u32, usize) {
        let low = rustudio_render::gpu_caps::is_low_vram_global();
        let mobile = cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android")) && rustudio_core::rustudio_settings::mobile_ui();
        let oom = rustudio_render::gpu_health::oom_seen();
        let budget = rustudio_render::gpu_caps::gui_vram_budget();
        let (mut max_dim, mut max_mips) = if mobile {
            (256u32, 1usize)
        } else if low {
            (512u32, 2usize)
        } else {
            (u32::MAX, 8usize)
        };
        if oom {
            max_dim = max_dim.min(if low || mobile { 64 } else { 128 });
            max_mips = 0;
        }
        if budget < usize::MAX {
            let b = budget.max(1);
            if self.gui_vram_bytes >= b {
                max_dim = max_dim.min(64);
                max_mips = 0;
            } else if self.gui_vram_bytes.saturating_mul(5) >= b.saturating_mul(4) {
                max_dim = max_dim.min(128);
                max_mips = 0;
            } else if self.gui_vram_bytes.saturating_mul(2) >= b {
                max_dim = max_dim.min(if oom { 64 } else { 256 });
                max_mips = max_mips.min(1);
            }
        }
        (max_dim, max_mips)
    }

    fn fx_image_max_dim(&self) -> u32 {
        let low = rustudio_render::gpu_caps::is_low_vram_global();
        let mobile = cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android")) && rustudio_core::rustudio_settings::mobile_ui();
        let oom = rustudio_render::gpu_health::oom_seen();
        let budget = rustudio_render::gpu_caps::gui_vram_budget();
        let mut max_dim = if low || mobile { 256u32 } else { u32::MAX };
        if oom {
            max_dim = max_dim.min(if low || mobile { 64 } else { 128 });
        }
        if budget < usize::MAX {
            let b = budget.max(1);
            if self.gui_vram_bytes >= b {
                max_dim = max_dim.min(64);
            } else if self.gui_vram_bytes.saturating_mul(5) >= b.saturating_mul(4) {
                max_dim = max_dim.min(if low || mobile || oom { 64 } else { 256 });
            } else if self.gui_vram_bytes.saturating_mul(2) >= b {
                max_dim = max_dim.min(if low || mobile || oom { 64 } else { 512 });
            }
        }
        max_dim
    }

    /// Makes the textures of images decoded off the main thread, at most
    /// about 8 MB of new texels a frame (the rest the next frames: one image
    /// at least).
    fn poll_images(&mut self, ctx: &egui::Context) {
        if let Some((_, rx)) = &self.image_decode {
            self.images_ready.extend(rx.try_iter());
        }
        let mut budget: usize = 8 << 20;
        let mut first = true;
        while let Some((_, decoded)) = self.images_ready.front() {
            let bytes = decoded.as_ref().map_or(0, |(base, _)| base.pixels.len() * 4 * 4 / 3);
            if !first && bytes > budget {
                ctx.request_repaint();
                break;
            }
            first = false;
            budget = budget.saturating_sub(bytes);
            let (id, decoded) = self.images_ready.pop_front().expect("front");
            self.images_decoding.remove(&id);
            self.finish_image(ctx, &id, decoded);
        }
    }

    /// An image's textures (mip levels first, then the image, as they were
    /// always made) from its decoded pixels.
    fn finish_image(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        decoded: Option<(egui::ColorImage, Vec<egui::ColorImage>)>,
    ) -> Option<(egui::TextureId, [usize; 2])> {
        let Some((mut base, mut levels)) = decoded else {
            self.images.insert(id.to_string(), Img::Failed);
            return None;
        };
        let oom_changed = self.sync_oom_pressure();
        let oom = rustudio_render::gpu_health::oom_seen();
        let budget = rustudio_render::gpu_caps::gui_vram_budget();
        let mut base_bytes = base.pixels.len() * 4;
        let mut mip_bytes: usize = levels.iter().map(|l| l.pixels.len() * 4).sum();
        if oom || (budget < usize::MAX && self.gui_vram_bytes.saturating_add(base_bytes + mip_bytes) > budget) {
            // Drop optional mip levels first and reclaim LRU textures so the
            // image still loads instead of disappearing.
            levels.clear();
            mip_bytes = 0;
            self.reclaim_vram(base_bytes, oom_changed);
            if oom || (budget < usize::MAX && self.gui_vram_bytes.saturating_add(base_bytes) > budget) {
                let cap = if budget < usize::MAX && self.gui_vram_bytes.saturating_add(base_bytes) > budget {
                    64
                } else {
                    self.gui_image_limits().0 as usize
                };
                if base.size[0] > cap || base.size[1] > cap {
                    base = Self::compact_color_image(base, cap);
                    base_bytes = base.pixels.len() * 4;
                }
            }
        }
        let levels = levels
            .into_iter()
            .enumerate()
            .map(|(i, level)| ctx.load_texture(format!("gui:{id}#{}", i + 1), level, egui::TextureOptions::LINEAR))
            .collect::<Vec<_>>();
        if !levels.is_empty() {
            self.mips.insert(id.to_string(), levels);
        }
        // Report the original pre-downscale source dimensions so ImageRectOffset,
        // ImageRectSize, and 9-slice SliceCenter divide by the texture's authored
        // pixel coordinates even when downsampled on mobile or low-VRAM GPUs.
        let size = if base.source_size.x >= 1.0 && base.source_size.y >= 1.0 {
            [
                base.source_size.x.round() as usize,
                base.source_size.y.round() as usize,
            ]
        } else {
            base.size
        };
        let cpu_copy = (base.pixels.len() <= 1024 * 1024).then(|| Arc::new(base.clone()));
        let handle = ctx.load_texture(format!("gui:{id}"), base, egui::TextureOptions::LINEAR);
        let added_bytes = base_bytes.saturating_add(mip_bytes);
        self.gui_vram_bytes = self.gui_vram_bytes.saturating_add(added_bytes);
        let tid = handle.id();
        let out = (tid, size);
        if let Some(cpu) = cpu_copy {
            self.images_cpu.insert(id.to_string(), cpu);
            self.tex_to_id.insert(tid, id.to_string());
        }
        self.images.insert(
            id.to_string(),
            Img::Ready {
                handle,
                size,
                base_bytes,
                mip_bytes,
                last_used: self.vram_frame,
                editable: false,
            },
        );
        share().loaded.insert(id.to_string());
        Some(out)
    }

    /// An image as an egui texture with nearest-neighbor filtering (`ResampleMode::Pixelated`).
    pub fn texture_nearest(
        &mut self,
        ctx: &egui::Context,
        store: &mut AssetStore,
        doc_dir: Option<&std::path::Path>,
        id: &str,
    ) -> Option<(egui::TextureId, [usize; 2])> {
        let (base_tid, size) = self.texture(ctx, store, doc_dir, id)?;
        if rustudio_core::editable_source::image_key(id).is_some() {
            return Some((base_tid, size));
        }
        if let Some(handle) = self.images_nearest.get(id) {
            return Some((handle.id(), size));
        }
        let cpu = self.images_cpu.get(id)?;
        let handle = ctx.load_texture(
            format!("gui-nearest:{id}"),
            (**cpu).clone(),
            egui::TextureOptions::NEAREST,
        );
        let tid = handle.id();
        self.tex_to_id.insert(tid, id.to_string());
        self.images_nearest.insert(id.to_string(), handle);
        Some((tid, size))
    }

    /// Straight (unpremultiplied) RGBA texture for 3D effects (ParticleEmitter,
    /// Sparkles, Beam, Trail). Kept separate from `texture` so egui's
    /// premultiplied GUI textures stay untouched while 3D effect shaders get
    /// exact unpremultiplied RGB and A channels for filtering and mipmapping.
    pub fn fx_texture(
        &mut self,
        ctx: &egui::Context,
        store: &mut AssetStore,
        doc_dir: Option<&std::path::Path>,
        id: &str,
    ) -> Option<egui::TextureId> {
        let oom_changed = self.sync_oom_pressure();
        if let Some((_, rx)) = &self.fx_image_decode {
            self.fx_images_ready.extend(rx.try_iter());
        }
        let mut frame_budget: usize = 8 << 20;
        let mut first = true;
        let budget = rustudio_render::gpu_caps::gui_vram_budget();
        let oom = rustudio_render::gpu_health::oom_seen();
        while let Some((_, decoded)) = self.fx_images_ready.front() {
            let bytes = decoded.as_ref().map_or(0, |img| img.pixels.len() * 4);
            if !first && bytes > frame_budget {
                ctx.request_repaint();
                break;
            }
            first = false;
            frame_budget = frame_budget.saturating_sub(bytes);
            let (name, decoded) = self.fx_images_ready.pop_front().expect("front");
            self.fx_images_decoding.remove(&name);
            let entry = match decoded {
                None => FxImg::Failed,
                Some(mut img) => {
                    let mut b = img.pixels.len() * 4;
                    if oom || (budget < usize::MAX && self.gui_vram_bytes.saturating_add(b) > budget) {
                        self.reclaim_vram(b, oom_changed);
                        let cap = if budget < usize::MAX && self.gui_vram_bytes.saturating_add(b) > budget {
                            64
                        } else {
                            self.fx_image_max_dim() as usize
                        };
                        if img.size[0] > cap || img.size[1] > cap {
                            img = Self::compact_color_image(img, cap);
                            b = img.pixels.len() * 4;
                        }
                    }
                    self.gui_vram_bytes = self.gui_vram_bytes.saturating_add(b);
                    let handle = ctx.load_texture(format!("fx:{name}"), img, egui::TextureOptions::LINEAR);
                    FxImg::Ready { handle, bytes: b, last_used: self.vram_frame }
                }
            };
            self.fx_images.insert(name, entry);
        }
        if !store.allows(id) {
            return None;
        }
        if let Some(entry) = self.fx_images.get_mut(id) {
            return match entry {
                FxImg::Ready { handle, last_used, .. } => {
                    *last_used = self.vram_frame;
                    Some(handle.id())
                }
                FxImg::Failed => None,
            };
        }
        if self.fx_images_decoding.contains(id) {
            return None;
        }
        let mut bytes = match store.content(id, doc_dir) {
            Fetch::Ready(b) => b,
            Fetch::Pending => return None,
            Fetch::Unavailable(_) => {
                self.fx_images.insert(id.to_string(), FxImg::Failed);
                return None;
            }
        };
        if bytes.starts_with(b"<roblox") {
            let inner = Document::decode(&bytes).ok().and_then(|dom| {
                dom.descendants().find_map(|i| {
                    match i.properties.get(&rbx_dom_weak::ustr("Texture")) {
                        Some(Variant::ContentId(c)) => Some(c.as_str().to_string()),
                        Some(Variant::Content(c)) => c.as_uri().map(|s| s.to_string()),
                        _ => None,
                    }
                })
            });
            match inner.map(|i| store.content(&i, doc_dir)) {
                Some(Fetch::Ready(b)) => bytes = b,
                Some(Fetch::Pending) => return None,
                _ => {
                    self.fx_images.insert(id.to_string(), FxImg::Failed);
                    return None;
                }
            }
        }
        let max_dim = self.fx_image_max_dim();
        if rustudio_core::sim_clock::on() {
            let entry = match decode_fx_image(&bytes, max_dim) {
                None => FxImg::Failed,
                Some(mut img) => {
                    let mut b = img.pixels.len() * 4;
                    if oom || (budget < usize::MAX && self.gui_vram_bytes.saturating_add(b) > budget) {
                        self.reclaim_vram(b, oom_changed);
                        if budget < usize::MAX && self.gui_vram_bytes.saturating_add(b) > budget {
                            img = Self::compact_color_image(img, 64);
                            b = img.pixels.len() * 4;
                        }
                    }
                    self.gui_vram_bytes = self.gui_vram_bytes.saturating_add(b);
                    let handle = ctx.load_texture(format!("fx:{id}"), img, egui::TextureOptions::LINEAR);
                    FxImg::Ready { handle, bytes: b, last_used: self.vram_frame }
                }
            };
            let tid = match &entry {
                FxImg::Ready { handle, .. } => Some(handle.id()),
                FxImg::Failed => None,
            };
            self.fx_images.insert(id.to_string(), entry);
            return tid;
        }
        if self.fx_images_decoding.len() + self.fx_images_ready.len() >= 16 {
            ctx.request_repaint();
            return None;
        }
        let (tx, _) = self.fx_image_decode.get_or_insert_with(std::sync::mpsc::channel);
        let tx = tx.clone();
        let repaint = ctx.clone();
        let name = id.to_string();
        decode_off_thread(Box::new(move || {
            let decoded = decode_fx_image(&bytes, max_dim);
            let _ = tx.send((name, decoded));
            repaint.request_repaint();
        }));
        self.fx_images_decoding.insert(id.to_string());
        None
    }

    /// The texture to draw image `id` with when `minify` texels of its level
    /// 0 fall on each drawn pixel: level floor(log2(minify)), or `base`.
    pub(crate) fn mip(&self, id: &str, base: egui::TextureId, minify: f32) -> egui::TextureId {
        if !(minify >= 2.0) {
            return base;
        }
        let level = minify.log2().floor() as usize;
        match self.mips.get(id) {
            Some(l) if !l.is_empty() => l[level.min(l.len()) - 1].id(),
            _ => base,
        }
    }

}

impl Gui {
    /// The ViewportFrames drawn this frame (their parts make up the
    /// viewport's ViewportFrame scene).
    pub fn viewport_frames(&self) -> &HashSet<Ref> {
        &self.vf_live
    }

    /// The last laid-out render size of a ViewportFrame, if known.
    pub fn vf_size_of(&self, r: Ref) -> Option<[u32; 2]> {
        self.vf_size.get(&r).copied()
    }

    /// What each ViewportFrame drawn this frame shows, read now: its size
    /// from the last walk, its camera (`vf_camera`), Ambient, LightColor and
    /// LightDirection.
    pub fn vf_requests(&self, d: &Document) -> HashMap<Ref, rustudio_render::render::vf::Request> {
        let mut out = HashMap::new();
        for &r in &self.vf_live {
            let Some(&size) = self.vf_size.get(&r) else { continue };
            if let Some(req) = vf_request_for(d, r, size) {
                out.insert(r, req);
            }
        }
        out
    }

    /// The textures the renderer drew the ViewportFrames into.
    pub fn set_vf_textures(&mut self, tex: impl Fn(Ref) -> Option<(egui::TextureId, [u32; 2])>) {
        self.vf_tex.clear();
        for &r in &self.vf_live {
            if let Some(t) = tex(r) {
                self.vf_tex.insert(r, t);
            }
        }
        let live = &self.vf_live;
        self.vf_size.retain(|r, _| live.contains(r));
        self.vf_walked.retain(|r, _| live.contains(r));
    }
}

/// Builds a `vf::Request` for a `ViewportFrame` at `size` (shared by live GUI
/// draws and `ViewportFrame:CaptureSnapshotAsync`).
pub fn vf_request_for(d: &Document, r: Ref, size: [u32; 2]) -> Option<rustudio_render::render::vf::Request> {
    if !d.exists(r) {
        return None;
    }
    let (xf, fov) = vf_camera(d, r);
    let fov = fov.to_radians();
    let ambient = color(d, r, "Ambient", [200.0 / 255.0; 3]);
    let light = color(d, r, "LightColor", [140.0 / 255.0; 3]);
    let mut ldir = rustudio_render::scene::vec3_of(eff_prop(d, r, "LightDirection")).unwrap_or(Vec3::splat(-1.0));
    let length2 = ldir.length_squared();
    let tolerance = if (length2.abs() + 1.0).is_infinite() { 1.0e-5 } else { (length2.abs() + 1.0) * 1.0e-5 };
    if !(tolerance < length2.abs()) {
        ldir = Vec3::splat(-1.0);
    }
    let bg = color(d, r, "BackgroundColor3", [1.0; 3]);
    let bt = f32_of(eff_prop(d, r, "BackgroundTransparency")).unwrap_or(0.0).clamp(0.0, 1.0);
    Some(rustudio_render::render::vf::Request {
        size: [size[0].clamp(1, 4096), size[1].clamp(1, 4096)],
        cam: xf,
        fov_y: fov,
        ambient,
        light,
        light_dir: ldir.normalize_or_zero(),
        background: [bg[0], bg[1], bg[2], 1.0 - bt],
    })
}

/// The view a ViewportFrame renders from, (CFrame, vertical field of view
/// in degrees). Roblox renders every ViewportFrame from its own
/// `CameraCFrame` and `CameraFieldOfView` (radians), which mirror
/// CurrentCamera's CFrame and vertical FieldOfView while one is set
/// (updated as the camera changes) and are reset to the identity CFrame
/// and 70° when it is set to nil. Those two replicate while CurrentCamera
/// and Cameras never do, so a client's frame whose Camera stayed on the
/// server, or a clone of one, renders from them [verified: matches Roblox;
/// the default field of view is 1.2217 rad; the render camera comes from
/// those fields alone, CurrentCamera only setting its near plane; the
/// replication schema lists ViewportFrame CameraCFrame and
/// CameraFieldOfView].
pub fn vf_camera(d: &Document, r: Ref) -> (rustudio_core::math::Xform, f32) {
    use rustudio_core::math::Xform;
    if let Some(Variant::Ref(c)) = d.prop(r, "CurrentCamera") {
        if let Some(xf) = d.exists(c).then(|| rustudio_render::scene::xform_of(d, c)).flatten() {
            return (xf, f32_of(d.prop(c, "FieldOfView")).unwrap_or(70.0));
        }
    }
    let xf = match d.prop(r, "CameraCFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).orthonormalized(),
        _ => Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
    };
    let fov = f32_of(d.prop(r, "CameraFieldOfView")).map_or(70.0, f32::to_degrees);
    (xf, fov)
}

/// Picks a snapshot render size for a `ViewportFrame` (laid-out size if given,
/// else its `Size` UDim2 offset, else 128×128).
pub fn vf_snapshot_size(d: &Document, r: Ref, laid_out: Option<[u32; 2]>) -> [u32; 2] {
    if let Some(s) = laid_out {
        if s[0] > 0 && s[1] > 0 {
            return [s[0].clamp(1, 512), s[1].clamp(1, 512)];
        }
    }
    if let Some(Variant::UDim2(u)) = eff_prop(d, r, "Size") {
        let w = if u.x.offset > 0 { u.x.offset as u32 } else { 128 };
        let h = if u.y.offset > 0 { u.y.offset as u32 } else { 128 };
        return [w.clamp(1, 512), h.clamp(1, 512)];
    }
    [128, 128]
}

#[derive(Default)]
struct VfSnapQueue {
    next_id: u64,
    pending: Vec<(u64, Ref)>,
    done: HashMap<u64, String>,
}

fn vf_snaps() -> std::sync::MutexGuard<'static, VfSnapQueue> {
    static Q: std::sync::OnceLock<std::sync::Mutex<VfSnapQueue>> = std::sync::OnceLock::new();
    Q.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Queues a `ViewportFrame:CaptureSnapshotAsync` request; returns its poll id.
pub fn vf_snap_request(vf: Ref) -> u64 {
    let mut q = vf_snaps();
    q.next_id += 1;
    let id = q.next_id;
    q.pending.push((id, vf));
    id
}

/// Pending snapshot requests to render and read back this frame.
pub fn vf_snap_pending() -> Vec<(u64, Ref)> {
    vf_snaps().pending.clone()
}

/// Marks a snapshot request finished with its `rbxtemp://…` content id (or `""`).
pub fn vf_snap_complete(id: u64, content_id: String) {
    let mut q = vf_snaps();
    q.pending.retain(|(i, _)| *i != id);
    q.done.insert(id, content_id);
}

/// Polls a snapshot request (returns `Some(content_id)` once complete).
pub fn vf_snap_poll(id: u64) -> Option<String> {
    vf_snaps().done.remove(&id)
}

/// An image at half size (odd edges keep their last texel), each texel the
/// mean of up to four premultiplied texels.
fn half_image(src: &egui::ColorImage) -> egui::ColorImage {
    let [w, h] = src.size;
    let (nw, nh) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
    let mut out = Vec::with_capacity(nw * nh);
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0u32; 4];
            let mut n = 0u32;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                if sx < w && sy < h {
                    let c = src.pixels[sy * w + sx];
                    for (a, v) in acc.iter_mut().zip(c.to_array()) {
                        *a += v as u32;
                    }
                    n += 1;
                }
            }
            let v = |i: usize| ((acc[i] + n / 2) / n) as u8;
            out.push(Color32::from_rgba_premultiplied(v(0), v(1), v(2), v(3)));
        }
    }
    egui::ColorImage::new([nw, nh], out)
}

// ------------------------------------------------------------------ rich text

/// One run of rich text.
#[derive(Clone, Debug, Default)]
struct Run {
    text: String,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    color: Option<[f32; 3]>,
    size: Option<f32>,
    transparency: Option<f32>,
    font_face: Option<String>,
    weight: Option<u32>,
    smallcaps: bool,
    mark_color: Option<[f32; 3]>,
    mark_transparency: Option<f32>,
    stroke_color: Option<[f32; 3]>,
    stroke_thickness: Option<f32>,
    stroke_joins: Option<u32>,
    stroke_transparency: Option<f32>,
}

fn parse_color(s: &str) -> Option<[f32; 3]> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix('#') {
        if h.len() == 3 {
            let v = u32::from_str_radix(h, 16).ok()?;
            let r = ((v >> 8) & 15) * 17;
            let g = ((v >> 4) & 15) * 17;
            let b = (v & 15) * 17;
            return Some([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]);
        }
        let v = u32::from_str_radix(h, 16).ok()?;
        return Some([
            ((v >> 16) & 255) as f32 / 255.0,
            ((v >> 8) & 255) as f32 / 255.0,
            (v & 255) as f32 / 255.0,
        ]);
    }
    let inner = s.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')'))?;
    let v: Vec<f32> = inner
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .collect();
    (v.len() == 3).then(|| [v[0] / 255.0, v[1] / 255.0, v[2] / 255.0])
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{}=", name.to_ascii_lowercase());
    let mut from = 0;
    while let Some(rel) = lower[from..].find(&needle) {
        let i = from + rel;
        let ok_boundary = i == 0 || lower.as_bytes()[i - 1].is_ascii_whitespace();
        if ok_boundary {
            let rest = &tag[i + needle.len()..];
            let q = rest.chars().next()?;
            return if q == '"' || q == '\'' {
                let end = rest[1..].find(q)?;
                Some(rest[1..1 + end].to_string())
            } else {
                Some(
                    rest.split_whitespace()
                        .next()?
                        .trim_end_matches(['>', '/'])
                        .to_string(),
                )
            };
        }
        from = i + 1;
    }
    None
}

fn parse_font_weight(w: &str) -> Option<u32> {
    let w = w.trim();
    if let Ok(n) = w.parse::<u32>() {
        return Some(n.clamp(100, 900));
    }
    match w.to_ascii_lowercase().as_str() {
        "thin" => Some(100),
        "extralight" => Some(200),
        "light" => Some(300),
        "regular" => Some(400),
        "medium" => Some(500),
        "semibold" => Some(600),
        "bold" => Some(700),
        "extrabold" => Some(800),
        "heavy" => Some(900),
        _ => None,
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Roblox RichText: `<b> <i> <u> <s> <font color size transparency weight face family>`
/// `<stroke color thickness joins transparency> <mark color transparency>`
/// `<br/> <uppercase>/<uc> <smallcaps>/<sc> <comment> <!-- ... -->` and XML escapes.
fn rich_runs(src: &str) -> Vec<Run> {
    #[derive(Clone, Default)]
    struct St {
        b: bool,
        i: bool,
        u: bool,
        s: bool,
        upper: bool,
        smallcaps: bool,
        comment: bool,
        color: Option<[f32; 3]>,
        size: Option<f32>,
        tr: Option<f32>,
        font_face: Option<String>,
        weight: Option<u32>,
        mark_color: Option<[f32; 3]>,
        mark_tr: Option<f32>,
        stroke_color: Option<[f32; 3]>,
        stroke_thickness: Option<f32>,
        stroke_joins: Option<u32>,
        stroke_tr: Option<f32>,
    }
    let mut stack: Vec<(String, St)> = Vec::new();
    let mut st = St::default();
    let mut out = Vec::new();
    let mut rest = src;
    let push_run = |out: &mut Vec<Run>, text: String, st: &St, smallcaps: bool| {
        if text.is_empty() {
            return;
        }
        out.push(Run {
            text,
            bold: st.b,
            italic: st.i,
            underline: st.u,
            strike: st.s,
            color: st.color,
            size: st.size,
            transparency: st.tr,
            font_face: st.font_face.clone(),
            weight: st.weight,
            smallcaps,
            mark_color: st.mark_color,
            mark_transparency: st.mark_tr,
            stroke_color: st.stroke_color,
            stroke_thickness: st.stroke_thickness,
            stroke_joins: st.stroke_joins,
            stroke_transparency: st.stroke_tr,
        });
    };
    let push = |out: &mut Vec<Run>, text: &str, st: &St| {
        if text.is_empty() || st.comment {
            return;
        }
        let t = unescape(text);
        if st.upper {
            push_run(out, t.to_uppercase(), st, false);
        } else if st.smallcaps {
            // Split lowercase letters (rendered as scaled-down uppercase) from other characters.
            let mut cur = String::new();
            let mut cur_small = false;
            for ch in t.chars() {
                let is_low = ch.is_lowercase();
                if !cur.is_empty() && is_low != cur_small {
                    push_run(out, std::mem::take(&mut cur), st, cur_small);
                }
                cur_small = is_low;
                if is_low {
                    for u in ch.to_uppercase() {
                        cur.push(u);
                    }
                } else {
                    cur.push(ch);
                }
            }
            push_run(out, cur, st, cur_small);
        } else {
            push_run(out, t, st, false);
        }
    };
    while let Some(lt) = rest.find('<') {
        push(&mut out, &rest[..lt], &st);
        if rest[lt..].starts_with("<!--") {
            if let Some(end) = rest[lt + 4..].find("-->") {
                rest = &rest[lt + 4 + end + 3..];
                continue;
            } else {
                return out;
            }
        }
        let Some(gt) = rest[lt..].find('>') else {
            push(&mut out, &rest[lt..], &st);
            return out;
        };
        let tag = &rest[lt + 1..lt + gt];
        rest = &rest[lt + gt + 1..];
        let lower = tag.trim().to_ascii_lowercase();
        if lower == "br" || lower == "br/" || lower == "br /" {
            push(&mut out, "\n", &st);
            continue;
        }
        if let Some(name) = lower.strip_prefix('/') {
            if let Some(pos) = stack.iter().rposition(|(n, _)| n == name.trim()) {
                st = stack[pos].1.clone();
                stack.truncate(pos);
            }
            continue;
        }
        let name = lower
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        let prev = st.clone();
        match name.as_str() {
            "b" => st.b = true,
            "i" => st.i = true,
            "u" => st.u = true,
            "s" => st.s = true,
            "uppercase" | "uc" => st.upper = true,
            "smallcaps" | "sc" => st.smallcaps = true,
            "font" => {
                if let Some(c) = attr(tag, "color").and_then(|c| parse_color(&c)) {
                    st.color = Some(c);
                }
                if let Some(s) = attr(tag, "size").and_then(|s| s.parse().ok()) {
                    st.size = Some(s);
                }
                if let Some(t) = attr(tag, "transparency").and_then(|s| s.parse().ok()) {
                    st.tr = Some(t);
                }
                if let Some(f) = attr(tag, "family").or_else(|| attr(tag, "face")) {
                    st.font_face = Some(f);
                }
                if let Some(w) = attr(tag, "weight").and_then(|w| parse_font_weight(&w)) {
                    st.weight = Some(w);
                    if w >= 600 {
                        st.b = true;
                    }
                }
            }
            "stroke" => {
                if let Some(c) = attr(tag, "color").and_then(|c| parse_color(&c)) {
                    st.stroke_color = Some(c);
                }
                if let Some(th) = attr(tag, "thickness").and_then(|s| s.parse().ok()) {
                    st.stroke_thickness = Some(th);
                }
                if let Some(j) = attr(tag, "joins") {
                    st.stroke_joins = Some(match j.trim().to_ascii_lowercase().as_str() {
                        "bevel" => 1,
                        "miter" => 2,
                        _ => 0,
                    });
                }
                if let Some(t) = attr(tag, "transparency").and_then(|s| s.parse().ok()) {
                    st.stroke_tr = Some(t);
                }
            }
            "mark" => {
                let c = attr(tag, "color")
                    .and_then(|c| parse_color(&c))
                    .unwrap_or([1.0, 1.0, 0.0]);
                st.mark_color = Some(c);
                st.mark_tr = Some(
                    attr(tag, "transparency")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0.0),
                );
            }
            _ => {
                // Not a tag Roblox knows: shown as text.
                push(&mut out, &format!("<{tag}>"), &st);
                continue;
            }
        }
        if !tag.trim_end().ends_with('/') {
            stack.push((name, prev));
        }
    }
    push(&mut out, rest, &st);
    out
}

/// Returns true if `c` extends the preceding grapheme cluster (combining mark,
/// variation selector, or skin-tone modifier).
fn is_grapheme_extender(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    )
}

/// Truncate parsed RichText runs to at most `max_vis` visible grapheme clusters
/// (applied after tag parsing so markup tags do not consume grapheme budget).
fn truncate_runs_graphemes(runs: Vec<Run>, max_vis: i32) -> Vec<Run> {
    if max_vis < 0 {
        return runs;
    }
    if max_vis == 0 {
        return Vec::new();
    }
    let limit = max_vis as usize;
    let mut count = 0usize;
    let mut out = Vec::with_capacity(runs.len());
    let mut prev_zwj = false;
    for mut run in runs {
        let mut cut: Option<usize> = None;
        for (idx, ch) in run.text.char_indices() {
            if ch == '\u{200D}' {
                prev_zwj = true;
                continue;
            }
            let extends = prev_zwj || is_grapheme_extender(ch);
            prev_zwj = false;
            if !extends {
                if count == limit {
                    cut = Some(idx);
                    break;
                }
                count += 1;
            }
        }
        if let Some(byte_end) = cut {
            run.text.truncate(byte_end);
            if !run.text.is_empty() {
                out.push(run);
            }
            break;
        }
        out.push(run);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A SurfaceGui piece reaching behind the camera is cut at the near
    /// plane, not dropped: what's left lies wholly in front, covers the
    /// part of the piece that was, and keeps its uvs and colours there.
    #[test]
    fn surface_mesh_behind_the_camera_is_cut_at_the_near_plane() {
        let mut m = Mesh::default();
        m.add_rect_with_uv(
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(100.0, 100.0)),
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
            Color32::GREEN,
        );
        // w falls from 50 at the top edge to -50 at the bottom: the near
        // plane (w 0.1) crosses the canvas at y 49.9.
        let w = |p: Pos2| 50.0 - p.y;
        let cut = clip_mesh_front(&m, w, mech::NEAR);
        assert!(!cut.indices.is_empty());
        for v in &cut.vertices {
            assert!(w(v.pos) >= mech::NEAR - 1e-4, "{v:?}");
            assert!((v.uv.y - v.pos.y / 100.0).abs() < 1e-5 && v.color == Color32::GREEN, "{v:?}");
        }
        let area: f32 = cut
            .indices
            .chunks_exact(3)
            .map(|t| {
                let [a, b, c] = [0, 1, 2].map(|k| cut.vertices[t[k] as usize].pos);
                ((b - a).x * (c - a).y - (b - a).y * (c - a).x).abs() * 0.5
            })
            .sum();
        assert!((area - 100.0 * (50.0 - mech::NEAR)).abs() < 0.01, "{area}");
        // Wholly in front: the same mesh, not a copy.
        assert!(matches!(clip_mesh_front(&m, |_| 5.0, mech::NEAR), std::borrow::Cow::Borrowed(_)));
    }

    /// GUI images get halved copies with premultiplied means (odd edges kept).
    #[test]
    fn half_image_box_filter() {
        let px = |a: u8| Color32::from_rgba_premultiplied(a, a, a, a);
        let img = egui::ColorImage::new([3, 2], vec![px(0), px(255), px(10), px(255), px(0), px(30)]);
        let h = half_image(&img);
        assert_eq!(h.size, [2, 1]);
        assert_eq!(h.pixels[0], px(128));
        assert_eq!(h.pixels[1], px(20));
    }

    #[test]
    fn downscale_rgba_caps_large_textures() {
        let img = rustudio_core::texture::Rgba {
            width: 512,
            height: 256,
            pixels: vec![120u8; 512 * 256 * 4],
        };
        let out = downscale_rgba(img, 128);
        assert_eq!((out.width, out.height), (128, 64));
        assert_eq!(out.pixels.len(), 128 * 64 * 4);
        assert!(out.pixels.iter().all(|&b| b == 120));
    }

    #[test]
    fn reclaim_vram_drops_mips_and_lru_without_blocking_active_fx() {
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.vram_frame = 1;

        // Frame 1: load a cold GUI texture with mip levels and a cold FX texture.
        let big = egui::ColorImage::filled([256, 256], Color32::from_rgba_premultiplied(200, 100, 50, 255));
        let mip = egui::ColorImage::filled([128, 128], Color32::from_rgba_premultiplied(200, 100, 50, 255));
        assert!(gui.finish_image(&ctx, "cold_gui", Some((big.clone(), vec![mip]))).is_some());
        assert!(gui.mips.contains_key("cold_gui"));
        let cold_fx_h = ctx.load_texture("fx:cold_fx", big.clone(), egui::TextureOptions::LINEAR);
        let cold_fx_bytes = big.pixels.len() * 4;
        gui.gui_vram_bytes += cold_fx_bytes;
        gui.fx_images.insert(
            "cold_fx".into(),
            FxImg::Ready { handle: cold_fx_h, bytes: cold_fx_bytes, last_used: 1 },
        );

        // Frame 2: load an active FX texture used this frame.
        gui.vram_frame = 2;
        let active_fx_h = ctx.load_texture("fx:active_fx", big.clone(), egui::TextureOptions::LINEAR);
        gui.gui_vram_bytes += cold_fx_bytes;
        gui.fx_images.insert(
            "active_fx".into(),
            FxImg::Ready { handle: active_fx_h, bytes: cold_fx_bytes, last_used: 2 },
        );
        let before = gui.gui_vram_bytes;
        assert!(before > 0);

        // Force OOM reclamation: drops optional mips + cold LRU entries,
        // keeps the active current-frame FX texture alive.
        gui.reclaim_vram(0, true);
        assert!(gui.mips.is_empty(), "optional GUI mips should be purged under pressure");
        assert!(gui.gui_vram_bytes < before, "reclaim_vram should free tracked bytes");
        assert!(matches!(gui.fx_images.get("active_fx"), Some(FxImg::Ready { .. })));

        // Compact helper scales oversized images cleanly to <= 64x64 (~16 KiB).
        let compacted = Gui::compact_color_image(big, 64);
        assert_eq!(compacted.size, [64, 64]);
        assert_eq!(compacted.pixels.len() * 4, 64 * 64 * 4);
    }

    #[test]
    fn rich_text_runs() {
        let runs = rich_runs(
            "a <b>bold</b> <font color=\"#FF0000\" size=\"20\">red</font><br/>x &lt;y&gt;",
        );
        let texts: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, vec!["a ", "bold", " ", "red", "\n", "x <y>"]);
        assert!(runs[1].bold);
        assert_eq!(runs[3].color, Some([1.0, 0.0, 0.0]));
        assert_eq!(runs[3].size, Some(20.0));
    }

    #[test]
    fn clip_keeps_inside() {
        let m = quad_mesh(
            Rect::from_min_max(Pos2::new(-10.0, -10.0), Pos2::new(10.0, 10.0)),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            egui::TextureId::default(),
            &|_| Color32::WHITE,
            1,
        );
        let c = clip_mesh(m, Rect::from_min_max(Pos2::ZERO, Pos2::new(5.0, 5.0)));
        assert!(c.vertices.iter().all(|v| v.pos.x >= -1e-4
            && v.pos.x <= 5.0001
            && v.pos.y >= -1e-4
            && v.pos.y <= 5.0001));
        assert!(!c.indices.is_empty());
    }

    #[test]
    fn point_in_turned_quad() {
        let q = [
            Pos2::new(0.0, 5.0),
            Pos2::new(5.0, 0.0),
            Pos2::new(10.0, 5.0),
            Pos2::new(5.0, 10.0),
        ];
        assert!(point_in_quad(&q, Pos2::new(5.0, 5.0)));
        assert!(!point_in_quad(&q, Pos2::new(0.5, 0.5)));
        // Keep edges and corners interactive, with either winding order.
        for q in [q, [q[3], q[2], q[1], q[0]]] {
            assert!(point_in_quad(&q, Pos2::new(2.5, 2.5)));
            assert!(point_in_quad(&q, q[0]));
            assert!(point_in_quad(&q, Pos2::new(5.0, 5.0)));
        }
    }

    #[test]
    fn rounded_path_deduplicates_circles_and_pills() {
        let circle = Rect::from_min_size(Pos2::ZERO, egui::vec2(44.0, 44.0));
        let pts = rounded_path(circle, 22.0);
        assert_eq!(pts.len(), 64); // 4 * 16 segments, zero duplicates
        for i in 0..pts.len() {
            let (p0, n0) = pts[i];
            let (p1, _) = pts[(i + 1) % pts.len()];
            assert!((p1 - p0).length() > 1e-3, "duplicate vertex at {i}");
            assert!((n0.length() - 1.0).abs() < 1e-4, "non-unit normal at {i}");
        }

        let pill = Rect::from_min_size(Pos2::ZERO, egui::vec2(96.0, 44.0));
        let p_pts = rounded_path(pill, 22.0);
        assert_eq!(p_pts.len(), 66); // 64 + 2 tangent endpoints along flat top/bottom
        for i in 0..p_pts.len() {
            let (p0, _) = p_pts[i];
            let (p1, _) = p_pts[(i + 1) % p_pts.len()];
            assert!((p1 - p0).length() > 1e-3, "duplicate pill vertex at {i}");
        }
    }

    #[test]
    fn rounded_aa_fill_and_stroke_have_feathered_edges_and_valid_indices() {
        let r = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(96.0, 44.0));
        let fill = fill_rounded_aa_mesh(
            r,
            22.0,
            1.0,
            None,
            egui::TextureId::default(),
            &|_| Color32::WHITE,
            false,
        );
        assert!(fill.is_valid());
        assert!(fill.vertices.iter().any(|v| v.color == Color32::TRANSPARENT));
        assert!(fill.vertices.iter().any(|v| v.color == Color32::WHITE));

        let stroke = stroke_rounded_aa_mesh(r, Some(22.0), 2.0, 1.0, &|_| Color32::WHITE);
        assert!(stroke.is_valid());
        let max_bound = r.expand(3.0);
        // No miter spikes: every vertex stays tightly within rect + thickness + feather.
        assert!(stroke.vertices.iter().all(|v| max_bound.contains(v.pos)));

        // Textured rounded quad clamps UVs to the requested sub-rect.
        let uv = Rect::from_min_max(Pos2::new(0.25, 0.25), Pos2::new(0.75, 0.75));
        let img = rounded_quad_mesh(r, uv, egui::TextureId::default(), &|_| Color32::WHITE, 12.0, 1.0);
        assert!(img.is_valid());
        assert!(img.vertices.iter().all(|v| {
            v.uv.x >= 0.2499 && v.uv.x <= 0.7501 && v.uv.y >= 0.2499 && v.uv.y <= 0.7501
        }));
    }

    /// A mesh's interpolated vertex alpha at p (the triangle holding it).
    fn mesh_alpha_at(m: &Mesh, p: Pos2) -> Option<f32> {
        mesh_rgba_at(m, p).map(|c| c[3])
    }

    /// A mesh's interpolated (premultiplied) vertex colour at p.
    fn mesh_rgba_at(m: &Mesh, p: Pos2) -> Option<[f32; 4]> {
        for t in m.indices.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|i| m.vertices[t[i] as usize]);
            let d = (b.pos.y - c.pos.y) * (a.pos.x - c.pos.x) + (c.pos.x - b.pos.x) * (a.pos.y - c.pos.y);
            if d.abs() < 1e-9 {
                continue;
            }
            let wa = ((b.pos.y - c.pos.y) * (p.x - c.pos.x) + (c.pos.x - b.pos.x) * (p.y - c.pos.y)) / d;
            let wb = ((c.pos.y - a.pos.y) * (p.x - c.pos.x) + (a.pos.x - c.pos.x) * (p.y - c.pos.y)) / d;
            let wc = 1.0 - wa - wb;
            if wa >= -1e-4 && wb >= -1e-4 && wc >= -1e-4 {
                let ch = |i: usize| {
                    let v = |x: Vertex| x.color.to_array()[i] as f32;
                    wa * v(a) + wb * v(b) + wc * v(c)
                };
                return Some([ch(0), ch(1), ch(2), ch(3)]);
            }
        }
        None
    }

    /// A Border UIStroke's band: outside, centred on or inside the edge
    /// (BorderStrokePosition), moved by BorderOffset, its sharp outer
    /// corners by LineJoinMode, concentric around a UICorner, and a band
    /// wider than the box fills it.
    #[test]
    fn border_stroke_band_by_position_offset_join_and_corner() {
        let r = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(100.0, 50.0));
        let band = |th: f32, shift: f32, join: StrokeJoin, corner: f32, outside: bool| {
            let (inner, outer) = stroke_band(r, corner, th, shift, join, outside);
            let m = stroke_band_mesh(inner, outer, 1.0, true, Color32::WHITE);
            assert!(m.is_valid());
            m
        };
        let on = |m: &Mesh, x: f32, y: f32| mesh_alpha_at(m, Pos2::new(x, y)).is_some_and(|a| a > 250.0);
        let off = |m: &Mesh, x: f32, y: f32| mesh_alpha_at(m, Pos2::new(x, y)).is_none_or(|a| a < 5.0);
        use StrokeJoin::*;

        // Outer, 10 px: wholly outside the box; Round (the default) rounds
        // the outer corner about the box's corner, Bevel cuts it, Miter keeps it.
        let round = band(10.0, 5.0, Round, 0.0, true);
        assert!(on(&round, 60.0, 12.0) && on(&round, 60.0, 78.0) && on(&round, 4.0, 45.0));
        assert!(off(&round, 60.0, 22.0) && off(&round, 60.0, 8.0));
        assert!(on(&round, 3.5, 13.5), "9.2 px from the corner: inside the arc");
        assert!(off(&round, 1.0, 11.0), "12.7 px from the corner: outside the arc");
        let miter = band(10.0, 5.0, Miter, 0.0, true);
        assert!(on(&miter, 1.0, 11.0));
        let bevel = band(10.0, 5.0, Bevel, 0.0, true);
        assert!(on(&bevel, 6.0, 17.0) && off(&bevel, 2.0, 13.0), "cut along |dx| + |dy| = 10");

        // Center: half outside, half inside; the outer corner rounds by 5.
        let center = band(10.0, 0.0, Round, 0.0, true);
        assert!(on(&center, 60.0, 16.0) && on(&center, 60.0, 24.0));
        assert!(off(&center, 60.0, 13.5) && off(&center, 60.0, 26.5));
        assert!(on(&center, 12.0, 22.0), "the inner corner stays sharp");

        // Inner: wholly inside; the box's own corner stays sharp.
        let inner = band(10.0, -5.0, Round, 0.0, false);
        assert!(on(&inner, 60.0, 25.0) && on(&inner, 11.0, 21.0));
        assert!(off(&inner, 60.0, 18.0) && off(&inner, 60.0, 31.5));

        // BorderOffset 8 on a 3 px Outer stroke: a gap, then the band.
        let offset = band(3.0, 1.5 + 8.0, Round, 0.0, true);
        assert!(off(&offset, 60.0, 14.0) && on(&offset, 60.0, 10.5));

        // UICorner 8, Outer 4: rings 8..12 about the corner's centre (18, 28).
        let at = |d: f32| (18.0 - d * std::f32::consts::FRAC_1_SQRT_2, 28.0 - d * std::f32::consts::FRAC_1_SQRT_2);
        let rounded = band(4.0, 2.0, Round, 8.0, true);
        let (x, y) = at(10.0);
        assert!(on(&rounded, x, y));
        let (x, y) = at(6.5);
        assert!(off(&rounded, x, y));
        let (x, y) = at(13.5);
        assert!(off(&rounded, x, y));
        for join in [Bevel, Miter] {
            band(4.0, 2.0, join, 8.0, true);
        }

        // Inner 10 under a UICorner of 20: rings 10..20 about (30, 40).
        let inside = band(10.0, -5.0, Round, 20.0, false);
        let at = |d: f32| (30.0 - d * std::f32::consts::FRAC_1_SQRT_2, 40.0 - d * std::f32::consts::FRAC_1_SQRT_2);
        let (x, y) = at(15.0);
        assert!(on(&inside, x, y));
        let (x, y) = at(21.5);
        assert!(off(&inside, x, y));
        let (x, y) = at(8.5);
        assert!(off(&inside, x, y));

        // Inner 30 on a box 50 tall: no hole left.
        let full = band(30.0, -15.0, Round, 0.0, false);
        assert!(on(&full, 60.0, 45.0) && on(&full, 20.0, 30.0));
    }

    /// A UIGradient cut (a 0.001-wide transparency step moved by Offset,
    /// as health bars use) stays a hard edge at the cut, with or without a
    /// UICorner, instead of fading across the triangles around it.
    #[test]
    fn gradient_cut_stays_hard() {
        use rbx_dom_weak::{types::{NumberSequence, NumberSequenceKeypoint, Vector2}, InstanceBuilder};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let kp = |t: f32, v: f32| NumberSequenceKeypoint::new(t, v, 0.0);
        let g = doc.dom.insert(root, InstanceBuilder::new("UIGradient")
            .with_property("Transparency", NumberSequence {
                keypoints: vec![kp(0.0, 0.0), kp(0.5, 0.0), kp(0.501, 1.0), kp(1.0, 1.0)],
            })
            // Cut at 60% of the bar: Offset = fraction - 0.5.
            .with_property("Offset", Vector2::new(0.1, 0.0)));
        let rect = Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(200.0, 17.0));
        let gr = Grad::new(&doc, g, rect);
        let col = |p: Pos2| rgba([1.0, 0.0, 0.0], 1.0 - gr.at(p).1);
        let white = |_: Pos2| Color32::WHITE;
        let uv = Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV);
        for (name, shape) in [
            ("square", quad_mesh(rect, uv, egui::TextureId::default(), &white, 1)),
            ("rounded", fill_rounded_aa_mesh(rect, 6.0, 1.0, None, egui::TextureId::default(), &white, true)),
        ] {
            let m = gr.mesh(shape, &col);
            for y in [3.0, 8.5, 14.0] {
                // The cut is at x = 120 (0.2 px wide); 1 px either side is
                // fully drawn / fully cut.
                let left = mesh_alpha_at(&m, Pos2::new(119.0, y)).unwrap();
                let right = mesh_alpha_at(&m, Pos2::new(121.0, y)).unwrap();
                assert!(left > 254.0, "{name}: {left} just left of the cut at y {y}");
                assert!(right < 1.0, "{name}: {right} just right of the cut at y {y}");
                let mid = mesh_alpha_at(&m, Pos2::new(60.0, y)).unwrap();
                assert!(mid > 254.0, "{name}: {mid} inside the fill at y {y}");
            }
        }
    }

    /// A gradient that fades colour and transparency together (white to
    /// black while fading out) is cut finer than its keypoints: its
    /// premultiplied colour is their product, which isn't linear between
    /// two vertices, so halfway it is a half-transparent grey, not white.
    #[test]
    fn gradient_colour_and_transparency_fade_together() {
        use rbx_dom_weak::{
            types::{Color3, ColorSequence, ColorSequenceKeypoint, NumberSequence, NumberSequenceKeypoint},
            InstanceBuilder,
        };
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let g = doc.dom.insert(root, InstanceBuilder::new("UIGradient")
            .with_property("Color", ColorSequence {
                keypoints: vec![
                    ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                    ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 0.0)),
                ],
            })
            .with_property("Transparency", NumberSequence {
                keypoints: vec![NumberSequenceKeypoint::new(0.0, 0.0, 0.0), NumberSequenceKeypoint::new(1.0, 1.0, 0.0)],
            }));
        let rect = Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(200.0, 20.0));
        let gr = Grad::new(&doc, g, rect);
        let col = |p: Pos2| {
            let (c, t) = gr.at(p);
            rgba(c, 1.0 - t)
        };
        let white = |_: Pos2| Color32::WHITE;
        let uv = Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV);
        let m = gr.mesh(quad_mesh(rect, uv, egui::TextureId::default(), &white, 1), &col);
        for x in [25.0, 50.0, 100.0, 150.0] {
            let p = Pos2::new(x, 10.0);
            let want = col(p);
            let got = mesh_rgba_at(&m, p).unwrap();
            for (i, w) in want.to_array().iter().enumerate() {
                assert!((got[i] - *w as f32).abs() <= 2.0, "at x {x}: {got:?}, want {want:?}");
            }
        }
    }

    /// Cut gradient meshes match the gradient everywhere inside the shape,
    /// for rotated gradients, Offset, many colour keypoints and a
    /// transparency sequence of its own, square or rounded.
    #[test]
    fn gradient_mesh_matches_gradient() {
        use rbx_dom_weak::{
            types::{Color3, ColorSequence, ColorSequenceKeypoint, NumberSequence, NumberSequenceKeypoint, Vector2},
            InstanceBuilder,
        };
        let colours: Vec<_> = (0..=12)
            .map(|i| {
                let f = i as f32 / 12.0;
                ColorSequenceKeypoint::new(f, Color3::new((f * 7.0).sin().abs(), 1.0 - f, (i % 2) as f32))
            })
            .collect();
        let tr = NumberSequence {
            keypoints: vec![
                NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                NumberSequenceKeypoint::new(0.3, 0.6, 0.0),
                NumberSequenceKeypoint::new(1.0, 0.2, 0.0),
            ],
        };
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(160.0, 48.0));
        let white = |_: Pos2| Color32::WHITE;
        let uv = Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV);
        for rot in [0.0f32, 45.0, 90.0, 200.0] {
            let mut doc = Document::new_place();
            let root = doc.dom.root_ref();
            let g = doc.dom.insert(root, InstanceBuilder::new("UIGradient")
                .with_property("Color", ColorSequence { keypoints: colours.clone() })
                .with_property("Transparency", tr.clone())
                .with_property("Rotation", rot)
                .with_property("Offset", Vector2::new(0.15, -0.1)));
            let gr = Grad::new(&doc, g, rect);
            let col = |p: Pos2| {
                let (c, t) = gr.at(p);
                rgba(c, 1.0 - t)
            };
            for (name, shape) in [
                ("square", quad_mesh(rect, uv, egui::TextureId::default(), &white, 1)),
                ("rounded", fill_rounded_aa_mesh(rect, 8.0, 1.0, None, egui::TextureId::default(), &white, true)),
            ] {
                let m = gr.mesh(shape, &col);
                for i in 0..20 {
                    for j in 0..6 {
                        let p = Pos2::new(rect.left() + 12.0 + i as f32 * 7.0, rect.top() + 6.0 + j as f32 * 7.0);
                        let want = col(p).to_array();
                        let got = mesh_rgba_at(&m, p).unwrap();
                        for k in 0..4 {
                            assert!(
                                (got[k] - want[k] as f32).abs() <= 3.0,
                                "{name} rot {rot} at {p:?}: {got:?}, want {want:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn point_in_zero_size_quad() {
        // A zero-size object (all four corners at one point) is hit nowhere.
        let p = Pos2::new(12.0, 147.3);
        assert!(!point_in_quad(&[p; 4], Pos2::new(480.0, 300.0)));
        assert!(!point_in_quad(&[p; 4], p));

        // A single collapsed dimension is also noninteractive, even on the
        // resulting line or its endpoints. Include rotated and reversed quads.
        for end in [
            Pos2::new(10.0, 0.0),
            Pos2::new(0.0, 10.0),
            Pos2::new(10.0, 10.0),
        ] {
            for q in [
                [Pos2::ZERO, end, end, Pos2::ZERO],
                [Pos2::ZERO, Pos2::ZERO, end, end],
            ] {
                for p in [
                    Pos2::ZERO,
                    end,
                    Pos2::new(end.x * 0.5, end.y * 0.5),
                    Pos2::new(20.0, 3.0),
                ] {
                    assert!(!point_in_quad(&q, p), "quad {q:?} accepted {p:?}");
                }
            }
        }
    }

    /// A ViewportFrame with no CurrentCamera (on a client its Camera never
    /// replicates) renders from its CameraCFrame and CameraFieldOfView
    /// (radians); a camera, when it has one, wins; neither: the identity
    /// at 70°. Every frame renders.
    #[test]
    fn viewport_frame_without_a_camera_renders_from_its_own_cframe() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        use rbx_dom_weak::InstanceBuilder;
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let at = |x: f32| CFrame::new(Vector3::new(x, 2.0, 3.0), Matrix3::identity());
        let bare = d.dom.insert(root, InstanceBuilder::new("ViewportFrame"));
        let mirrored = d.dom.insert(
            root,
            InstanceBuilder::new("ViewportFrame")
                .with_property("CameraCFrame", at(-80.0))
                .with_property("CameraFieldOfView", 20f32.to_radians()),
        );
        let cam = d.dom.insert(mirrored, InstanceBuilder::new("Camera").with_property("CFrame", at(5.0)).with_property("FieldOfView", 40f32));
        let req = |d: &Document, r| vf_request_for(d, r, [10, 10]).unwrap();
        let r = req(&d, mirrored);
        assert!((r.cam.pos - Vec3::new(-80.0, 2.0, 3.0)).length() < 1e-5 && (r.fov_y - 20f32.to_radians()).abs() < 1e-6, "{r:?}");
        let r = req(&d, bare);
        assert!(r.cam.pos == Vec3::ZERO && r.cam.rot == glam::Mat3::IDENTITY && (r.fov_y - 70f32.to_radians()).abs() < 1e-6, "{r:?}");
        d.dom.get_by_ref_mut(mirrored).unwrap().properties.insert("CurrentCamera".into(), Variant::Ref(cam));
        let r = req(&d, mirrored);
        assert!((r.cam.pos - Vec3::new(5.0, 2.0, 3.0)).length() < 1e-5 && (r.fov_y - 40f32.to_radians()).abs() < 1e-6, "{r:?}");
    }
}

#[cfg(test)]
mod calibrate {
    /// Prints egui's width for Roblox's measured strings (TextService:GetTextSize
    /// in Studio: "START GAME" Oswald 14 → 46×14, 18 → 58×18, 24 → 78×24, 32 → 104×32).
    #[test]
    fn oswald_width() {
        let path = rustudio_core::assets::content_dir().join("fonts/Oswald-Regular.ttf");
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let ctx = egui::Context::default();
        let mut defs = egui::FontDefinitions::default();
        defs.font_data.insert(
            "oswald".into(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        defs.families.insert(
            egui::FontFamily::Name("oswald".into()),
            vec!["oswald".into()],
        );
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for s in [14.0f32, 18.0, 24.0, 32.0] {
                let g = ui.ctx().fonts_mut(|f| {
                    f.layout_job(egui::text::LayoutJob::simple_singleline(
                        "START GAME".into(),
                        egui::FontId::new(s, egui::FontFamily::Name("oswald".into())),
                        egui::Color32::WHITE,
                    ))
                });
                println!("CAL oswald {s}: {:.2} x {:.2}", g.size().x, g.size().y);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn fallback_color_emoji_and_bidi_metrics() {
        let ss_path = rustudio_core::assets::content_dir().join("fonts/SourceSansPro-Regular.ttf");
        let Ok(ss_bytes) = std::fs::read(&ss_path) else {
            return;
        };
        let ctx = egui::Context::default();
        let mut defs = egui::FontDefinitions::default();
        defs.font_data.insert(
            "ss".into(),
            std::sync::Arc::new(egui::FontData::from_owned(ss_bytes)),
        );
        let mut fam_list = vec!["ss".to_string()];
        for (i, bytes) in super::fallback_fonts().iter().enumerate() {
            let key = format!("rbx:fallback{i}");
            defs.font_data
                .insert(key.clone(), std::sync::Arc::new(super::fallback_font_data(bytes)));
            fam_list.push(key);
        }
        let fam = egui::FontFamily::Name("ss".into());
        defs.families.insert(fam.clone(), fam_list);
        ctx.set_fonts(defs);

        let mut output = ctx.run_ui(Default::default(), |ui| {
            let line = ui.ctx().fonts_mut(|f| f.row_height(&egui::FontId::new(100.0, fam.clone()))) / 100.0;
            let em = rustudio_core::mech::GUI_FONT_EM_PER_TEXT_SIZE / line.max(0.5);
            let font_id = egui::FontId::new(24.0 * em, fam.clone());

            // 1. Color emoji (COLR/CPAL) rasterize as color glyphs and match Studio's exact 21px width at 24px.
            for sample in ["🏆", "🛒", "🎟", "❤️", "👨‍👩‍👧‍👦", "🇺🇸", "1️⃣"] {
                let mut f = egui::TextFormat::simple(font_id.clone(), egui::Color32::from_rgb(255, 70, 70));
                f.studio_text_size = Some(24.0);
                f.line_height = Some(24.0);
                let mut job = egui::text::LayoutJob::default();
                job.append(sample, 0.0, f);
                job.round_output_to_gui = false;
                let g = ui.ctx().fonts_mut(|fo| fo.layout_job(job));
                let w = g.rect.width().ceil();
                assert_eq!(w, 21.0, "{sample:?} width={w} (Studio=21)");
                let row = &g.rows[0].row;
                assert!(
                    !row.visuals.color_glyph_vertex_starts.is_empty(),
                    "{sample:?} should render as a COLR color glyph"
                );
                // Color glyph vertex must be white (un-tinted), not red (255, 70, 70).
                let v0 = row.visuals.mesh.vertices[row.visuals.color_glyph_vertex_starts[0] as usize];
                assert_eq!(v0.color, egui::Color32::WHITE, "{sample:?} color glyph was tinted");
            }

            // 2. Hebrew + Latin RTL paragraph visually reorders "שלום עולם Hello 42" -> "Hello 42" on left.
            let mut f = egui::TextFormat::simple(font_id.clone(), egui::Color32::WHITE);
            f.studio_text_size = Some(24.0);
            f.line_height = Some(24.0);
            let mut job = egui::text::LayoutJob::default();
            job.append("שלום עולם Hello 42", 0.0, f);
            job.round_output_to_gui = false;
            let g = ui.ctx().fonts_mut(|fo| fo.layout_job(job));
            let first_chr = g.rows[0].row.glyphs.first().map(|gl| gl.chr);
            assert_eq!(first_chr, Some('H'), "RTL paragraph should place 'Hello 42' on the left");
        });
        output.textures_delta.clear();
    }
}

/// Faces the GUI walk has drawn text with (font -> egui family, em per
/// TextSize), and its egui context: what `text_bounds_now` measures with.
pub type FaceKey = (String, u32, bool);
static TEXT_CTX: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();
static TEXT_FACES: std::sync::Mutex<Option<HashMap<FaceKey, (FontFamily, f32)>>> = std::sync::Mutex::new(None);
/// OpenType GSUB Type-4 ligatures (e.g. BuilderIcons `"tilt"` -> U+F200) per egui font family name.
static FONT_LIGATURES: std::sync::Mutex<Option<HashMap<String, HashMap<String, char>>>> = std::sync::Mutex::new(None);

fn parse_ttf_ligatures(data: &[u8]) -> Option<HashMap<String, char>> {
    let u16be = |off: usize| -> Option<u16> { Some(u16::from_be_bytes([*data.get(off)?, *data.get(off + 1)?])) };
    let i16be = |off: usize| -> Option<i16> { Some(i16::from_be_bytes([*data.get(off)?, *data.get(off + 1)?])) };
    let u32be = |off: usize| -> Option<u32> {
        Some(u32::from_be_bytes([*data.get(off)?, *data.get(off + 1)?, *data.get(off + 2)?, *data.get(off + 3)?]))
    };
    let num_tables = u16be(4)? as usize;
    let mut cmap_off = None;
    let mut gsub_off = None;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = data.get(rec..rec + 4)?;
        let off = u32be(rec + 8)? as usize;
        if tag == b"cmap" { cmap_off = Some(off); }
        else if tag == b"GSUB" { gsub_off = Some(off); }
    }
    let (c_off, g_off) = (cmap_off?, gsub_off?);
    // Parse cmap format 4 to build glyph_id -> char
    let n_sub = u16be(c_off + 2)? as usize;
    let mut g2c: HashMap<u16, char> = HashMap::new();
    for i in 0..n_sub {
        let sub_off = u32be(c_off + 4 + i * 8 + 4)? as usize;
        let so = c_off + sub_off;
        if u16be(so)? != 4 { continue; }
        let seg_count = (u16be(so + 6)? / 2) as usize;
        let end_base = so + 14;
        let start_base = end_base + seg_count * 2 + 2;
        let delta_base = start_base + seg_count * 2;
        let ro_base = delta_base + seg_count * 2;
        for s in 0..seg_count {
            let ec = u16be(end_base + s * 2)?;
            if ec == 0xFFFF { continue; }
            let sc = u16be(start_base + s * 2)?;
            let dl = i16be(delta_base + s * 2)? as i32;
            let ro = u16be(ro_base + s * 2)? as usize;
            for cp in sc..=ec {
                let gid = if ro == 0 {
                    ((cp as i32 + dl) & 0xFFFF) as u16
                } else {
                    let ptr = ro_base + s * 2 + ro + (cp - sc) as usize * 2;
                    let raw = u16be(ptr)?;
                    if raw == 0 { 0 } else { ((raw as i32 + dl) & 0xFFFF) as u16 }
                };
                if gid != 0 {
                    if let Some(ch) = char::from_u32(cp as u32) {
                        g2c.entry(gid).or_insert(ch);
                    }
                }
            }
        }
    }
    // Parse GSUB LookupList -> Type 4 (LigatureSubst)
    let ll_off = g_off + u16be(g_off + 8)? as usize;
    let n_lookups = u16be(ll_off)? as usize;
    let mut ligs: HashMap<String, char> = HashMap::new();
    for i in 0..n_lookups {
        let lo = ll_off + u16be(ll_off + 2 + i * 2)? as usize;
        let ltype = u16be(lo)?;
        if ltype != 4 { continue; }
        let n_st = u16be(lo + 4)? as usize;
        for j in 0..n_st {
            let so = lo + u16be(lo + 6 + j * 2)? as usize;
            let cov_off = so + u16be(so + 2)? as usize;
            let cov_fmt = u16be(cov_off)?;
            let mut cov = Vec::new();
            if cov_fmt == 1 {
                let n = u16be(cov_off + 2)? as usize;
                for k in 0..n { cov.push(u16be(cov_off + 4 + k * 2)?); }
            } else if cov_fmt == 2 {
                let n = u16be(cov_off + 2)? as usize;
                for k in 0..n {
                    let a = u16be(cov_off + 4 + k * 6)?;
                    let b = u16be(cov_off + 6 + k * 6)?;
                    for g in a..=b { cov.push(g); }
                }
            }
            let n_ls = u16be(so + 4)? as usize;
            for (ci, &first_gid) in cov.iter().take(n_ls).enumerate() {
                let lso = so + u16be(so + 6 + ci * 2)? as usize;
                let n_l = u16be(lso)? as usize;
                for li in 0..n_l {
                    let ligo = lso + u16be(lso + 2 + li * 2)? as usize;
                    let lig_gid = u16be(ligo)?;
                    let cc = u16be(ligo + 2)? as usize;
                    let Some(&lig_ch) = g2c.get(&lig_gid) else { continue };
                    let mut seq = String::with_capacity(cc);
                    let mut ok = true;
                    if let Some(&ch0) = g2c.get(&first_gid) {
                        seq.push(ch0);
                    } else {
                        ok = false;
                    }
                    for ci2 in 0..cc.saturating_sub(1) {
                        let g = u16be(ligo + 4 + ci2 * 2)?;
                        if let Some(&ch) = g2c.get(&g) { seq.push(ch); } else { ok = false; break; }
                    }
                    if ok && !seq.is_empty() {
                        ligs.insert(seq, lig_ch);
                    }
                }
            }
        }
    }
    (!ligs.is_empty()).then_some(ligs)
}

fn register_font_ligatures(family_name: &str, bytes: &[u8]) {
    let Some(ligs) = parse_ttf_ligatures(bytes) else { return };
    let mut guard = FONT_LIGATURES.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(family_name.to_string(), ligs);
}

pub(super) fn apply_font_ligatures<'a>(family: &FontFamily, text: &'a str) -> Cow<'a, str> {
    let FontFamily::Name(name) = family else { return Cow::Borrowed(text) };
    let guard = FONT_LIGATURES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ligs) = guard.as_ref().and_then(|m| m.get(name.as_ref())) else {
        return Cow::Borrowed(text);
    };
    if let Some(&ch) = ligs.get(text) {
        return Cow::Owned(ch.to_string());
    }
    Cow::Borrowed(text)
}

pub fn legacy_face_key(enum_name: &str) -> FaceKey {
    legacy_font(enum_name)
}

pub fn normalize_face_key(family: &str, weight: u32, italic: bool) -> FaceKey {
    (crate::font_enum::drawn_family(family), weight, italic)
}

/// Standalone measure-only `Fonts` backed by Studio's local content fonts +
/// fallback chain, used by `measure_text_string` / `text_bounds_now` when a
/// requested face has not yet been registered in `TEXT_FACES` (or before the
/// first GUI frame).
struct StandaloneFonts {
    defs: egui::FontDefinitions,
    fonts: egui::epaint::text::Fonts,
    fallback_keys: Vec<String>,
    faces: HashMap<std::path::PathBuf, FontFamily>,
}

static STANDALONE_FONTS: std::sync::Mutex<Option<StandaloneFonts>> = std::sync::Mutex::new(None);

fn local_face_bytes(family_json: &str, weight: u32, italic: bool) -> Option<(String, Vec<u8>)> {
    let raw = rustudio_core::assets::read_local_bytes(family_json, None)?;
    let j: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let mut best: Option<(u32, String, Vec<u8>)> = None;
    for f in j.get("faces")?.as_array()? {
        let id = f.get("assetId")?.as_str()?;
        if !id.starts_with("rbxasset://") {
            continue;
        }
        let Some(bytes) = rustudio_core::assets::read_local_bytes(id, None) else {
            continue;
        };
        let w = f.get("weight")?.as_u64()? as u32;
        let it = f.get("style")?.as_str()? == "italic";
        let cost = w.abs_diff(weight) + if it != italic { 1000 } else { 0 };
        if best.as_ref().is_none_or(|(c, _, _)| cost < *c) {
            best = Some((cost, id.to_string(), bytes.as_ref().clone()));
        }
    }
    best.map(|(_, id, b)| (id, b))
}

impl StandaloneFonts {
    fn new() -> Self {
        let mut defs = egui::FontDefinitions::empty();
        let mut fallback_keys = Vec::new();
        for (i, bytes) in fallback_fonts().iter().enumerate() {
            let key = format!("rbx:fallback{i}");
            defs.font_data.insert(key.clone(), std::sync::Arc::new(fallback_font_data(bytes)));
            fallback_keys.push(key);
        }
        let mut fonts = egui::epaint::text::Fonts::new(egui::epaint::text::TextOptions::default(), defs.clone());
        fonts.set_measure_only(true);
        Self { defs, fonts, fallback_keys, faces: HashMap::new() }
    }

    fn ensure_face(&mut self, font: &FaceKey) -> Option<FontFamily> {
        let (id, bytes) = local_face_bytes(&font.0, font.1, font.2)
            .or_else(|| local_face_bytes("rbxasset://fonts/families/SourceSansPro.json", 400, false))?;
        let key = std::path::PathBuf::from(&id);
        if let Some(fam) = self.faces.get(&key) {
            return Some(fam.clone());
        }
        let name = format!("rbx:local:{id}");
        register_font_ligatures(&name, &bytes);
        let fam = FontFamily::Name(name.clone().into());
        self.defs.font_data.insert(name.clone(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        let mut chain = Vec::with_capacity(1 + self.fallback_keys.len());
        chain.push(name);
        chain.extend(self.fallback_keys.iter().cloned());
        self.defs.families.insert(fam.clone(), chain);
        self.fonts = egui::epaint::text::Fonts::new(egui::epaint::text::TextOptions::default(), self.defs.clone());
        self.fonts.set_measure_only(true);
        self.faces.insert(key, fam.clone());
        Some(fam)
    }
}

fn build_measure_job(
    text: &str,
    ts: f32,
    line_height: f32,
    scale: f32,
    legacy_scale: f32,
    wrap: f32,
    rich: bool,
    font: &FaceKey,
    mut resolve_fam: impl FnMut(&FaceKey) -> (FontFamily, f32),
) -> (egui::text::LayoutJob, bool) {
    let mut job = egui::text::LayoutJob::default();
    let mut has_custom_size = false;
    if rich {
        let runs = rich_runs(text);
        let base = resolve_fam(font);
        let bold_face = font.1 >= 600;
        let italic_face = font.2;
        let bold_fam = if !bold_face && runs.iter().any(|r| r.bold && !r.italic) {
            Some(resolve_fam(&(font.0.clone(), 700, font.2)))
        } else {
            None
        };
        let italic_fam = if !italic_face && runs.iter().any(|r| r.italic && !r.bold) {
            Some(resolve_fam(&(font.0.clone(), font.1, true)))
        } else {
            None
        };
        let bold_italic_fam = if !(bold_face && italic_face) && runs.iter().any(|r| r.bold && r.italic) {
            Some(resolve_fam(&(font.0.clone(), 700, true)))
        } else {
            None
        };
        for run in &runs {
            if run.size.is_some() {
                has_custom_size = true;
            }
            let rs = run.size.map(|s| s * scale * legacy_scale).unwrap_or(ts).max(1.0);
            let (fam, em) = match (run.bold, run.italic) {
                (true, true) => bold_italic_fam
                    .as_ref()
                    .or(bold_fam.as_ref())
                    .or(italic_fam.as_ref())
                    .unwrap_or(&base),
                (true, false) => bold_fam.as_ref().unwrap_or(&base),
                (false, true) => italic_fam.as_ref().unwrap_or(&base),
                (false, false) => &base,
            };
            let shaped = apply_font_ligatures(fam, &run.text);
            let mut f = egui::TextFormat::simple(egui::FontId::new(rs * *em, fam.clone()), Color32::WHITE);
            f.studio_text_size = Some(rs);
            f.line_height = Some(rs * line_height);
            job.append(shaped.as_ref(), 0.0, f);
        }
    } else {
        let (fam, em) = resolve_fam(font);
        let shaped = apply_font_ligatures(&fam, text);
        let mut f = egui::TextFormat::simple(egui::FontId::new(ts * em, fam), Color32::WHITE);
        f.studio_text_size = Some(ts);
        f.line_height = Some(ts * line_height);
        job.append(shaped.as_ref(), 0.0, f);
    }
    job.wrap.max_width = wrap;
    job.keep_trailing_whitespace = true;
    job.round_output_to_gui = false;
    (job, has_custom_size)
}

/// Measures `text` for TextService:GetTextSize / GetTextBoundsAsync using the
/// same egui font faces and LayoutJob as the GUI walk.
pub fn measure_text_string(text: &str, text_size: f32, font: &FaceKey, frame_w: f32, rich: bool) -> [f32; 2] {
    let legacy_scale = legacy_text_scale(font);
    let ts = text_size.max(1.0) * legacy_scale;
    if text.is_empty() || (rich && content_text(text).is_empty()) {
        return [0.0, ts.ceil()];
    }
    let wrap = if frame_w > 0.0 && frame_w.is_finite() { frame_w } else { f32::INFINITY };
    // Prefer an exact face already registered in the GUI walk (covers cloud fonts).
    if let Some((ctx, base_fam, base_em)) = exact_text_face(font) {
        let (job, has_custom_size) = build_measure_job(
            text, ts, 1.0, 1.0, legacy_scale, wrap, rich, font,
            |fk| exact_text_face(fk).map(|(_, f, e)| (f, e)).unwrap_or_else(|| (base_fam.clone(), base_em)),
        );
        let g = measured_layout(ctx, job);
        let h = if has_custom_size { g.rect.height().ceil() } else { walk::text_rows_height(g.rows.len(), ts, 1.0).ceil() };
        return [g.rect.width().ceil(), h];
    }
    // Load the exact Studio local font face on demand (also works before the first GUI frame).
    {
        let mut guard = STANDALONE_FONTS.lock().unwrap_or_else(|e| e.into_inner());
        let sf = guard.get_or_insert_with(StandaloneFonts::new);
        if let Some(base_fam) = sf.ensure_face(font) {
            let (job, has_custom_size) = build_measure_job(
                text, ts, 1.0, 1.0, legacy_scale, wrap, rich, font,
                |fk| (sf.ensure_face(fk).unwrap_or_else(|| base_fam.clone()), 1.0),
            );
            let g = sf.fonts.with_pixels_per_point(1.0).layout_job(job);
            let h = if has_custom_size { g.rect.height().ceil() } else { walk::text_rows_height(g.rows.len(), ts, 1.0).ceil() };
            return [g.rect.width().ceil(), h];
        }
    }
    if let Some((ctx, family, em)) = text_face(font) {
        let (job, has_custom_size) = build_measure_job(
            text, ts, 1.0, 1.0, legacy_scale, wrap, rich, font,
            |_| (family.clone(), em),
        );
        let g = measured_layout(ctx, job);
        let h = if has_custom_size { g.rect.height().ceil() } else { walk::text_rows_height(g.rows.len(), ts, 1.0).ceil() };
        return [g.rect.width().ceil(), h];
    }
    // Pre-first-frame fallback (when no Studio content folder is present).
    let plain = if rich { Cow::Owned(content_text(text)) } else { Cow::Borrowed(text) };
    let char_w = ts * 0.52;
    let max_w = wrap;
    let mut best_w = 0.0f32;
    let mut lines = 0u32;
    for raw_line in plain.split('\n') {
        let w = raw_line.chars().count() as f32 * char_w;
        if w <= max_w {
            best_w = best_w.max(w);
            lines += 1;
        } else {
            best_w = best_w.max(max_w);
            lines += (w / max_w).ceil().max(1.0) as u32;
        }
    }
    [best_w.ceil(), (lines.max(1) as f32 * ts).ceil()]
}

pub(super) fn note_text_face(ctx: &egui::Context, font: &FaceKey, family: &FontFamily, em: f32) {
    let _ = TEXT_CTX.set(ctx.clone());
    let mut m = TEXT_FACES.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(HashMap::new);
    if (*family != FontFamily::Proportional || !m.contains_key(font)) && m.get(font).is_none_or(|(f, e)| f != family || *e != em) {
        m.insert(font.clone(), (family.clone(), em));
        FACES_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Faces registered for reads (`TEXT_FACES`) changed this many times.
static FACES_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Moves whenever a read's text measurement may come out differently for
/// the same object: fonts added, another pixels per point (`MEASURE_GEN`),
/// or another face registered for a font (`FACES_GEN`). (Both only grow,
/// so their sum moves when either does.)
pub(crate) fn text_measure_gen() -> u64 {
    use std::sync::atomic::Ordering;
    MEASURE_GEN.load(Ordering::Acquire).wrapping_add(FACES_GEN.load(Ordering::Acquire))
}

/// Galleys laid out for reads outside the GUI walk (TextBounds, TextFits,
/// AutomaticSize, TextService:GetTextSize), by their job. egui's own cache
/// keeps only what its last pass used (epaint `GalleyCache::flush_cache`),
/// so a script polling the same labels laid each one out again on every
/// read, under the drawing thread's context lock. An entry counts while
/// the fonts and pixels per point are those it was laid out with
/// (`MEASURE_GEN`).
static MEASURED: std::sync::Mutex<Option<HashMap<u64, (u64, Arc<egui::Galley>)>>> = std::sync::Mutex::new(None);
static MEASURE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// A font was added: it takes effect at the context's next pass.
static FONTS_ADDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MEASURE_PPP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Entries kept before the cache starts over (a bound on its memory, not a
/// behaviour: a miss lays the text out as before).
const MEASURED_MAX: usize = 4096;

/// `ctx.fonts_mut(|f| f.layout_job(job))` for a read outside the walk.
fn measured_layout(ctx: &egui::Context, mut job: egui::text::LayoutJob) -> Arc<egui::Galley> {
    use std::sync::atomic::Ordering;
    // Defense-in-depth: if `ctx.set_fonts(...)` replaced egui's font definitions
    // before dynamically registered `rbx:*` families were re-added, never pass an
    // unbound `FontFamily::Name` into epaint (which panics in `FontsImpl::font`).
    let has_named = job.sections.iter().any(|s| matches!(s.format.font_id.family, FontFamily::Name(_)));
    if has_named {
        ctx.fonts(|f| {
            let defs = f.definitions();
            for sec in &mut job.sections {
                if matches!(sec.format.font_id.family, FontFamily::Name(_))
                    && !defs.families.contains_key(&sec.format.font_id.family)
                {
                    sec.format.font_id.family = FontFamily::Proportional;
                }
            }
        });
    }
    let key = egui::epaint::util::hash(&job);
    let generation = MEASURE_GEN.load(Ordering::Acquire);
    {
        let m = MEASURED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((g, galley)) = m.as_ref().and_then(|m| m.get(&key)) {
            if *g == generation {
                return galley.clone();
            }
        }
    }
    let galley = ctx.fonts_mut(|fo| fo.layout_job(job));
    let mut m = MEASURED.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(HashMap::new);
    if m.len() >= MEASURED_MAX {
        m.clear();
    }
    m.insert(key, (generation, galley.clone()));
    galley
}

/// Drops cached measured text galleys under mobile/iOS memory pressure or on Play stop.
pub fn clear_measured_cache() {
    if let Ok(mut m) = MEASURED.lock() {
        if let Some(map) = m.as_mut() {
            map.clear();
        }
    }
}

/// Bumped whenever `ctx.set_fonts(...)` replaces egui's font definitions and
/// clears dynamically added `rbx:*` families.
static FONT_RESET_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Fonts were added to the text context: what was measured before, and
/// until its next pass puts them to use, is measured again.
pub(super) fn text_fonts_changed() {
    MEASURE_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    FONTS_ADDED.store(true, std::sync::atomic::Ordering::Release);
}

/// Called after `ctx.set_fonts(...)` replaces all font definitions: drops cached
/// `rbx:*` family references from `TEXT_FACES` and signals `Gui::family` to
/// re-register dynamic Roblox fonts on the next frame.
pub(super) fn text_fonts_reset() {
    FONT_RESET_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    {
        let mut m = TEXT_FACES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = m.as_mut() {
            map.retain(|_, (fam, _)| !matches!(fam, FontFamily::Name(n) if n.starts_with("rbx:")));
        }
    }
    FACES_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    text_fonts_changed();
}

/// Once a frame on the drawing thread, inside the context's pass: fonts
/// added since the last pass, or another pixels per point, start the
/// measurement cache over. (While the GUI isn't drawn nothing adds fonts.)
pub(super) fn note_text_pass(ctx: &egui::Context) {
    use std::sync::atomic::Ordering;
    if TEXT_CTX.get().is_none_or(|t| t != ctx) {
        return;
    }
    static MEASURE_ATLAS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ppp = ctx.pixels_per_point().to_bits();
    let ppp_changed = MEASURE_PPP.swap(ppp, Ordering::AcqRel) != ppp;
    let atlas_gen = ctx.fonts(|f| f.font_atlas_generation());
    let atlas_changed = MEASURE_ATLAS_GEN.swap(atlas_gen, Ordering::AcqRel) != atlas_gen;
    if FONTS_ADDED.swap(false, Ordering::AcqRel) || ppp_changed || atlas_changed {
        MEASURE_GEN.fetch_add(1, Ordering::AcqRel);
    }
}

/// TextBounds of a text object that wasn't drawn with its current text or
/// box (`size`, its AbsoluteSize): Studio measures on the read, so a script
/// reading it right after the object appeared (the title templates'
/// EmitterSize scripts) gets the text's size, not a guess. Measured like the
/// walk does (TextScaled fitted to the box, wrapping, UITextSizeConstraint),
/// with the face the walk last used for this font, else the default face.
/// None before the GUI has drawn any text.
pub fn text_bounds_now(d: &Document, r: Ref, size: [f32; 2], ui_scale: f32) -> Option<[f32; 2]> {
    let _styled = enter_styled(d.id);
    let ctx = TEXT_CTX.get()?;
    let font = font_of(d, r);
    let (family, em) = {
        let m = TEXT_FACES.lock().unwrap_or_else(|e| e.into_inner());
        let m = m.as_ref()?;
        match m.get(&font) {
            Some(f) => f.clone(),
            None => m
                .iter()
                .find(|(_, (f, _))| *f == FontFamily::Proportional)
                .or_else(|| m.iter().next())
                .map(|(_, f)| f.clone())?,
        }
    };
    let text = text_prop(d, r, "Text");
    let rich = boolp(d, r, "RichText", false);
    let wrapped = boolp(d, r, "TextWrapped", false);
    let scaled = boolp(d, r, "TextScaled", false);
    let line_height = num(d, r, "LineHeight", 1.0);
    let tsc = child_of_class(d, r, "UITextSizeConstraint");
    let legacy_scale = legacy_text_scale(&font);
    let mut ts = num(d, r, "TextSize", 14.0) * ui_scale * legacy_scale;
    if !scaled {
        if let Some(c) = tsc {
            ts = walk::constrain_font_size(ts, num(d, c, "MinTextSize", 1.0) * ui_scale, num(d, c, "MaxTextSize", 100.0) * ui_scale);
        }
    }
    if text.is_empty() || (rich && content_text(&text).is_empty()) {
        return Some([0.0, ts]);
    }
    let layout = |ts: f32, wrap: bool| {
        let max_w = if wrap { size[0].max(1.0) } else { f32::INFINITY };
        let (job, has_custom_size) = build_measure_job(
            &text, ts, line_height, ui_scale, legacy_scale, max_w, rich, &font,
            |fk| exact_text_face(fk).map(|(_, f, e)| (f, e)).unwrap_or_else(|| (family.clone(), em)),
        );
        (measured_layout(ctx, job), has_custom_size)
    };
    if scaled {
        let max = tsc.map(|c| num(d, c, "MaxTextSize", 100.0)).unwrap_or(100.0).min(100.0) * ui_scale.max(1.0);
        let mut lo = 1i32;
        let mut hi = (max.floor().max(1.0) as i32) + 1;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            let (g, _) = layout(mid as f32, true);
            let h = walk::text_rows_height(g.rows.len(), mid as f32, line_height);
            if !walk::has_mid_word_break(&g) && g.size().x <= size[0] + 0.5 && h <= size[1] + 0.5 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        ts = lo as f32;
        if let Some(c) = tsc {
            ts = ts.max(num(d, c, "MinTextSize", 1.0) * ui_scale);
        }
    }
    let (g, has_custom_size) = layout(ts, wrapped || scaled);
    let h = if has_custom_size && (line_height - 1.0).abs() < 1e-4 {
        g.rect.height().ceil()
    } else {
        walk::text_rows_height(g.rows.len(), ts, line_height)
    };
    Some([g.rect.width().ceil(), h])
}

/// Exact face registered by the GUI walk for `font`.
fn exact_text_face(font: &FaceKey) -> Option<(&'static egui::Context, FontFamily, f32)> {
    let ctx = TEXT_CTX.get()?;
    let m = TEXT_FACES.lock().unwrap_or_else(|e| e.into_inner());
    let (family, em) = m.as_ref()?.get(font)?.clone();
    Some((ctx, family, em))
}

/// The face the walk last drew `font` with (else its default face), and
/// the egui context it measures with: None before any text was drawn.
fn text_face(font: &FaceKey) -> Option<(&'static egui::Context, FontFamily, f32)> {
    let ctx = TEXT_CTX.get()?;
    let m = TEXT_FACES.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.as_ref()?;
    let (family, em) = match m.get(font) {
        Some(f) => f.clone(),
        None => m
            .iter()
            .find(|(_, (f, _))| *f == FontFamily::Proportional)
            .or_else(|| m.iter().next())
            .map(|(_, f)| f.clone())?,
    };
    Some((ctx, family, em))
}

/// `Walk::measure_text` outside the walk, with the walk's faces.
struct FaceText;

impl walk::AutoText for FaceText {
    fn measure_text(&mut self, d: &Document, r: Ref, wrap: f32, scale: f32) -> egui::Vec2 {
        let mut text = text_prop(d, r, "Text");
        if text.is_empty() && d.class_of(r).is_some_and(|c| c == "TextBox") {
            text = text_prop(d, r, "PlaceholderText");
        }
        let rich = boolp(d, r, "RichText", false);
        let font = font_of(d, r);
        let legacy_scale = legacy_text_scale(&font);
        let mut size = num(d, r, "TextSize", 14.0) * scale * legacy_scale;
        if let Some(c) = child_of_class(d, r, "UITextSizeConstraint") {
            size = walk::constrain_font_size(
                size,
                num(d, c, "MinTextSize", 1.0) * scale,
                num(d, c, "MaxTextSize", 100.0) * scale,
            );
        }
        if text.is_empty() || (rich && content_text(&text).is_empty()) {
            return egui::vec2(0.0, size);
        }
        let Some((ctx, family, em)) = text_face(&font) else { return egui::vec2(0.0, size) };
        let lh = num(d, r, "LineHeight", 1.0);
        let (job, has_custom_size) = build_measure_job(
            &text, size, lh, scale, legacy_scale, wrap.max(1.0), rich, &font,
            |fk| exact_text_face(fk).map(|(_, f, e)| (f, e)).unwrap_or_else(|| (family.clone(), em)),
        );
        let g = measured_layout(ctx, job);
        let h = if has_custom_size && (lh - 1.0).abs() < 1e-4 {
            g.rect.height().ceil()
        } else {
            walk::text_rows_height(g.rows.len(), size, lh)
        };
        egui::vec2(g.rect.width().ceil(), h)
    }
}

/// Slots in a single list or grid, in coordinates relative to the parent content origin.
pub(crate) fn layout_slots(
    d: &Document,
    parent: Ref,
    size: [f32; 2],
    scale: f32,
) -> (HashMap<Ref, Rect>, Vec<(Ref, GuiBox)>) {
    let _styled = enter_styled(d.id);
    let mut gui = Gui::default();
    let ctx = egui::Context::default();
    let cam = Camera::default();
    let mut store = AssetStore::default();
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(size[0], size[1]));
    let mut input = DrawIn {
        render_state: None, doc: d, cam: &cam, rect, store: &mut store,
        doc_dir: None, playing: false, fixed_step: true, roots: Roots::View,
    };
    let mut walk = walk::Walk {
        gui: &mut gui, ctx: &ctx, input: &mut input, items: Vec::new(),
        hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false,
        abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: parent, rec: Vec::new(),
        replaying: 0, table_cells: HashMap::new(),
    };
    let slots = walk.place_children(parent, rect, scale, true);
    (slots, walk.boxes)
}

/// Grows the requested axes from a resolved box, including a grid cell.
pub(crate) fn grow_axes(d: &Document, r: Ref, size: [f32; 2], scale: f32, auto: u32, room: f32) -> [f32; 2] {
    let _styled = enter_styled(d.id);
    let mut sizer = walk::Sizer::new(d, FaceText);
    let c = sizer.content_size_in(r, egui::vec2(size[0], size[1]), scale, auto, 0, room);
    [
        if auto & 1 != 0 { size[0].max(c.x) } else { size[0] },
        if auto & 2 != 0 { size[1].max(c.y) } else { size[1] },
    ]
}

/// An AutomaticSize object's `size` (from its Size in a `parent` content
/// box) grown to hold its content, for a script reading AbsoluteSize before
/// the GUI walk has laid it out (Studio's ProximityPrompt reads its
/// AutomaticSize X frame two RenderSteppeds after building it: with the Play
/// worker the walk's boxes reach scripts a step later, and it read 0).
/// The walk's rules (`walk::Sizer`) with the text faces available to scripts.
pub fn auto_grow_now(d: &Document, r: Ref, size: [f32; 2], parent: [f32; 2], position: [f32; 2], scale: f32) -> Option<[f32; 2]> {
    let _styled = enter_styled(d.id);
    let auto = enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0);
    Some(grow_axes(d, r, size, scale, auto, parent[0] - position[0]))
}

/// Tests: lets reads measure text as if the walk had drawn some with
/// egui's default face.
#[cfg(test)]
pub(crate) fn prime_text_measure() {
    let ctx = TEXT_CTX.get_or_init(egui::Context::default).clone();
    ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
    let line = ctx.fonts_mut(|f| f.row_height(&egui::FontId::new(100.0, FontFamily::Proportional))) / 100.0;
    let em = rustudio_core::mech::GUI_FONT_EM_PER_TEXT_SIZE / line.max(0.5);
    let mut m = TEXT_FACES.lock().unwrap_or_else(|e| e.into_inner());
    let faces = m.get_or_insert_with(HashMap::new);
    if !faces.contains_key(&(String::new(), 0, false)) {
        faces.insert((String::new(), 0, false), (FontFamily::Proportional, em));
        FACES_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// What RichText leaves of a string once its tags are gone (ContentText).
pub fn content_text(src: &str) -> String {
    rich_runs(src).into_iter().map(|r| r.text).collect()
}

#[cfg(test)]
mod unbound_font_tests {
    use super::*;

    #[test]
    fn measured_layout_falls_back_when_rbx_font_family_is_unbound() {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        let mut job = egui::text::LayoutJob::default();
        job.append(
            "Hello",
            0.0,
            egui::TextFormat::simple(
                egui::FontId::new(14.0, FontFamily::Name("rbx:rbxasset://fonts/BuilderSans-Bold.otf".into())),
                egui::Color32::WHITE,
            ),
        );
        let galley = measured_layout(&ctx, job);
        assert!(galley.rect.width() > 0.0);
    }
}

#[cfg(test)]
mod ui_fix_tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rbx_dom_weak::types::{Color3, ColorSequence, ColorSequenceKeypoint, NumberSequence, NumberSequenceKeypoint};

    #[test]
    fn styled_by_doc_isolates_concurrent_documents() {
        let mut doc_a = Document::new_place();
        let mut doc_b = Document::new_place();
        let frame_a = doc_a.dom.insert(doc_a.dom.root_ref(), InstanceBuilder::new("Frame"));
        let frame_b = doc_b.dom.insert(doc_b.dom.root_ref(), InstanceBuilder::new("Frame"));
        let key = rbx_dom_weak::Ustr::from("BackgroundColor3");
        let col_a = Variant::Color3(Color3::new(0.1, 0.2, 0.3));
        let col_b = Variant::Color3(Color3::new(0.8, 0.7, 0.6));

        update_styled_props(doc_a.id, &[(frame_a, key, col_a.clone())], &[]);
        update_styled_props(doc_b.id, &[(frame_b, key, col_b.clone())], &[]);

        {
            let _ga = enter_styled(doc_a.id);
            assert_eq!(eff_prop(&doc_a, frame_a, "BackgroundColor3").as_ref(), Some(&col_a));
        }
        {
            let _gb = enter_styled(doc_b.id);
            assert_eq!(eff_prop(&doc_b, frame_b, "BackgroundColor3").as_ref(), Some(&col_b));
        }
        clear_styled_doc(doc_a.id);
        clear_styled_doc(doc_b.id);
    }

    #[test]
    fn clip_mesh_planes_clips_rotated_box() {
        let mut mesh = Mesh::default();
        let r = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(100.0, 100.0));
        mesh.add_colored_rect(r, Color32::WHITE);
        // Diagonal half-plane: x + y <= 100 -> -x - y + 100 >= 0 (normalized).
        let inv = std::f32::consts::FRAC_1_SQRT_2;
        let planes = [[-inv, -inv, 100.0 * inv]];
        let clipped = clip_mesh_planes(mesh, &planes);
        assert!(!clipped.vertices.is_empty());
        for v in &clipped.vertices {
            assert!(
                v.pos.x + v.pos.y <= 100.01,
                "vertex {:?} leaked past diagonal clip plane",
                v.pos
            );
        }
    }

    #[test]
    fn recolor_galley_grad_slices_sharp_text_cuts() {
        let ctx = egui::Context::default();
        let mut galley_opt = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut job = egui::text::LayoutJob::default();
            job.append(
                "FIGHTERS",
                0.0,
                egui::TextFormat::simple(egui::FontId::new(48.0, FontFamily::Proportional), Color32::WHITE),
            );
            galley_opt = Some(ui.ctx().fonts_mut(|f| f.layout_job(job)));
        });
        out.textures_delta.clear();
        let galley = galley_opt.unwrap();
        let orig_verts: usize = galley.rows.iter().map(|r| r.row.visuals.mesh.vertices.len()).sum();

        let mut doc = Document::new_place();
        let g = doc.dom.insert(
            doc.dom.root_ref(),
            InstanceBuilder::new("UIGradient")
                .with_property("Rotation", 90.0f32)
                .with_property(
                    "Color",
                    ColorSequence {
                        keypoints: vec![
                            ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 0.0, 0.0)),
                            ColorSequenceKeypoint::new(0.49, Color3::new(1.0, 0.0, 0.0)),
                            ColorSequenceKeypoint::new(0.51, Color3::new(0.0, 0.0, 1.0)),
                            ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 1.0)),
                        ],
                    },
                )
                .with_property(
                    "Transparency",
                    NumberSequence {
                        keypoints: vec![
                            NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                            NumberSequenceKeypoint::new(0.49, 0.0, 0.0),
                            NumberSequenceKeypoint::new(0.51, 1.0, 0.0),
                            NumberSequenceKeypoint::new(1.0, 1.0, 0.0),
                        ],
                    },
                ),
        );
        let rect = Rect::from_min_size(Pos2::ZERO, galley.size());
        let grad = Grad::new(&doc, g, rect);
        let colored = recolor_galley_grad(&galley, Pos2::ZERO, &grad);
        let new_verts: usize = colored.rows.iter().map(|r| r.row.visuals.mesh.vertices.len()).sum();
        assert!(
            new_verts > orig_verts,
            "sharp UIGradient cuts must subdivide glyph triangles ({new_verts} <= {orig_verts})"
        );
    }
}
