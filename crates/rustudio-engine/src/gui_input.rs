//! Placing GUIs on the screen (ScreenGui, SurfaceGui, BillboardGui), painting
//! them, and the mouse / keyboard: hover, clicks, text boxes, scrolling and
//! GuiService selection.

use egui::epaint::{TessellationOptions, Tessellator};
use egui::Shape;
use glam::Mat3;

use super::walk::{padded, Aff, Down, Walk};
use super::*;
use rustudio_core::math::Xform;
use rustudio_core::mech;
use rustudio_render::scene::{vec3_of, xform_of};

/// Outcome of one frame of Edit-mode direct in-place text editing on a GUI element.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InlineEditResult {
    /// Updated text to write to `Text` when modified this frame.
    pub text: Option<String>,
    /// `Some(true)` = commit (Enter), `Some(false)` = cancel (Escape), `None` = keep editing.
    pub finish: Option<bool>,
}

/// The GUI's debugging switches (read once).
#[derive(Clone, Copy)]
enum DebugEnv {
    /// RUSTUDIO_GUI_CACHE_WHY: say why each GUI was walked.
    Why,
    /// RUSTUDIO_GUI_CACHE_VERIFY: walk kept GUIs anyway (and once more
    /// without memos) and compare.
    Verify,
    /// RUSTUDIO_GUI_LAYOUT_VERIFY: compare the kept layout with a fresh one.
    LayoutVerify,
    /// RUSTUDIO_GUI_BLACK_BG: ScreenGuis over black (GUI-only captures).
    BlackBg,
}

fn debug_env(e: DebugEnv) -> bool {
    static ON: std::sync::OnceLock<[bool; 4]> = std::sync::OnceLock::new();
    ON.get_or_init(|| {
        ["RUSTUDIO_GUI_CACHE_WHY", "RUSTUDIO_GUI_CACHE_VERIFY", "RUSTUDIO_GUI_LAYOUT_VERIFY", "RUSTUDIO_GUI_BLACK_BG"]
            .map(|n| std::env::var_os(n).is_some())
    })[e as usize]
}

/// The LocalPlayer's PlayerGui (where play-mode ScreenGuis live).
pub(super) fn local_player_gui(d: &Document) -> Option<Ref> {
    d.find_child(d.dom.root_ref(), "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
        Some(Variant::Ref(lp)) if d.exists(lp) => d.find_child(lp, "PlayerGui"),
        _ => None,
    })
}

/// A ScreenGui's output from the frame it was last walked: its triangles
/// on the screen, what can be clicked, and its Stats counts. Drawn again as
/// it is until a journal mark touches its tree or something it was drawn
/// with changes (hover, focus, selection, the font atlas, the view).
///
/// Studio does the same: each GuiBase2d's LayoutNode keeps dirty bits
/// (LayoutDirty, ViewportDirty, MarkedForViewportUpdate, ChildSort,
/// IntrinsicSize, ContentSize…; names at Studio, dumped by
/// Studio), layout runs only for dirty nodes, and the vertices sit in
/// a retained Graphics::GuiCluster per layer collector (an ISuperCluster,
/// vtable Studio) that is refilled only when marked (the frame stats
/// time UILayout, FillGuiVertices and Render2d apart, Studio).
pub(super) struct RootCache {
    key: [u32; 13],
    shapes: Vec<Shape>,
    hits: Vec<Hit>,
    /// Stats.UI2D: draw calls, triangles.
    ui2d: (u64, u64),
    vfs: Vec<Ref>,
    /// SurfaceGuis / BillboardGuis: the canvas triangles (with their
    /// bounds for the view test) and hit boxes, mapped again each frame.
    citems: Vec<(Rect, Arc<Mesh>)>,
    lhits: Vec<walk::LocalHit>,
    /// Conservative visual envelope for BillboardGuis (including children that
    /// overflow an unclipped canvas), used to frustum-cull off-screen billboards.
    visual_bounds: Option<BillboardVisualBounds>,
}

/// Conservative screen-space visual bounds for a `BillboardGui` relative to its
/// projected canvas center. Captures both fixed-pixel overshoot (e.g. `UIStroke`
/// or pixel-offset children) and canvas-fraction extent (scale-positioned
/// children) so unclipped off-screen billboards can be safely frustum-culled
/// without falsely culling children that extend past `canvas_rect`.
#[derive(Clone, Copy, Debug)]
pub(super) struct BillboardVisualBounds {
    pad_l: f32,
    pad_r: f32,
    pad_t: f32,
    pad_b: f32,
    rel_l: f32,
    rel_r: f32,
    rel_t: f32,
    rel_b: f32,
}

impl BillboardVisualBounds {
    fn from_items(citems: &[(Rect, Arc<Mesh>)], canvas: [f32; 2]) -> Self {
        let mut u = Rect::NOTHING;
        for (b, _) in citems {
            u = u.union(*b);
        }
        if !u.is_positive() {
            return Self {
                pad_l: 0.0, pad_r: 0.0, pad_t: 0.0, pad_b: 0.0,
                rel_l: 0.5, rel_r: 0.5, rel_t: 0.5, rel_b: 0.5,
            };
        }
        let w = canvas[0].max(1.0);
        let h = canvas[1].max(1.0);
        let cx = canvas[0] * 0.5;
        let cy = canvas[1] * 0.5;
        let dl = (cx - u.min.x).max(0.0);
        let dr = (u.max.x - cx).max(0.0);
        let dt = (cy - u.min.y).max(0.0);
        let db = (u.max.y - cy).max(0.0);
        Self {
            pad_l: (dl - cx).max(0.0),
            pad_r: (dr - cx).max(0.0),
            pad_t: (dt - cy).max(0.0),
            pad_b: (db - cy).max(0.0),
            rel_l: (dl / w).max(0.5),
            rel_r: (dr / w).max(0.5),
            rel_t: (dt / h).max(0.5),
            rel_b: (db / h).max(0.5),
        }
    }

    fn projected_rect(self, center: Pos2, canvas: [f32; 2], expand: f32) -> Rect {
        let hw = canvas[0] * 0.5;
        let hh = canvas[1] * 0.5;
        let l = (hw + self.pad_l).max(canvas[0] * self.rel_l) + expand;
        let r = (hw + self.pad_r).max(canvas[0] * self.rel_r) + expand;
        let t = (hh + self.pad_t).max(canvas[1] * self.rel_t) + expand;
        let b = (hh + self.pad_b).max(canvas[1] * self.rel_b) + expand;
        Rect::from_min_max(Pos2::new(center.x - l, center.y - t), Pos2::new(center.x + r, center.y + b))
    }
}

/// Returns true when a cached `BillboardGui` key `cached` differs from `target`
/// only by a modest canvas-size scale (no clip, DPI, or flag change) so cached
/// triangles can be scaled on projection instead of re-walking and re-fitting
/// text on every 1 px camera yaw shift.
fn billboard_key_scale_match(cached: [u32; 13], target: [u32; 13]) -> bool {
    if cached[0] != target[0]
        || cached[1] != target[1]
        || cached[4] != target[4]
        || cached[5] != target[5]
        || cached[6] != target[6]
        || cached[7] != target[7]
        || cached[10] != target[10]
        || cached[11] != target[11]
        || cached[12] != target[12]
        || cached[12] != 2.0_f32.to_bits()
    {
        return false;
    }
    let unclipped = cached[8] == target[8] && cached[9] == target[9];
    let clipped_to_canvas = cached[8] == cached[2]
        && cached[9] == cached[3]
        && target[8] == target[2]
        && target[9] == target[3];
    if !unclipped && !clipped_to_canvas {
        return false;
    }
    let cw = f32::from_bits(cached[2]);
    let ch = f32::from_bits(cached[3]);
    let tw = f32::from_bits(target[2]);
    let th = f32::from_bits(target[3]);
    if !(cw >= 1.0 && ch >= 1.0 && tw >= 1.0 && th >= 1.0) {
        return false;
    }
    if (tw - cw).abs() <= 1.0 && (th - ch).abs() <= 1.0 {
        return true;
    }
    let sx = tw / cw;
    let sy = th / ch;
    const MIN_SCALE: f32 = 0.78;
    const MAX_SCALE: f32 = 1.20;
    const MAX_ASPECT_DRIFT: f32 = 1.15;
    sx >= MIN_SCALE
        && sx <= MAX_SCALE
        && sy >= MIN_SCALE
        && sy <= MAX_SCALE
        && (sx / sy).max(sy / sx) <= MAX_ASPECT_DRIFT
}

/// Scores how close a scale-compatible cached billboard canvas is to `target`
/// (lower is better; slightly prefers downscaling a slightly larger supersampled
/// canvas over upscaling a smaller one).
fn billboard_scale_score(cached: [u32; 13], target: [u32; 13]) -> f32 {
    let cw = f32::from_bits(cached[2]).max(1.0);
    let ch = f32::from_bits(cached[3]).max(1.0);
    let tw = f32::from_bits(target[2]).max(1.0);
    let th = f32::from_bits(target[3]).max(1.0);
    let err = (tw / cw).ln().abs() + (th / ch).ln().abs();
    let upscale_bias = if cw < tw || ch < th { 0.02 } else { 0.0 };
    err + upscale_bias
}

/// A previously projected edit billboard. If the camera returns to this
/// canvas size (or a close scale-compatible size), update its projection
/// without revisiting the GUI tree.
struct BillboardCanvas {
    output: RootCache,
    boxes: Vec<(Ref, GuiBox)>,
    reads: Vec<(Ref, Ref)>,
    children: Vec<Ref>,
}

#[derive(Default)]
pub(super) struct BillboardArchive {
    canvases: Vec<BillboardCanvas>,
    reads: rustc_hash::FxHashSet<Ref>,
    use_tick: u64,
}

/// The state outside the document that cached GUIs were drawn with.
#[derive(Default)]
pub(super) struct CacheWith {
    hovered: HashSet<Ref>,
    pressed: Option<Ref>,
    focus: Option<Ref>,
    selected: Option<Ref>,
    selected_core: Option<Ref>,
    selection_visible: bool,
    atlas: [usize; 2],
    fill: f32,
    atlas_gen: u64,
    /// Font files and families egui knows: a font added rebuilds egui's
    /// atlas from scratch (glyphs move) at the next frame.
    fonts: (usize, usize),
    ppp: f32,
}

/// What a GUI root is drawn onto.
#[derive(Clone, Copy)]
enum Target {
    /// Screen: canvas (0,0) at this point.
    Screen(Pos2),
    /// A part's face: canvas corners top-left, top-right, bottom-left (world),
    /// plus optional horizontal curvature angle in degrees (> 0 for CurvedHorizontally).
    Surface { tl: Vec3, tr: Vec3, bl: Vec3, curvature_deg: f32 },
    /// Billboard: canvas centred on this screen point (its world anchor).
    Billboard(Pos2, Vec3),
}

struct Root {
    /// Drawn over the world (AlwaysOnTop, ScreenGuis), not depth-tested.
    on_top: bool,
    /// Render layer: 0 = 3D world GUIs, 1 = 3D AlwaysOnTop GUIs, 2 = PlayerGui ScreenGuis, 3 = CoreGui.
    layer: u8,
    /// Tie-breaker within `(layer, order)`: 0 = ScreenGui / normal, 1 = AlwaysOnTop Billboard/SurfaceGui parented under a ScreenGui.
    sub_layer: u8,
    /// Secondary Z order (e.g. `ZOffset` for BillboardGuis promoted to their parent ScreenGui's layer).
    sub_order: i64,
    /// `[sqrt(LightInfluence), Brightness]`.
    light_look: [f32; 2],
    order: i64,
    dist: f32,
    gui: Ref,
    target: Target,
    canvas: [f32; 2],
    abs_offset: [f32; 2],
    /// One of CoreGui's (the CoreScripts' UI): timed apart in a bench
    /// (`gui_core_root`).
    core: bool,
}

/// Wraps epaint's `Tessellator` so non-text shapes can feather at `ppp_shapes`
/// (e.g. a scaled Device Simulator screen) while `Shape::Text` always tessellates
/// at the galley's own layout `pixels_per_point` (avoiding dpi-mismatch warnings
/// and keeping glyph pixel snapping exact).
struct GuiTessellator {
    shapes: Tessellator,
    text: Option<Tessellator>,
}

impl GuiTessellator {
    fn new(ppp_shapes: f32, ppp_text: f32, atlas: [usize; 2]) -> Self {
        let shapes = Tessellator::new(ppp_shapes, TessellationOptions::default(), atlas, Vec::new());
        let text = (ppp_shapes != ppp_text)
            .then(|| Tessellator::new(ppp_text, TessellationOptions::default(), atlas, Vec::new()));
        Self { shapes, text }
    }

    fn tessellate_shape(&mut self, shape: Shape, out: &mut Mesh) {
        if matches!(shape, Shape::Text(_)) {
            if let Some(text) = &mut self.text {
                text.tessellate_shape(shape, out);
                return;
            }
        }
        self.shapes.tessellate_shape(shape, out);
    }
}

impl Gui {
    /// Drops TextBox keyboard focus without firing FocusLost (the session
    /// it belonged to has ended: Play stopping with the chat bar focused
    /// would otherwise leave the editor's keys going to a box that's gone).
    pub fn drop_focus(&mut self) {
        self.focus = None;
        self.tb_script_focus = false;
        self.tb_cursor = -1;
        self.tb_sel = -1;
        self.tb_selecting = None;
        self.tb_held_key = None;
        self.clear_ime_focus();
        let mut sh = super::share();
        sh.focus = None;
        sh.focus_req.clear();
        sh.focus_events.clear();
    }

    fn hit_screen_rect(&self, h: &Hit) -> Rect {
        let mut r = Rect::from_points(&h.quad);
        if let Some(c) = h.clip {
            r = r.intersect(Rect::from_points(&c));
        }
        if !r.is_positive() {
            return Rect::NOTHING;
        }
        if let Some(m) = self.pointer_map {
            let inv = m.inverse();
            r = Rect::from_min_max(inv * r.min, inv * r.max);
        }
        r
    }

    /// Returns true when `r` is an actually rendered, visible, on-screen `TextBox`
    /// (not a hidden/offscreen/0-size/fully-transparent plugin hotkey sink).
    fn textbox_is_visible_on_screen(&self, doc: &Document, ctx: &egui::Context, r: Ref) -> bool {
        if !boolp(doc, r, "Visible", true) {
            return false;
        }
        let bg_t = num(doc, r, "BackgroundTransparency", 0.0);
        let text_t = num(doc, r, "TextTransparency", 0.0);
        if bg_t >= 0.99 && text_t >= 0.99 {
            return false;
        }
        let Some(h) = self.hits.iter().rev().find(|h| h.r == r) else {
            return false;
        };
        let sr = self.hit_screen_rect(h);
        if sr.width() < 6.0 || sr.height() < 6.0 {
            return false;
        }
        let cr = ctx.content_rect();
        if cr.is_positive() {
            let vis = sr.intersect(cr);
            vis.width() >= 6.0 && vis.height() >= 6.0
        } else {
            true
        }
    }

    fn ime_rect_for(&self, ctx: &egui::Context, r: Ref) -> Rect {
        if let Some(h) = self.hits.iter().rev().find(|h| h.r == r) {
            let sr = self.hit_screen_rect(h);
            if sr.is_positive() {
                return sr;
            }
        }
        let cr = ctx.content_rect();
        if cr.is_positive() {
            cr
        } else {
            Rect::from_min_size(Pos2::ZERO, egui::Vec2::splat(1.0))
        }
    }

    /// Publishes `PlatformOutput::ime` and `mutable_text_under_cursor` while a
    /// Roblox `TextBox` or Edit-mode inline text edit is focused so `eframe`
    /// (Web) focuses its hidden `text_agent` `<input>` for mobile/iOS/Android
    /// virtual keyboards and `egui-winit` enables OS/iOS IME input.
    fn emit_ime_output(&mut self, ctx: &egui::Context, r: Ref) {
        let rect = self.ime_rect_for(ctx, r);
        let changed = self.tb_ime_last_focus != Some(r);
        if changed {
            self.tb_ime_last_focus = Some(r);
            self.tb_focus_at = ui_time(ctx);
            #[cfg(target_os = "ios")]
            rustudio_core::ios_ffi::show_keyboard();
            #[cfg(target_os = "android")]
            rustudio_core::android_ffi::show_keyboard();
        }
        ctx.output_mut(|o| {
            o.mutable_text_under_cursor = true;
            if o.ime.is_none() {
                o.ime = Some(egui::output::IMEOutput {
                    rect,
                    cursor_rect: rect,
                    should_interrupt_composition: changed,
                    purpose: egui::IMEPurpose::Normal,
                });
            }
        });
    }

    fn clear_ime_focus(&mut self) {
        if self.tb_ime_last_focus.take().is_some() {
            #[cfg(target_os = "ios")]
            rustudio_core::ios_ffi::hide_keyboard();
            #[cfg(target_os = "android")]
            rustudio_core::android_ffi::hide_keyboard();
        }
    }

    /// Cleanly releases keyboard focus on the active `TextBox` (e.g. when the
    /// user dismisses the mobile OS soft keyboard with iOS "Done"), firing
    /// `FocusLost(false, nil)` and `UserInputService.TextBoxFocusReleased`.
    pub fn blur_focus(&mut self, ctx: &egui::Context) {
        let Some(f) = self.focus.take() else {
            self.clear_ime_focus();
            return;
        };
        self.tb_cursor = -1;
        self.tb_sel = -1;
        self.tb_selecting = None;
        self.tb_held_key = None;
        self.clear_ime_focus();
        let mut sh = super::share();
        sh.focus_events.push((f, false, false, None));
        sh.focus = None;
        sh.tb_cursor.insert(f, -1);
        sh.tb_sel.insert(f, -1);
        ctx.request_repaint();
    }

    /// Seconds elapsed since the currently focused `TextBox` or inline text edit
    /// gained focus (used to ignore stale browser blur events on opening frames).
    pub fn focus_age_secs(&self, ctx: &egui::Context) -> f64 {
        (ui_time(ctx) - self.tb_focus_at).max(0.0)
    }

    /// Returns `(single_tap, double_tap)` canvas-CSS-pixel rectangles `[x0, y0, x1, y1]`
    /// for unobscured text-editable GUI objects so mobile web browsers (especially iOS
    /// Safari) can synchronously focus eframe's hidden `text_agent` inside `touchend`
    /// even on fast taps or release-triggered Edit-mode clicks.
    pub fn web_text_hit_rects(
        &self,
        doc: &Document,
        ctx: &egui::Context,
        vp_layer: Option<egui::LayerId>,
        playing: bool,
        inline_target: Option<Ref>,
    ) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
        if ctx.memory(|m| m.top_modal_layer()).is_some() {
            return (Vec::new(), Vec::new());
        }
        let zoom = ctx.zoom_factor().max(1e-3);
        let is_vp_layer = |pos: Pos2| -> bool {
            match vp_layer {
                None => true,
                Some(vp) => match ctx.layer_id_at(pos) {
                    None => true,
                    Some(l) => l == vp || l.order == egui::Order::Background,
                },
            }
        };
        let mut single = Vec::new();
        let mut double = Vec::new();
        for (idx, h) in self.hits.iter().enumerate() {
            let is_inline = inline_target == Some(h.r);
            let is_editable_tb = h.textbox && (!playing || boolp(doc, h.r, "TextEditable", true));
            let is_edit_label = !playing
                && !is_editable_tb
                && !is_inline
                && doc
                    .class_of(h.r)
                    .is_some_and(|c| matches!(c.as_str(), "TextLabel" | "TextButton"));
            if !is_editable_tb && !is_inline && !is_edit_label {
                continue;
            }
            let mut rect = self.hit_screen_rect(h);
            if !rect.is_positive() {
                continue;
            }
            // In Play mode, trim any right-edge overlap from a later GuiButton
            // drawn over the TextBox pill (e.g. ExperienceChat's SendButton) so
            // tapping the button does not trigger synchronous keyboard focus.
            if playing && is_editable_tb {
                for above in &self.hits[idx + 1..] {
                    if !above.button {
                        continue;
                    }
                    let br = self.hit_screen_rect(above);
                    if !br.is_positive() || !rect.intersects(br) {
                        continue;
                    }
                    if br.min.x > rect.min.x + 8.0 && br.max.x >= rect.max.x - 4.0 {
                        rect.max.x = rect.max.x.min(br.min.x);
                    } else if br.max.x < rect.max.x - 8.0 && br.min.x <= rect.min.x + 4.0 {
                        rect.min.x = rect.min.x.max(br.max.x);
                    }
                }
                if !rect.is_positive() {
                    continue;
                }
            }
            if !is_vp_layer(rect.center()) {
                continue;
            }
            let css = [
                rect.min.x * zoom,
                rect.min.y * zoom,
                rect.max.x * zoom,
                rect.max.y * zoom,
            ];
            if is_editable_tb || is_inline {
                single.push(css);
            } else {
                double.push(css);
            }
        }
        (single, double)
    }

    /// Keeps the list of SurfaceGuis / BillboardGuis under Workspace from the
    /// document's journal: scanning Place B's 116k instances for them was
    /// 8 ms a frame. Call before `draw`.
    pub fn sync_roots(&mut self, d: &mut Document) {
        let _p = rustudio_core::bench::scope("gui_roots");
        let marks = d.marks_for(doc::Reader::Gui);
        self.cache_marks(d, &marks);
        let ws = d.workspace();
        let cg = d.find_child(d.dom.root_ref(), "CoreGui");
        let layer = |d: &Document, r: Ref| {
            d.dom
                .get_by_ref(r)
                .is_some_and(|i| i.class == "SurfaceGui" || i.class == "BillboardGui")
                && ws.is_some_and(|w| d.is_ancestor(w, r))
        };
        let is_humanoid = |d: &Document, r: Ref| {
            d.dom.get_by_ref(r).is_some_and(|i| i.class == "Humanoid")
                && ws.is_some_and(|w| d.is_ancestor(w, r))
        };
        // Adornments under the LocalPlayer's PlayerGui come from the same
        // journal (scanning that subtree every frame was 4 ms in Place E); a new
        // PlayerGui (LocalPlayer set, respawn) is scanned once.
        let pg = local_player_gui(d);
        self.messages.sync(d, &marks, pg);
        let pg_new = pg != self.adorn_pg_of || d.id != self.roots_doc;
        if pg_new || !matches!(marks, doc::Marks::Some(_)) {
            self.adorn_pg_of = pg;
            self.adorn_pg = match pg {
                Some(pg) => d
                    .subtree(pg)
                    .into_iter()
                    .filter(|r| d.class_of(*r).is_some_and(|c| super::adorn::is_adornment(&c)))
                    .collect(),
                None => HashSet::new(),
            };
            self.adorn_pg_order = None;
        }
        match marks {
            doc::Marks::Some(marks) if d.id == self.roots_doc => {
                for m in marks {
                    let doc::Mark::Tree(t) = m else { continue };
                    // (the CoreGui plan changes only if a container or layered
                    // GUI it went through moved, or one came into one of them:
                    // not for the Frames React makes and drops under CoreGui)
                    if let Some(p) = self.core_plan.as_mut().filter(|p| !p.stale && p.key.0 == d.id) {
                        p.stale = p.seen.contains(&t)
                            || d.dom.get_by_ref(t).is_some_and(|i| {
                                p.seen.contains(&i.parent())
                                    && matches!(i.class.as_str(), "ScreenGui" | "Folder" | "BillboardGui" | "SurfaceGui")
                            });
                    }
                    for r in d.subtree(t) {
                        let adorn = d.dom.get_by_ref(r).is_some_and(|i| super::adorn::is_adornment(&i.class));
                        if adorn
                            && (ws.is_some_and(|w| d.is_ancestor(w, r))
                                || cg.is_some_and(|c| d.is_ancestor(c, r)))
                        {
                            self.adorn_roots.insert(r);
                        } else {
                            self.adorn_roots.remove(&r);
                        }
                        let in_pg = adorn && pg.is_some_and(|p| d.is_ancestor(p, r));
                        let changed = if in_pg { self.adorn_pg.insert(r) } else { self.adorn_pg.remove(&r) };
                        if changed {
                            self.adorn_pg_order = None;
                        }
                        self.surface_specs.remove(&r);
                        self.root_props.remove(&r);
                        let keep = layer(d, r);
                        let has = self.world_roots_set.contains(&r);
                        if keep && !has {
                            self.world_roots_set.insert(r);
                            self.world_roots.push(r);
                        } else if !keep && has {
                            self.world_roots_set.remove(&r);
                            self.world_roots.retain(|x| *x != r);
                            self.root_boxes.remove(&r);
                        }
                        let keep_hum = is_humanoid(d, r);
                        let has_hum = self.humanoid_roots_set.contains(&r);
                        if keep_hum && !has_hum {
                            self.humanoid_roots_set.insert(r);
                            self.humanoid_roots.push(r);
                        } else if !keep_hum && has_hum {
                            self.humanoid_roots_set.remove(&r);
                            self.humanoid_roots.retain(|x| *x != r);
                        }
                    }
                    if !d.exists(t) {
                        self.humanoid_roots.retain(|r| d.exists(*r));
                        self.humanoid_roots_set.retain(|r| d.exists(*r));
                    }
                }
                // (every tree change up to now was looked at for it)
                if let Some(p) = self.core_plan.as_mut().filter(|p| !p.stale && p.key.0 == d.id) {
                    p.rev = d.tree_revision;
                }
            }
            _ => {
                self.roots_doc = d.id;
                self.core_plan = None;
                self.surface_specs.clear();
                self.root_props.clear();
                self.surface_geo.clear();
                self.world_roots.clear();
                self.humanoid_roots.clear();
                self.adorn_roots.clear();
                if let Some(ws) = ws {
                    for i in d.dom.descendants_of(ws) {
                        let cls = i.class.as_str();
                        if cls == "SurfaceGui" || cls == "BillboardGui" {
                            self.world_roots.push(i.referent());
                        } else if cls == "Humanoid" {
                            self.humanoid_roots.push(i.referent());
                        } else if super::adorn::is_adornment(cls) {
                            self.adorn_roots.insert(i.referent());
                        }
                    }
                }
                if let Some(cg) = cg {
                    for i in d.dom.descendants_of(cg) {
                        if super::adorn::is_adornment(&i.class) {
                            self.adorn_roots.insert(i.referent());
                        }
                    }
                }
                self.world_roots_set = self.world_roots.iter().copied().collect();
                self.humanoid_roots_set = self.humanoid_roots.iter().copied().collect();
                self.root_boxes.clear();
                self.layout.clear();
                self.layout_from.clear();
                self.layout_changed = true;
            }
        }
    }

    /// Lightweight sync for a plugin DockWidget / QWidget `Gui`
    /// (`Roots::Widget`): only invalidates its own 2D caches from journal
    /// marks without scanning CoreGui or Workspace for 3D world layers /
    /// handle adornments (which only the CoreGui overlay draws).
    pub fn sync_widget(&mut self, d: &Document, marks: &doc::Marks) {
        let _p = rustudio_core::bench::scope("gui_roots_widget");
        self.cache_marks(d, marks);
        if !matches!(marks, doc::Marks::Some(_)) || d.id != self.roots_doc {
            self.roots_doc = d.id;
            self.surface_specs.clear();
            self.root_props.clear();
            self.surface_geo.clear();
            self.root_boxes.clear();
            self.layout.clear();
            self.layout_from.clear();
            self.layout_changed = true;
        }
    }

    /// `sync_roots` for a plugin `Gui` (Roots::CoreGui / Widget): the
    /// journal's marks come from the caller (one reader for all plugin
    /// GUIs: src/plugin_host/widgets_ui.rs). Keeps the BillboardGuis /
    /// SurfaceGuis under CoreGui and the handle adornments under CoreGui or
    /// Workspace (Studio draws a plugin's handles in the edit view).
    pub fn sync_plugin(&mut self, d: &Document, marks: &doc::Marks) {
        let _p = rustudio_core::bench::scope("gui_roots_plugin");
        self.cache_marks(d, marks);
        let root = d.dom.root_ref();
        let core = d.find_child(root, "CoreGui");
        let ws = d.workspace();
        let under = |r: Ref| core.is_some_and(|c| d.is_ancestor(c, r)) || ws.is_some_and(|w| d.is_ancestor(w, r));
        let layer = |r: Ref| {
            d.dom.get_by_ref(r).is_some_and(|i| i.class == "SurfaceGui" || i.class == "BillboardGui")
                && core.is_some_and(|c| d.is_ancestor(c, r))
        };
        match marks {
            doc::Marks::Some(marks) if d.id == self.roots_doc => {
                for m in marks {
                    let doc::Mark::Tree(t) = m else { continue };
                    for r in d.subtree(*t) {
                        let adorn = d.class_of(r).is_some_and(|c| super::adorn::is_adornment(&c));
                        if adorn && under(r) {
                            self.adorn_roots.insert(r);
                        } else {
                            self.adorn_roots.remove(&r);
                        }
                        self.surface_specs.remove(&r);
                        self.root_props.remove(&r);
                        let keep = layer(r);
                        let has = self.world_roots_set.contains(&r);
                        if keep && !has {
                            self.world_roots_set.insert(r);
                            self.world_roots.push(r);
                        } else if !keep && has {
                            self.world_roots_set.remove(&r);
                            self.world_roots.retain(|x| *x != r);
                            self.root_boxes.remove(&r);
                        }
                    }
                    // (a removed subtree: its entries go)
                    if !d.exists(*t) {
                        self.adorn_roots.remove(t);
                    }
                }
                self.adorn_roots.retain(|r| d.exists(*r));
            }
            _ => {
                self.roots_doc = d.id;
                self.surface_specs.clear();
                self.root_props.clear();
                self.surface_geo.clear();
                let scan = |top: Option<Ref>| -> Vec<Ref> {
                    top.map(|t| d.dom.descendants_of(t).map(|i| i.referent()).collect()).unwrap_or_default()
                };
                let core_list = scan(core);
                self.world_roots = core_list.iter().copied().filter(|r| layer(*r)).collect();
                self.world_roots_set = self.world_roots.iter().copied().collect();
                self.adorn_roots = core_list
                    .into_iter()
                    .chain(scan(ws))
                    .filter(|r| d.class_of(*r).is_some_and(|c| super::adorn::is_adornment(&c)))
                    .collect();
                self.root_boxes.clear();
                self.layout.clear();
                self.layout_from.clear();
                self.layout_changed = true;
            }
        }
    }

    /// Drops the kept output of every ScreenGui a mark touches: a property of
    /// something its walk read, or an instance added, moved or removed where
    /// that walk listed the children (or that it read itself).
    fn cache_marks(&mut self, d: &Document, marks: &doc::Marks) {
        // A SurfaceGui's own placement properties (`SurfaceSpec`): any of
        // its properties written drops its entry; reparenting drops it in
        // `sync_roots` / `sync_plugin` (Tree marks).
        // (and a root's own RootProps the same way)
        if !self.surface_specs.is_empty() || !self.root_props.is_empty() {
            match marks {
                doc::Marks::Some(marks) if d.id == self.roots_doc => {
                    for mark in marks {
                        if let doc::Mark::Prop(r, key) = mark {
                            // SurfaceGui/BillboardGui never own CFrame or Transform.
                            let k = key.as_str();
                            if k == "Transform" || k == "CFrame" {
                                continue;
                            }
                            self.surface_specs.remove(r);
                            self.root_props.remove(r);
                        }
                    }
                }
                _ => {
                    self.surface_specs.clear();
                    self.root_props.clear();
                    self.surface_geo.clear();
                }
            }
        }
        if !self.billboard_model_centers.is_empty() {
            match marks {
                doc::Marks::Some(marks) if d.id == self.roots_doc => {
                    for mark in marks {
                        if self.billboard_model_centers.is_empty() {
                            break;
                        }
                        match *mark {
                            doc::Mark::Tree(_) => {
                                self.billboard_model_centers.clear();
                                break;
                            }
                            doc::Mark::Prop(r, name) if matches!(name.as_str(), "CFrame" | "Position" | "Orientation" | "Rotation") => {
                                let mut part = r;
                                while let Some(inst) = d.dom.get_by_ref(part) {
                                    self.billboard_model_centers.remove(&part);
                                    part = inst.parent();
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => self.billboard_model_centers.clear(),
            }
        }
        let marks = match marks {
            doc::Marks::Some(m) if d.id == self.roots_doc => m,
            _ => {
                self.clear_billboard_canvases();
                self.cache.clear();
                self.memo.clear();
                return;
            }
        };
        if self.cache_owner.is_empty() && self.billboard_archive_owner.is_empty() {
            return;
        }
        let why_on = debug_env(DebugEnv::Why);
        for m in marks {
            let r = match *m {
                doc::Mark::Prop(_, key) if key.as_str() == "Transform" => continue,
                doc::Mark::Prop(r, _) | doc::Mark::Tree(r) => r,
            };
            self.invalidate_billboard_archive(r);
            let (read, listed) = match *m {
                doc::Mark::Prop(r, _) => (self.cache_owner.get(&r).map(|o| (o.0, o.1)), None),
                doc::Mark::Tree(r) => {
                    let parent = d.dom.get_by_ref(r).map(|i| i.parent());
                    if let Some(parent) = parent {
                        self.invalidate_billboard_archive(parent);
                    }
                    // Direct parent hit, or an enclosing skipped Folder whose
                    // subtree previously had no GuiObjects (gui_walk.rs `gui_children`).
                    let mut listed = None;
                    let mut cur = parent;
                    let mut first = true;
                    while let Some(p) = cur.filter(|p| !p.is_none()) {
                        if let Some(g) = self.cache_kids.get(&p) {
                            listed = Some((*g, p));
                            break;
                        }
                        if !first && d.class_of(p).as_deref() != Some("Folder") {
                            break;
                        }
                        first = false;
                        if d.class_of(p).as_deref() != Some("Folder") {
                            break;
                        }
                        cur = d.dom.get_by_ref(p).map(|i| i.parent());
                    }
                    (self.cache_owner.get(&r).map(|o| (o.0, o.1)), listed)
                }
            };
            // The objects whose memos it touches: itself and up, the one that
            // read it and up (it may be gone, or read from elsewhere: a
            // ViewportFrame's camera), the parent that listed it and up.
            if let Some((g, by)) = read {
                self.memo_up(d, r, g);
                self.memo_up(d, by, g);
            }
            if let Some((g, p)) = listed {
                self.memo_up(d, p, g);
            }
            let hit = read.map(|x| x.0).or(listed.map(|x| x.0));
            if let Some(g) = hit {
                if self.cache.remove(&g).is_some() && why_on {
                    let what = match *m {
                        doc::Mark::Prop(_, n) => n.to_string(),
                        doc::Mark::Tree(_) => "<tree>".to_string(),
                    };
                    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
                    self.cache_why.insert(g, format!("mark {class} {} {what}", name_of(d, r)));
                }
            }
        }
    }

    /// RUSTUDIO_GUI_CACHE_VERIFY: GUI `g` walked again (`shapes` / `hits` on
    /// the screen, `citems` / `lhits` in its canvas) against what was kept.
    #[allow(clippy::too_many_arguments)]
    fn cache_verify(
        &self,
        d: &Document,
        g: Ref,
        k: &RootCache,
        screen: bool,
        shapes: &[Shape],
        hits: &[Hit],
        citems: &[(Rect, Arc<Mesh>)],
        lhits: &[walk::LocalHit],
    ) {
        let same_mesh = |a: &Mesh, b: &Mesh| {
            a.texture_id == b.texture_id
                && a.indices == b.indices
                && a.vertices.len() == b.vertices.len()
                && a.vertices.iter().zip(&b.vertices).all(|(x, y)| x.pos == y.pos && x.uv == y.uv && x.color == y.color)
        };
        let same_shape = |a: &Shape, b: &Shape| match (a, b) {
            (Shape::Mesh(a), Shape::Mesh(b)) => same_mesh(a, b),
            _ => false,
        };
        let same_hit = |a: &Hit, b: &Hit| a.r == b.r && a.quad == b.quad && a.clip == b.clip && a.sink == b.sink;
        let same_lhit = |a: &walk::LocalHit, b: &walk::LocalHit| a.r == b.r && a.rect == b.rect && a.clip == b.clip && a.sink == b.sink;
        let (n_shape, n_hit) = if screen {
            (
                (k.shapes.len() != shapes.len()).then_some(usize::MAX).or_else(|| k.shapes.iter().zip(shapes).position(|(a, b)| !same_shape(a, b))),
                (k.hits.len() != hits.len()).then_some(usize::MAX).or_else(|| k.hits.iter().zip(hits).position(|(a, b)| !same_hit(a, b))),
            )
        } else {
            (
                (k.citems.len() != citems.len()).then_some(usize::MAX).or_else(|| k.citems.iter().zip(citems).position(|(a, b)| a.0 != b.0 || !same_mesh(&a.1, &b.1))),
                (k.lhits.len() != lhits.len()).then_some(usize::MAX).or_else(|| k.lhits.iter().zip(lhits).position(|(a, b)| !same_lhit(a, b))),
            )
        };
        let same = n_shape.is_none() && n_hit.is_none();
        rustudio_core::bench::add(if same { "gui_verify_same" } else { "gui_verify_differ" }, 0.0, 1);
        if !same {
            eprintln!(
                "[guiverify] {} differs from its kept output: first differing triangles {:?}, hit {:?} (usize::MAX: counts differ; {} / {} screen shapes, {} / {} canvas items)",
                name_of(d, g),
                n_shape,
                n_hit,
                k.shapes.len(),
                shapes.len(),
                k.citems.len(),
                citems.len(),
            );
        }
    }

    /// Whether `layout` changed since this was last asked (the viewport
    /// hands it to the game only then).
    pub fn take_layout_change(&mut self) -> bool {
        std::mem::take(&mut self.layout_changed)
    }

    /// Keeps what ScreenGui `g`'s walk read (`walk_reads`, `walk_kids`) for
    /// `cache_marks`, in place of what its last walk read.
    fn cache_own(&mut self, g: Ref) {
        let mut reads = std::mem::take(&mut self.walk_reads);
        let mut kids = std::mem::take(&mut self.walk_kids);
        reads.push((g, g));
        // The same reads as its last walk, each still its own (a property
        // changed, nothing moved: a pulsing badge walks a whole lobby GUI
        // every frame): the maps already say all this would write.
        if self.cache_owned.get(&g).is_some_and(|(old_reads, old_kids)| {
            *old_reads == reads
                && *old_kids == kids
                && reads.iter().all(|(x, by)| self.cache_owner.get(x).is_some_and(|o| o.0 == g && o.1 == *by))
                && kids.iter().all(|x| self.cache_kids.get(x) == Some(&g))
        }) {
            reads.clear();
            kids.clear();
            (self.walk_reads, self.walk_kids) = (reads, kids);
            return;
        }
        self.own_gen = self.own_gen.wrapping_add(1);
        let gen = self.own_gen;
        for (x, by) in &reads {
            self.cache_owner.insert(*x, (g, *by, gen));
        }
        let old = self.cache_owned.remove(&g);
        if let Some((old_reads, old_kids)) = &old {
            // What this walk no longer read (under something hidden now, or
            // gone): its entry goes, and so do the memos of it and of what
            // read it, which nothing would keep up to date while unread.
            for (x, by) in old_reads {
                if self.cache_owner.get(x).is_some_and(|o| o.0 == g && o.2 != gen) {
                    self.cache_owner.remove(x);
                    self.memo.remove(x);
                    self.memo.remove(by);
                }
            }
            for x in old_kids {
                if self.cache_kids.get(x) == Some(&g) {
                    self.cache_kids.remove(x);
                }
            }
        }
        for x in &kids {
            self.cache_kids.insert(*x, g);
        }
        self.cache_owned.insert(g, (reads, kids));
    }

    /// Scales the V of every kept font-atlas triangle by `s` (a power of
    /// two: exact). Memos whose triangles are shared elsewhere are dropped.
    fn rescale_font_uvs(&mut self, s: f32) {
        fn mesh(m: &mut Arc<Mesh>, s: f32) {
            if m.texture_id == egui::TextureId::default() {
                for v in &mut Arc::make_mut(m).vertices {
                    v.uv.y *= s;
                }
            }
        }
        fn root(c: &mut RootCache, s: f32) {
            for shape in &mut c.shapes {
                if let Shape::Mesh(m) = shape {
                    mesh(m, s);
                }
            }
            for (_, m) in &mut c.citems {
                mesh(m, s);
            }
        }
        for c in self.cache.values_mut() {
            root(c, s);
        }
        for archive in self.billboard_canvases.values_mut() {
            for canvas in &mut archive.canvases {
                root(&mut canvas.output, s);
            }
        }
        for t in self.gpu_canvas_groups.values_mut() {
            t.rescale_font_uvs(s);
        }
        self.memo.retain(|_, memo| {
            memo.segs.iter_mut().all(|seg| {
                let walk::Seg::Own { items, .. } = seg else { return true };
                items.iter_mut().all(|it| match Arc::get_mut(&mut it.tess) {
                    Some(lock) => {
                        if let Some(Some((_, m))) = lock.get_mut() {
                            mesh(m, s);
                        }
                        true
                    }
                    None => false,
                })
            })
        });
    }

    fn sync_midframe_atlas(
        &mut self,
        ctx: &egui::Context,
        ppp_out: f32,
        atlas: &mut [usize; 2],
        atlas_gen: &mut u64,
        tess: &mut GuiTessellator,
        out: &mut [Shape],
        world_parts: &mut [WorldPart],
        surface_jobs: &mut [SurfaceJob],
        items: &mut [walk::Item],
    ) {
        let (cur_atlas, cur_fill, cur_gen) = ctx.fonts(|f| {
            (
                f.font_image_size(),
                f.font_atlas_fill_ratio(),
                f.font_atlas_generation(),
            )
        });
        if cur_atlas == *atlas && cur_gen == *atlas_gen {
            return;
        }
        if cur_gen == *atlas_gen
            && cur_atlas[0] == atlas[0]
            && cur_atlas[1] > atlas[1]
            && (cur_atlas[1] / atlas[1].max(1)).is_power_of_two()
            && cur_atlas[1] % atlas[1].max(1) == 0
        {
            let s = atlas[1] as f32 / cur_atlas[1] as f32;
            for shape in out.iter_mut() {
                if let Shape::Mesh(m) = shape {
                    if m.texture_id == egui::TextureId::default() {
                        for v in &mut Arc::make_mut(m).vertices {
                            v.uv.y *= s;
                        }
                    }
                }
            }
            for t in self.gpu_canvas_groups.values_mut() {
                t.rescale_font_uvs(s);
            }
            for part in world_parts.iter_mut() {
                if let WorldPart::Batches(batches) = part {
                    for b in batches.iter_mut() {
                        if b.texture == Some(egui::TextureId::default()) {
                            for v in &mut b.vertices {
                                v.uv[1] *= s;
                            }
                        }
                    }
                }
            }
            for job in surface_jobs.iter_mut() {
                for (_, m) in &mut job.items {
                    if m.texture_id == egui::TextureId::default() {
                        for v in &mut Arc::make_mut(m).vertices {
                            v.uv.y *= s;
                        }
                    }
                }
            }
            // Memoized items collected into `items` before the atlas grew share an
            // `Arc<OnceLock>` with `self.memo`, so `Arc::get_mut` in `rescale_font_uvs`
            // drops the memo entry without rescaling them. Clone & rescale any already
            // tessellated font-atlas mesh on `items` so it matches `cur_atlas[1]`.
            for it in items.iter_mut() {
                if let Some(Some((b, m))) = it.tess.get() {
                    if m.texture_id == egui::TextureId::default() {
                        let mut rescaled = (**m).clone();
                        for v in &mut rescaled.vertices {
                            v.uv.y *= s;
                        }
                        let cell = std::sync::OnceLock::new();
                        let _ = cell.set(Some((*b, Arc::new(rescaled))));
                        it.tess = Arc::new(cell);
                    }
                }
            }
            self.rescale_font_uvs(s);
            self.cache_with.atlas = cur_atlas;
            self.cache_with.fill = cur_fill;
        } else if cur_gen != *atlas_gen {
            for it in items.iter_mut() {
                if it.tess.get().is_some() {
                    it.tess = Arc::new(std::sync::OnceLock::new());
                }
            }
            self.memo.clear();
            self.cache.clear();
            self.clear_billboard_canvases();
            self.text_fit.clear_galleys();
            self.no_cache = Some("atlas reset");
            self.cache_with.atlas = cur_atlas;
            self.cache_with.fill = cur_fill;
            self.cache_with.atlas_gen = cur_gen;
            ctx.request_repaint();
        }
        *atlas = cur_atlas;
        *atlas_gen = cur_gen;
        *tess = GuiTessellator::new(ppp_out, ctx.pixels_per_point(), cur_atlas);
    }

    pub(crate) fn clear_billboard_canvases(&mut self) {
        self.billboard_canvases.clear();
        self.billboard_archive_owner.clear();
        self.billboard_archive_tick = 0;
    }

    fn billboard_visual_bounds(&self, g: Ref) -> Option<BillboardVisualBounds> {
        if let Some(c) = self.cache.get(&g) {
            return c.vfs.is_empty().then_some(c.visual_bounds).flatten();
        }
        self.billboard_canvases
            .get(&g)
            .and_then(|archive| archive.canvases.last())
            .filter(|c| c.output.vfs.is_empty())
            .and_then(|c| c.output.visual_bounds)
    }

    fn invalidate_billboard_archive(&mut self, touched: Ref) {
        let Some(gui) = self.billboard_archive_owner.get(&touched).copied() else { return };
        self.drop_billboard_archive(gui);
    }

    fn drop_billboard_archive(&mut self, gui: Ref) {
        if let Some(archive) = self.billboard_canvases.remove(&gui) {
            for read in archive.reads {
                if self.billboard_archive_owner.get(&read) == Some(&gui) {
                    self.billboard_archive_owner.remove(&read);
                }
            }
        }
    }

    fn reuse_billboard_canvas(&mut self, g: Ref, key: [u32; 13]) {
        const BILLBOARD_ROOTS: usize = 512;
        const CANVASES_PER_ROOT: usize = 8;
        const VERTICES_PER_CANVAS: usize = 4096;
        if self.cache.get(&g).is_some_and(|c| c.key == key || billboard_key_scale_match(c.key, key)) {
            if let Some(archive) = self.billboard_canvases.get_mut(&g) {
                self.billboard_archive_tick = self.billboard_archive_tick.wrapping_add(1);
                archive.use_tick = self.billboard_archive_tick;
            }
            return;
        }
        let previous = self.billboard_canvases.get_mut(&g).and_then(|archive| {
            let exact = archive.canvases.iter().position(|canvas| canvas.output.key == key);
            let index = exact.or_else(|| {
                archive
                    .canvases
                    .iter()
                    .enumerate()
                    .filter(|(_, canvas)| billboard_key_scale_match(canvas.output.key, key))
                    .min_by(|(_, a), (_, b)| {
                        billboard_scale_score(a.output.key, key)
                            .total_cmp(&billboard_scale_score(b.output.key, key))
                    })
                    .map(|(idx, _)| idx)
            })?;
            Some(archive.canvases.remove(index))
        });
        let can_archive = self.cache.get(&g).is_some_and(|c| {
            c.vfs.is_empty() && c.citems.iter().map(|(_, mesh)| mesh.vertices.len()).sum::<usize>() <= VERTICES_PER_CANVAS
        });
        if can_archive {
            if self.billboard_canvases.len() >= BILLBOARD_ROOTS && !self.billboard_canvases.contains_key(&g) {
                if let Some(lru) = self
                    .billboard_canvases
                    .iter()
                    .min_by_key(|(_, archive)| archive.use_tick)
                    .map(|(&gui, _)| gui)
                {
                    self.drop_billboard_archive(lru);
                }
            }
            if let (Some(output), Some(boxes), Some((reads, children))) = (
                self.cache.remove(&g), self.root_boxes.get(&g), self.cache_owned.get(&g),
            ) {
                self.billboard_archive_tick = self.billboard_archive_tick.wrapping_add(1);
                let tick = self.billboard_archive_tick;
                let archive = self.billboard_canvases.entry(g).or_default();
                archive.use_tick = tick;
                for r in reads.iter().map(|(r, _)| *r).chain(children.iter().copied()) {
                    if archive.reads.insert(r) {
                        self.billboard_archive_owner.insert(r, g);
                    }
                }
                if archive.canvases.len() == CANVASES_PER_ROOT {
                    archive.canvases.remove(0);
                }
                archive.canvases.push(BillboardCanvas {
                    output, boxes: boxes.clone(), reads: reads.clone(), children: children.clone(),
                });
            }
        }
        if let Some(previous) = previous {
            if let Some(archive) = self.billboard_canvases.get_mut(&g) {
                if archive.canvases.is_empty() {
                    self.drop_billboard_archive(g);
                } else {
                    self.billboard_archive_tick = self.billboard_archive_tick.wrapping_add(1);
                    archive.use_tick = self.billboard_archive_tick;
                }
            }
            for r in self.layout_from.remove(&g).unwrap_or_default() {
                if r != g { self.layout.remove(&r); }
            }
            self.layout.extend(previous.boxes.iter().copied());
            self.layout_from.insert(g, previous.boxes.iter().map(|(r, _)| *r).collect());
            self.root_boxes.insert(g, previous.boxes);
            self.layout_changed = true;
            self.walk_reads = previous.reads;
            self.walk_kids = previous.children;
            self.cache_own(g);
            self.cache.insert(g, previous.output);
            rustudio_core::bench::add("gui_billboard_canvas_hit", 0.0, 1);
        }
    }

    /// Drops the memos of `from` and every object above it, up to GUI `g`.
    fn memo_up(&mut self, d: &Document, from: Ref, g: Ref) {
        let mut c = from;
        while c.is_some() && c != g {
            self.memo.remove(&c);
            match d.dom.get_by_ref(c) {
                Some(i) => c = i.parent(),
                None => break,
            }
        }
    }

    /// The GUIs drawn without an image that has since landed (decoded, or
    /// failed), or that can now start decoding (downloaded, and a decode
    /// slot free): their objects and the GUI are walked again, as a walk
    /// each frame while it loaded would have drawn them.
    fn wake_image_waiters(&mut self, d: &Document, store: &mut AssetStore, doc_dir: Option<&std::path::Path>) {
        if self.image_waiters.is_empty() {
            return;
        }
        let room = self.images_decoding.len() + self.images_ready.len() < GUI_DECODES_IN_FLIGHT;
        let landed: Vec<String> = self
            .image_waiters
            .keys()
            .filter(|id| {
                if self.images.contains_key(id.as_str()) {
                    return true;
                }
                !self.images_decoding.contains(id.as_str()) && room && !matches!(store.content(id, doc_dir), Fetch::Pending)
            })
            .cloned()
            .collect();
        for id in landed {
            for (g, r) in self.image_waiters.remove(&id).unwrap_or_default() {
                self.invalidate_billboard_archive(r);
                self.cache.remove(&g);
                self.memo_up(d, r, g);
            }
        }
    }

    /// The outside state cached GUIs were drawn with changed: drop those it
    /// touches (hover / press / focus / selection), or all (font atlas).
    fn cache_check(&mut self, ctx: &egui::Context, d: &Document, render_state: Option<&egui_wgpu::RenderState>) {
        let ppp = ctx.pixels_per_point();
        let (atlas, fill, atlas_gen, fonts) = ctx.fonts(|f| {
            let defs = f.definitions();
            (
                f.font_image_size(),
                f.font_atlas_fill_ratio(),
                f.font_atlas_generation(),
                (defs.font_data.len(), defs.families.len()),
            )
        });
        let gs = d.find_child(d.dom.root_ref(), "GuiService");
        let selected = gs.and_then(|gs| match d.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if d.exists(r) => Some(r),
            _ => None,
        });
        let selected_core = gs.and_then(|gs| match d.prop(gs, "SelectedCoreObject") {
            Some(Variant::Ref(r)) if d.exists(r) => Some(r),
            _ => None,
        });
        let selection_visible = super::share().selection_visible;
        let now = CacheWith {
            hovered: self.hovered.clone(),
            pressed: self.pressed.map(|p| p.0),
            focus: self.focus,
            selected,
            selected_core,
            selection_visible,
            atlas,
            fill,
            atlas_gen,
            fonts,
            ppp,
        };
        let was = std::mem::replace(&mut self.cache_with, now);
        // Skip speculative font-atlas prewarming on mobile (wasm32/iOS): pre-allocating
        // doubled atlas + mip textures burns 16-32 MB of GPU memory up front.
        let skip_prewarm = cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))
            && rustudio_core::rustudio_settings::mobile_ui();
        if let Some(rs) = render_state.filter(|_| !skip_prewarm) {
            // Large first-use clears can hold wgpu's submission lock while
            // the driver allocates backing pages, even on the prewarm worker.
            // Prepare the starting atlas and its first doubling. Larger
            // allocations are made by the existing upload path if needed.
            const MAX_PREWARM_TEXELS: usize = 16 * 1024 * 1024;
            let [width, height] = atlas;
            let texels = width * height;
            if texels > 0 && texels <= MAX_PREWARM_TEXELS {
                let key = rustudio_render::world_gui::mip_copy_key(width as u32, height as u32);
                egui_wgpu::prewarm::prewarm_once(&rs.device, &rs.queue, key);
            }
            if height > 0 && height < width && texels <= MAX_PREWARM_TEXELS / 2 {
                let (w, h) = (width as u32, height as u32 * 2);
                let keys = [rustudio_render::world_gui::font_atlas_key(w, h), rustudio_render::world_gui::mip_copy_key(w, h)];
                for key in keys {
                    egui_wgpu::prewarm::prewarm(&rs.device, &rs.queue, key);
                }
            }
        }
        // Memos of objects that are gone (now and then).
        self.memo_frames += 1;
        if self.memo_frames % 600 == 0 {
            self.memo.retain(|r, _| d.exists(*r));
            self.canvas_groups.retain(|r, h| {
                let keep = d.exists(*r);
                if !keep {
                    self.canvas_group_cpu.remove(&h.id());
                }
                keep
            });
            self.gpu_canvas_groups.retain(|r, t| {
                let keep = d.exists(*r);
                if !keep {
                    self.gpu_canvas_by_tex.remove(&t.tex_id);
                }
                keep
            });
            self.text_fit.retain_drawn(|r| d.exists(r));
        }
        // egui's atlas only grew taller (it doubles): the kept triangles'
        // font UVs are texel × (1 / height), so scaling their V by the
        // power-of-two ratio gives, bit for bit, what tessellating again
        // would. Everything else stays kept.
        let grew = was.atlas[0] != 0
            && atlas_gen == was.atlas_gen
            && atlas[0] == was.atlas[0]
            && atlas[1] > was.atlas[1]
            && (atlas[1] / was.atlas[1].max(1)).is_power_of_two()
            && atlas[1] % was.atlas[1].max(1) == 0
            && fill >= was.fill
            && fonts == was.fonts
            && ppp == was.ppp;
        if grew {
            rustudio_core::bench::add("gui_atlas_grow", 0.0, 1);
            if std::env::var_os("RUSTUDIO_ATLAS_TRACE").is_some() {
                eprintln!("[atlas] grew {:?} -> {:?}: kept GUIs rescaled", was.atlas, atlas);
            }
            self.rescale_font_uvs(was.atlas[1] as f32 / atlas[1] as f32);
        }
        if atlas != was.atlas {
            // (textures made ahead for sizes the atlas has passed go; the
            // current size's may still be waiting to be taken this frame)
            let (w, h) = (atlas[0] as u32, atlas[1] as u32);
            use rustudio_render::world_gui::{font_atlas_key, mip_copy_key};
            egui_wgpu::prewarm::drop_except(&[font_atlas_key(w, h), mip_copy_key(w, h), font_atlas_key(w, h * 2), mip_copy_key(w, h * 2)]);
        }
        // (egui's atlas grew wider, or started over: glyph UVs moved)
        if !grew && (atlas_gen != was.atlas_gen || atlas != was.atlas || fill < was.fill || fonts != was.fonts || ppp != was.ppp) {
            rustudio_core::bench::add("gui_atlas_reset", 0.0, 1);
            if std::env::var_os("RUSTUDIO_ATLAS_TRACE").is_some() {
                eprintln!("[atlas] {:?} -> {:?} fill {} -> {} gen {} -> {} fonts {:?} -> {:?}", was.atlas, atlas, was.fill, fill, was.atlas_gen, atlas_gen, was.fonts, fonts);
            }
            if fonts != was.fonts || ppp != was.ppp {
                self.text_fit = Default::default();
            } else if atlas_gen != was.atlas_gen || atlas[0] != was.atlas[0] || fill < was.fill {
                // Height growth changes normalized mesh UVs below, but not
                // the pixel coordinates stored by the galleys.
                self.text_fit.clear_galleys();
            }
            self.memo.clear();
            self.cache.clear();
            self.clear_billboard_canvases();
            return;
        }
        let now = &self.cache_with;
        let vis_changed = now.selection_visible != was.selection_visible;
        let touched: Vec<Ref> = now
            .hovered
            .symmetric_difference(&was.hovered)
            .copied()
            .chain([now.pressed, was.pressed].into_iter().flatten().filter(|_| now.pressed != was.pressed))
            .chain([now.focus, was.focus].into_iter().flatten().filter(|_| now.focus != was.focus))
            .chain([now.selected, was.selected].into_iter().flatten().filter(|_| vis_changed || now.selected != was.selected))
            .chain([now.selected_core, was.selected_core].into_iter().flatten().filter(|_| vis_changed || now.selected_core != was.selected_core))
            .collect();
        for r in touched {
            self.invalidate_billboard_archive(r);
            if let Some((g, _, _)) = self.cache_owner.get(&r).copied() {
                self.cache.remove(&g);
                self.memo_up(d, r, g);
            }
        }
        // UIPageLayout jumps / tweens mutate GuiShare::pages outside the DOM.
        let (pages_rev, page_lays) = {
            let sh = super::share();
            if sh.pages_rev != self.pages_rev {
                (sh.pages_rev, sh.pages.keys().copied().collect::<Vec<_>>())
            } else {
                (self.pages_rev, Vec::new())
            }
        };
        if pages_rev != self.pages_rev {
            self.pages_rev = pages_rev;
            let prev = std::mem::replace(&mut self.last_pages, page_lays.clone());
            for lay in page_lays.into_iter().chain(prev) {
                let target = if self.cache_owner.contains_key(&lay) {
                    Some(lay)
                } else {
                    d.dom.get_by_ref(lay).map(|i| i.parent()).filter(|p| p.is_some())
                };
                if let Some(t) = target {
                    if let Some((g, _, _)) = self.cache_owner.get(&t).copied() {
                        self.cache.remove(&g);
                        self.memo_up(d, t, g);
                    }
                }
            }
        }
        // Path2D control points, SortOrder.Custom orders, and StyleSheet overrides mutate GuiShare outside the DOM.
        let (p2d_rev, cs_rev, st_rev) = {
            let sh = super::share();
            (sh.path2d_rev, sh.custom_sorts_rev, sh.styled_rev)
        };
        if p2d_rev != self.path2d_rev || cs_rev != self.custom_sorts_rev || st_rev != self.styled_rev {
            self.path2d_rev = p2d_rev;
            self.custom_sorts_rev = cs_rev;
            self.styled_rev = st_rev;
            self.cache.clear();
            self.memo.clear();
            self.clear_billboard_canvases();
        }
    }

    fn screen_root(&self, rect: Rect, screen: Rect, insets: Option<u32>, inset: f32) -> (Target, [f32; 2], [f32; 2]) {
        let bar = self.topbar_inset.unwrap_or_else(|| {
            crate::gui::fallback_topbar_inset(rect.width(), self.topbar_chat.unwrap_or(true))
        });
        screen_root(rect, screen, insets, inset, bar)
    }

    /// Draws every GUI in view and remembers what can be clicked.
    pub fn draw(&mut self, ctx: &egui::Context, painter: &egui::Painter, mut inp: DrawIn<'_>) {
        let _styled = super::enter_styled(inp.doc.id);
        self.vf_live.clear();
        self.hits.clear();
        for b in self.world_batches.drain(..) {
            rustudio_render::world_gui::recycle_batch(&mut self.world_batch_pool, b);
        }
        super::note_text_pass(ctx);
        let retry_epoch = inp.store.retry_epoch();
        if retry_epoch != self.last_retry_epoch {
            self.last_retry_epoch = retry_epoch;
            let prev_img = self.images.len();
            self.images.retain(|_, v| !matches!(v, Img::Failed));
            self.fx_images.retain(|_, v| !matches!(v, FxImg::Failed));
            if self.images.len() != prev_img {
                self.memo.clear();
                self.cache.clear();
                self.clear_billboard_canvases();
            }
        }
        self.poll_images(ctx);
        self.cache_check(ctx, inp.doc, inp.render_state);
        self.wake_image_waiters(inp.doc, &mut *inp.store, inp.doc_dir);
        let verify = debug_env(DebugEnv::Verify);
        self.text_fit.begin_frame(ctx, !verify && !inp.fixed_step);
        if self.retry_missing_faces(inp.store) {
            self.memo.clear();
            self.cache.clear();
            self.clear_billboard_canvases();
        }
        if inp.roots == Roots::View {
            self.preload_faces(ctx, inp.store, inp.doc);
        }
        self.fx_frame(inp.doc);
        if (inp.playing && inp.roots == Roots::View) || inp.roots == Roots::CoreGui {
            let _a = rustudio_core::bench::scope("gui_adorn");
            let view = match self.device {
                Some(f) if inp.roots == Roots::View => f.screen,
                _ => inp.rect,
            };
            self.draw_adornments(inp.doc, inp.cam, view, painter, Some((ctx, inp.store)));
        }
        if inp.roots == Roots::View && inp.playing {
            self.draw_messages(ctx, painter, inp.store, inp.doc, inp.rect);
        }
        let pre = rustudio_core::bench::scope("gui_pre");
        let d = inp.doc;
        let root = d.dom.root_ref();
        let rect = inp.rect;
        // A simulated device: the GUI is laid out in its points (Game moves
        // the shapes into place), its whole screen around the safe-area view.
        let (screen, ppp_out) = match self.device {
            Some(f) if inp.roots == Roots::View => (f.screen, ctx.pixels_per_point() * f.scale),
            _ => (rect, ctx.pixels_per_point()),
        };
        let mut roots: Vec<Root> = Vec::new();

        // ScreenGuis: the LocalPlayer's PlayerGui while playing; StarterGui
        // (ShowDevelopmentGui) while editing, as Studio shows them.
        let local_player = if inp.playing {
            d.find_child(root, "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
                Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
                _ => None,
            })
        } else {
            None
        };
        let screen_parent = if inp.roots != Roots::View {
            None
        } else if inp.playing {
            local_player.and_then(|lp| d.find_child(lp, "PlayerGui"))
        } else {
            d.find_child(root, "StarterGui")
                .filter(|sg| boolp(d, *sg, "ShowDevelopmentGui", true))
        };
        // `(gui_ref, Option<(parent_screen_layer, parent_display_order)>)`
        let mut layered: Vec<(Ref, Option<(u8, i64)>)> = Vec::new();
        if let Some(pg) = screen_parent {
            let mut stack: Vec<Ref> = children(d, pg);
            stack.reverse();
            while let Some(g) = stack.pop() {
                let Some(class) = d.class_of(g) else { continue };
                match class.as_str() {
                    "ScreenGui" => {
                        if !boolp(d, g, "Enabled", true) {
                            continue;
                        }
                        // ScreenInsets None / DeviceSafeInsets (IgnoreGuiInset, which
                        // doc.rs derives from it both ways): the whole view.
                        // TopbarSafeInsets: the top bar's free area, GuiService.TopbarInset
                        // (right of Roblox's buttons, the bar's height) — TopbarPlus's
                        // ScreenGui, whose icons sit at Y scale 0.5 of it, next to the
                        // chat button.
                        let si = enum_u32(d.prop(g, "ScreenInsets"));
                        let ignore = matches!(si, Some(0) | Some(1));
                        let inset = if ignore { 0.0 } else { mech::GUI_TOP_INSET };
                        // Editing (StarterGui): no top bar in the edit DataModel, so
                        // every ScreenGui covers the whole view at AbsolutePosition
                        // 0, 0 whatever its ScreenInsets (STUDIO-FACTS F46;
                        // checks/gui-layout/studio captures: GetGuiInset 0, the
                        // CoreUISafeInsets ScreenGui at 0, 0 the viewport's size).
                        // Roblox's UIEditor draws its outline and handles at the
                        // frame's AbsolutePosition in a default ScreenGui it makes
                        // in CoreGui (UIEditor.rbxm CoreGuiManager.createScreenGui
                        // sets only ClipToDeviceSafeArea / SafeAreaCompatibility),
                        // drawn here with no inset (Roots::CoreGui): with the 58 px
                        // inset this ScreenGui sat that far below the outline.
                        let (target, canvas, abs_offset) = if inp.playing {
                            self.screen_root(rect, screen, si, inset)
                        } else {
                            (Target::Screen(rect.min), [rect.width(), rect.height()], [0.0, 0.0])
                        };
                        let parent_order = num(d, g, "DisplayOrder", 0.0) as i64;
                        roots.push(Root {
                            on_top: true,
                            layer: 2,
                            sub_layer: 0,
                            sub_order: 0,
                            light_look: [0.0, 1.0],
                            order: parent_order,
                            dist: 0.0,
                            gui: g,
                            target,
                            canvas,
                            abs_offset,
                            core: false,
                        });
                        // BillboardGuis / SurfaceGuis kept in a ScreenGui (the
                        // proximity prompts' ProximityPrompts gui) draw at
                        // their Adornee; nested ScreenGuis (e.g. F3X popups)
                        // render as their own ScreenGui roots.
                        let mut nested = Vec::new();
                        for c in children(d, g) {
                            match d.class_of(c).as_deref() {
                                Some("BillboardGui" | "SurfaceGui") => {
                                    if boolp(d, c, "Enabled", true)
                                        && matches!(d.prop(c, "Adornee"), Some(Variant::Ref(a)) if d.exists(a))
                                    {
                                        layered.push((c, Some((2, parent_order))));
                                    }
                                }
                                Some("ScreenGui" | "Folder") => nested.push(c),
                                _ => {}
                            }
                        }
                        nested.reverse();
                        stack.extend(nested);
                    }
                    "SurfaceGui" | "BillboardGui" => {
                        if boolp(d, g, "Enabled", true) {
                            layered.push((g, None));
                        }
                    }
                    "Folder" => {
                        let mut k = children(d, g);
                        k.reverse();
                        stack.extend(k);
                    }
                    _ => {}
                }
            }
        }
        // CoreGui during Play: Roblox's built-in in-experience UIs (ExperienceChat,
        // bubbleChat BillboardGuis, top-bar chat toggle) live in CoreGui, respecting
        // ScreenInsets / DisplayOrder just like PlayerGui.
        let core_layered = layered.len();
        if inp.playing && inp.roots == Roots::View && !self.hide_core_gui {
            if let Some(core) = d.find_child(root, "CoreGui") {
                // (where its GUIs are only changes with CoreGui's tree:
                // listed again then, not walked every frame through
                // RobloxGui's thousands of module Folders, nor on every
                // tree change elsewhere: `sync_roots` marks it stale from
                // the journal, and a tree change it didn't see rebuilds it)
                let key = (d.id, core);
                if self.core_plan.as_ref().is_none_or(|p| p.key != key || p.stale || p.rev != d.tree_revision) {
                    let mut plan = CorePlan { key, nodes: Vec::new(), seen: Default::default(), rev: d.tree_revision, stale: false };
                    plan.seen.insert(core);
                    for c in children(d, core) {
                        core_plan(d, c, &mut plan.nodes, &mut plan.seen);
                    }
                    self.core_plan = Some(plan);
                }
                let plan = &self.core_plan.as_ref().expect("planned").nodes;
                let mut i = 0;
                while i < plan.len() {
                    match plan[i] {
                        CoreNode::Screen { gui: g, end } => {
                            if !boolp(d, g, "Enabled", true) {
                                i = end;
                                continue;
                            }
                            let si = enum_u32(d.prop(g, "ScreenInsets"));
                            let ignore = matches!(si, Some(0) | Some(1));
                            let inset = if ignore { 0.0 } else { mech::GUI_TOP_INSET };
                            let (target, canvas, abs_offset) = self.screen_root(rect, screen, si, inset);
                            roots.push(Root {
                                on_top: true,
                                // CoreGui ScreenGuis always render above PlayerGui ScreenGuis
                                // regardless of DisplayOrder (e.g. CoreGui.PlayerList above game HUD).
                                layer: 3,
                                sub_layer: 0,
                                sub_order: 0,
                                light_look: [0.0, 1.0],
                                order: num(d, g, "DisplayOrder", 0.0) as i64,
                                dist: 0.0,
                                gui: g,
                                target,
                                canvas,
                                abs_offset,
                                core: true,
                            });
                        }
                        CoreNode::Layered(c) => {
                            if boolp(d, c, "Enabled", true)
                                && matches!(d.prop(c, "Adornee"), Some(Variant::Ref(a)) if d.exists(a))
                            {
                                layered.push((c, None));
                            }
                        }
                    }
                    i += 1;
                }
            }
        }
        let core_layered = core_layered..layered.len();
        match inp.roots {
            Roots::View => {}
            // A plugin's dock widget: its panel's content is the canvas, in
            // widget pixels from the panel's top-left.
            Roots::Widget(w) => {
                if d.exists(w) {
                    roots.push(Root {
                        on_top: true,
                        layer: 2,
                        sub_layer: 0,
                        sub_order: 0,
                        light_look: [0.0, 1.0],
                        order: 0,
                        dist: 0.0,
                        gui: w,
                        target: Target::Screen(rect.min),
                        canvas: [rect.width(), rect.height()],
                        abs_offset: [0.0, 0.0],
                        core: false,
                    });
                }
            }
            // CoreGui in the edit viewport: its ScreenGuis (directly in it or
            // in Folders) cover the whole view with no inset (F46: the
            // viewport's size, IgnoreGuiInset false).
            Roots::CoreGui => {
                if let Some(core) = d.find_child(root, "CoreGui") {
                    let mut stack: Vec<Ref> = children(d, core);
                    stack.reverse();
                    while let Some(g) = stack.pop() {
                        let Some(class) = d.class_of(g) else { continue };
                        if class == "ScreenGui" {
                            if boolp(d, g, "Enabled", true) {
                                roots.push(Root {
                                    on_top: true,
                                    layer: 2,
                                    sub_layer: 0,
                                    sub_order: 0,
                                    light_look: [0.0, 1.0],
                                    order: num(d, g, "DisplayOrder", 0.0) as i64,
                                    dist: 0.0,
                                    gui: g,
                                    target: Target::Screen(rect.min),
                                    canvas: [rect.width(), rect.height()],
                                    abs_offset: [0.0, 0.0],
                                    core: false,
                                });
                                let mut k = children(d, g);
                                k.reverse();
                                stack.extend(k);
                            }
                        } else if !doc::is_a(&class, "LayerCollector") && !doc::is_a(&class, "GuiObject") {
                            let mut k = children(d, g);
                            k.reverse();
                            stack.extend(k);
                        }
                    }
                }
            }
        }
        // (the cached SurfaceGuis' properties need the journal `sync_roots`
        // / `sync_plugin` read for this document)
        let specs_ok = d.id == self.roots_doc;
        if !specs_ok {
            self.surface_specs.clear();
            self.root_props.clear();
            self.surface_geo.clear();
        }
        let first_world = layered.len();
        layered.extend(self.world_roots.iter().copied().filter(|g| {
            !matches!(inp.roots, Roots::Widget(_)) && d.exists(*g) && match self.surface_specs.get(g) {
                Some(spec) => spec.enabled,
                None => boolp(d, *g, "Enabled", true),
            }
        }).map(|g| (g, None)));
        drop(pre);
        let place = rustudio_core::bench::scope("gui_place");
        let safe_rect = rect;
        // From here on the whole screen: a simulated device's world GUIs and
        // ScreenGui clips cover its notch too, and its pixels are its scale.
        let rect = screen;
        let view_proj = inp.cam.view_proj(rect);
        for (i, (g, parent_screen)) in layered.into_iter().enumerate() {
            if let Some(lp) = local_player {
                if d.class_of(g).as_deref() == Some("BillboardGui")
                    && matches!(d.prop(g, "PlayerToHideFrom"), Some(Variant::Ref(hide)) if hide == lp)
                {
                    continue;
                }
            }
            // SurfaceGuis under Workspace: their own properties from the
            // last frame unless the journal touched them, the part's
            // placement read now.
            let spec = (specs_ok && i >= first_world)
                .then(|| {
                    let fresh = self.surface_specs.get(&g).is_some_and(|s| s.current(d));
                    if !fresh {
                        let spec = SurfaceSpec::read(d, g)?;
                        self.surface_specs.insert(g, spec);
                    }
                    self.surface_specs.get(&g).copied()
                })
                .flatten();
            let placed = match spec {
                Some(spec) => {
                    let geo = self.surface_geo.entry(g).or_default();
                    spec.place_kept(d, inp.cam, geo).map(|p| (p, spec.on_top, spec.light_props, spec.z_offset))
                }
                None => place_3d(d, inp.cam, &view_proj, rect, g, &mut self.billboard_model_centers).map(|p| {
                    let on_top = boolp(d, g, "AlwaysOnTop", false);
                    let light_props = if on_top { [0.0; 2] } else { light_props(d, g) };
                    (p, on_top, light_props, num(d, g, "ZOffset", 0.0) as i64)
                }),
            };
            if let Some(((target, canvas, dist), on_top, light_props, z_offset)) = placed {
                // AlwaysOnTop disables lighting (0.0);
                // otherwise `[sqrt(LightInfluence), Brightness]`.
                let light_look = if on_top {
                    [0.0, 1.0]
                } else {
                    [light_props[0].sqrt(), light_props[1]]
                };
                // An `AlwaysOnTop` BillboardGui/SurfaceGui parented under a
                // ScreenGui (such as `PlayerGui.ProximityPrompts`) renders and
                // hit-tests at its parent ScreenGui's layer & DisplayOrder with
                // `sub_layer = 1`, placing it above sibling DisplayOrder=0 HUD
                // ScreenGuis like `TouchGui` while still yielding to higher
                // DisplayOrder modal ScreenGuis and CoreGui.
                let (layer, order, sub_layer, sub_order) = match (on_top, parent_screen) {
                    (true, Some((p_layer, p_order))) => (p_layer, p_order, 1u8, z_offset),
                    _ => (u8::from(on_top), z_offset, 0u8, 0i64),
                };
                roots.push(Root {
                    on_top,
                    layer,
                    sub_layer,
                    sub_order,
                    light_look,
                    order,
                    dist,
                    gui: g,
                    target,
                    canvas,
                    abs_offset: [0.0, 0.0],
                    core: core_layered.contains(&i),
                });
            }
        }
        // ScreenGuis on a DisplayOrder tie: the one that came into the
        // PlayerGui (CoreGui) or was enabled last draws on top [verified: a
        // game's team menu, enabled after the HUD ScreenGui came in,
        // drew over its crosshair in a Roblox client; the 0.747 client's
        // render notes, Studio and 0.747 client captures]. One that isn't
        // drawn loses its place.
        {
            let screens: HashSet<Ref> = roots
                .iter()
                .filter(|r| r.layer == 2 && r.sub_layer == 0)
                .map(|r| r.gui)
                .collect();
            self.screen_seq.retain(|g, _| screens.contains(g));
            for r in roots.iter().filter(|r| r.layer == 2 && r.sub_layer == 0) {
                self.screen_seq.entry(r.gui).or_insert_with(|| {
                    self.next_screen_seq += 1;
                    self.next_screen_seq
                });
            }
        }
        // Back to front: 3D GUIs (far first, AlwaysOnTop after), then ScreenGuis by DisplayOrder.
        {
            let _sort = rustudio_core::bench::scope("gui_z_sort");
            // (stably by layer, order, sub_layer, sub_order, then far to near:
            // the same order as a stable sort of the roots, sorting small keys instead)
            let mut keys: Vec<(u8, i64, u8, i64, f32, u64, u32)> = roots
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let seq = if r.layer == 2 && r.sub_layer == 0 {
                        self.screen_seq.get(&r.gui).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    (r.layer, r.order, r.sub_layer, r.sub_order, r.dist, seq, i as u32)
                })
                .collect();
            keys.sort_unstable_by(|a, b| {
                a.0.cmp(&b.0)
                    .then(a.1.cmp(&b.1))
                    .then(a.2.cmp(&b.2))
                    .then(a.3.cmp(&b.3))
                    .then(b.4.total_cmp(&a.4))
                    .then(a.5.cmp(&b.5))
                    .then(a.6.cmp(&b.6))
            });
            let mut slots: Vec<Option<Root>> = roots.drain(..).map(Some).collect();
            roots.extend(keys.iter().map(|k| slots[k.6 as usize].take().expect("each root once")));
        }
        drop(place);

        // (No prepared discs: they only speed up small circles.)
        let (mut atlas, mut atlas_gen) = ctx.fonts(|f| (f.font_image_size(), f.font_atlas_generation()));
        // The renderer's reverse-Z projection: the depth the world GUI pass tests.
        let view_proj_rz = inp.cam.view_proj_reverse_z(rect);
        let mut tess = GuiTessellator::new(ppp_out, ctx.pixels_per_point(), atlas);
        let mut out: Vec<Shape> = Vec::new();
        // World GUI triangles in root order: each world root's own batches,
        // or a SurfaceGui reprojection job run after the loop (on several
        // threads when there are many vertices), appended in this order.
        let mut world_parts: Vec<WorldPart> = Vec::new();
        let mut surface_jobs: Vec<SurfaceJob> = Vec::new();
        let mut projected: Vec<Pos2> = Vec::new();
        let surface_view = SurfaceView {
            view_proj,
            view_proj_rz,
            cam_pos: inp.cam.pos,
            rect,
            ppp: ppp_out,
        };
        let mut cached_roots = 0;
        let mut triangle_counts = [0, 0, 0];
        let mut drawn_roots: Vec<Ref> = Vec::with_capacity(roots.len());
        // (RUSTUDIO_GUI_CACHE_WHY: say why each GUI was walked)
        let why_on = debug_env(DebugEnv::Why);
        // Insertion index in `out` where ScreenGuis (layer >= 2) begin, so
        // AlwaysOnTop Humanoid overhead nameplates render over 3D geometry and
        // underneath ScreenGuis (HUD, menus, chat).
        let mut screen_out_start: Option<usize> = None;
        for root in roots {
            if root.layer >= 2 && screen_out_start.is_none() {
                screen_out_start = Some(out.len());
            }
            let _core_scope = root.core.then(|| rustudio_core::bench::scope("gui_core_root"));
            let g = root.gui;
            let read_props = || {
                let class = d.class_of(g).unwrap_or_default();
                let class = class.as_str();
                RootProps {
                    // ZIndexBehavior: Global 0, Sibling 1.
                    global_z: enum_u32(d.prop(g, "ZIndexBehavior")).unwrap_or(0) == 0,
                    screen_gui: class == "ScreenGui",
                    clips: doc::is_a(class, "PluginGui")
                        || boolp(d, g, "ClipsDescendants", class == "SurfaceGui"),
                    clip_safe: class == "ScreenGui"
                        && boolp(d, g, "ClipToDeviceSafeArea", false)
                        && enum_u32(d.prop(g, "ScreenInsets")) != Some(0),
                    // SafeAreaCompatibility defaults to FullscreenExtension (1) in Roblox.
                    fullscreen_ext: class == "ScreenGui"
                        && enum_u32(d.prop(g, "SafeAreaCompatibility")).unwrap_or(1) == 1,
                }
            };
            // (kept while the journal is this document's: see cache_marks)
            let RootProps { global_z, screen_gui, clips, clip_safe, fullscreen_ext } = if specs_ok {
                *self.root_props.entry(g).or_insert_with(read_props)
            } else {
                read_props()
            };
            let canvas_rect =
                Rect::from_min_size(Pos2::ZERO, egui::vec2(root.canvas[0], root.canvas[1]));
            let clip = if screen_gui {
                // A ScreenGui's content is not held to its inset box (Roblox: a Frame at Y offset
                // -58 in a CoreUISafeInsets gui shows under the top bar; fullscreen scrims extend
                // behind notches/home bars unless ClipToDeviceSafeArea is true).
                let clip_rect = if clip_safe { safe_rect } else { screen };
                match root.target {
                    Target::Screen(o) => Rect::from_min_max(clip_rect.min - o.to_vec2(), clip_rect.max - o.to_vec2()),
                    _ => canvas_rect,
                }
            } else if clips {
                canvas_rect
            } else {
                Rect::EVERYTHING
            };
            let root_box = GuiBox {
                pos: root.abs_offset,
                size: root.canvas,
                rot: 0.0,
                ..Default::default()
            };
            if self.layout.insert(g, root_box) != Some(root_box) {
                self.layout_changed = true;
            }
            drawn_roots.push(g);
            // A clipped SurfaceGui that can't colour a pixel of the view
            // (off to the side, or too far to cover a pixel centre) isn't
            // walked: scripts keep reading its last layout (its canvas
            // doesn't depend on the camera).
            if let Target::Surface { tl, tr, bl, curvature_deg } = root.target {
                if clip != Rect::EVERYTHING && curvature_deg <= 0.1 && !surface_in_view(&view_proj, rect, ppp_out, tl, tr, bl) {
                    // (its entries from its last walk stay in `layout`)
                    rustudio_core::bench::add("gui_unseen", 0.0, 1);
                    continue;
                }
            }
            // An off-screen BillboardGui isn't walked or projected (in Edit and
            // Play mode, matching SurfaceGui above). Unclipped billboards use
            // their cached visual envelope once walked, or a generous fallback
            // before their first walk so billboards crossing ±90° never blow up
            // canvas/text-fit work miles off-screen.
            if let Target::Billboard(center, _) = root.target {
                let projected = if clip != Rect::EVERYTHING {
                    Rect::from_center_size(center, canvas_rect.size()).expand(1.0 / ppp_out)
                } else if let Some(vb) = self.billboard_visual_bounds(g) {
                    vb.projected_rect(center, root.canvas, 1.0 / ppp_out)
                } else {
                    let fallback = egui::vec2(
                        canvas_rect.width() * 4.0 + 512.0,
                        canvas_rect.height() * 4.0 + 512.0,
                    );
                    Rect::from_center_size(center, fallback).expand(1.0 / ppp_out)
                };
                if !projected.intersects(rect) {
                    rustudio_core::bench::add("gui_unseen", 0.0, 1);
                    continue;
                }
            }
            // A ScreenGui nothing touched since it was walked is drawn from
            // what that walk made.
            // A GUI nothing touched since it was walked is drawn from what
            // that walk made: a ScreenGui's screen triangles as they are, a
            // SurfaceGui's / BillboardGui's canvas triangles projected again.
            let screen_root = matches!(root.target, Target::Screen(_));
            let key = {
                let (ox, oy, kind) = match root.target {
                    Target::Screen(o) => (o.x, o.y, 0.0),
                    Target::Surface { .. } => (0.0, 0.0, 1.0),
                    Target::Billboard(..) => (0.0, 0.0, 2.0),
                };
                [
                    ox, oy, root.canvas[0], root.canvas[1], root.abs_offset[0], root.abs_offset[1],
                    clip.min.x, clip.min.y, clip.max.x, clip.max.y, ppp_out,
                    ((global_z as u32) | ((clip_safe as u32) << 1) | ((fullscreen_ext as u32) << 2)) as f32, kind,
                ]
                .map(f32::to_bits)
            };
            // (RUSTUDIO_GUI_CACHE_VERIFY: walk it anyway and compare)
            if !verify && matches!(root.target, Target::Billboard(..)) {
                self.reuse_billboard_canvas(g, key);
            }
            let mut kept: Option<RootCache> = None;
            let mut reuse: Option<RootCache> = None;
            let is_billboard = matches!(root.target, Target::Billboard(..));
            if let Some(c) = self
                .cache
                .get(&g)
                .filter(|c| c.key == key || (!verify && is_billboard && billboard_key_scale_match(c.key, key)))
            {
                // (its ViewportFrames' images are the renderer's, updated in
                // place: kept unless one got a new texture)
                let vfs_ok = c.vfs.iter().all(|v| {
                    let now = self.vf_tex.get(v).filter(|t| Some(&t.1) == self.vf_size.get(v)).map(|t| t.0);
                    self.vf_walked.get(v).is_some_and(|w| *w == now && now.is_some())
                });
                if vfs_ok {
                    self.vf_live.extend(c.vfs.iter().copied());
                    if let std::collections::hash_map::Entry::Vacant(entry) = self.layout_from.entry(g) {
                        if let Some(boxes) = self.root_boxes.get(&g) {
                            self.layout.extend(boxes.iter().copied());
                            entry.insert(boxes.iter().map(|(r, _)| *r).collect());
                            self.layout_changed = true;
                        }
                    }
                }
                if vfs_ok && verify {
                    kept = self.cache.remove(&g);
                } else if vfs_ok && screen_root {
                    let c = self.cache.get(&g).unwrap();
                    out.extend(c.shapes.iter().cloned());
                    self.hits.extend(c.hits.iter().cloned());
                    crate::runtime::domains::services::perf::draw(crate::runtime::domains::services::perf::UI2D, c.ui2d.0, c.ui2d.1);
                    cached_roots += 1;
                    continue;
                } else if vfs_ok {
                    reuse = self.cache.remove(&g);
                    cached_roots += 1;
                }
            }
            let (target, canvas) = (root.target, root.canvas);
            // World GUIs go to the renderer's pass (depth-tested, lit and
            // tone-mapped with the scene, as Studio's); AlwaysOnTop ones and
            // ScreenGuis to egui over the view (Studio draws AlwaysOnTop
            // colours as they are: tools/fidelity gui-depth).
            let world = !matches!(target, Target::Screen(_)) && !root.on_top;
            let light_look = root.light_look;
            // A canvas point's reverse-Z depth (SurfaceGui: its world point;
            // BillboardGui: its anchor's).
            // (and its distance from the camera, for fog).
            // (a world point's)
            let depth_at = |w: Vec3| -> (f32, f32) {
                let c = view_proj_rz * w.extend(1.0);
                let dist = (w - inp.cam.pos).length();
                (if c.w <= 1e-6 { 1.0 } else { c.z / c.w }, dist)
            };
            // A SurfaceGui canvas point's world point (flat or CurvedHorizontally).
            let surface_point = |p: Pos2| -> Option<Vec3> {
                let Target::Surface { tl, tr, bl, curvature_deg } = target else {
                    return None;
                };
                let (u, v) = (p.x / canvas[0].max(1.0), p.y / canvas[1].max(1.0));
                if curvature_deg.abs() > 0.1 {
                    let right_vec = tr - tl;
                    let w_studs = right_vec.length();
                    if w_studs > 1e-4 {
                        let theta = curvature_deg.to_radians();
                        let r = w_studs / theta;
                        let r_hat = right_vec / w_studs;
                        let n_hat = (bl - tl).cross(right_vec).normalize_or_zero();
                        let top_center = (tl + tr) * 0.5;
                        let alpha = (u - 0.5) * theta;
                        return Some(
                            top_center
                                + r_hat * (r * alpha.sin())
                                + n_hat * (r * (1.0 - alpha.cos()))
                                + (bl - tl) * v,
                        );
                    }
                }
                Some(tl + (tr - tl) * u + (bl - tl) * v)
            };
            // A world point, outward normal, reverse-Z depth, and distance for
            // BillboardGui / curved SurfaceGui `GuiVertex` submission.
            let billboard_normal = (-inp.cam.forward()).normalize_or_zero();
            let world_and_normal = |p: Pos2| -> (Vec3, Vec3) {
                match target {
                    Target::Surface { tl, tr, bl, curvature_deg } => {
                        let w = surface_point(p).expect("a surface");
                        let right_vec = tr - tl;
                        let n_hat = (bl - tl).cross(right_vec).normalize_or_zero();
                        let n = if curvature_deg.abs() > 0.1 {
                            let w_studs = right_vec.length();
                            if w_studs > 1e-4 {
                                let u = p.x / canvas[0].max(1.0);
                                let alpha = (u - 0.5) * curvature_deg.to_radians();
                                let r_hat = right_vec / w_studs;
                                (n_hat * alpha.cos() - r_hat * alpha.sin()).normalize_or_zero()
                            } else {
                                n_hat
                            }
                        } else {
                            n_hat
                        };
                        (w, n)
                    }
                    Target::Billboard(_, at) => (at, billboard_normal),
                    Target::Screen(_) => (Vec3::ZERO, Vec3::Z),
                }
            };
            // A world point's screen position and clip-space w.
            let project_w = |world: Vec3| -> Option<(Pos2, f32)> {
                let clip = view_proj * world.extend(1.0);
                if clip.w <= 1e-4 {
                    return None;
                }
                let ndc = clip.truncate() / clip.w;
                Some((
                    Pos2::new(
                        rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
                        rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
                    ),
                    clip.w,
                ))
            };
            let project = |world: Vec3| project_w(world).map(|(p, _)| p);
            // SurfaceGuis: a canvas point's screen position and w.
            let surface = |p: Pos2| -> Option<(Pos2, f32)> { project_w(surface_point(p)?) };
            let billboard_origin = match target {
                Target::Billboard(center, _) => center - egui::vec2(canvas[0] * 0.5, canvas[1] * 0.5),
                _ => Pos2::ZERO,
            };
            let bb_scale = match (&target, reuse.as_ref()) {
                (Target::Billboard(..), Some(c)) if c.key != key => {
                    let cw = f32::from_bits(c.key[2]).max(1.0);
                    let ch = f32::from_bits(c.key[3]).max(1.0);
                    egui::vec2(canvas[0] / cw, canvas[1] / ch)
                }
                _ => egui::vec2(1.0, 1.0),
            };
            let map = |p: Pos2| -> Option<Pos2> {
                match target {
                    Target::Screen(o) => Some(o + p.to_vec2()),
                    Target::Billboard(..) => Some(Pos2::new(
                        billboard_origin.x + p.x * bb_scale.x,
                        billboard_origin.y + p.y * bb_scale.y,
                    )),
                    Target::Surface { .. } => project(surface_point(p)?),
                }
            };
            let perspective = matches!(target, Target::Surface { .. });
            let ppp = ppp_out;
            // Whether an item can colour any pixel of the view, in two
            // halves: its bounds (turned, clipped) in the canvas, kept with
            // its triangles (None: nothing to draw)...
            let canvas_bounds = |it: &walk::Item| -> Option<Rect> {
                // (+ the tessellator's feathering, 1 / ppp canvas units)
                let b = it.shape.visual_bounding_rect();
                if !b.is_positive() {
                    return None;
                }
                let b = b.expand(1.0 / ppp);
                let c = [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()]
                    .map(|p| it.aff.apply(p));
                let mut b = Rect::from_points(&c);
                if it.clip != Rect::EVERYTHING {
                    b = b.intersect(it.clip);
                    if !b.is_positive() {
                        return None;
                    }
                }
                Some(b)
            };
            // ... and, each frame, those bounds on screen must overlap the
            // view and hold a pixel centre (the GUI pass has no MSAA, so a
            // triangle with none draws nothing). Unknown (behind the
            // camera) counts as yes.
            let on_screen = |b: Rect| -> bool {
                let mut s = Rect::NOTHING;
                for p in [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()] {
                    match map(p) {
                        Some(q) => s.extend_with(q),
                        None => return true,
                    }
                }
                let s = s.intersect(screen);
                // A pixel centre (i + 0.5) / ppp inside on both axes.
                s.is_positive() && contains_pixel_center(s.min.x, s.max.x, ppp)
                    && contains_pixel_center(s.min.y, s.max.y, ppp)
            };
            let (out_from, hits_from) = (out.len(), self.hits.len());
            // The walk and the canvas triangles (or the kept ones).
            self.text_fit.set_screen(screen_root);
            let (citems, lhits) = match reuse.as_mut() {
                Some(c) => (std::mem::take(&mut c.citems), std::mem::take(&mut c.lhits)),
                None => {
                    self.cache.remove(&g);
                    self.no_cache = None;
                    self.walk_waits.clear();
                    self.walk_cur = Some(g);
                    self.walk_vfs.clear();
                    self.walk_vf_meta.clear();
                    self.walk_reads.clear();
                    self.walk_kids.clear();
                    // Its old entries make way for what this walk writes.
                    for r in self.layout_from.remove(&g).unwrap_or_default() {
                        if r != g {
                            self.layout.remove(&r);
                        }
                    }
                    if root.core {
                        rustudio_core::bench::add("count: gui_core_walks", 1.0, 1);
                    }
                    let walk_scope = rustudio_core::bench::scope("gui_walk");
                    let fullscreen_ext_rects = if screen_gui && fullscreen_ext && screen != safe_rect {
                        match root.target {
                            Target::Screen(o) => Some((
                                Rect::from_min_max(safe_rect.min - o.to_vec2(), safe_rect.max - o.to_vec2()),
                                Rect::from_min_max(screen.min - o.to_vec2(), screen.max - o.to_vec2()),
                            )),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let [n_items, n_hits, n_boxes] = self.walk_sizes.get(&g).copied().unwrap_or_default();
                    let mut w = Walk {
                        gui: self,
                        ctx,
                        input: &mut inp,
                        items: Vec::with_capacity(n_items),
                        hits: Vec::with_capacity(n_hits),
                        seq: 0,
                        boxes: Vec::with_capacity(n_boxes),
                        global_z,
                        abs_offset: root.abs_offset,
                        screen: match root.target {
                            Target::Screen(p) => Some(p),
                            _ => None,
                        },
                        fullscreen_ext: fullscreen_ext_rects,
                        cur: Ref::none(),
                        rec: Vec::new(),
                        replaying: 0,
                        table_cells: HashMap::new(),
                    };
                    // A UIScale under the GUI itself scales offsets and text, not
                    // the canvas (Studio: RoundResultsGui at 1.5 keeps its
                    // full-screen Background, labels 1.5x, still centred).
                    let root_scale = root_ui_scale(d, g);
                    w.children(
                        g,
                        padded(d, g, canvas_rect, root_scale),
                        Down {
                            aff: Aff::ID,
                            clip,
                            alpha: 1.0,
                            tint: [1.0, 1.0, 1.0],
                            scale: root_scale,
                            z: 0,
                            turn: 0.0,
                        },
                    );
                    drop(walk_scope);
                    let _mesh_scope = rustudio_core::bench::scope("gui_mesh");
                    let mut items = std::mem::take(&mut w.items);
                    let mut hits = std::mem::take(&mut w.hits);
                    let boxes = std::mem::take(&mut w.boxes);
                    if self.walk_sizes.len() > 1024 {
                        self.walk_sizes.clear();
                    }
                    self.walk_sizes.insert(g, [items.len(), hits.len(), boxes.len()]);
                    if verify {
                        // The same walk without memos must give the same.
                        let saved = (self.no_cache, self.walk_reads.len(), self.walk_kids.len(), self.walk_vfs.len(), self.walk_vf_meta.len());
                        self.memo_off = true;
                        let mut w = Walk {
                            gui: self,
                            ctx,
                            input: &mut inp,
                            items: Vec::new(),
                            hits: Vec::new(),
                            seq: 0,
                            boxes: Vec::new(),
                            global_z,
                            abs_offset: root.abs_offset,
                            screen: match root.target {
                                Target::Screen(p) => Some(p),
                                _ => None,
                            },
                            fullscreen_ext: fullscreen_ext_rects,
                            cur: Ref::none(),
                            rec: Vec::new(),
                            replaying: 0,
                            table_cells: HashMap::new(),
                        };
                        w.children(g, padded(d, g, canvas_rect, root_ui_scale(d, g)), Down { aff: Aff::ID, clip, alpha: 1.0, tint: [1.0, 1.0, 1.0], scale: root_ui_scale(d, g), z: 0, turn: 0.0 });
                        let (items2, hits2, boxes2) = (std::mem::take(&mut w.items), std::mem::take(&mut w.hits), std::mem::take(&mut w.boxes));
                        self.memo_off = false;
                        self.no_cache = saved.0;
                        self.walk_reads.truncate(saved.1);
                        self.walk_kids.truncate(saved.2);
                        self.walk_vfs.truncate(saved.3);
                        self.walk_vf_meta.truncate(saved.4);
                        let tess_of = |tess: &mut GuiTessellator, it: &walk::Item| {
                            let mut m = Mesh::default();
                            tess.tessellate_shape(it.shape.clone(), &mut m);
                            (m.vertices.iter().map(|v| (v.pos, v.uv, v.color)).collect::<Vec<_>>(), m.indices, m.texture_id)
                        };
                        let mut bad: Option<String> = None;
                        if items.len() != items2.len() {
                            bad = Some(format!("{} / {} items", items.len(), items2.len()));
                        } else {
                            for (i, (a, b)) in items.iter().zip(&items2).enumerate() {
                                if a.z != b.z || a.seq != b.seq || a.clip != b.clip || !a.aff.same(&b.aff) || tess_of(&mut tess, a) != tess_of(&mut tess, b) {
                                    let path = |r: Ref| {
                                        let mut n = Vec::new();
                                        let mut c = r;
                                        while let Some(i) = d.dom.get_by_ref(c) {
                                            if c == g || n.len() > 8 {
                                                break;
                                            }
                                            n.push(i.name.clone());
                                            c = i.parent();
                                        }
                                        n.reverse();
                                        n.join(".")
                                    };
                                    let (ta, tb) = (tess_of(&mut tess, a), tess_of(&mut tess, b));
                                    bad = Some(format!(
                                        "item {i} by {} / {}: z {} {} seq {} {} clip {:?} {:?} verts {:?} / {:?}",
                                        path(a.by), path(b.by), a.z, b.z, a.seq, b.seq, a.clip, b.clip,
                                        &ta.0[..ta.0.len().min(4)], &tb.0[..tb.0.len().min(4)]
                                    ));
                                    break;
                                }
                            }
                        }
                        let same_hit = |a: &walk::LocalHit, b: &walk::LocalHit| a.r == b.r && a.rect == b.rect && a.clip == b.clip && a.sink == b.sink && a.button == b.button && a.painted == b.painted && a.z == b.z && a.aff.same(&b.aff);
                        if bad.is_none() && (hits.len() != hits2.len() || !hits.iter().zip(&hits2).all(|(a, b)| same_hit(a, b))) {
                            bad = Some(format!("hits {} / {}", hits.len(), hits2.len()));
                        }
                        if bad.is_none() && boxes != boxes2 {
                            bad = Some(format!("boxes {} / {}", boxes.len(), boxes2.len()));
                        }
                        rustudio_core::bench::add(if bad.is_none() { "gui_verify_memo_same" } else { "gui_verify_memo_differ" }, 0.0, 1);
                        if let Some(b) = bad {
                            eprintln!("[guiverify] {}: memo walk differs from a full walk: {b}", name_of(d, g));
                        }
                    }
                    self.layout_from.insert(g, boxes.iter().map(|b| b.0).collect());
                    if self.root_boxes.get(&g) != Some(&boxes) {
                        self.layout_changed = true;
                    }
                    self.root_boxes.insert(g, boxes);
                    // (what it read: for the marks that drop kept output)
                    self.cache_own(g);
                    if global_z {
                        items.sort_by_key(|i| (i.z, i.seq));
                        // The pointer hits what's drawn on top: a Global
                        // root's objects by ZIndex across the whole GUI, then
                        // in drawing order, so a close button at ZIndex 1000
                        // takes the click from its title bar's full-width
                        // button at 500 wherever each sits in the tree
                        // [estimate: Roblox documents ZIndexBehavior as the
                        // order rendering and input both follow; such a
                        // window's close button works in the Roblox player].
                        hits.sort_by_key(|h| h.z);
                    }
                    // Walking this root may have rasterized new glyphs and grown
                    // the font atlas taller mid-frame: refresh `tess` and rescale
                    // earlier meshes from this frame before tessellating `items`.
                    self.sync_midframe_atlas(
                        ctx,
                        ppp_out,
                        &mut atlas,
                        &mut atlas_gen,
                        &mut tess,
                        &mut out,
                        &mut world_parts,
                        &mut surface_jobs,
                        &mut items,
                    );
                    let _tess = rustudio_core::bench::scope("gui_tessellate");
                    let mut citems = Vec::with_capacity(items.len());
                    for it in &items {
                        let kept = it.tess.get_or_init(|| {
                            let b = canvas_bounds(it)?;
                            let mut mesh = Mesh::default();
                            tess.tessellate_shape(it.shape.clone(), &mut mesh);
                            if mesh.is_empty() {
                                return None;
                            }
                            if !it.aff.is_id() {
                                for v in &mut mesh.vertices {
                                    v.pos = it.aff.apply(v.pos);
                                }
                            }
                            if it.clip != Rect::EVERYTHING {
                                mesh = clip_mesh(mesh, it.clip);
                            }
                            if let Some(planes) = &it.rot_clips {
                                mesh = clip_mesh_planes(mesh, planes);
                            }
                            Some((b, Arc::new(mesh)))
                        });
                        let Some((b, mesh)) = kept else { continue };
                        // (a ScreenGui's view test needs no camera: done now)
                        if screen_root && !on_screen(*b) {
                            continue;
                        }
                        citems.push((*b, mesh.clone()));
                    }
                    (citems, hits)
                }
            };
            let project_scope = (!citems.is_empty()).then(|| rustudio_core::bench::scope("gui_project_mesh"));
            let mut ui2d = (0u64, 0u64);
            let mut last_texture = None;
            let mut n_in = 0;
            let mut n_out = 0;
            let billboard_info = match target {
                Target::Billboard(_, at) if world => Some((at, billboard_normal, depth_at(at))),
                _ => None,
            };
            let mut world_part: Vec<rustudio_render::world_gui::GuiBatch> = Vec::new();
            let curved_surface = matches!(target, Target::Surface { curvature_deg, .. } if curvature_deg.abs() > 0.1);
            // (flat world SurfaceGuis: their kept meshes are placed on the GPU,
            // `SurfaceView::push` after the loop; curved ones tessellate via CPU)
            let surface_items: &[(Rect, Arc<Mesh>)] = if let (true, true, Target::Surface { tl, tr, bl, curvature_deg }) = (perspective, world, target) {
                if curvature_deg.abs() <= 0.1 {
                    world_parts.push(WorldPart::Job(surface_jobs.len()));
                    surface_jobs.push(SurfaceJob { root: g, tl, tr, bl, canvas, light_look, items: citems.clone() });
                    &[]
                } else {
                    &citems
                }
            } else {
                &citems
            };
            for (bounds, retained) in surface_items {
                if !screen_root && !curved_surface && !on_screen(*bounds) {
                    continue;
                }
                n_in += retained.indices.len() as u64 / 3;
                let (curved_sliced, front, subdivided);
                // (the vertices' screen positions when subdivide already
                // projected them for its test)
                projected.clear();
                let mesh = if perspective {
                    let src_mesh = if curved_surface {
                        curved_sliced = slice_mesh_horizontal(retained.as_ref(), canvas[0].max(1.0), 16);
                        &curved_sliced
                    } else {
                        retained.as_ref()
                    };
                    // (reaching behind the camera: cut at the near plane)
                    front = clip_mesh_front(src_mesh, |p| surface_point(p).map_or(f32::INFINITY, |w| (view_proj * w.extend(1.0)).w), mech::NEAR);
                    subdivided = subdivide(front.as_ref(), mech::GUI_SURFACE_AFFINE_ERR_PX, rect, &surface, &mut projected);
                    subdivided.as_ref()
                } else {
                    retained.as_ref()
                };
                let projected = (projected.len() == mesh.vertices.len()).then_some(projected.as_slice());
                n_out += mesh.indices.len() as u64 / 3;
                if mesh.is_empty() {
                    continue;
                }
                if world {
                    let width = rect.width().max(1.0);
                    let height = rect.height().max(1.0);
                    let vertex = |v: &Vertex, p: Pos2, w: Vec3, n: Vec3, (depth, dist)| rustudio_render::world_gui::GuiVertex {
                        ndc: [
                            (p.x - rect.min.x) / width * 2.0 - 1.0,
                            1.0 - (p.y - rect.min.y) / height * 2.0,
                        ],
                        depth,
                        uv: [v.uv.x, v.uv.y],
                        color: v.color.to_array(),
                        world: w.to_array(),
                        dist,
                        normal: n.to_array(),
                        look: light_look,
                    };
                    if let Some((at, n, depth)) = billboard_info {
                        // All triangles share the billboard's translation, optional scale, and depth.
                        let verts = mesh.vertices.iter().map(|v| {
                            let p = Pos2::new(
                                billboard_origin.x + v.pos.x * bb_scale.x,
                                billboard_origin.y + v.pos.y * bb_scale.y,
                            );
                            vertex(v, p, at, n, depth)
                        });
                        rustudio_render::world_gui::push_pooled(
                            &mut world_part,
                            &mut self.world_batch_pool,
                            mesh.texture_id,
                            verts,
                            &mesh.indices,
                        );
                    } else {
                        let verts: Option<Vec<_>> = mesh.vertices.iter().enumerate().map(|(i, v)| {
                            let p = match projected {
                                Some(p) => p[i],
                                None => map(v.pos)?,
                            };
                            let (w, n) = world_and_normal(v.pos);
                            Some(vertex(v, p, w, n, depth_at(w)))
                        }).collect();
                        if let Some(verts) = verts {
                            rustudio_render::world_gui::push_pooled(
                                &mut world_part,
                                &mut self.world_batch_pool,
                                mesh.texture_id,
                                verts,
                                &mesh.indices,
                            );
                        }
                    }
                } else {
                    // Screen roots are already clipped to the canvas. Retain one
                    // mesh per consecutive texture run, preserving alpha order.
                    if let Target::Screen(origin) = target {
                        if out.len() > out_from {
                            if let Some(Shape::Mesh(last)) = out.last_mut() {
                                if last.texture_id == mesh.texture_id {
                                    let last = Arc::make_mut(last);
                                    let offset = last.vertices.len() as u32;
                                    last.indices.extend(mesh.indices.iter().map(|i| offset + i));
                                    last.vertices.extend(mesh.vertices.iter().map(|vertex| Vertex {
                                        pos: origin + vertex.pos.to_vec2(),
                                        ..*vertex
                                    }));
                                    ui2d.1 += (mesh.indices.len() / 3) as u64;
                                    continue;
                                }
                            }
                        }
                    }
                    let mut mesh = mesh.clone();
                    if !mesh.vertices.iter_mut().all(|v| {
                        if let Some(p) = map(v.pos) {
                            v.pos = p;
                            true
                        } else {
                            false
                        }
                    }) {
                        continue;
                    }
                    ui2d.1 += (mesh.indices.len() / 3) as u64;
                    ui2d.0 += (last_texture.replace(mesh.texture_id) != Some(mesh.texture_id)) as u64;
                    out.push(Shape::Mesh(mesh.into()));
                }
            }
            if ui2d.0 > 0 {
                crate::runtime::domains::services::perf::draw(crate::runtime::domains::services::perf::UI2D, ui2d.0, ui2d.1);
            }
            if !world_part.is_empty() {
                world_parts.push(WorldPart::Batches(world_part));
            }
            triangle_counts[perspective as usize] += n_in;
            triangle_counts[2] += n_out;
            drop(project_scope);
            let hit_scope = (!lhits.is_empty()).then(|| rustudio_core::bench::scope("gui_project_hits"));
            let screen_or_bb_origin = match target {
                Target::Screen(o) => Some(o),
                Target::Billboard(..) => Some(billboard_origin),
                Target::Surface { .. } => None,
            };
            for h in &lhits {
                let corners = [
                    h.rect.left_top(),
                    h.rect.right_top(),
                    h.rect.right_bottom(),
                    h.rect.left_bottom(),
                ]
                .map(|p| h.aff.apply(p));
                let project_quad = |[a, b, c, d]: [Pos2; 4]| Some([map(a)?, map(b)?, map(c)?, map(d)?]);
                let Some(quad) = project_quad(corners) else { continue };
                let clip = h.clip.and_then(|c| {
                    project_quad([c.left_top(), c.right_top(), c.right_bottom(), c.left_bottom()])
                });
                let inv_aff = screen_or_bb_origin.and_then(|origin| {
                    let shift = Aff::translate(-origin.to_vec2());
                    let to_canvas = if bb_scale.x != 1.0 || bb_scale.y != 1.0 {
                        shift.then(&Aff::scale(1.0 / bb_scale.x, 1.0 / bb_scale.y))
                    } else {
                        shift
                    };
                    h.aff.inverse().map(|inv| to_canvas.then(&inv))
                });
                self.hits.push(Hit {
                    r: h.r,
                    quad,
                    clip,
                    corner: h.corner,
                    local_rect: h.rect,
                    inv_aff,
                    button: h.button,
                    textbox: h.textbox,
                    sink: h.sink,
                    scrolling: h.scrolling,
                    scroll_left: h.scroll_left,
                    scroll_thickness: h.scroll_thickness,
                    page_layout: h.page_layout,
                    drag: h.drag,
                    painted: h.painted,
                });
            }
            drop(hit_scope);
            if let Some(mut c) = reuse {
                // (drawn from what was kept: keep it)
                c.citems = citems;
                c.lhits = lhits;
                self.cache.insert(g, c);
                continue;
            }
            if let Some(k) = kept.take() {
                self.cache_verify(d, g, &k, screen_root, &out[out_from..], &self.hits[hits_from..], &citems, &lhits);
            }
            for (id, r) in std::mem::take(&mut self.walk_waits) {
                let at = self.image_waiters.entry(id).or_default();
                if !at.contains(&(g, r)) {
                    at.push((g, r));
                }
            }
            if self.no_cache.is_none() {
                let (shapes, hits) = if screen_root {
                    (out[out_from..].to_vec(), self.hits[hits_from..].to_vec())
                } else {
                    (Vec::new(), Vec::new())
                };
                let visual_bounds = matches!(target, Target::Billboard(..))
                    .then(|| BillboardVisualBounds::from_items(&citems, canvas));
                let (citems, lhits) = if screen_root { (Vec::new(), Vec::new()) } else { (citems, lhits) };
                self.cache.insert(
                    g,
                    RootCache {
                        key,
                        shapes,
                        hits,
                        ui2d,
                        vfs: std::mem::take(&mut self.walk_vfs),
                        citems,
                        lhits,
                        visual_bounds,
                    },
                );
            } else {
                rustudio_core::bench::add("gui_uncached", 0.0, 1);
            }
            if why_on {
                eprintln!(
                    "[guiwhy] {} walked: {}",
                    name_of(d, g),
                    match (self.no_cache, self.cache_why.remove(&g)) {
                        (Some(v), _) => format!("kept out: {v}"),
                        (_, Some(w)) => w,
                        _ => "new or view changed".to_string(),
                    }
                );
            }
        }
        // Native Humanoid overhead nameplates and health bars anchored above
        // each character's Head: rendered in the 2D overlay layer over 3D parts
        // and hats (never Z-buffer clipped by accessories/geometry) and underneath
        // ScreenGuis (HUD, menus, chat).
        if inp.roots == Roots::View && !self.humanoid_roots.is_empty() {
            let humanoids_start = world_parts.len();
            let overlay_shapes = self.append_humanoid_billboards(
                ctx,
                &mut inp,
                rect,
                ppp_out,
                &view_proj,
            );
            // If humanoid nameplate glyph rasterization grew the font atlas,
            // rescale earlier roots from this frame (humanoid billboards were
            // already tessellated against the post-layout atlas size).
            self.sync_midframe_atlas(
                ctx,
                ppp_out,
                &mut atlas,
                &mut atlas_gen,
                &mut tess,
                &mut out,
                &mut world_parts[..humanoids_start],
                &mut surface_jobs,
                &mut [],
            );
            if !overlay_shapes.is_empty() {
                let at = screen_out_start.unwrap_or(out.len());
                out.splice(at..at, overlay_shapes);
            }
        }
        // The world SurfaceGuis' kept meshes (the GPU places them), then
        // every world root's in order.
        {
            let _p = (!surface_jobs.is_empty()).then(|| rustudio_core::bench::scope("gui_project_surfaces"));
            for part in world_parts {
                match part {
                    WorldPart::Batches(batches) => {
                        for b in batches {
                            rustudio_render::world_gui::push_batch(&mut self.world_batches, &mut self.world_batch_pool, b);
                        }
                    }
                    WorldPart::Job(i) => {
                        let n = surface_view.push(&surface_jobs[i], &mut self.world_batches);
                        triangle_counts[1] += n;
                        triangle_counts[2] += n;
                    }
                }
            }
        }
        // (RUSTUDIO_GUI_BATCH_HASH: print a hash of the frame's world GUI
        // triangles, to compare builds frame by frame without the 3D view)
        static BATCH_HASH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *BATCH_HASH.get_or_init(|| std::env::var_os("RUSTUDIO_GUI_BATCH_HASH").is_some()) {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for b in &self.world_batches {
                b.texture.hash(&mut h);
                for v in &b.vertices {
                    for f in v.ndc.iter().chain([&v.depth]).chain(&v.uv).chain(&v.world).chain([&v.dist]).chain(&v.normal).chain(&v.look) {
                        f.to_bits().hash(&mut h);
                    }
                    v.color.hash(&mut h);
                }
                b.indices.hash(&mut h);
                if let Some(s) = &b.surface {
                    s.root.hash(&mut h);
                    for f in s.place.clip.iter().chain(&s.place.rel).flatten() {
                        f.to_bits().hash(&mut h);
                    }
                    for m in &s.meshes {
                        for v in &m.vertices {
                            for f in [v.pos.x, v.pos.y, v.uv.x, v.uv.y] {
                                f.to_bits().hash(&mut h);
                            }
                            v.color.hash(&mut h);
                        }
                        m.indices.hash(&mut h);
                    }
                }
            }
            let tris = |b: &rustudio_render::world_gui::GuiBatch| b.indices.len() + b.surface.as_ref().map_or(0, |s| s.meshes.iter().map(|m| m.indices.len()).sum());
            eprintln!("[guihash] {} {}", self.world_batches.iter().map(tris).sum::<usize>(), h.finish());
        }
        let deferred = self.text_fit.take_deferred();
        if deferred > 0 {
            rustudio_core::bench::add("gui_text_deferred", 0.0, deferred);
            ctx.request_repaint();
        }
        // `draw_world_gui` runs before `egui::Context::end_pass` uploads this
        // frame's font atlas delta; request one follow-up repaint whenever
        // world GUIs are visible and new glyphs or atlas rows are pending so
        // idle Editor frames never stay stuck on stale/blank 3D text.
        if !self.world_batches.is_empty() && ctx.fonts(|f| f.font_atlas_has_dirty()) {
            ctx.request_repaint();
        }
        rustudio_core::bench::add("gui_cached", 0.0, cached_roots);
        for (name, count) in ["gui_tris_flat", "gui_tris_surface_in", "gui_tris_out"].into_iter().zip(triangle_counts) {
            rustudio_core::bench::add(name, 0.0, count);
        }
        // GUIs drawn last frame and not now: their entries go.
        let was = std::mem::take(&mut self.layout_roots);
        let now: rustc_hash::FxHashSet<Ref> = drawn_roots.iter().copied().collect();
        let mut gone: rustc_hash::FxHashSet<Ref> = Default::default();
        for g in was.iter().filter(|g| !now.contains(*g) && gone.insert(**g)) {
            for r in self.layout_from.remove(g).unwrap_or_default() {
                self.layout.remove(&r);
            }
            self.layout.remove(g);
            self.layout_changed = true;
        }
        if debug_env(DebugEnv::Verify) || debug_env(DebugEnv::LayoutVerify) {
            // The layout as a fresh frame would write it.
            let mut fresh: HashMap<Ref, GuiBox> = HashMap::new();
            for g in &drawn_roots {
                for (r, b) in self.root_boxes.get(g).into_iter().flatten() {
                    fresh.insert(*r, *b);
                }
            }
            for g in &drawn_roots {
                if let Some(b) = self.layout.get(g) {
                    fresh.insert(*g, *b);
                }
            }
            let same = fresh == self.layout;
            rustudio_core::bench::add(if same { "gui_verify_layout_same" } else { "gui_verify_layout_differ" }, 0.0, 1);
            if !same {
                eprintln!("[guiverify] layout: {} kept, {} fresh", self.layout.len(), fresh.len());
            }
        }
        self.layout_roots = drawn_roots;
        rustudio_core::bench::add("gui_memo_hit", 0.0, std::mem::take(&mut self.memo_hits));
        rustudio_core::bench::add("gui_memo_walk", 0.0, std::mem::take(&mut self.memo_walks));
        self.drawn = out.len();
        if rustudio_core::profiler::active() {
            use rustudio_core::profiler::{counter, Cat};
            counter("GUI items drawn", Cat::Gui, out.len() as f64);
            counter("GUI layers", Cat::Gui, self.layout_roots.len() as f64);
        }
        let _paint = rustudio_core::bench::scope("gui_paint");
        let clipped = painter.with_clip_rect(screen);
        // (RUSTUDIO_GUI_BLACK_BG: ScreenGuis over black, to compare GUI
        // captures without the 3D view's frame-to-frame differences)
        if debug_env(DebugEnv::BlackBg) {
            clipped.rect_filled(screen, 0.0, Color32::BLACK);
        }
        if !self.gpu_canvas_groups.is_empty() {
            let mut visited: HashSet<egui::TextureId> = HashSet::new();
            let mut passes: Vec<Arc<super::canvas_gpu::GpuCanvasJob>> = Vec::new();
            fn visit_gpu_canvas(
                tex_id: egui::TextureId,
                by_tex: &HashMap<egui::TextureId, Ref>,
                targets: &HashMap<Ref, super::canvas_gpu::GpuCanvasTarget>,
                visited: &mut HashSet<egui::TextureId>,
                passes: &mut Vec<Arc<super::canvas_gpu::GpuCanvasJob>>,
            ) {
                let Some(&cg_ref) = by_tex.get(&tex_id) else {
                    return;
                };
                if !visited.insert(tex_id) {
                    return;
                }
                let Some(target) = targets.get(&cg_ref) else {
                    return;
                };
                for m in &target.job.meshes {
                    if by_tex.contains_key(&m.texture_id) {
                        visit_gpu_canvas(m.texture_id, by_tex, targets, visited, passes);
                    }
                }
                passes.push(target.job.clone());
            }
            for shape in &out {
                if let Shape::Mesh(m) = shape {
                    visit_gpu_canvas(
                        m.texture_id,
                        &self.gpu_canvas_by_tex,
                        &self.gpu_canvas_groups,
                        &mut visited,
                        &mut passes,
                    );
                }
            }
            if !passes.is_empty() {
                clipped.add(egui::Shape::Callback(egui_wgpu::Callback::new_paint_callback(
                    screen,
                    super::canvas_gpu::GpuCanvasBatch { passes },
                )));
            }
        }
        if self.defer_screen_shapes {
            if let Some(at) = screen_out_start {
                self.deferred_screen = out.split_off(at);
                self.deferred_clip = Some(screen);
                self.deferred_atlas_h = atlas[1];
            } else {
                self.deferred_screen.clear();
                self.deferred_clip = None;
                self.deferred_atlas_h = 0;
            }
        }
        clipped.extend(out);
    }

    /// Paints 2D `ScreenGui` shapes held aside when `defer_screen_shapes` is
    /// enabled (used by the edit viewport so `CoreGui` `ScreenGui`s render
    /// above Studio's 3D gizmos and ViewCube).
    pub fn flush_deferred_screen(&mut self, painter: &egui::Painter) {
        let mut shapes = std::mem::take(&mut self.deferred_screen);
        let saved_h = std::mem::take(&mut self.deferred_atlas_h);
        if let Some(clip) = self.deferred_clip.take() {
            if !shapes.is_empty() {
                if saved_h > 0 {
                    let cur_h = painter.ctx().fonts(|f| f.font_image_size()[1]);
                    if cur_h > saved_h && (cur_h / saved_h).is_power_of_two() && cur_h % saved_h == 0 {
                        let s = saved_h as f32 / cur_h as f32;
                        for shape in &mut shapes {
                            if let Shape::Mesh(m) = shape {
                                if m.texture_id == egui::TextureId::default() {
                                    for v in &mut Arc::make_mut(m).vertices {
                                        v.uv.y *= s;
                                    }
                                }
                            }
                        }
                    }
                }
                painter.with_clip_rect(clip).extend(shapes);
            }
        }
    }

    /// Pointer over the viewport: hover, clicks and the wheel. Queues events;
    /// returns true when the GUI took the input (no 3D picking or clicks).
    /// Some GUI object has the pointer over it (MouseEnter without a Leave yet).
    pub fn has_hover(&self) -> bool {
        !self.hovered.is_empty()
    }

    /// Pointer is currently over a GUI object that sinks clicks (`Active`, button, or TextBox).
    pub fn pointer_over_sink(&self) -> bool {
        self.last_over_sink
    }

    /// The last frame's mouse wheel was consumed by a GUI object.
    pub fn wheel_sunk(&self) -> bool {
        self.last_wheel_sunk
    }

    /// Whether a mouse wheel at screen point `p` lands on a GUI object that
    /// consumes scroll / pointer input (an Active/sink object, ScrollingFrame, or UIPageLayout).
    pub fn sinks_wheel_at(&self, p: Pos2) -> bool {
        let p = self.pointer_map.map_or(p, |m| m * p);
        self.hits
            .iter()
            .rev()
            .any(|h| {
                (h.sink || h.scrolling || h.page_layout.is_some_and(|(_, wheel, _, _)| wheel))
                    && point_in_hit(h, p)
            })
    }

    /// Whether screen point `p` lands on a GUI object that sinks pointer clicks
    /// (`Active`, GuiButton, or TextBox).
    pub fn sinks_pointer_at(&self, p: Pos2) -> bool {
        let p = self.pointer_map.map_or(p, |m| m * p);
        self.hits
            .iter()
            .rev()
            .any(|h| (h.sink || h.button || h.textbox) && point_in_hit(h, p))
    }

    /// A drag from elsewhere (Explorer instances) let go at `p` over this
    /// plugin GUI: nothing here was pressed, so only the top object that
    /// takes clicks hears MouseButton1Up (a button) and InputEnded
    /// (MouseButton1); no Click or Activated (Studio 0.747,
    /// checks/plugins/ref/captures/xdrag.txt S1, S4).
    pub fn drop_release(&mut self, p: Pos2, rect: Rect) {
        let Some(t) = self
            .hits
            .iter()
            .rev()
            .find(|h| h.sink && point_in_hit(h, p))
            .cloned()
        else {
            return;
        };
        let inset = self.input_inset.unwrap_or(mech::GUI_TOP_INSET);
        let (x, y) = (p.x - rect.left(), p.y - rect.top() - inset);
        if t.button {
            self.events.push(GuiEvent::Fire(t.r, "MouseButton1Up", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
        }
        self.events.push(GuiEvent::Fire(t.r, "InputEnded", vec![GuiArg::Input { button: 1, began: false, x, y }]));
    }

    /// Real multi-touch input (simultaneous fingers on phones / tablets):
    /// each finger independently hit-tests GUI objects and fires Touch
    /// InputObjects + button/TextBox activation, returning `(touch_id, hit_gui)`.
    pub fn input_touches(
        &mut self,
        ctx: &egui::Context,
        rect: Rect,
        touches: &[(u32, u8, Pos2)],
    ) -> Vec<(u32, bool)> {
        let map = self.pointer_map;
        let bounds = self.device.map_or(rect, |f| f.screen);
        let inset = self.input_inset.unwrap_or(mech::GUI_TOP_INSET);
        let gui_xy = |p: Pos2| (p.x - rect.left(), p.y - rect.top() - inset);
        let mut results = Vec::with_capacity(touches.len());
        let mut any_sink = false;
        for &(id, phase, raw_pos) in touches {
            let p = map.map_or(raw_pos, |m| m * raw_pos);
            let in_bounds = bounds.contains(p);
            let under: Vec<Hit> = if in_bounds {
                self.hits
                    .iter()
                    .filter(|h| point_in_hit(h, p))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            let top_sink = under.iter().rev().find(|h| h.sink).cloned();
            let top_interactive_idx = under.iter().rposition(|h| h.button || h.textbox);
            // `GuiObject.Active` on a non-interactive object (e.g. a hover Frame
            // inside an ImageButton or TouchGui's DynamicThumbstickFrame) sinks
            // world input without blocking GuiButton or TextBox clicks underneath it.
            let top = top_interactive_idx
                .map(|idx| under[idx].clone())
                .or(top_sink);
            let top_scroll = under
                .iter()
                .rev()
                .find(|h| {
                    h.scrolling
                        && self.layout.get(&h.r).is_none_or(|b| {
                            let win = b.window.unwrap_or(b.size);
                            b.canvas.is_none_or(|c| c[0] > win[0] + 1.0 || c[1] > win[1] + 1.0)
                        })
                })
                .or_else(|| under.iter().rev().find(|h| h.scrolling))
                .cloned();
            // Stop GUI input dispatch at the topmost sinking/scrolling element so overlays
            // (e.g., Roblox SettingsHub, modal frames, ScrollingFrames) never leak touches
            // through to TouchGui / DynamicThumbstick underneath — while keeping the
            // resolved topmost interactive button/TextBox (`top`) eligible and preventing
            // an `Active`-only non-interactive Frame (like `TouchGui.DynamicThumbstickFrame`)
            // above that button from also receiving `InputBegan` and stealing the touch.
            let mut sink_start = under
                .iter()
                .rposition(|h| h.sink || h.scrolling)
                .unwrap_or(0);
            if let Some(top_idx) = top_interactive_idx {
                sink_start = sink_start.min(top_idx);
            }
            let visible_under: Vec<&Hit> = under[sink_start..]
                .iter()
                .enumerate()
                .filter(|&(rel_i, h)| {
                    let abs_i = sink_start + rel_i;
                    match top_interactive_idx {
                        Some(top_idx) if abs_i > top_idx => {
                            !(h.sink && !h.button && !h.textbox && !h.scrolling)
                        }
                        _ => true,
                    }
                })
                .map(|(_, h)| h)
                .collect();
            let (x, y) = gui_xy(p);
            let input = GuiArg::Touch {
                id,
                state: phase,
                x,
                y,
            };
            match phase {
                0 => {
                    // Began
                    let top_i = under.iter().rposition(|h| h.sink);
                    let drag_target = under
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(i, h)| h.drag && top_i.is_none_or(|t| *i >= t))
                        .map(|(_, h)| h.r);
                    let mut thumb_grab = false;
                    if let Some(sf) = &top_scroll {
                        let min_x = sf.quad.iter().map(|q| q.x).fold(f32::INFINITY, f32::min);
                        let max_x = sf.quad.iter().map(|q| q.x).fold(f32::NEG_INFINITY, f32::max);
                        let max_y = sf.quad.iter().map(|q| q.y).fold(f32::NEG_INFINITY, f32::max);
                        let hit_th = sf.scroll_thickness.max(24.0);
                        let in_vbar = if sf.scroll_left { p.x <= min_x + hit_th } else { p.x >= max_x - hit_th };
                        let mode = if let Some(b) = self.layout.get(&sf.r) {
                            let win = b.window.unwrap_or(b.size);
                            let canvas = b.canvas.unwrap_or(win);
                            if canvas[1] > win[1] + 1.0 && in_vbar {
                                thumb_grab = true;
                                TouchScrollMode::ThumbY((canvas[1] / win[1].max(1.0)).clamp(1.0, 20.0))
                            } else if canvas[0] > win[0] + 1.0 && p.y >= max_y - hit_th {
                                thumb_grab = true;
                                TouchScrollMode::ThumbX((canvas[0] / win[0].max(1.0)).clamp(1.0, 20.0))
                            } else {
                                TouchScrollMode::Content
                            }
                        } else {
                            TouchScrollMode::Content
                        };
                        // Yield ScrollingFrame content-drag to Draggable / UIDragDetector
                        // children (e.g. Roblox Backpack inventory slots inside ScrollingFrame)
                        // unless the finger directly grabbed the scrollbar thumb.
                        if thumb_grab || drag_target.is_none() {
                            self.touch_scroll.insert(
                                id,
                                TouchScroll {
                                    sf: sf.r,
                                    start: p,
                                    last: p,
                                    dragging: thumb_grab,
                                    mode,
                                },
                            );
                        }
                    } else if drag_target.is_none() {
                        if let Some((host, pl, vertical)) = under.iter().rev().find_map(|h| {
                            h.page_layout
                                .filter(|&(_, _, touch, _)| touch)
                                .map(|(pl, _, _, vertical)| (h.r, pl, vertical))
                        }) {
                            self.touch_scroll.insert(
                                id,
                                TouchScroll {
                                    sf: host,
                                    start: p,
                                    last: p,
                                    dragging: false,
                                    mode: TouchScrollMode::PageSwipe { pl, vertical },
                                },
                            );
                        }
                    }
                    let hit_sink = top.is_some() || top_scroll.is_some() || drag_target.is_some();
                    any_sink |= hit_sink;
                    if let Some(f) = self
                        .focus
                        .filter(|f| top.as_ref().is_none_or(|t| t.r != *f))
                    {
                        let mut sh = super::share();
                        sh.focus_events.push((f, false, false, Some((1, x, y))));
                        sh.focus = None;
                        sh.tb_cursor.insert(f, -1);
                        sh.tb_sel.insert(f, -1);
                        self.focus = None;
                        self.tb_cursor = -1;
                        self.tb_sel = -1;
                        self.tb_selecting = None;
                        self.tb_held_key = None;
                        self.clear_ime_focus();
                    }
                    for h in visible_under {
                        self.events
                            .push(GuiEvent::Fire(h.r, "InputBegan", vec![input.clone()]));
                    }
                    if !thumb_grab {
                        if let Some(d) = drag_target {
                            self.touch_dragging.insert(id, (d, p, false));
                            let mut sh = super::share();
                            sh.touch_dragging = true;
                            sh.drags.push((d, 0, x, y));
                        }
                        if let Some(t) = &top {
                            self.touch_pressed.insert(id, (t.r, t.button));
                            super::share().pressed = Some(t.r);
                            self.events.push(GuiEvent::GuiStateChanged(t.r));
                            if t.button {
                                self.events.push(GuiEvent::Fire(
                                    t.r,
                                    "MouseButton1Down",
                                    vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                                ));
                            }
                            if t.textbox {
                                let now_s = ui_time(ctx);
                                let click_pos = self.textbox_pos_from_screen(t.r, p);
                                self.tb_blink = now_s;
                                ctx.memory_mut(|m| {
                                    if let Some(fid) = m.focused() {
                                        m.surrender_focus(fid);
                                    }
                                });
                                if self.focus != Some(t.r) {
                                    self.focus = Some(t.r);
                                    self.tb_script_focus = false;
                                    self.tb_focus_at = now_s;
                                    let pos = click_pos.unwrap_or(1);
                                    self.tb_cursor = pos as i32;
                                    self.tb_sel = -1;
                                    self.tb_held_key = None;
                                    let mut sh = super::share();
                                    sh.tb_focus_click = click_pos.map(|cp| (t.r, cp));
                                    sh.focus_events.push((t.r, true, false, Some((1, x, y))));
                                    sh.focus = Some(t.r);
                                    sh.tb_cursor.insert(t.r, self.tb_cursor);
                                    sh.tb_sel.insert(t.r, -1);
                                }
                            }
                        }
                    }
                    results.push((id, hit_sink));
                }
                1 => {
                    // Moved
                    let mut dragging_now = false;
                    if let Some(&mut (d, start, ref mut moved)) = self.touch_dragging.get_mut(&id) {
                        dragging_now = true;
                        if (p - start).length() > 8.0 {
                            *moved = true;
                        }
                        super::share().drags.push((d, 1, x, y));
                    }
                    let mut scroll_delta: Option<(Ref, [f32; 2])> = None;
                    let mut cancel_press = false;
                    let mut scrolling_now = false;
                    if let Some(ts) = self.touch_scroll.get_mut(&id) {
                        scrolling_now = true;
                        let step = p - ts.last;
                        match ts.mode {
                            TouchScrollMode::ThumbY(ratio) => {
                                if step.y.abs() > 0.01 {
                                    scroll_delta = Some((ts.sf, [0.0, step.y * ratio]));
                                }
                                ts.dragging = true;
                            }
                            TouchScrollMode::ThumbX(ratio) => {
                                if step.x.abs() > 0.01 {
                                    scroll_delta = Some((ts.sf, [step.x * ratio, 0.0]));
                                }
                                ts.dragging = true;
                            }
                            TouchScrollMode::Content => {
                                if !ts.dragging {
                                    let total = p - ts.start;
                                    if total.length() >= 6.0 {
                                        ts.dragging = true;
                                        cancel_press = true;
                                        scroll_delta = Some((ts.sf, [-total.x, -total.y]));
                                    }
                                } else if step.x.abs() > 0.01 || step.y.abs() > 0.01 {
                                    scroll_delta = Some((ts.sf, [-step.x, -step.y]));
                                }
                            }
                            TouchScrollMode::PageSwipe { .. } => {
                                if !ts.dragging && (p - ts.start).length() >= 12.0 {
                                    ts.dragging = true;
                                    cancel_press = true;
                                }
                            }
                        }
                        ts.last = p;
                    }
                    if cancel_press {
                        if let Some((pr, _)) = self.touch_pressed.remove(&id) {
                            if self.touch_pressed.is_empty() {
                                super::share().pressed = None;
                            }
                            self.events.push(GuiEvent::GuiStateChanged(pr));
                            self.events.push(GuiEvent::Fire(
                                pr,
                                "InputEnded",
                                vec![GuiArg::Touch { id, state: 2, x, y }],
                            ));
                        }
                    }
                    if let Some((sf, d)) = scroll_delta {
                        self.events.push(GuiEvent::TouchScroll(sf, d));
                    }
                    let pressed_r = self.touch_pressed.get(&id).map(|&(r, _)| r);
                    let hit_sink = pressed_r.is_some() || top.is_some() || scrolling_now || dragging_now;
                    any_sink |= hit_sink;
                    let mut fired_pressed = false;
                    for h in visible_under {
                        if Some(h.r) == pressed_r {
                            fired_pressed = true;
                        }
                        self.events
                            .push(GuiEvent::Fire(h.r, "InputChanged", vec![input.clone()]));
                    }
                    if let Some(pr) = pressed_r {
                        if !fired_pressed {
                            self.events
                                .push(GuiEvent::Fire(pr, "InputChanged", vec![input.clone()]));
                        }
                    }
                    results.push((id, hit_sink));
                }
                _ => {
                    // Ended / Cancelled
                    let drag_entry = self.touch_dragging.remove(&id);
                    let was_dragging = drag_entry
                        .is_some_and(|(_, start, moved)| moved || (p - start).length() > 8.0);
                    if let Some((d, _, _)) = drag_entry {
                        let mut sh = super::share();
                        sh.touch_dragging = !self.touch_dragging.is_empty();
                        sh.drags.push((d, 2, x, y));
                    }
                    let scroll_entry = self.touch_scroll.remove(&id);
                    if let Some(TouchScroll {
                        start,
                        mode: TouchScrollMode::PageSwipe { pl, vertical },
                        ..
                    }) = scroll_entry
                    {
                        let delta = if vertical { p.y - start.y } else { p.x - start.x };
                        if delta.abs() >= 24.0 {
                            super::share().page_scrolls.push((pl, if delta < 0.0 { 1 } else { -1 }, true));
                        }
                    }
                    let was_scrolling = scroll_entry.is_some_and(|s| s.dragging);
                    let pressed_entry = self.touch_pressed.remove(&id);
                    let pressed_r = pressed_entry.map(|(r, _)| r);
                    let pressed_is_button = pressed_entry.is_some_and(|(_, b)| b);
                    let hit_sink =
                        pressed_r.is_some() || top.is_some() || scroll_entry.is_some() || drag_entry.is_some();
                    any_sink |= hit_sink;
                    let mut fired_pressed = false;
                    for h in visible_under {
                        if Some(h.r) == pressed_r {
                            fired_pressed = true;
                        }
                        self.events
                            .push(GuiEvent::Fire(h.r, "InputEnded", vec![input.clone()]));
                    }
                    if let Some(pr) = pressed_r {
                        if !fired_pressed {
                            self.events
                                .push(GuiEvent::Fire(pr, "InputEnded", vec![input.clone()]));
                        }
                        if self.touch_pressed.is_empty() {
                            super::share().pressed = None;
                        }
                        self.events.push(GuiEvent::GuiStateChanged(pr));
                        let release_on_pressed = top.as_ref().is_some_and(|t| t.r == pr)
                            || (top.as_ref().is_none_or(|t| !t.button && !t.textbox)
                                && self.hits.iter().any(|h| {
                                    h.r == pr
                                        && Rect::from_points(&h.quad).expand(8.0).contains(p)
                                        && h.clip.is_none_or(|c| Rect::from_points(&c).expand(8.0).contains(p))
                                }));
                        if !was_scrolling && !was_dragging {
                            if pressed_is_button || self.hits.iter().any(|h| h.r == pr && h.button) {
                                self.events.push(GuiEvent::Fire(
                                    pr,
                                    "MouseButton1Up",
                                    vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                                ));
                                if release_on_pressed {
                                    self.events.push(GuiEvent::Fire(pr, "MouseButton1Click", vec![]));
                                    self.events.push(GuiEvent::Fire(
                                        pr,
                                        "Activated",
                                        vec![input.clone(), GuiArg::Num(1.0)],
                                    ));
                                    self.last_click = Some(pr);
                                }
                            }
                            if release_on_pressed {
                                self.events.push(GuiEvent::Fire(
                                    pr,
                                    "TouchTap",
                                    vec![GuiArg::TouchPositions(vec![[x, y]])],
                                ));
                            }
                        }
                    }
                    results.push((id, hit_sink));
                }
            }
        }
        if touches.is_empty() && !ctx.input(|i| i.any_touches()) {
            // Reconcile orphaned touch maps after dropped browser touchend/touchcancel
            // so `last_over_sink` never latches `true` permanently.
            if !self.touch_pressed.is_empty() {
                self.touch_pressed.clear();
                super::share().pressed = None;
            }
            self.touch_scroll.clear();
            self.touch_dragging.clear();
        }
        self.last_over_sink = any_sink
            || !self.touch_pressed.is_empty()
            || !self.touch_scroll.is_empty()
            || !self.touch_dragging.is_empty();
        results
    }

    pub fn input(&mut self, ctx: &egui::Context, resp: &egui::Response, rect: Rect) -> bool {
        let from = self.events.len();
        let took = self.input_pointer(ctx, resp, rect);
        if let Some(id) = self.touch_id {
            self.as_touch(from, id);
        }
        took
    }

    /// Mouse-as-touch: this frame's mouse InputObjects become the finger's
    /// (left button), hover-only and right-button / wheel input goes.
    fn as_touch(&mut self, from: usize, id: u32) {
        let events = self.events.split_off(from);
        for ev in events {
            let GuiEvent::Fire(r, name, args) = &ev else {
                self.events.push(ev);
                continue;
            };
            let input = args.iter().find_map(|a| match a {
                GuiArg::Input { button, began, .. } => Some((*button, *began)),
                _ => None,
            });
            // The finger's InputObject in place of the mouse's (Activated's
            // too: buttons read its UserInputType), the other arguments kept.
            let touch = |state: u8| {
                let args = args
                    .iter()
                    .map(|a| match a {
                        GuiArg::Input { x, y, .. } => GuiArg::Touch { id, state, x: *x, y: *y },
                        other => other.clone(),
                    })
                    .collect();
                Some(GuiEvent::Fire(*r, name, args))
            };
            let keep = match (input, *name) {
                (None, "MouseButton2Down" | "MouseButton2Up" | "MouseButton2Click" | "MouseWheelForward" | "MouseWheelBackward") => None,
                (None, _) => Some(ev.clone()),
                (Some((1, _)), "InputBegan") => touch(0),
                (Some((1, _)), "InputChanged") => touch(1),
                (Some((1, began)), _) => touch(if began { 0 } else { 2 }),
                (Some((0, _)), "InputChanged") => touch(1),
                _ => None,
            };
            self.events.extend(keep);
        }
    }

    fn input_pointer(&mut self, ctx: &egui::Context, resp: &egui::Response, rect: Rect) -> bool {
        // (a simulated device: window points to its points, where it was laid
        // out; a finger touches only while pressed: no hover)
        let map = self.pointer_map;
        let touching = self.touch_id.is_none()
            || ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_released() || i.pointer.primary_pressed());
        let bounds = self.device.map_or(rect, |f| f.screen);
        // Read raw button & touch events outside `ctx.layer_id_at` (calling
        // `layer_id_at` inside `ctx.input` deadlocks egui's RwLock).
        let (btn_event_pos, raw_touches): (Option<Pos2>, Vec<(u64, egui::TouchPhase, Pos2)>) = ctx.input(|i| {
            let bp = i.events.iter().rev().find_map(|e| match *e {
                egui::Event::PointerButton { pos, .. } => Some(pos),
                _ => None,
            });
            let ts = i
                .events
                .iter()
                .filter_map(|e| match *e {
                    egui::Event::Touch { id, phase, pos, .. } => Some((id.0, phase, pos)),
                    _ => None,
                })
                .collect();
            (bp, ts)
        });
        let resp_layer = resp.layer_id;
        let touch_event_pos = raw_touches.last().map(|&(_, _, pos)| pos);
        let pointer = self
            .pointer_override
            .or_else(|| resp.hover_pos())
            .or_else(|| resp.interact_pointer_pos().filter(|p| self.pointer_layer_ok(ctx, resp_layer, *p)))
            .or_else(|| {
                if resp.sense.interactive() {
                    btn_event_pos
                        .or(touch_event_pos)
                        .filter(|p| rect.contains(*p) && self.pointer_layer_ok(ctx, resp_layer, *p))
                } else {
                    None
                }
            })
            .or_else(|| self.touch_id.and_then(|_| ctx.input(|i| i.pointer.latest_pos())))
            .map(|p| map.map_or(p, |m| m * p))
            .filter(|p| bounds.contains(*p) && touching);
        let under: Vec<Hit> = match pointer {
            Some(p) => self
                .hits
                .iter()
                .filter(|h| point_in_hit(h, p))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        let top_sink = under.iter().rev().find(|h| h.sink).cloned();
        // `GuiObject.Active` on a non-interactive object (e.g. a hover Frame
        // inside an ImageButton) sinks world input without blocking GuiButton
        // or TextBox clicks underneath it.
        let top = under
            .iter()
            .rev()
            .find(|h| h.button || h.textbox)
            .cloned()
            .or_else(|| top_sink.clone());
        self.last_over_sink = top_sink.is_some();
        self.last_wheel_sunk = false;
        // GUI coordinates: from the view's top-left, below the top bar inset (as InputObject.Position).
        let inset = self.input_inset.unwrap_or(mech::GUI_TOP_INSET);
        // Plugin GUIs (dock widgets, CoreGui in the edit view) follow Studio's
        // edit-mode order (checks/plugins/widgets/captures): the pointer coming
        // in is an InputBegan (MouseMovement), MouseButton1Down comes before
        // InputBegan, MouseButton1Click before MouseButton1Up, Activated's
        // click count is 0.
        let plugin = self.input_inset.is_some();
        let gui_xy = |p: Pos2| (p.x - rect.left(), p.y - rect.top() - inset);
        let now: HashSet<Ref> = under.iter().map(|h| h.r).collect();
        let moved = ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
        if let Some(p) = pointer {
            let (x, y) = gui_xy(p);
            for h in &under {
                if !self.hovered.contains(&h.r) {
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "MouseEnter",
                        vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                    ));
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "InputBegan",
                        vec![GuiArg::Input { button: 0, began: true, x, y }],
                    ));
                    self.events.push(GuiEvent::GuiStateChanged(h.r));
                } else if moved {
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "MouseMoved",
                        vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                    ));
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "InputChanged",
                        vec![GuiArg::Input { button: 0, began: false, x, y }],
                    ));
                }
            }
        }
        let (lx, ly) = pointer.map(gui_xy).unwrap_or((0.0, 0.0));
        if moved {
            if let (Some((sf_r, horiz, ratio, last_p)), Some(p)) = (self.mouse_scroll_drag.as_mut(), pointer) {
                if ctx.input(|i| i.pointer.primary_down()) {
                    let step = p - *last_p;
                    let delta = if *horiz { [step.x * *ratio, 0.0] } else { [0.0, step.y * *ratio] };
                    if delta[0].abs() > 0.01 || delta[1].abs() > 0.01 {
                        self.events.push(GuiEvent::TouchScroll(*sf_r, delta));
                    }
                    *last_p = p;
                } else {
                    self.mouse_scroll_drag = None;
                }
            }
            if let (Some((d, start, drag_moved)), Some(p)) = (self.dragging.as_mut(), pointer) {
                if (p - *start).length() > 6.0 {
                    *drag_moved = true;
                }
                let (x, y) = gui_xy(p);
                super::share().drags.push((*d, 1, x, y));
            }
            if let (Some(tb), Some(p)) = (self.tb_selecting, pointer) {
                if self.focus == Some(tb) && ctx.input(|i| i.pointer.primary_down()) {
                    if let Some(pos) = self.textbox_pos_from_screen(tb, p) {
                        if let Some(layout) = self.tb_layouts.get(&tb) {
                            let mut st = textbox::TextBoxState {
                                text: layout.text.clone(),
                                cursor: self.tb_cursor,
                                selection_start: self.tb_sel,
                                focused: true,
                                editable: true,
                                multi_line: false,
                                clear_text_on_focus: false,
                            };
                            let out = st.apply(textbox::EditAction::DragTo { pos });
                            if out.changed_cursor || out.changed_selection {
                                self.tb_cursor = st.cursor;
                                self.tb_sel = st.selection_start;
                                self.tb_blink = ui_time(ctx);
                                let mut sh = super::share();
                                sh.tb_cursor.insert(tb, st.cursor);
                                sh.tb_sel.insert(tb, st.selection_start);
                                drop(sh);
                                self.events.push(GuiEvent::TextBoxUpdate {
                                    r: tb,
                                    text: None,
                                    cursor: out.changed_cursor.then_some(st.cursor),
                                    selection: out.changed_selection.then_some(st.selection_start),
                                });
                            }
                        }
                    }
                }
            }
        }
        for r in self.hovered.difference(&now) {
            self.events.push(GuiEvent::Fire(
                *r,
                "MouseLeave",
                vec![GuiArg::Num(lx as f64), GuiArg::Num(ly as f64)],
            ));
            self.events.push(GuiEvent::Fire(
                *r,
                "InputEnded",
                vec![GuiArg::Input { button: 0, began: false, x: lx, y: ly }],
            ));
            self.events.push(GuiEvent::GuiStateChanged(*r));
        }
        self.hovered = now;
        {
            let mut sh = super::share();
            sh.hovered = self.hovered.clone();
            sh.buttons = ctx.input(|i| {
                [
                    i.pointer.primary_down(),
                    i.pointer.secondary_down(),
                    i.pointer.middle_down(),
                ]
            });
        }

        let mut took = top.is_some() && (resp.clicked() || resp.secondary_clicked());
        let presses: Vec<(egui::PointerButton, bool)> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::PointerButton {
                        button, pressed, ..
                    } => Some((*button, *pressed)),
                    _ => None,
                })
                .collect()
        });
        let had_press = !presses.is_empty();
        for (button, pressed) in presses {
            let b = match button {
                egui::PointerButton::Primary => 1u8,
                egui::PointerButton::Secondary => 2,
                _ => continue,
            };
            let Some(p) = pointer else { continue };
            {
                let mut sh = super::share();
                sh.mouse_edges.push((b, pressed, top.is_some()));
                if sh.mouse_edges.len() > 64 {
                    sh.mouse_edges.remove(0);
                }
            }
            let (x, y) = gui_xy(p);
            let input = GuiArg::Input {
                button: b,
                began: pressed,
                x,
                y,
            };
            if pressed {
                // Clicking anywhere else ends text editing.
                if let Some(f) = self
                    .focus
                    .filter(|f| top.as_ref().is_none_or(|t| t.r != *f))
                {
                    // The scripts fire FocusLost (crates/rustudio-engine/src/domains/gui_input.rs).
                    let mut sh = super::share();
                    sh.focus_events.push((f, false, false, Some((b, x, y))));
                    sh.focus = None;
                    sh.tb_cursor.insert(f, -1);
                    sh.tb_sel.insert(f, -1);
                    self.focus = None;
                    self.tb_cursor = -1;
                    self.tb_sel = -1;
                    self.tb_selecting = None;
                    self.tb_held_key = None;
                    self.clear_ime_focus();
                }
                let began_at = self.events.len();
                for h in &under {
                    self.events
                        .push(GuiEvent::Fire(h.r, "InputBegan", vec![input.clone()]));
                }
                // A left press on a ScrollingFrame's scrollbar starts a desktop thumb drag.
                let mut started_scroll_drag = false;
                if b == 1 && raw_touches.is_empty() {
                    if let Some(sf) = under.iter().rev().find(|h| h.scrolling && h.scroll_thickness > 0.0) {
                        if let Some(gb) = self.layout.get(&sf.r) {
                            let win = gb.window.unwrap_or(gb.size);
                            let canvas = gb.canvas.unwrap_or(win);
                            let min_x = sf.quad.iter().map(|q| q.x).fold(f32::INFINITY, f32::min);
                            let max_x = sf.quad.iter().map(|q| q.x).fold(f32::NEG_INFINITY, f32::max);
                            let max_y = sf.quad.iter().map(|q| q.y).fold(f32::NEG_INFINITY, f32::max);
                            let hit_th = sf.scroll_thickness.max(8.0);
                            let in_vbar = if sf.scroll_left { p.x <= min_x + hit_th } else { p.x >= max_x - hit_th };
                            if canvas[1] > win[1] + 1.0 && in_vbar {
                                let ratio = (canvas[1] / win[1].max(1.0)).clamp(1.0, 40.0);
                                self.mouse_scroll_drag = Some((sf.r, false, ratio, p));
                                started_scroll_drag = true;
                                took = true;
                            } else if canvas[0] > win[0] + 1.0 && p.y >= max_y - hit_th {
                                let ratio = (canvas[0] / win[0].max(1.0)).clamp(1.0, 40.0);
                                self.mouse_scroll_drag = Some((sf.r, true, ratio, p));
                                started_scroll_drag = true;
                                took = true;
                            }
                        }
                    }
                }
                // A left press starts dragging the top-most draggable object
                // that nothing in front of it took.
                if b == 1 && !started_scroll_drag {
                    let top_i = under.iter().rposition(|h| h.sink);
                    let drag = under
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(i, h)| h.drag && top_i.is_none_or(|t| *i >= t))
                        .map(|(_, h)| h.r);
                    if let Some(d) = drag {
                        self.dragging = Some((d, p, false));
                        super::share().drags.push((d, 0, x, y));
                        took = true;
                    }
                }
                if let Some(t) = &top {
                    took = true;
                    self.pressed = Some((t.r, b));
                    super::share().pressed = Some(t.r);
                    self.events.push(GuiEvent::GuiStateChanged(t.r));
                    if t.button {
                        let ev = GuiEvent::Fire(
                            t.r,
                            if b == 1 {
                                "MouseButton1Down"
                            } else {
                                "MouseButton2Down"
                            },
                            vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                        );
                        if plugin {
                            self.events.insert(began_at, ev);
                        } else {
                            self.events.push(ev);
                        }
                    }
                    if t.textbox && b == 1 {
                        let now_s = ui_time(ctx);
                        let click_pos = self.textbox_pos_from_screen(t.r, p);
                        let is_dbl = self.tb_last_click.is_some_and(|(lr, lt, lp)| {
                            lr == t.r && (now_s - lt) <= 0.4 && (lp - p).length() <= 6.0
                        });
                        self.tb_last_click = if is_dbl { None } else { Some((t.r, now_s, p)) };
                        self.tb_blink = now_s;
                        ctx.memory_mut(|m| {
                            if let Some(fid) = m.focused() {
                                m.surrender_focus(fid);
                            }
                        });
                        if self.focus != Some(t.r) {
                            self.focus = Some(t.r);
                            self.tb_script_focus = false;
                            self.tb_focus_at = now_s;
                            let pos = click_pos.unwrap_or(1);
                            self.tb_cursor = pos as i32;
                            self.tb_sel = -1;
                            self.tb_selecting = Some(t.r);
                            self.tb_held_key = None;
                            let mut sh = super::share();
                            sh.tb_focus_click = click_pos.map(|cp| (t.r, cp));
                            sh.focus_events.push((t.r, true, false, Some((b, x, y))));
                            sh.focus = Some(t.r);
                            sh.tb_cursor.insert(t.r, self.tb_cursor);
                            sh.tb_sel.insert(t.r, -1);
                        } else if let (Some(pos), Some(layout)) = (click_pos, self.tb_layouts.get(&t.r)) {
                            let shift = ctx.input(|i| i.modifiers.shift);
                            let mut st = textbox::TextBoxState {
                                text: layout.text.clone(),
                                cursor: self.tb_cursor,
                                selection_start: self.tb_sel,
                                focused: true,
                                editable: true,
                                multi_line: false,
                                clear_text_on_focus: false,
                            };
                            let action = if is_dbl {
                                textbox::EditAction::DoubleClickAt { pos }
                            } else {
                                self.tb_selecting = Some(t.r);
                                textbox::EditAction::ClickAt { pos, shift }
                            };
                            let out = st.apply(action);
                            if out.changed_cursor || out.changed_selection {
                                self.tb_cursor = st.cursor;
                                self.tb_sel = st.selection_start;
                                let mut sh = super::share();
                                sh.tb_cursor.insert(t.r, st.cursor);
                                sh.tb_sel.insert(t.r, st.selection_start);
                                drop(sh);
                                self.events.push(GuiEvent::TextBoxUpdate {
                                    r: t.r,
                                    text: None,
                                    cursor: out.changed_cursor.then_some(st.cursor),
                                    selection: out.changed_selection.then_some(st.selection_start),
                                });
                            }
                        }
                    }
                }
            } else {
                let mut was_mouse_dragging = false;
                if b == 1 {
                    self.tb_selecting = None;
                    self.mouse_scroll_drag = None;
                    if let Some((d, start, drag_moved)) = self.dragging.take() {
                        was_mouse_dragging = drag_moved || (p - start).length() > 6.0;
                        super::share().drags.push((d, 2, x, y));
                    }
                }
                for h in &under {
                    self.events
                        .push(GuiEvent::Fire(h.r, "InputEnded", vec![input.clone()]));
                }
                if let Some((pr, pb)) = self.pressed.take() {
                    super::share().pressed = None;
                    self.events.push(GuiEvent::GuiStateChanged(pr));
                    if pb != b {
                        continue;
                    }
                    took = true;
                    if self.hits.iter().any(|h| h.r == pr && h.button) {
                        let up_at = self.events.len();
                        self.events.push(GuiEvent::Fire(
                            pr,
                            if b == 1 {
                                "MouseButton1Up"
                            } else {
                                "MouseButton2Up"
                            },
                            vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                        ));
                        let release_on_pressed = top.as_ref().is_some_and(|t| t.r == pr)
                            || (!raw_touches.is_empty()
                                && top.as_ref().is_none_or(|t| !t.button && !t.textbox)
                                && self.hits.iter().any(|h| {
                                    h.r == pr
                                        && Rect::from_points(&h.quad).expand(8.0).contains(p)
                                        && h.clip.is_none_or(|c| Rect::from_points(&c).expand(8.0).contains(p))
                                }));
                        let block_click = b == 1 && was_mouse_dragging;
                        if plugin && release_on_pressed && !block_click {
                            // Click, Up, Activated (count 0)
                            let up = self.events.remove(up_at);
                            self.events.push(GuiEvent::Fire(pr, if b == 1 { "MouseButton1Click" } else { "MouseButton2Click" }, vec![]));
                            self.events.push(up);
                            if b == 1 {
                                self.events.push(GuiEvent::Fire(pr, "Activated", vec![input.clone(), GuiArg::Num(0.0)]));
                            } else {
                                self.events.push(GuiEvent::Fire(pr, "SecondaryActivated", vec![input.clone()]));
                            }
                            self.last_click = Some(pr);
                        } else if release_on_pressed && !block_click {
                            self.events.push(GuiEvent::Fire(
                                pr,
                                if b == 1 {
                                    "MouseButton1Click"
                                } else {
                                    "MouseButton2Click"
                                },
                                vec![],
                            ));
                            if b == 1 {
                                self.events.push(GuiEvent::Fire(
                                    pr,
                                    "Activated",
                                    vec![input.clone(), GuiArg::Num(1.0)],
                                ));
                            } else {
                                // GuiButton.SecondaryActivated: a right-click press-and-release
                                // on the button; its argument is the release's InputObject.
                                self.events.push(GuiEvent::Fire(pr, "SecondaryActivated", vec![input.clone()]));
                            }
                            self.last_click = Some(pr);
                        }
                    }
                }
            }
        }
        // Single-finger touch-drag scrolling for `ScrollingFrame`s in Edit-mode
        // CoreGui and DockWidgetPluginGui (real touchscreens where no wheel
        // events are generated inside the viewport or plugin widget).
        let mut touch_scroll_consumed_release = false;
        if self.touch_id.is_none() && !raw_touches.is_empty() {
            for &(tid, phase, raw_pos) in &raw_touches {
                let p = map.map_or(raw_pos, |m| m * raw_pos);
                match phase {
                    egui::TouchPhase::Start => {
                        if self.pointer_touch_scroll.is_none()
                            && resp.sense.interactive()
                            && bounds.contains(p)
                            && self.pointer_layer_ok(ctx, resp_layer, raw_pos)
                        {
                            if let Some(sf) = under.iter().rev().find(|h| h.scrolling) {
                                if let Some(b) = self.layout.get(&sf.r) {
                                    let win = b.window.unwrap_or(b.size);
                                    let canvas = b.canvas.unwrap_or(win);
                                    let can_y = canvas[1] > win[1] + 1.0;
                                    let can_x = canvas[0] > win[0] + 1.0;
                                    if can_y || can_x {
                                        let min_x = sf.quad.iter().map(|q| q.x).fold(f32::INFINITY, f32::min);
                                        let max_x = sf.quad.iter().map(|q| q.x).fold(f32::NEG_INFINITY, f32::max);
                                        let max_y = sf.quad.iter().map(|q| q.y).fold(f32::NEG_INFINITY, f32::max);
                                        let hit_th = sf.scroll_thickness.max(24.0);
                                        let in_vbar = if sf.scroll_left { p.x <= min_x + hit_th } else { p.x >= max_x - hit_th };
                                        let mode = if can_y && in_vbar {
                                            TouchScrollMode::ThumbY((canvas[1] / win[1].max(1.0)).clamp(1.0, 20.0))
                                        } else if can_x && p.y >= max_y - hit_th {
                                            TouchScrollMode::ThumbX((canvas[0] / win[0].max(1.0)).clamp(1.0, 20.0))
                                        } else {
                                            TouchScrollMode::Content
                                        };
                                        let is_thumb = matches!(mode, TouchScrollMode::ThumbY(_) | TouchScrollMode::ThumbX(_));
                                        if is_thumb {
                                            if let Some((pr, _)) = self.pressed.take() {
                                                super::share().pressed = None;
                                                self.events.push(GuiEvent::GuiStateChanged(pr));
                                            }
                                            took = true;
                                        }
                                        self.pointer_touch_scroll = Some((
                                            tid,
                                            TouchScroll {
                                                sf: sf.r,
                                                start: p,
                                                last: p,
                                                dragging: is_thumb,
                                                mode,
                                            },
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    egui::TouchPhase::Move => {
                        let mut drop_scroll = false;
                        if let Some((cur_id, ts)) = self.pointer_touch_scroll.as_mut() {
                            if *cur_id == tid {
                                let step = p - ts.last;
                                match ts.mode {
                                    TouchScrollMode::ThumbY(ratio) => {
                                        if step.y.abs() > 0.01 {
                                            self.events.push(GuiEvent::TouchScroll(ts.sf, [0.0, step.y * ratio]));
                                            took = true;
                                        }
                                        ts.dragging = true;
                                        ts.last = p;
                                    }
                                    TouchScrollMode::ThumbX(ratio) => {
                                        if step.x.abs() > 0.01 {
                                            self.events.push(GuiEvent::TouchScroll(ts.sf, [step.x * ratio, 0.0]));
                                            took = true;
                                        }
                                        ts.dragging = true;
                                        ts.last = p;
                                    }
                                    TouchScrollMode::Content => {
                                        if self.dragging.is_some() {
                                            drop_scroll = true;
                                        } else if !ts.dragging {
                                            let total = p - ts.start;
                                            if total.length() >= 8.0 {
                                                let (can_x, can_y) = self
                                                    .layout
                                                    .get(&ts.sf)
                                                    .map(|b| {
                                                        let w = b.window.unwrap_or(b.size);
                                                        let c = b.canvas.unwrap_or(w);
                                                        (c[0] > w[0] + 1.0, c[1] > w[1] + 1.0)
                                                    })
                                                    .unwrap_or((false, false));
                                                let vert = total.y.abs() >= total.x.abs();
                                                if (vert && can_y) || (!vert && can_x) {
                                                    ts.dragging = true;
                                                    let dx = if can_x { -total.x } else { 0.0 };
                                                    let dy = if can_y { -total.y } else { 0.0 };
                                                    self.events.push(GuiEvent::TouchScroll(ts.sf, [dx, dy]));
                                                    if let Some((pr, _)) = self.pressed.take() {
                                                        super::share().pressed = None;
                                                        self.events.push(GuiEvent::GuiStateChanged(pr));
                                                    }
                                                    took = true;
                                                    ts.last = p;
                                                } else {
                                                    // Dragging perpendicular to scroll axis (e.g. horizontal
                                                    // timeline scrub): yield to the plugin's own drag.
                                                    drop_scroll = true;
                                                }
                                            }
                                        } else if step.x.abs() > 0.01 || step.y.abs() > 0.01 {
                                            let (can_x, can_y) = self
                                                .layout
                                                .get(&ts.sf)
                                                .map(|b| {
                                                    let w = b.window.unwrap_or(b.size);
                                                    let c = b.canvas.unwrap_or(w);
                                                    (c[0] > w[0] + 1.0, c[1] > w[1] + 1.0)
                                                })
                                                .unwrap_or((false, false));
                                            let dx = if can_x { -step.x } else { 0.0 };
                                            let dy = if can_y { -step.y } else { 0.0 };
                                            self.events.push(GuiEvent::TouchScroll(ts.sf, [dx, dy]));
                                            let dt_s = ctx.input(|i| i.unstable_dt).clamp(1.0 / 240.0, 0.1);
                                            let now_s = ctx.input(|i| i.time);
                                            let inst_v = [(dx / dt_s).clamp(-4000.0, 4000.0), (dy / dt_s).clamp(-4000.0, 4000.0)];
                                            self.scroll_inertia
                                                .entry(ts.sf)
                                                .and_modify(|(v, t)| {
                                                    v[0] = v[0] * 0.4 + inst_v[0] * 0.6;
                                                    v[1] = v[1] * 0.4 + inst_v[1] * 0.6;
                                                    *t = now_s;
                                                })
                                                .or_insert((inst_v, now_s));
                                            took = true;
                                            ts.last = p;
                                        }
                                    }
                                    TouchScrollMode::PageSwipe { .. } => {}
                                }
                            }
                        }
                        if drop_scroll {
                            self.pointer_touch_scroll = None;
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        if self.pointer_touch_scroll.as_ref().is_some_and(|(cur_id, _)| *cur_id == tid) {
                            if let Some((_, ts)) = self.pointer_touch_scroll.take() {
                                if ts.dragging {
                                    touch_scroll_consumed_release = true;
                                    self.pressed = None;
                                    super::share().pressed = None;
                                    took = true;
                                } else {
                                    self.scroll_inertia.remove(&ts.sf);
                                }
                            }
                        }
                    }
                }
            }
        }
        // Step inertial coasting for released ScrollingFrames (exponential decay).
        if !self.scroll_inertia.is_empty() {
            let active_sf = self.pointer_touch_scroll.as_ref().map(|(_, ts)| ts.sf);
            let now_s = ctx.input(|i| i.time);
            let dt_s = ctx.input(|i| i.unstable_dt).clamp(1.0 / 240.0, 0.05);
            let decay = (-6.5 * dt_s).exp();
            let mut coast_events = Vec::new();
            self.scroll_inertia.retain(|&sf, (v, last_t)| {
                if active_sf == Some(sf) {
                    return true;
                }
                if now_s - *last_t > 0.2 && v[0].hypot(v[1]) < 15.0 {
                    return false;
                }
                v[0] *= decay;
                v[1] *= decay;
                if v[0].hypot(v[1]) < 12.0 {
                    return false;
                }
                coast_events.push((sf, [v[0] * dt_s, v[1] * dt_s]));
                *last_t = now_s;
                true
            });
            for (sf, delta) in coast_events {
                self.events.push(GuiEvent::TouchScroll(sf, delta));
            }
        }
        if touch_scroll_consumed_release {
            // Skip firing button click on the frame a touch-scroll finishes.
            let _ = had_press;
        }
        // The wheel over a ScrollingFrame scrolls it: ScrollWheelDeltaAmount
        // (100) pixels per notch (supports both vertical and horizontal wheel / Shift+wheel).
        let (wheel_x, wheel_y, shift_held): (f32, f32, bool) = ctx.input(|i| {
            let mut wx = 0.0f32;
            let mut wy = 0.0f32;
            for e in &i.raw.events {
                if let egui::Event::MouseWheel { unit, delta, .. } = e {
                    let scale = mech::GUI_SCROLL_PX_PER_NOTCH
                        * match unit {
                            egui::MouseWheelUnit::Line => 1.0,
                            egui::MouseWheelUnit::Point => 1.0 / mech::WHEEL_POINTS_PER_NOTCH,
                            egui::MouseWheelUnit::Page => 3.0,
                        };
                    wx += delta.x * scale;
                    wy += delta.y * scale;
                }
            }
            (wx, wy, i.modifiers.shift)
        });
        let (wheel_x, wheel_y) = if shift_held && wheel_x == 0.0 && wheel_y != 0.0 {
            (wheel_y, 0.0)
        } else {
            (wheel_x, wheel_y)
        };
        let wheel = if wheel_y != 0.0 { wheel_y } else { wheel_x };
        if moved || had_press || wheel_x != 0.0 || wheel_y != 0.0 {
            // Mouse activity hides the keyboard/gamepad selection cursor (matching Roblox).
            super::share().selection_visible = false;
        }
        if (wheel_x != 0.0 || wheel_y != 0.0) && (resp.hovered() || pointer.is_some()) {
            // Every object under the pointer hears the notch (MouseWheelForward
            // / Backward and InputChanged with a MouseWheel InputObject).
            if let Some(p) = pointer {
                let (x, y) = gui_xy(p);
                let fwd = wheel > 0.0;
                for h in &under {
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        if fwd { "MouseWheelForward" } else { "MouseWheelBackward" },
                        vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                    ));
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "InputChanged",
                        vec![GuiArg::Input { button: if fwd { 3 } else { 4 }, began: false, x, y }],
                    ));
                }
            }
            if let Some(sf) = under.iter().rev().find(|h| h.scrolling) {
                let (mut sx, mut sy) = (-wheel_x, -wheel_y);
                if sx == 0.0 && sy != 0.0 {
                    if let Some(gb) = self.layout.get(&sf.r) {
                        let win = gb.window.unwrap_or(gb.size);
                        let canvas = gb.canvas.unwrap_or(win);
                        if canvas[1] <= win[1] + 0.5 && canvas[0] > win[0] + 0.5 {
                            sx = sy;
                            sy = 0.0;
                        }
                    }
                }
                self.events.push(GuiEvent::Scroll(sf.r, [sx, sy]));
                took = true;
                self.last_wheel_sunk = true;
            } else if let Some((pl, _, _, _)) = under
                .iter()
                .rev()
                .find_map(|h| h.page_layout.filter(|&(_, wheel, _, _)| wheel))
            {
                super::share().page_scrolls.push((pl, if wheel > 0.0 { -1 } else { 1 }, false));
                took = true;
                self.last_wheel_sunk = true;
            } else if top.is_some() {
                took = true;
                self.last_wheel_sunk = true;
            }
        }
        took
    }

    /// Maps a screen pointer position `p` into a 1-based UTF-8 byte offset inside `tb`'s text.
    fn textbox_pos_from_screen(&self, tb: Ref, p: Pos2) -> Option<usize> {
        let layout = self.tb_layouts.get(&tb)?;
        if layout.is_placeholder || layout.text.is_empty() {
            return Some(1);
        }
        let origin = layout.screen_origin?;
        let canvas_p = Pos2::new(p.x - origin.x, p.y - origin.y);
        let local_p = if layout.aff.is_id() {
            canvas_p
        } else {
            layout.aff.inverse().map_or(canvas_p, |inv| inv.apply(canvas_p))
        };
        let rel = local_p - layout.text_origin;
        let cc = layout.galley.cursor_from_pos(rel);
        let char_idx: usize = cc.index.into();
        let byte_pos = layout
            .text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(layout.text.len());
        Some(byte_pos + 1)
    }

    /// Editing the focused TextBox: full caret movement, selection, clipboard,
    /// word jumps/deletes, MultiLine, TextEditable, key repeat, and Enter/Escape.
    /// True while a TextBox has the keyboard.
    pub fn keyboard(&mut self, ctx: &egui::Context, doc: &Document) -> bool {
        // A focus a script takes from a key's InputBegan (the chat's "/"
        // hotkey calling CaptureFocus) doesn't receive that key's character,
        // as in Roblox. The script runs on the Play worker and the character
        // can come a frame or two after the key (IME commit), so remember the
        // last key's character and drop it once if it arrives soon after.
        const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
        let now = rustudio_core::sim_clock::now();
        let now_s = ui_time(ctx);
        ctx.input(|i| {
            for e in &i.raw.events {
                if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = e {
                    if !modifiers.ctrl && !modifiers.command && !modifiers.alt {
                        let sym = key.symbol_or_name();
                        self.last_key_char = (sym.len() == 1 && sym.as_bytes()[0].is_ascii_graphic()).then(|| (sym.to_lowercase(), now));
                    }
                }
            }
        });
        // Scripts' TextBox:CaptureFocus / ReleaseFocus (they fired the events).
        // Only drain requests that belong to this Gui's subtree (or stale/hidden
        // refs) so a DockWidgetPluginGui slot cannot steal a focus request meant
        // for CoreGui / Play viewport or vice versa.
        let hide_core_gui = self.hide_core_gui;
        let in_hidden_core = |r: Ref| {
            hide_core_gui
                && doc
                    .find_child(doc.dom.root_ref(), "CoreGui")
                    .is_some_and(|c| doc.is_ancestor(c, r))
        };
        let owns_ref = |r: Ref| {
            self.focus == Some(r)
                || self.layout.contains_key(&r)
                || self
                    .layout_roots
                    .iter()
                    .any(|&root| root == r || doc.is_ancestor(root, r))
        };
        let (focus_reqs, script_sels, clear_other_focus) = {
            let mut sh = super::share();
            let mut mine_focus = Vec::new();
            let mut keep_focus = Vec::new();
            let mut clear_self = false;
            for req in std::mem::take(&mut sh.focus_req) {
                match req {
                    Some(r) if owns_ref(r) || !doc.exists(r) || in_hidden_core(r) => {
                        mine_focus.push(Some(r));
                    }
                    Some(r) => {
                        if self.focus.is_some() {
                            clear_self = true;
                        }
                        keep_focus.push(Some(r));
                    }
                    None => {
                        if self.focus.is_some() || sh.focus.is_none() {
                            mine_focus.push(None);
                        } else {
                            keep_focus.push(None);
                        }
                    }
                }
            }
            sh.focus_req = keep_focus;
            let mut mine_sel = Vec::new();
            let mut keep_sel = Vec::new();
            for entry in std::mem::take(&mut sh.tb_script_sel) {
                if owns_ref(entry.0) || !doc.exists(entry.0) {
                    mine_sel.push(entry);
                } else {
                    keep_sel.push(entry);
                }
            }
            sh.tb_script_sel = keep_sel;
            (mine_focus, mine_sel, clear_self)
        };
        if clear_other_focus && focus_reqs.is_empty() {
            self.focus = None;
            self.tb_script_focus = false;
            self.tb_cursor = -1;
            self.tb_sel = -1;
            self.tb_selecting = None;
            self.tb_held_key = None;
            self.clear_ime_focus();
        }
        for req in focus_reqs {
            if req.is_some_and(in_hidden_core) {
                continue;
            }
            if req.is_some() && req != self.focus {
                self.swallow = self.last_key_char.take().filter(|(_, at)| now - *at < WINDOW);
                self.tb_blink = now_s;
                self.tb_focus_at = now_s;
                self.tb_held_key = None;
                ctx.memory_mut(|m| {
                    if let Some(fid) = m.focused() {
                        m.surrender_focus(fid);
                    }
                });
                if let Some(r) = req {
                    let sh = super::share();
                    let text_len = text_prop(doc, r, "Text").len() as i32;
                    self.tb_cursor = sh.tb_cursor.get(&r).copied().unwrap_or(text_len + 1);
                    self.tb_sel = sh.tb_sel.get(&r).copied().unwrap_or(-1);
                }
            } else if req.is_none() {
                self.tb_cursor = -1;
                self.tb_sel = -1;
                self.tb_selecting = None;
                self.tb_held_key = None;
                self.clear_ime_focus();
            }
            self.focus = req;
            self.tb_script_focus = req.is_some();
        }
        for (r, cur, sel) in script_sels {
            if self.focus == Some(r) {
                if let Some(c) = cur {
                    self.tb_cursor = c;
                    self.tb_blink = now_s;
                }
                if let Some(s) = sel {
                    self.tb_sel = s;
                }
            }
        }
        if self.swallow.as_ref().is_some_and(|(_, at)| now - *at >= WINDOW) {
            self.swallow = None;
        }
        let Some(f) = self.focus else {
            self.clear_ime_focus();
            return false;
        };
        if !doc.exists(f) || in_hidden_core(f) {
            self.focus = None;
            self.tb_cursor = -1;
            self.tb_sel = -1;
            self.tb_selecting = None;
            self.tb_held_key = None;
            self.clear_ime_focus();
            let mut sh = super::share();
            sh.focus = None;
            sh.tb_cursor.insert(f, -1);
            sh.tb_sel.insert(f, -1);
            return false;
        }
        // Keep live cursor valid against the document's current Text.
        let cur_text = text_prop(doc, f, "Text");
        let editable = boolp(doc, f, "TextEditable", true);
        let multi_line = boolp(doc, f, "MultiLine", false);
        let clear_on_focus = boolp(doc, f, "ClearTextOnFocus", true);
        if self.tb_cursor < 1 {
            self.tb_cursor = (cur_text.len() + 1) as i32;
        } else if (self.tb_cursor - 1) as usize > cur_text.len() {
            self.tb_cursor = (cur_text.len() + 1) as i32;
        }
        if self.tb_sel > (cur_text.len() + 1) as i32 {
            self.tb_sel = (cur_text.len() + 1) as i32;
        }
        let mut state = textbox::TextBoxState {
            text: cur_text,
            cursor: self.tb_cursor,
            selection_start: self.tb_sel,
            focused: true,
            editable,
            multi_line,
            clear_text_on_focus: clear_on_focus,
        };

        // Collect raw events (nothing else in the editor may have used them up).
        let raw_events: Vec<egui::Event> = ctx.input(|i| i.raw.events.clone());
        let saw_copy_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Copy));
        let saw_cut_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Cut));
        let saw_paste_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
        let saw_enter_key = raw_events.iter().any(|e| {
            matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, .. })
        });

        let key_to_action = |key: egui::Key, mods: egui::Modifiers, repeat: bool, multi: bool, clip: &str| -> Option<textbox::EditAction> {
            let cmd = mods.ctrl || mods.command;
            let word = cmd || (cfg!(target_os = "macos") && mods.alt);
            let shift = mods.shift;
            match key {
                egui::Key::ArrowLeft => Some(textbox::EditAction::Left { shift, word }),
                egui::Key::ArrowRight => Some(textbox::EditAction::Right { shift, word }),
                egui::Key::ArrowUp => Some(textbox::EditAction::Up { shift }),
                egui::Key::ArrowDown => Some(textbox::EditAction::Down { shift }),
                egui::Key::Home => Some(textbox::EditAction::Home { shift }),
                egui::Key::End => Some(textbox::EditAction::End { shift }),
                egui::Key::Backspace => Some(textbox::EditAction::Backspace { word }),
                egui::Key::Delete => Some(textbox::EditAction::Delete { word }),
                egui::Key::Enter => (!repeat || multi).then_some(textbox::EditAction::Enter),
                egui::Key::Escape => (!repeat).then_some(textbox::EditAction::Escape),
                egui::Key::A if cmd && !mods.alt => Some(textbox::EditAction::SelectAll),
                egui::Key::C if cmd && !mods.alt && !shift && !saw_copy_ev => Some(textbox::EditAction::Copy),
                egui::Key::X if cmd && !mods.alt && !shift && !saw_cut_ev => Some(textbox::EditAction::Cut),
                egui::Key::V if cmd && !mods.alt && !shift && !saw_paste_ev => {
                    Some(textbox::EditAction::Paste(clip.to_string()))
                }
                _ => None,
            }
        };
        let is_repeatable = |key: egui::Key| {
            matches!(
                key,
                egui::Key::ArrowLeft
                    | egui::Key::ArrowRight
                    | egui::Key::ArrowUp
                    | egui::Key::ArrowDown
                    | egui::Key::Backspace
                    | egui::Key::Delete
            )
        };

        let mut actions: Vec<textbox::EditAction> = Vec::new();
        for e in &raw_events {
            match e {
                egui::Event::Copy => actions.push(textbox::EditAction::Copy),
                egui::Event::Cut => actions.push(textbox::EditAction::Cut),
                egui::Event::Paste(s) => actions.push(textbox::EditAction::Paste(s.clone())),
                egui::Event::Text(t) | egui::Event::Ime(egui::ImeEvent::Commit(t)) => {
                    self.ime_preedit.clear();
                    let mut s = t.as_str();
                    if let Some((c, _)) = self.swallow.as_ref() {
                        if let Some(rest) = s.strip_prefix(c.as_str()) {
                            s = rest;
                            self.swallow = None;
                        } else if !s.is_empty() {
                            self.swallow = None;
                        }
                    }
                    push_text_or_commit_actions(s, multi_line, saw_enter_key, &mut actions);
                }
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                    self.ime_preedit = text.clone();
                }
                egui::Event::Ime(egui::ImeEvent::Disabled) => {
                    self.ime_preedit.clear();
                }
                egui::Event::Ime(egui::ImeEvent::DeleteSurrounding {
                    before_chars,
                    after_chars,
                }) => {
                    for _ in 0..(*before_chars).min(4096) {
                        actions.push(textbox::EditAction::Backspace { word: false });
                    }
                    for _ in 0..(*after_chars).min(4096) {
                        actions.push(textbox::EditAction::Delete { word: false });
                    }
                }
                egui::Event::Key { key, pressed: true, repeat, modifiers, .. } => {
                    if *repeat {
                        if let Some(held) = self.tb_held_key.as_mut() {
                            held.4 = true;
                        }
                    } else if is_repeatable(*key) {
                        self.tb_held_key = Some((*key, *modifiers, now_s, now_s, false));
                    }
                    if let Some(act) = key_to_action(*key, *modifiers, *repeat, multi_line, &self.tb_clipboard) {
                        actions.push(act);
                    }
                }
                egui::Event::Key { key, pressed: false, .. } => {
                    if self.tb_held_key.is_some_and(|(hk, ..)| hk == *key) {
                        self.tb_held_key = None;
                    }
                }
                _ => {}
            }
        }

        // Synthetic key repeat for held navigation/delete keys when the platform/harness
        // does not emit OS `repeat: true` events (400ms initial delay, 33ms repeat interval).
        if let Some((hk, hmods, pressed_at, last_rep, saw_os_rep)) = self.tb_held_key {
            if !saw_os_rep && (now_s - pressed_at) >= 0.40 && (now_s - last_rep) >= 0.033 {
                self.tb_held_key = Some((hk, hmods, pressed_at, now_s, false));
                if let Some(act) = key_to_action(hk, hmods, true, multi_line, &self.tb_clipboard) {
                    actions.push(act);
                }
            }
        }

        let mut lost_focus: Option<bool> = None;
        for act in actions {
            let out = state.apply(act);
            if let Some(copied) = out.copied {
                self.tb_clipboard = copied.clone();
                ctx.copy_text(copied);
            }
            if let Some(enter) = out.lost_focus {
                lost_focus = Some(enter);
                break;
            }
            if out.changed_cursor || out.changed_selection || out.changed_text {
                self.tb_cursor = state.cursor;
                self.tb_sel = state.selection_start;
                self.tb_blink = now_s;
                {
                    let mut sh = super::share();
                    sh.tb_cursor.insert(f, state.cursor);
                    sh.tb_sel.insert(f, state.selection_start);
                }
                self.events.push(GuiEvent::TextBoxUpdate {
                    r: f,
                    text: out.changed_text.then(|| state.text.clone()),
                    cursor: out.changed_cursor.then_some(state.cursor),
                    selection: out.changed_selection.then_some(state.selection_start),
                });
            }
        }

        if let Some(enter) = lost_focus {
            // Enter / Esc: the scripts fire FocusLost with the key's InputObject.
            let ev = (f, false, enter, Some((0, 0.0, 0.0)));
            let mut sh = super::share();
            sh.focus_events.push(ev);
            #[cfg(test)]
            self.test_focus_events.push(ev);
            sh.focus = None;
            sh.tb_cursor.insert(f, -1);
            sh.tb_sel.insert(f, -1);
            self.focus = None;
            self.tb_script_focus = false;
            self.tb_cursor = -1;
            self.tb_sel = -1;
            self.tb_selecting = None;
            self.tb_held_key = None;
            self.clear_ime_focus();
        } else if editable {
            let touch_device = cfg!(any(target_os = "android", target_os = "ios"))
                || rustudio_core::rustudio_settings::touch_device();
            let suppress_ime = (touch_device && self.tb_script_focus && self.suppress_script_ime)
                || !self.textbox_is_visible_on_screen(doc, ctx, f);
            if suppress_ime {
                self.clear_ime_focus();
            } else {
                self.emit_ime_output(ctx, f);
            }
        } else {
            self.clear_ime_focus();
        }
        true
    }

    /// Keyboard navigation of GuiService.SelectedCoreObject / SelectedObject:
    /// `\` toggles UI navigation mode (when `UiNavigationKeyBindEnabled` is on),
    /// arrows move to the NextSelection* object or the nearest Selectable one
    /// that way; Enter activates it.
    pub fn navigate(&mut self, ctx: &egui::Context, doc: &Document) {
        if self.focus.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let (dir, enter, toggle_nav) = ctx.input(|i| {
            use egui::Key::*;
            let d = if i.key_pressed(ArrowUp) {
                Some((0.0, -1.0, "NextSelectionUp"))
            } else if i.key_pressed(ArrowDown) {
                Some((0.0, 1.0, "NextSelectionDown"))
            } else if i.key_pressed(ArrowLeft) {
                Some((-1.0, 0.0, "NextSelectionLeft"))
            } else if i.key_pressed(ArrowRight) {
                Some((1.0, 0.0, "NextSelectionRight"))
            } else {
                None
            };
            (d, i.key_pressed(Enter), i.key_pressed(Backslash))
        });
        if dir.is_none() && !enter && !toggle_nav {
            return;
        }
        self.navigate_step(doc, dir, enter, false, toggle_nav);
    }

    /// Gamepad UI selection & navigation: D-Pad / Left Stick move `GuiService.SelectedObject`
    /// (honoring `NextSelection*` and `SelectionBehavior` Stop/Wrap), `ButtonA` activates
    /// the selected `GuiButton` (or focuses a `TextBox`), `ButtonB` clears selection, and
    /// `ButtonSelect` toggles UI navigation mode.
    pub fn navigate_gamepad(
        &mut self,
        doc: &Document,
        dir: Option<(f32, f32, &'static str)>,
        activate: bool,
        back: bool,
        toggle_nav: bool,
    ) {
        if self.focus.is_some() {
            return;
        }
        if dir.is_none() && !activate && !back && !toggle_nav {
            return;
        }
        self.navigate_step(doc, dir, activate, back, toggle_nav);
    }

    fn navigate_step(
        &mut self,
        doc: &Document,
        dir: Option<(f32, f32, &'static str)>,
        activate: bool,
        back: bool,
        toggle_nav: bool,
    ) {
        let Some(gs) = doc.find_child(doc.dom.root_ref(), "GuiService") else {
            return;
        };
        let selected_core = match doc.prop(gs, "SelectedCoreObject") {
            Some(Variant::Ref(r)) if doc.exists(r) => Some(r),
            _ => None,
        };
        let selected_game = match doc.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if doc.exists(r) => Some(r),
            _ => None,
        };
        let is_selectable = |h: &Hit| -> bool {
            if !boolp(doc, h.r, "Interactable", true) {
                return false;
            }
            match doc.prop(h.r, "Selectable") {
                Some(Variant::Bool(s)) => s,
                _ => h.button || h.textbox,
            }
        };
        if toggle_nav {
            let mut sh = super::share();
            if !sh.ui_nav_toggle_disabled {
                let core_menu = sh.core_menu_open;
                if core_menu {
                    let next = !sh.selection_visible;
                    sh.selection_visible = next;
                    drop(sh);
                    if next && selected_core.is_none() {
                        if let Some(h) = self.hits.iter().find(|h| is_selectable(h)) {
                            self.events.push(GuiEvent::SelectCore(Some(h.r)));
                        }
                    }
                } else if selected_game.is_some() {
                    sh.selection_visible = false;
                    drop(sh);
                    self.events.push(GuiEvent::Select(None));
                } else if let Some(h) = self.hits.iter().find(|h| is_selectable(h)) {
                    sh.selection_visible = true;
                    drop(sh);
                    self.events.push(GuiEvent::Select(Some(h.r)));
                }
            }
            return;
        }
        let core_menu = super::share().core_menu_open;
        let (sel, is_core) = if let Some(r) = selected_core.filter(|_| core_menu) {
            (r, true)
        } else if let Some(r) = selected_game {
            (r, false)
        } else if let Some(r) = selected_core.filter(|_| super::share().selection_visible) {
            (r, true)
        } else {
            return;
        };
        if back {
            super::share().selection_visible = false;
            if is_core {
                self.events.push(GuiEvent::SelectCore(None));
            } else {
                self.events.push(GuiEvent::Select(None));
            }
            return;
        }
        if activate && (!is_core || super::share().selection_visible) {
            if doc.class_of(sel).is_some_and(|c| doc::is_a(&c, "GuiButton")) {
                self.events
                    .push(GuiEvent::Fire(sel, "MouseButton1Click", vec![]));
                self.events.push(GuiEvent::Fire(
                    sel,
                    "Activated",
                    vec![
                        GuiArg::Input {
                            button: 0,
                            began: false,
                            x: 0.0,
                            y: 0.0,
                        },
                        GuiArg::Num(1.0),
                    ],
                ));
            }
        }
        let Some((dx, dy, prop)) = dir else { return };
        super::share().selection_visible = true;
        let emit_select = |events: &mut Vec<GuiEvent>, target: Ref| {
            if is_core {
                events.push(GuiEvent::SelectCore(Some(target)));
            } else {
                events.push(GuiEvent::Select(Some(target)));
            }
        };
        if let Some(Variant::Ref(n)) = doc.prop(sel, prop) {
            if doc.exists(n) {
                emit_select(&mut self.events, n);
                return;
            }
        }
        let Some(from) = self.layout.get(&sel).copied() else {
            return;
        };
        let behavior_prop = match prop {
            "NextSelectionUp" => "SelectionBehaviorUp",
            "NextSelectionDown" => "SelectionBehaviorDown",
            "NextSelectionLeft" => "SelectionBehaviorLeft",
            _ => "SelectionBehaviorRight",
        };
        // SelectionBehavior: Escape = 0, Stop = 1, Wrap = 2.
        let mut bound_container: Option<(Ref, u32)> = None;
        let mut anc = doc.dom.get_by_ref(sel).map(|i| i.parent());
        while let Some(a) = anc {
            if a.is_none() {
                break;
            }
            let beh = enum_u32(doc.prop(a, behavior_prop)).unwrap_or(0);
            if beh == 1 || beh == 2 {
                bound_container = Some((a, beh));
                break;
            }
            anc = doc.dom.get_by_ref(a).map(|i| i.parent());
        }
        let is_inside = |cand: Ref, container: Ref| -> bool {
            let mut cur = Some(cand);
            while let Some(c) = cur {
                if c == container {
                    return true;
                }
                if c.is_none() {
                    break;
                }
                cur = doc.dom.get_by_ref(c).map(|i| i.parent());
            }
            false
        };
        let c0 = (
            from.pos[0] + from.size[0] * 0.5,
            from.pos[1] + from.size[1] * 0.5,
        );
        let mut best: Option<(f32, Ref)> = None;
        let mut wrap_best: Option<(f32, Ref)> = None;
        for h in &self.hits {
            if h.r == sel {
                continue;
            }
            if let Some((container, _)) = bound_container {
                if !is_inside(h.r, container) {
                    continue;
                }
            }
            let Some(b) = self.layout.get(&h.r) else {
                continue;
            };
            if !is_selectable(h) {
                continue;
            }
            let c = (
                b.pos[0] + b.size[0] * 0.5 - c0.0,
                b.pos[1] + b.size[1] * 0.5 - c0.1,
            );
            let along = c.0 * dx + c.1 * dy;
            let perp = (c.0 * dy - c.1 * dx).abs();
            if along > 1.0 {
                let cost = along + perp * 2.0;
                if best.is_none_or(|(bc, _)| cost < bc) {
                    best = Some((cost, h.r));
                }
            } else if bound_container.is_some_and(|(_, beh)| beh == 2) {
                // Wrap: pick the farthest selectable sibling behind us along -dir (aligned on perp).
                let wrap_score = along + perp * 2.0;
                if wrap_best.is_none_or(|(wc, _)| wrap_score < wc) {
                    wrap_best = Some((wrap_score, h.r));
                }
            }
        }
        if let Some((_, r)) = best.or(wrap_best) {
            emit_select(&mut self.events, r);
        }
    }

    /// Returns true if `p` falls within any visible 3D adornment's projected
    /// screen bounding rect expanded by `slop` pixels (used for synchronous
    /// frame-1 touch hit-testing of plugin 3D gizmos on mobile).
    pub fn adornment_at(&self, p: Pos2, slop: f32) -> bool {
        let p = self.pointer_map.map_or(p, |m| m * p);
        self.adorn_screen_rects
            .iter()
            .any(|r| r.expand(slop).contains(p))
    }

    /// The topmost GuiObject under a screen point (Studio selects it when
    /// clicked while editing). Empty transparent containers (a full-screen
    /// BackgroundTransparency=1 Frame holding a layout) are clicked through.
    pub fn object_at(&self, p: Pos2) -> Option<Ref> {
        // (window points; a simulated device's GUI was laid out in its own)
        let p = self.pointer_map.map_or(p, |m| m * p);
        self.hits
            .iter()
            .rev()
            .find(|h| h.painted && point_in_hit(h, p))
            .map(|h| h.r)
    }

    fn pointer_layer_ok(&self, ctx: &egui::Context, resp_layer: egui::LayerId, p: Pos2) -> bool {
        ctx.layer_id_at(p).is_none_or(|l| {
            l == resp_layer
                || (resp_layer.order == egui::Order::Background && l.order == egui::Order::Background)
                || (self.pass_through_layers.contains(&l) && self.core_hit_at(p).is_some())
        })
    }

    /// Topmost interactive (`GuiButton` / `TextBox` / `ScrollingFrame` /
    /// `UIDragDetector` / `Active = true`) `GuiObject` under screen point `p`.
    /// Used for plugin `CoreGui` overlays so clickable panels/buttons capture
    /// input while non-active visual overlays (like Brushtool's full-screen
    /// `ViewportFrame` preview) pass clicks through to `PluginMouse` and the
    /// 3D viewport, matching Roblox Studio.
    pub fn core_hit_at(&self, p: Pos2) -> Option<Ref> {
        let p = self.pointer_map.map_or(p, |m| m * p);
        self.hits
            .iter()
            .rev()
            .find(|h| (h.button || h.textbox || h.sink || h.scrolling || h.drag) && point_in_hit(h, p))
            .map(|h| h.r)
    }

    /// All drawn GuiObjects under a screen point, topmost first (used by
    /// Alt+Click click-through cycling in the edit viewport).
    pub fn objects_at(&self, p: Pos2) -> Vec<Ref> {
        let p = self.pointer_map.map_or(p, |m| m * p);
        let mut out = Vec::new();
        for h in self.hits.iter().rev() {
            if h.painted && point_in_hit(h, p) && !out.contains(&h.r) {
                out.push(h.r);
            }
        }
        out
    }

    /// Detailed 2D/3D GUI layer stack under screen point `p`, topmost first,
    /// for the Pixel Path Inspector. When `include_unpainted` is true, also
    /// includes transparent container frames (`BackgroundTransparency == 1`).
    pub fn inspect_hits_at(
        &self,
        doc: &Document,
        p: Pos2,
        layer_override: Option<&str>,
        include_unpainted: bool,
    ) -> Vec<rustudio_core::profiler::pixel_inspect::GuiLayerHit> {
        use rustudio_core::profiler::pixel_inspect::GuiLayerHit;
        let p = self.pointer_map.map_or(p, |m| m * p);
        let mut seen = Vec::new();
        let mut out = Vec::new();
        let prop_i32 = |r: Ref, k: &str, d: i32| match doc.prop(r, k) {
            Some(Variant::Int32(n)) => n,
            Some(Variant::Int64(n)) => n as i32,
            Some(Variant::Float32(f)) => f as i32,
            Some(Variant::Float64(f)) => f as i32,
            _ => d,
        };
        let prop_bool = |r: Ref, k: &str, d: bool| match doc.prop(r, k) {
            Some(Variant::Bool(b)) => b,
            _ => d,
        };
        for h in self.hits.iter().rev() {
            if (!include_unpainted && !h.painted)
                || !point_in_quad(&h.quad, p)
                || !h.clip.is_none_or(|c| point_in_quad(&c, p))
                || seen.contains(&h.r)
            {
                continue;
            }
            seen.push(h.r);
            let Some(inst) = doc.dom.get_by_ref(h.r) else { continue };
            let class_name = inst.class.to_string();
            let path = rustudio_core::profiler::pixel_inspect::instance_path(doc, h.r);
            let z_index = prop_i32(h.r, "ZIndex", 1);
            let bg_transparency = num(doc, h.r, "BackgroundTransparency", 0.0);
            let blocks_input = h.button || h.textbox || h.sink || h.scrolling || h.drag;
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for pt in h.quad {
                min_x = min_x.min(pt.x);
                min_y = min_y.min(pt.y);
                max_x = max_x.max(pt.x);
                max_y = max_y.max(pt.y);
            }
            let layer = if let Some(ov) = layer_override {
                ov.to_string()
            } else {
                let mut cur = h.r;
                let mut found = "ScreenGui".to_string();
                let mut in_core = false;
                while let Some(c) = doc.dom.get_by_ref(cur) {
                    let cls = c.class.as_str();
                    if cls == "CoreGui" {
                        in_core = true;
                        break;
                    }
                    match cls {
                        "ViewportFrame" => {
                            found = "ViewportFrame".to_string();
                        }
                        "ScreenGui" => {
                            let order = prop_i32(cur, "DisplayOrder", 0);
                            if found != "ViewportFrame" {
                                found = format!("ScreenGui (DisplayOrder={order})");
                            }
                        }
                        "BillboardGui" => {
                            let top = prop_bool(cur, "AlwaysOnTop", false);
                            found = if top {
                                "BillboardGui (AlwaysOnTop)".to_string()
                            } else {
                                "BillboardGui (World)".to_string()
                            };
                            break;
                        }
                        "SurfaceGui" => {
                            let top = prop_bool(cur, "AlwaysOnTop", false);
                            found = if top {
                                "SurfaceGui (AlwaysOnTop)".to_string()
                            } else {
                                "SurfaceGui (World)".to_string()
                            };
                            break;
                        }
                        _ => {}
                    }
                    let parent = c.parent();
                    if parent.is_none() {
                        break;
                    }
                    cur = parent;
                }
                if in_core {
                    format!("CoreGui · {found}")
                } else {
                    found
                }
            };
            out.push(GuiLayerHit {
                instance_ref: Some(h.r),
                path,
                class_name,
                layer,
                z_index,
                painted: h.painted,
                blocks_input,
                bg_transparency,
                occluded: false,
                bounds: [min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)],
            });
        }
        out
    }

    /// Maps a canvas-space position `canvas_p` into a 1-based UTF-8 byte offset inside `tb`'s text.
    pub fn textbox_pos_from_canvas(&self, tb: Ref, canvas_p: Pos2) -> Option<usize> {
        let layout = self.tb_layouts.get(&tb)?;
        if layout.is_placeholder || layout.text.is_empty() {
            return Some(1);
        }
        let local_p = if layout.aff.is_id() {
            canvas_p
        } else {
            layout.aff.inverse().map_or(canvas_p, |inv| inv.apply(canvas_p))
        };
        let rel = local_p - layout.text_origin;
        let cc = layout.galley.cursor_from_pos(rel);
        let char_idx: usize = cc.index.into();
        let byte_pos = layout
            .text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(layout.text.len());
        Some(byte_pos + 1)
    }

    /// Focuses a `TextBox`, `TextLabel`, or `TextButton` for Edit-mode direct in-place text editing.
    pub fn focus_inline_edit(
        &mut self,
        ctx: &egui::Context,
        doc: &Document,
        r: Ref,
        click_canvas: Option<Pos2>,
        select_all: bool,
    ) {
        let text = text_prop(doc, r, "Text");
        let now_s = ui_time(ctx);
        ctx.memory_mut(|m| {
            if let Some(fid) = m.focused() {
                m.surrender_focus(fid);
            }
        });
        self.focus = Some(r);
        self.tb_script_focus = false;
        self.tb_blink = now_s;
        self.tb_focus_at = now_s;
        self.tb_held_key = None;
        if select_all {
            self.tb_cursor = (text.len() + 1) as i32;
            self.tb_sel = if text.is_empty() { -1 } else { 1 };
            self.tb_selecting = None;
        } else if let Some(p) = click_canvas {
            let pos = self.textbox_pos_from_canvas(r, p).unwrap_or(text.len() + 1);
            self.tb_cursor = pos as i32;
            self.tb_sel = -1;
            self.tb_selecting = ctx.input(|i| i.pointer.primary_down()).then_some(r);
        } else {
            self.tb_cursor = (text.len() + 1) as i32;
            self.tb_sel = -1;
            self.tb_selecting = None;
        }
        let mut sh = super::share();
        sh.focus = Some(r);
        sh.tb_cursor.insert(r, self.tb_cursor);
        sh.tb_sel.insert(r, self.tb_sel);
        drop(sh);
        self.emit_ime_output(ctx, r);
        ctx.request_repaint();
    }

    /// Clears Edit-mode direct in-place text editing focus.
    pub fn blur_inline_edit(&mut self, r: Ref) {
        if self.focus == Some(r) {
            self.focus = None;
            self.tb_cursor = -1;
            self.tb_sel = -1;
            self.tb_selecting = None;
            self.tb_held_key = None;
            self.clear_ime_focus();
        }
        let mut sh = super::share();
        if sh.focus == Some(r) {
            sh.focus = None;
        }
        sh.tb_cursor.remove(&r);
        sh.tb_sel.remove(&r);
    }

    /// Applies mouse click / double-click / drag selection inside an Edit-mode inline-edited element.
    pub fn inline_edit_pointer(
        &mut self,
        ctx: &egui::Context,
        doc: &Document,
        r: Ref,
        canvas_p: Pos2,
        pressed: bool,
        double_clicked: bool,
        dragging: bool,
        shift: bool,
    ) {
        if self.focus != Some(r) {
            return;
        }
        if !ctx.input(|i| i.pointer.primary_down()) {
            self.tb_selecting = None;
        }
        let Some(pos) = self.textbox_pos_from_canvas(r, canvas_p) else {
            return;
        };
        let cur_text = text_prop(doc, r, "Text");
        let mut st = textbox::TextBoxState {
            text: cur_text,
            cursor: self.tb_cursor.max(1),
            selection_start: self.tb_sel,
            focused: true,
            editable: true,
            multi_line: true,
            clear_text_on_focus: false,
        };
        let act = if double_clicked {
            self.tb_selecting = None;
            Some(textbox::EditAction::DoubleClickAt { pos })
        } else if pressed {
            self.tb_selecting = Some(r);
            Some(textbox::EditAction::ClickAt { pos, shift })
        } else if dragging && self.tb_selecting == Some(r) {
            Some(textbox::EditAction::DragTo { pos })
        } else {
            None
        };
        if let Some(act) = act {
            let out = st.apply(act);
            if out.changed_cursor || out.changed_selection {
                self.tb_cursor = st.cursor;
                self.tb_sel = st.selection_start;
                self.tb_blink = ui_time(ctx);
                let mut sh = super::share();
                sh.tb_cursor.insert(r, st.cursor);
                sh.tb_sel.insert(r, st.selection_start);
                ctx.request_repaint();
            }
        }
    }

    /// Processes one frame of keyboard input for Edit-mode direct in-place text editing.
    pub fn inline_edit_keyboard(
        &mut self,
        ctx: &egui::Context,
        doc: &Document,
        r: Ref,
        multi_line: bool,
    ) -> InlineEditResult {
        if self.focus != Some(r) {
            return InlineEditResult::default();
        }
        let now_s = ui_time(ctx);
        let cur_text = text_prop(doc, r, "Text");
        if self.tb_cursor < 1 || (self.tb_cursor - 1) as usize > cur_text.len() {
            self.tb_cursor = (cur_text.len() + 1) as i32;
        }
        if self.tb_sel > (cur_text.len() + 1) as i32 {
            self.tb_sel = (cur_text.len() + 1) as i32;
        }
        let mut state = textbox::TextBoxState {
            text: cur_text,
            cursor: self.tb_cursor,
            selection_start: self.tb_sel,
            focused: true,
            editable: true,
            multi_line,
            clear_text_on_focus: false,
        };

        let raw_events: Vec<egui::Event> = ctx.input(|i| i.raw.events.clone());
        let saw_copy_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Copy));
        let saw_cut_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Cut));
        let saw_paste_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
        let saw_enter_key = raw_events.iter().any(|e| {
            matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, .. })
        });

        let mut finish: Option<bool> = None;
        let key_to_action = |key: egui::Key, mods: egui::Modifiers, repeat: bool, clip: &str| -> Option<textbox::EditAction> {
            let cmd = mods.ctrl || mods.command;
            let word = cmd || (cfg!(target_os = "macos") && mods.alt);
            let shift = mods.shift;
            match key {
                egui::Key::ArrowLeft => Some(textbox::EditAction::Left { shift, word }),
                egui::Key::ArrowRight => Some(textbox::EditAction::Right { shift, word }),
                egui::Key::ArrowUp => Some(textbox::EditAction::Up { shift }),
                egui::Key::ArrowDown => Some(textbox::EditAction::Down { shift }),
                egui::Key::Home => Some(textbox::EditAction::Home { shift }),
                egui::Key::End => Some(textbox::EditAction::End { shift }),
                egui::Key::Backspace => Some(textbox::EditAction::Backspace { word }),
                egui::Key::Delete => Some(textbox::EditAction::Delete { word }),
                egui::Key::Enter => (!repeat || multi_line).then_some(textbox::EditAction::Enter),
                egui::Key::Escape => (!repeat).then_some(textbox::EditAction::Escape),
                egui::Key::A if cmd && !mods.alt => Some(textbox::EditAction::SelectAll),
                egui::Key::C if cmd && !mods.alt && !shift && !saw_copy_ev => Some(textbox::EditAction::Copy),
                egui::Key::X if cmd && !mods.alt && !shift && !saw_cut_ev => Some(textbox::EditAction::Cut),
                egui::Key::V if cmd && !mods.alt && !shift && !saw_paste_ev => {
                    Some(textbox::EditAction::Paste(clip.to_string()))
                }
                _ => None,
            }
        };
        let is_repeatable = |key: egui::Key| {
            matches!(
                key,
                egui::Key::ArrowLeft
                    | egui::Key::ArrowRight
                    | egui::Key::ArrowUp
                    | egui::Key::ArrowDown
                    | egui::Key::Backspace
                    | egui::Key::Delete
            )
        };

        let mut actions: Vec<textbox::EditAction> = Vec::new();
        for e in &raw_events {
            match e {
                egui::Event::Copy => actions.push(textbox::EditAction::Copy),
                egui::Event::Cut => actions.push(textbox::EditAction::Cut),
                egui::Event::Paste(s) => actions.push(textbox::EditAction::Paste(s.clone())),
                egui::Event::Text(t) | egui::Event::Ime(egui::ImeEvent::Commit(t)) => {
                    push_text_or_commit_actions(t.as_str(), multi_line, saw_enter_key, &mut actions);
                }
                egui::Event::Ime(egui::ImeEvent::DeleteSurrounding {
                    before_chars,
                    after_chars,
                }) => {
                    for _ in 0..(*before_chars).min(4096) {
                        actions.push(textbox::EditAction::Backspace { word: false });
                    }
                    for _ in 0..(*after_chars).min(4096) {
                        actions.push(textbox::EditAction::Delete { word: false });
                    }
                }
                egui::Event::Key { key, pressed: true, repeat, modifiers, .. } => {
                    if *key == egui::Key::Enter && multi_line && (modifiers.ctrl || modifiers.command) {
                        finish = Some(true);
                        break;
                    }
                    if *key == egui::Key::Enter && !multi_line && modifiers.shift {
                        actions.push(textbox::EditAction::InsertText("\n".to_string()));
                        continue;
                    }
                    if *repeat {
                        if let Some(held) = self.tb_held_key.as_mut() {
                            held.4 = true;
                        }
                    } else if is_repeatable(*key) {
                        self.tb_held_key = Some((*key, *modifiers, now_s, now_s, false));
                    }
                    if let Some(act) = key_to_action(*key, *modifiers, *repeat, &self.tb_clipboard) {
                        actions.push(act);
                    }
                }
                egui::Event::Key { key, pressed: false, .. } => {
                    if self.tb_held_key.is_some_and(|(hk, ..)| hk == *key) {
                        self.tb_held_key = None;
                    }
                }
                _ => {}
            }
        }

        if finish.is_none() {
            if let Some((hk, hmods, pressed_at, last_rep, saw_os_rep)) = self.tb_held_key {
                if !saw_os_rep && (now_s - pressed_at) >= 0.40 && (now_s - last_rep) >= 0.033 {
                    self.tb_held_key = Some((hk, hmods, pressed_at, now_s, false));
                    if let Some(act) = key_to_action(hk, hmods, true, &self.tb_clipboard) {
                        actions.push(act);
                    }
                }
            }
        }

        let mut text_changed = false;
        for act in actions {
            let out = state.apply(act);
            if let Some(copied) = out.copied {
                self.tb_clipboard = copied.clone();
                ctx.copy_text(copied);
            }
            if let Some(enter) = out.lost_focus {
                finish = Some(enter);
                break;
            }
            if out.changed_text {
                text_changed = true;
            }
            if out.changed_cursor || out.changed_selection || out.changed_text {
                self.tb_cursor = state.cursor;
                self.tb_sel = state.selection_start;
                self.tb_blink = now_s;
                let mut sh = super::share();
                sh.tb_cursor.insert(r, state.cursor);
                sh.tb_sel.insert(r, state.selection_start);
                ctx.request_repaint();
            }
        }

        if finish.is_some() {
            self.clear_ime_focus();
            ctx.request_repaint();
        } else {
            self.emit_ime_output(ctx, r);
        }

        InlineEditResult {
            text: text_changed.then_some(state.text),
            finish,
        }
    }

    /// Screen centre of a drawn GuiObject (the self-test clicks there).
    pub fn screen_center(&self, r: Ref) -> Option<Pos2> {
        let h = self.hits.iter().find(|h| h.r == r)?;
        Some((h.quad.iter().fold(egui::Vec2::ZERO, |a, p| a + p.to_vec2()) / 4.0).to_pos2())
    }

    /// Native Roblox Humanoid overhead nameplates and health bars anchored
    /// above each character Head.
    ///
    /// Returns screen-space overlay `Shape`s drawn over 3D parts/hats (matching
    /// Roblox's built-in Humanoid nameplate layer, never Z-buffer clipped by
    /// hats or accessories) and spliced underneath `ScreenGui`s.
    fn append_humanoid_billboards(
        &mut self,
        ctx: &egui::Context,
        inp: &mut DrawIn<'_>,
        rect: Rect,
        ppp_out: f32,
        view_proj: &glam::Mat4,
    ) -> Vec<Shape> {
        let d = inp.doc;
        let root = d.dom.root_ref();
        let players_svc = d.find_child(root, "Players");
        let local_player = if inp.playing {
            players_svc.and_then(|ps| match d.prop(ps, "LocalPlayer") {
                Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
                _ => None,
            })
        } else {
            None
        };
        let local_char = local_player.and_then(|lp| match d.prop(lp, "Character") {
            Some(Variant::Ref(ch)) if d.exists(ch) => Some(ch),
            _ => None,
        });
        let find_head = |model: Ref| -> Option<Ref> {
            children(d, model).into_iter().find(|&c| {
                d.dom
                    .get_by_ref(c)
                    .is_some_and(|i| i.name == "Head" && doc::is_a(&i.class, "BasePart"))
            })
        };
        let local_head_pos = local_char
            .and_then(find_head)
            .and_then(|h| match d.prop(h, "CFrame") {
                Some(Variant::CFrame(cf)) => Some(Vec3::new(cf.position.x, cf.position.y, cf.position.z)),
                _ => None,
            });
        // Map Character Ref -> (team RGB, Player.DisplayName) for Players.
        let mut char_players: Vec<(Ref, Option<[f32; 3]>, Option<String>)> = Vec::new();
        if let Some(ps) = players_svc {
            for p in children(d, ps) {
                if d.class_of(p).as_deref() != Some("Player") {
                    continue;
                }
                let Some(Variant::Ref(ch)) = d.prop(p, "Character") else { continue };
                if !d.exists(ch) {
                    continue;
                }
                let team_rgb = if boolp(d, p, "Neutral", true) {
                    None
                } else if let Some(Variant::BrickColor(bc)) = d.prop(p, "TeamColor") {
                    let c = bc.to_color3uint8();
                    Some([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0])
                } else {
                    None
                };
                let display_name = match d.prop(p, "DisplayName") {
                    Some(Variant::String(s)) if !s.is_empty() => Some(s.clone()),
                    _ => None,
                };
                char_players.push((ch, team_rgb, display_name));
            }
        }
        let fade_alpha = |dist: f32, max_d: f32| -> f32 {
            if max_d <= 0.0 || !max_d.is_finite() || dist >= max_d {
                0.0
            } else if dist <= 0.9 * max_d {
                1.0
            } else {
                ((max_d - dist) / (0.1 * max_d)).clamp(0.0, 1.0)
            }
        };
        struct Entry {
            cam_dist: f32,
            center: Pos2,
            font_size: f32,
            name: String,
            name_color: [f32; 3],
            name_alpha: f32,
            health_frac: Option<f32>,
            health_alpha: f32,
        }
        let mut entries: Vec<Entry> = Vec::new();
        for &hum in &self.humanoid_roots {
            let Some(hinst) = d.dom.get_by_ref(hum) else { continue };
            let model = hinst.parent();
            if !d.exists(model) || d.class_of(model).as_deref() != Some("Model") {
                continue;
            }
            if local_char == Some(model) {
                continue;
            }
            // DisplayDistanceType: 0 = Viewer, 1 = Subject, 2 = None.
            let ddt = enum_u32(d.prop(hum, "DisplayDistanceType")).unwrap_or(0);
            if ddt == 2 {
                continue;
            }
            let Some(head) = find_head(model) else {
                continue;
            };
            if num(d, head, "Transparency", 0.0) > 0.99 {
                continue;
            }
            let Some(Variant::CFrame(hcf)) = d.prop(head, "CFrame") else { continue };
            let head_h = match d.prop(head, "Size") {
                Some(Variant::Vector3(s)) if s.y.is_finite() && s.y > 0.0 => s.y,
                _ => 1.0,
            };
            let anchor = Vec3::new(hcf.position.x, hcf.position.y + head_h * 0.5 + 1.0, hcf.position.z);
            let cam_dist = (anchor - inp.cam.pos).length();
            let eval_dist = local_head_pos.map_or(cam_dist, |lh| (anchor - lh).length());
            let (name_max, health_max) = if ddt == 1 {
                (
                    num(d, hum, "NameDisplayDistance", 100.0),
                    num(d, hum, "HealthDisplayDistance", 100.0),
                )
            } else {
                (
                    local_player.map_or(100.0, |lp| num(d, lp, "NameDisplayDistance", 100.0)),
                    local_player.map_or(100.0, |lp| num(d, lp, "HealthDisplayDistance", 100.0)),
                )
            };
            if eval_dist >= name_max && eval_dist >= health_max {
                continue;
            }
            let name_alpha = fade_alpha(eval_dist, name_max);
            let health_alpha = fade_alpha(eval_dist, health_max);
            let max_hp = num(d, hum, "MaxHealth", 100.0);
            let hp = match d.prop(hum, "Health").or_else(|| d.prop(hum, "Health_XML")) {
                Some(Variant::Float32(v)) => v,
                Some(Variant::Float64(v)) => v as f32,
                _ => max_hp,
            };
            // HealthDisplayType: 0 = DisplayWhenDamaged, 1 = AlwaysOn, 2 = AlwaysOff.
            let hdt = enum_u32(d.prop(hum, "HealthDisplayType")).unwrap_or(0);
            let show_hp = health_alpha > 0.0
                && max_hp > 0.0
                && (hdt == 1 || (hdt == 0 && hp < max_hp));
            let char_info = char_players.iter().find(|(ch, ..)| *ch == model);
            let name = match d.prop(hum, "InternalDisplayName") {
                Some(Variant::String(s)) if !s.is_empty() => s.clone(),
                _ => match d.prop(hum, "DisplayName") {
                    Some(Variant::String(s)) if !s.is_empty() => s.clone(),
                    _ => char_info
                        .and_then(|(_, _, dn)| dn.clone())
                        .unwrap_or_else(|| d.dom.get_by_ref(model).map(|m| m.name.clone()).unwrap_or_default()),
                },
            };
            let show_name = name_alpha > 0.0 && !name.is_empty();
            if !show_name && !show_hp {
                continue;
            }
            let clip = *view_proj * anchor.extend(1.0);
            if clip.w <= 1e-4 {
                continue;
            }
            let ndc = clip.truncate() / clip.w;
            let center = Pos2::new(
                rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
                rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
            );
            if center.x < rect.min.x - 320.0
                || center.x > rect.max.x + 320.0
                || center.y < rect.min.y - 120.0
                || center.y > rect.max.y + 120.0
            {
                continue;
            }
            let font_size = if cam_dist < 20.0 {
                24.0
            } else if cam_dist < 50.0 {
                18.0
            } else {
                12.0
            };
            let name_color = char_info
                .and_then(|(_, rgb, _)| *rgb)
                .unwrap_or([1.0, 1.0, 1.0]);
            entries.push(Entry {
                cam_dist,
                center,
                font_size,
                name: if show_name { name } else { String::new() },
                name_color,
                name_alpha,
                health_frac: show_hp.then(|| (hp / max_hp).clamp(0.0, 1.0)),
                health_alpha,
            });
        }
        if entries.is_empty() {
            return Vec::new();
        }
        entries.sort_unstable_by(|a, b| b.cam_dist.total_cmp(&a.cam_dist));
        let font_spec = ("SourceSans".to_string(), 700, false);
        let family = self.family(ctx, inp.store, &font_spec);
        let em_per_size = ctx.fonts_mut(|fonts| {
            let h = fonts.row_height(&egui::FontId::new(100.0, family.clone()));
            if h > 1.0 { (100.0 / h).clamp(0.5, 1.2) } else { 0.85 }
        });
        // Pass 1: lay out all nameplate galleys before reading the final font
        // atlas dimensions so an atlas resize during entry N doesn't leave
        // entries 0..N-1 tessellated with stale UVs.
        let mut laid_out: Vec<Vec<Shape>> = Vec::with_capacity(entries.len());
        for e in entries {
            let mut shapes: Vec<Shape> = Vec::new();
            if !e.name.is_empty() {
                let c = e.name_color;
                // Perceptual lightness threshold matching Roblox overhead drop shadow.
                let lum = (0.25 * c[0] + 0.21 * c[1] + 0.0722 * c[2]).max(0.0).cbrt();
                let light_shadow = (lum * 116.0 - 16.0) / 100.0 < 0.52;
                let sh_v = if light_shadow { 0.8901961 } else { 0.19215687 };
                let sh_col = rgba([sh_v, sh_v, sh_v], e.name_alpha * 0.5);
                let fg_col = rgba(c, e.name_alpha);
                let mut job = egui::text::LayoutJob::default();
                let mut fmt = egui::TextFormat::simple(
                    egui::FontId::new((e.font_size * em_per_size).max(1.0), family.clone()),
                    fg_col,
                );
                fmt.line_height = Some(e.font_size);
                job.append(&e.name, 0.0, fmt);
                job.halign = egui::Align::Center;
                job.round_output_to_gui = false;
                let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
                let pos = Pos2::new(e.center.x, e.center.y - 2.0 - e.font_size);
                let mut shadow_ts = egui::epaint::TextShape::new(pos + egui::vec2(1.0, 1.0), galley.clone(), sh_col);
                shadow_ts.override_text_color = Some(sh_col);
                shapes.push(Shape::Text(shadow_ts));
                shapes.push(Shape::Text(egui::epaint::TextShape::new(pos, galley, fg_col)));
            }
            if let Some(frac) = e.health_frac {
                let bar_w = e.font_size * 4.0;
                let x0 = e.center.x - bar_w * 0.5;
                let x1 = x0 + bar_w;
                let y0 = e.center.y + 2.0;
                let y1 = e.center.y + 6.0;
                let bg_col = rgba([0.396, 0.392, 0.392], e.health_alpha * 0.5);
                let border_col = rgba([0.392, 0.392, 0.392], e.health_alpha);
                // Backing and 1px frame.
                shapes.push(Shape::rect_filled(
                    Rect::from_min_max(Pos2::new(x0 - 1.0, y0 - 1.0), Pos2::new(x1 + 1.0, y1 + 1.0)),
                    0.0,
                    bg_col,
                ));
                shapes.push(Shape::rect_stroke(
                    Rect::from_min_max(Pos2::new(x0 - 1.0, y0 - 1.0), Pos2::new(x1 + 1.0, y1 + 1.0)),
                    0.0,
                    egui::Stroke::new(1.0, border_col),
                    egui::StrokeKind::Inside,
                ));
                let hp_rgb = if frac <= 0.1 {
                    [1.0, 0.10980392, 0.0]
                } else if frac >= 0.8 {
                    [0.105882354, 0.9882353, 0.41960785]
                } else if frac < 0.5 {
                    let t = (frac - 0.1) / 0.4;
                    [1.0, 0.10980392 + t * (0.85 - 0.10980392), 0.0]
                } else {
                    let t = (frac - 0.5) / 0.3;
                    [
                        1.0 + t * (0.105882354 - 1.0),
                        0.85 + t * (0.9882353 - 0.85),
                        t * 0.41960785,
                    ]
                };
                if frac > 0.0 {
                    shapes.push(Shape::rect_filled(
                        Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x0 + bar_w * frac, y1)),
                        0.0,
                        rgba(hp_rgb, e.health_alpha),
                    ));
                }
            }
            laid_out.push(shapes);
        }
        // Pass 2: tessellate all laid-out billboards with the final font atlas size.
        let atlas = ctx.fonts(|f| f.font_image_size());
        let mut local_tess = GuiTessellator::new(ppp_out, ctx.pixels_per_point(), atlas);
        let mut overlay_shapes: Vec<Shape> = Vec::new();
        for shapes in laid_out {
            for shape in shapes {
                let mut mesh = Mesh::default();
                local_tess.tessellate_shape(shape, &mut mesh);
                if mesh.is_empty() {
                    continue;
                }
                overlay_shapes.push(Shape::Mesh(mesh.into()));
            }
        }
        overlay_shapes
    }
}

/// Where a SurfaceGui / BillboardGui is drawn, its canvas size and distance.
/// Whether a SurfaceGui canvas (corners top-left, top-right, bottom-left)
/// can colour a pixel of the view: on screen it must overlap the view and
/// hold a pixel centre. Behind the camera in part counts as yes.
fn surface_in_view(view_proj: &glam::Mat4, rect: Rect, ppp: f32, tl: Vec3, tr: Vec3, bl: Vec3) -> bool {
    let mut s = Rect::NOTHING;
    for p in [tl, tr, bl, tr + bl - tl] {
        let c = *view_proj * p.extend(1.0);
        if c.w <= 1e-4 {
            return true;
        }
        let ndc = c.truncate() / c.w;
        s.extend_with(Pos2::new(
            rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
            rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
        ));
    }
    // (+ a pixel for the tessellator's feathering)
    let s = s.expand(1.0 / ppp).intersect(rect);
    s.is_positive() && contains_pixel_center(s.min.x, s.max.x, ppp)
        && contains_pixel_center(s.min.y, s.max.y, ppp)
}

fn contains_pixel_center(lo: f32, hi: f32, ppp: f32) -> bool {
    let lo = lo * ppp - 0.5;
    let hi = hi * ppp - 0.5;
    hi - lo > 1.0 || hi.floor() >= lo.ceil()
}

/// A CoreGui GUI root, in the order Play draws them (`core_plan`): a
/// ScreenGui and, up to `end`, what is found inside it (skipped while it is
/// disabled), or a BillboardGui / SurfaceGui drawn when it is enabled and
/// adorned.
#[derive(Clone, Copy)]
pub(super) enum CoreNode {
    Screen { gui: Ref, end: usize },
    Layered(Ref),
}

/// The CoreGui roots (`core_plan`) as listed for (document, CoreGui), with
/// CoreGui and every ScreenGui, Folder and layered GUI the listing went
/// through: a tree mark on one of those, or one of those classes coming
/// into one of them, makes it `stale` (`sync_roots`), and it was up to date
/// at tree revision `rev`.
pub(super) struct CorePlan {
    key: (u64, Ref),
    nodes: Vec<CoreNode>,
    seen: rustc_hash::FxHashSet<Ref>,
    rev: u64,
    stale: bool,
}

/// Lists the CoreGui roots under `g` (a CoreGui child) in the order the
/// per-frame walk found them: a ScreenGui's BillboardGuis / SurfaceGuis
/// in reverse child order, then its ScreenGuis and Folders in order, and a
/// Folder's children in order. `seen` gets the containers and layered GUIs.
fn core_plan(d: &Document, g: Ref, plan: &mut Vec<CoreNode>, seen: &mut rustc_hash::FxHashSet<Ref>) {
    let Some(class) = d.class_of(g) else { return };
    match class.as_str() {
        "ScreenGui" => {
            seen.insert(g);
            let at = plan.len();
            plan.push(CoreNode::Screen { gui: g, end: 0 });
            // Nested ScreenGuis (e.g. CoreGui.ExperienceChat.bubbleChat)
            // and BillboardGuis / SurfaceGuis inside CoreGui ScreenGuis.
            let sub = children(d, g);
            let mut nested = Vec::new();
            for &c in sub.iter().rev() {
                match d.class_of(c).as_deref() {
                    Some("BillboardGui" | "SurfaceGui") => {
                        seen.insert(c);
                        plan.push(CoreNode::Layered(c));
                    }
                    Some("ScreenGui" | "Folder") => nested.push(c),
                    _ => {}
                }
            }
            for &c in nested.iter().rev() {
                core_plan(d, c, plan, seen);
            }
            let end = plan.len();
            plan[at] = CoreNode::Screen { gui: g, end };
        }
        "BillboardGui" | "SurfaceGui" => {
            seen.insert(g);
            plan.push(CoreNode::Layered(g));
        }
        "Folder" => {
            seen.insert(g);
            for c in children(d, g) {
                core_plan(d, c, plan, seen);
            }
        }
        _ => {}
    }
}

/// A Play ScreenGui's canvas: where it is drawn, its size and its
/// AbsolutePosition. `rect` is the view (a simulated device's safe area),
/// `screen` the whole screen: ScreenInsets None covers it, notch and all
/// (measured, iPhone 14 landscape: (-47, -58) 843x389); DeviceSafeInsets
/// is the view; CoreUISafeInsets the view below the top bar; TopbarSafeInsets
/// the bar's free area (`bar`, GuiService.TopbarInset).
fn screen_root(rect: Rect, screen: Rect, insets: Option<u32>, inset: f32, bar: crate::ltypes::LRect) -> (Target, [f32; 2], [f32; 2]) {
    if insets == Some(3) {
        return (
            Target::Screen(rect.min + egui::vec2(bar.min.x, bar.min.y)),
            (bar.max - bar.min).to_array(),
            [bar.min.x, bar.min.y - mech::GUI_TOP_INSET],
        );
    }
    if insets == Some(0) && inset == 0.0 {
        return (
            Target::Screen(screen.min),
            [screen.width(), screen.height()],
            [screen.min.x - rect.min.x, screen.min.y - rect.min.y - mech::GUI_TOP_INSET],
        );
    }
    (
        Target::Screen(Pos2::new(rect.left(), rect.top() + inset)),
        [rect.width(), rect.height() - inset],
        [0.0, inset - mech::GUI_TOP_INSET],
    )
}

fn place_3d(
    d: &Document,
    cam: &Camera,
    view_proj: &glam::Mat4,
    rect: Rect,
    g: Ref,
    model_centers: &mut HashMap<Ref, Option<Vec3>>,
) -> Option<(Target, [f32; 2], f32)> {
    let class = d.class_of(g)?;
    let adornee = match d.prop(g, "Adornee") {
        Some(Variant::Ref(a)) if d.exists(a) => Some(a),
        _ => None,
    };
    let host = adornee.unwrap_or(d.dom.get_by_ref(g)?.parent());
    let host_class = d.class_of(host)?;
    if class == "SurfaceGui" {
        if !doc::is_a(&host_class, "BasePart") {
            return None;
        }
        let spec = SurfaceSpec::read(d, g)?;
        return spec.place(d, cam);
    }
    // BillboardGui: over a part, attachment or model.
    let part_position = |r| match d.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Some(Vec3::new(cf.position.x, cf.position.y, cf.position.z)),
        _ => None,
    };
    let base = if doc::is_a(&host_class, "BasePart") {
        part_position(host)?
    } else if doc::is_a(&host_class, "Attachment") {
        rustudio_core::attachment::world(d, host, true)?.pos
    } else if doc::is_a(&host_class, "Model") {
        (*model_centers.entry(host).or_insert_with(|| {
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = Vec3::splat(f32::NEG_INFINITY);
            for inst in d.dom.descendants_of(host) {
                if !doc::is_a(&inst.class, "BasePart") {
                    continue;
                }
                if let Some(Variant::CFrame(cf)) = d.prop(inst.referent(), "CFrame") {
                    let xf = Xform::from_cframe(&cf);
                    let h = vec3_of(d.prop(inst.referent(), "Size")).unwrap_or(Vec3::ONE) * 0.5;
                    let ext = Vec3::new(
                        xf.rot.x_axis.x.abs() * h.x + xf.rot.y_axis.x.abs() * h.y + xf.rot.z_axis.x.abs() * h.z,
                        xf.rot.x_axis.y.abs() * h.x + xf.rot.y_axis.y.abs() * h.y + xf.rot.z_axis.y.abs() * h.z,
                        xf.rot.x_axis.z.abs() * h.x + xf.rot.y_axis.z.abs() * h.y + xf.rot.z_axis.z.abs() * h.z,
                    );
                    lo = lo.min(xf.pos - ext);
                    hi = hi.max(xf.pos + ext);
                }
            }
            (lo.is_finite() && hi.is_finite()).then(|| (lo + hi) * 0.5)
        }))?
    } else {
        return None;
    };
    let world_off = vec3_of(d.prop(g, "StudsOffsetWorldSpace")).unwrap_or(Vec3::ZERO);
    let cam_off = vec3_of(d.prop(g, "StudsOffset")).unwrap_or(Vec3::ZERO);
    let ext_cam = vec3_of(d.prop(g, "ExtentsOffset")).unwrap_or(Vec3::ZERO);
    let ext_world = vec3_of(d.prop(g, "ExtentsOffsetWorldSpace")).unwrap_or(Vec3::ZERO);
    let extents_off = if ext_cam != Vec3::ZERO || ext_world != Vec3::ZERO {
        let obb_half_along = |rot: Mat3, h: Vec3, axis: Vec3| -> f32 {
            rot.x_axis.dot(axis).abs() * h.x
                + rot.y_axis.dot(axis).abs() * h.y
                + rot.z_axis.dot(axis).abs() * h.z
        };
        let (half_world, half_cam) = if doc::is_a(&host_class, "BasePart") {
            let sz = vec3_of(d.prop(host, "Size")).unwrap_or(Vec3::new(2.0, 1.0, 2.0));
            let rot = match d.prop(host, "CFrame") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).rot,
                _ => Mat3::IDENTITY,
            };
            let h = sz * 0.5;
            let hw = Vec3::new(
                rot.x_axis.x.abs() * h.x + rot.y_axis.x.abs() * h.y + rot.z_axis.x.abs() * h.z,
                rot.x_axis.y.abs() * h.x + rot.y_axis.y.abs() * h.y + rot.z_axis.y.abs() * h.z,
                rot.x_axis.z.abs() * h.x + rot.y_axis.z.abs() * h.y + rot.z_axis.z.abs() * h.z,
            );
            let hc = Vec3::new(
                obb_half_along(rot, h, cam.right()),
                obb_half_along(rot, h, cam.up()),
                obb_half_along(rot, h, -cam.forward()),
            );
            (hw, hc)
        } else if doc::is_a(&host_class, "Model") {
            let mut w_lo = Vec3::splat(f32::INFINITY);
            let mut w_hi = Vec3::splat(f32::NEG_INFINITY);
            let mut c_lo = Vec3::splat(f32::INFINITY);
            let mut c_hi = Vec3::splat(f32::NEG_INFINITY);
            let cr = cam.right();
            let cu = cam.up();
            let cb = -cam.forward();
            for inst in d.dom.descendants_of(host) {
                if !doc::is_a(&inst.class, "BasePart") {
                    continue;
                }
                if let Some(Variant::CFrame(cf)) = d.prop(inst.referent(), "CFrame") {
                    let xf = Xform::from_cframe(&cf);
                    let h = vec3_of(d.prop(inst.referent(), "Size")).unwrap_or(Vec3::ONE) * 0.5;
                    let w_ext = Vec3::new(
                        xf.rot.x_axis.x.abs() * h.x + xf.rot.y_axis.x.abs() * h.y + xf.rot.z_axis.x.abs() * h.z,
                        xf.rot.x_axis.y.abs() * h.x + xf.rot.y_axis.y.abs() * h.y + xf.rot.z_axis.y.abs() * h.z,
                        xf.rot.x_axis.z.abs() * h.x + xf.rot.y_axis.z.abs() * h.y + xf.rot.z_axis.z.abs() * h.z,
                    );
                    w_lo = w_lo.min(xf.pos - w_ext);
                    w_hi = w_hi.max(xf.pos + w_ext);
                    let rel = xf.pos - base;
                    let c_pos = Vec3::new(rel.dot(cr), rel.dot(cu), rel.dot(cb));
                    let c_ext = Vec3::new(
                        obb_half_along(xf.rot, h, cr),
                        obb_half_along(xf.rot, h, cu),
                        obb_half_along(xf.rot, h, cb),
                    );
                    c_lo = c_lo.min(c_pos - c_ext);
                    c_hi = c_hi.max(c_pos + c_ext);
                }
            }
            let hw = if w_lo.is_finite() && w_hi.is_finite() { (w_hi - w_lo) * 0.5 } else { Vec3::ZERO };
            let hc = if c_lo.is_finite() && c_hi.is_finite() { (c_hi - c_lo) * 0.5 } else { Vec3::ZERO };
            (hw, hc)
        } else {
            (Vec3::ZERO, Vec3::ZERO)
        };
        ext_world * half_world
            + cam.right() * (ext_cam.x * half_cam.x)
            + cam.up() * (ext_cam.y * half_cam.y)
            - cam.forward() * (ext_cam.z * half_cam.z)
    } else {
        Vec3::ZERO
    };
    let p = base + world_off + extents_off + cam.right() * cam_off.x + cam.up() * cam_off.y
        - cam.forward() * cam_off.z;
    let dist = (p - cam.pos).length();
    let depth = (p - cam.pos).dot(cam.forward());
    let max = num(d, g, "MaxDistance", 0.0);
    if max > 0.0 && max.is_finite() && depth > max {
        return None;
    }
    let clip = *view_proj * p.extend(1.0);
    if clip.w <= 1e-4 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let c = Pos2::new(
        rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
        rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
    );
    let s = udim2(d, g, "Size");
    // Size: scale in studs, offset in pixels.
    // (by view-space depth, not distance: Studio's 230 px at 10 studs
    // off-axis is depth's 229.76, distance's would be 229.46)
    let mut eff_depth = depth.max(0.01);
    let d_lo = num(d, g, "DistanceLowerLimit", 0.0);
    let d_hi = num(d, g, "DistanceUpperLimit", -1.0);
    let d_step = num(d, g, "DistanceStep", 0.0);
    if d_lo > 0.0 {
        eff_depth = eff_depth.max(d_lo);
    }
    if d_hi >= 0.0 && d_hi >= d_lo {
        eff_depth = eff_depth.min(d_hi.max(0.01));
    }
    if d_step > 0.0 {
        eff_depth = ((eff_depth / d_step).floor() * d_step).max(d_lo.max(0.01));
    }
    let px_per_stud =
        rect.height() / (2.0 * eff_depth * (cam.fov_deg.to_radians() * 0.5).tan());
    // Whole pixels, rounded, as Studio's AbsoluteSize (Studio 2026-11-16, a
    // 4 x 0.75-stud tag: 80x15 at 30 studs, 7.5 → 8, 2.25 → 2, 0.9 → 1;
    // descendants lay out in the rounded box, and sub-pixel motion changes
    // nothing — the test place's 200 NPC name tags re-walked every frame on
    // ~1e-6 stud jitter).
    let canvas = [(s[0] * px_per_stud + s[1]).round(), (s[2] * px_per_stud + s[3]).round()];
    if canvas[0] <= 0.0 || canvas[1] <= 0.0 || canvas[0] > 8192.0 || canvas[1] > 8192.0 {
        return None;
    }
    // SizeOffset shifts the billboard center in fractions of its rendered size
    // (+X right, +Y up in Roblox's screen-space offset convention).
    let size_off = vec2(d, g, "SizeOffset", [0.0, 0.0]);
    let c = Pos2::new(c.x + size_off[0] * canvas[0], c.y - size_off[1] * canvas[1]);
    Some((Target::Billboard(c, p), canvas, dist))
}

/// A world GUI's LightInfluence (0..1, default 0.0)
/// and Brightness (≥ 0, default 1.0).
fn light_props(d: &Document, g: Ref) -> [f32; 2] {
    [num(d, g, "LightInfluence", 0.0).clamp(0.0, 1.0), num(d, g, "Brightness", 1.0).max(0.0)]
}

/// Shortest Euclidean distance from `point` to the rectangular SurfaceGui face
/// defined by its `(tl, tr, bl)` corners.
fn distance_from_surface_face(tl: Vec3, tr: Vec3, bl: Vec3, point: Vec3) -> f32 {
    let u_vec = tr - tl;
    let v_vec = bl - tl;
    let u_len2 = u_vec.length_squared().max(1e-8);
    let v_len2 = v_vec.length_squared().max(1e-8);
    let rel = point - tl;
    let u = (rel.dot(u_vec) / u_len2).clamp(0.0, 1.0);
    let v = (rel.dot(v_vec) / v_len2).clamp(0.0, 1.0);
    let closest = tl + u_vec * u + v_vec * v;
    (point - closest).length()
}

/// What a SurfaceGui's placement reads from itself and which part it is on
/// (`place_3d`). Kept from frame to frame (Gui::surface_specs, dropped by
/// the journal): a game's ~970 world SurfaceGuis read ~15 properties each a
/// frame for this. The part's CFrame and Size are read each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SurfaceSpec {
    enabled: bool,
    host: Ref,
    /// The Adornee as set, and whether it existed (else the parent hosts).
    adornee: Option<(Ref, bool)>,
    face: u32,
    max_distance: f32,
    /// SizingMode PixelsPerStud: the PixelsPerStud; FixedSize: None.
    pixels_per_stud: Option<f32>,
    canvas_size: [f32; 2],
    /// Horizontal curvature in degrees when `Shape == CurvedHorizontally (1)`, else `0.0`.
    curvature_deg: f32,
    on_top: bool,
    light_props: [f32; 2],
    z_offset: i64,
}

impl SurfaceSpec {
    /// None: not a SurfaceGui on a part (it draws nowhere).
    fn read(d: &Document, g: Ref) -> Option<SurfaceSpec> {
        if d.class_of(g)? != "SurfaceGui" {
            return None;
        }
        let adornee = match d.prop(g, "Adornee") {
            Some(Variant::Ref(a)) if !a.is_none() => Some((a, d.exists(a))),
            _ => None,
        };
        let host = match adornee {
            Some((a, true)) => a,
            _ => d.dom.get_by_ref(g)?.parent(),
        };
        if !doc::is_a(&d.class_of(host)?, "BasePart") {
            return None;
        }
        let on_top = boolp(d, g, "AlwaysOnTop", false);
        let curvature_deg = if enum_u32(d.prop(g, "Shape")).unwrap_or(0) == 1 {
            num(d, g, "HorizontalCurvature", 0.0).clamp(-360.0, 360.0)
        } else {
            0.0
        };
        Some(SurfaceSpec {
            enabled: boolp(d, g, "Enabled", true),
            host,
            adornee,
            face: enum_u32(d.prop(g, "Face")).unwrap_or(5),
            max_distance: num(d, g, "MaxDistance", 0.0),
            pixels_per_stud: (enum_u32(d.prop(g, "SizingMode")).unwrap_or(0) == 1)
                .then(|| num(d, g, "PixelsPerStud", 50.0)),
            canvas_size: vec2(d, g, "CanvasSize", [800.0, 600.0]),
            curvature_deg,
            on_top,
            light_props: if on_top { [0.0, 1.0] } else { light_props(d, g) },
            z_offset: num(d, g, "ZOffset", 0.0) as i64,
        })
    }

    /// Still what `read` would give: the journal drops it on any write to
    /// the GUI or a reparent; an Adornee appearing or going is checked here.
    fn current(&self, d: &Document) -> bool {
        self.adornee.is_none_or(|(a, existed)| d.exists(a) == existed) && d.exists(self.host)
    }

    /// Where it is drawn this frame: its canvas corners on the part's face,
    /// canvas size and distance; None when the face looks away or it is
    /// beyond MaxDistance.
    fn place(&self, d: &Document, cam: &Camera) -> Option<(Target, [f32; 2], f32)> {
        let host = self.host;
        let xf = xform_of(d, host)?;
        let h = vec3_of(d.prop(host, "Size")).unwrap_or(Vec3::ONE) * 0.5;
        let (n, right, up) = surface_face_axes(self.face);
        let (wr, hu) = ((right * h).length(), (up * h).length());
        let centre = n * (n * h).length() + n * mech::GUI_SURFACE_LIFT;
        let mid = xf.apply(centre);
        let tl = xf.apply(centre - right * wr + up * hu);
        let tr = xf.apply(centre + right * wr + up * hu);
        let bl = xf.apply(centre - right * wr - up * hu);
        // Only seen from in front of the face (curved surfaces may wrap past the flat plane).
        if self.curvature_deg.abs() <= 0.1 && (xf.rot * n).dot(cam.pos - mid) <= 0.0 {
            return None;
        }
        let max = self.max_distance;
        let dist = (mid - cam.pos).length();
        if max > 0.0 && distance_from_surface_face(tl, tr, bl, cam.pos) > max {
            return None;
        }
        // SizingMode: FixedSize 0 (CanvasSize), PixelsPerStud 1.
        let canvas = match self.pixels_per_stud {
            Some(pps) => [wr * 2.0 * pps, hu * 2.0 * pps],
            None => self.canvas_size,
        };
        Some((Target::Surface { tl, tr, bl, curvature_deg: self.curvature_deg }, canvas, dist))
    }

    /// `place`, from `geo` while the host part's CFrame and Size are the
    /// same bit for bit as when it was worked out (only the camera tests
    /// run again; the same arithmetic, so the same result).
    fn place_kept(&self, d: &Document, cam: &Camera, geo: &mut Option<SurfaceGeo>) -> Option<(Target, [f32; 2], f32)> {
        thread_local! {
            static KEYS: (rbx_dom_weak::Ustr, rbx_dom_weak::Ustr) =
                (rbx_dom_weak::ustr("CFrame"), rbx_dom_weak::ustr("Size"));
        }
        let (kc, ks) = KEYS.with(|k| *k);
        let inst = d.dom.get_by_ref(self.host)?;
        let (Some(Variant::CFrame(cf)), Some(Variant::Vector3(size))) = (inst.properties.get(&kc), inst.properties.get(&ks)) else {
            *geo = None;
            return self.place(d, cam);
        };
        let o = &cf.orientation;
        let key = SurfaceGeoKey {
            cframe: [
                cf.position.x, cf.position.y, cf.position.z,
                o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z,
            ].map(f32::to_bits),
            size: [size.x, size.y, size.z].map(f32::to_bits),
            spec: *self,
        };
        if geo.as_ref().is_none_or(|g| g.key != key) {
            *geo = SurfaceGeo::new(self, d, key);
        }
        let g = geo.as_ref()?;
        // Only seen from in front of the face (curved surfaces may wrap past the flat plane).
        if self.curvature_deg.abs() <= 0.1 && g.facing.dot(cam.pos - g.mid) <= 0.0 {
            return None;
        }
        let max = self.max_distance;
        let dist = (g.mid - cam.pos).length();
        if max > 0.0 && distance_from_surface_face(g.tl, g.tr, g.bl, cam.pos) > max {
            return None;
        }
        Some((
            Target::Surface { tl: g.tl, tr: g.tr, bl: g.bl, curvature_deg: self.curvature_deg },
            g.canvas,
            dist,
        ))
    }
}

/// A world root's place in the frame's world GUI triangles (`Gui::draw`).
enum WorldPart {
    Batches(Vec<rustudio_render::world_gui::GuiBatch>),
    Job(usize),
}

/// A world SurfaceGui's kept canvas triangles to draw this frame.
struct SurfaceJob {
    root: Ref,
    tl: Vec3,
    tr: Vec3,
    bl: Vec3,
    canvas: [f32; 2],
    light_look: [f32; 2],
    items: Vec<(Rect, Arc<Mesh>)>,
}

/// What placing a world SurfaceGui reads from the frame (the same
/// arithmetic `Gui::draw`'s closures use for every other root).
struct SurfaceView {
    view_proj: glam::Mat4,
    view_proj_rz: glam::Mat4,
    cam_pos: Vec3,
    rect: Rect,
    ppp: f32,
}

impl SurfaceView {
    /// A canvas point's world point.
    fn point(&self, j: &SurfaceJob, p: Pos2) -> Vec3 {
        let (u, v) = (p.x / j.canvas[0].max(1.0), p.y / j.canvas[1].max(1.0));
        j.tl + (j.tr - j.tl) * u + (j.bl - j.tl) * v
    }

    /// A world point's screen position and clip-space w.
    fn project_w(&self, world: Vec3) -> Option<(Pos2, f32)> {
        let rect = self.rect;
        let clip = self.view_proj * world.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some((
            Pos2::new(
                rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
                rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
            ),
            clip.w,
        ))
    }

    /// Whether canvas bounds `b` can colour a pixel of the view (unknown,
    /// behind the camera, counts as yes).
    fn on_screen(&self, j: &SurfaceJob, b: Rect) -> bool {
        let mut s = Rect::NOTHING;
        for p in [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()] {
            match self.project_w(self.point(j, p)) {
                Some((q, _)) => s.extend_with(q),
                None => return true,
            }
        }
        let s = s.intersect(self.rect);
        s.is_positive() && contains_pixel_center(s.min.x, s.max.x, self.ppp)
            && contains_pixel_center(s.min.y, s.max.y, self.ppp)
    }

    /// Where the job's canvas is this frame (`SurfacePlace`): canvas (x, y)
    /// to reverse-Z clip space and to its world point less the camera's,
    /// `point` and the view's matrix folded into one affine map.
    fn place(&self, j: &SurfaceJob) -> rustudio_render::world_gui::SurfacePlace {
        let ux = (j.tr - j.tl) / j.canvas[0].max(1.0);
        let vy = (j.bl - j.tl) / j.canvas[1].max(1.0);
        let m = self.view_proj_rz;
        rustudio_render::world_gui::SurfacePlace {
            clip: [(m * ux.extend(0.0)).to_array(), (m * vy.extend(0.0)).to_array(), (m * j.tl.extend(1.0)).to_array()],
            rel: [
                ux.extend(j.light_look[0]).to_array(),
                vy.extend(j.light_look[1]).to_array(),
                (j.tl - self.cam_pos).extend(0.0).to_array(),
            ],
        }
    }

    /// One SurfaceGui's kept meshes that can colour a pixel of the view, in
    /// order, for the GPU to place (`world_gui::SurfaceRun`); their
    /// triangles.
    fn push(&self, j: &SurfaceJob, out: &mut Vec<rustudio_render::world_gui::GuiBatch>) -> u64 {
        let place = self.place(j);
        let mut tris = 0;
        for (bounds, mesh) in &j.items {
            if mesh.indices.is_empty() || !self.on_screen(j, *bounds) {
                continue;
            }
            tris += mesh.indices.len() as u64 / 3;
            rustudio_render::world_gui::push_surface(out, j.root, place, mesh.clone());
        }
        tris
    }
}

/// A drawn root's own properties the draw reads (gui.rs `root_props`).
#[derive(Clone, Copy)]
pub(crate) struct RootProps {
    global_z: bool,
    screen_gui: bool,
    clips: bool,
    clip_safe: bool,
    fullscreen_ext: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct SurfaceGeoKey {
    cframe: [u32; 12],
    size: [u32; 3],
    spec: SurfaceSpec,
}

/// What `SurfaceSpec::place` works out from the part alone (gui.rs
/// `surface_geo`): the face's outward normal and middle, the canvas
/// corners and size.
#[derive(Clone, Copy)]
pub(crate) struct SurfaceGeo {
    key: SurfaceGeoKey,
    facing: Vec3,
    mid: Vec3,
    tl: Vec3,
    tr: Vec3,
    bl: Vec3,
    canvas: [f32; 2],
}

impl SurfaceGeo {
    /// `SurfaceSpec::place`'s camera-free part, line for line.
    fn new(spec: &SurfaceSpec, d: &Document, key: SurfaceGeoKey) -> Option<SurfaceGeo> {
        let host = spec.host;
        let xf = xform_of(d, host)?;
        let h = vec3_of(d.prop(host, "Size")).unwrap_or(Vec3::ONE) * 0.5;
        let (n, right, up) = surface_face_axes(spec.face);
        let (wr, hu) = ((right * h).length(), (up * h).length());
        let centre = n * (n * h).length() + n * mech::GUI_SURFACE_LIFT;
        let mid = xf.apply(centre);
        let canvas = match spec.pixels_per_stud {
            Some(pps) => [wr * 2.0 * pps, hu * 2.0 * pps],
            None => spec.canvas_size,
        };
        Some(SurfaceGeo {
            key,
            facing: xf.rot * n,
            mid,
            tl: xf.apply(centre - right * wr + up * hu),
            tr: xf.apply(centre + right * wr + up * hu),
            bl: xf.apply(centre - right * wr - up * hu),
            canvas,
        })
    }
}

/// A SurfaceGui's face (Enum.NormalId: Right 0, Top 1, Back 2, Left 3,
/// Bottom 4, Front 5) in the part's own axes: (outward normal, canvas
/// right, canvas up) [verified: matches Roblox]. Top and Bottom both run
/// the canvas's right along −Z, with its top toward −X on Top and +X on
/// Bottom.
pub(crate) fn surface_face_axes(face: u32) -> (Vec3, Vec3, Vec3) {
    match face {
        0 => (Vec3::X, -Vec3::Z, Vec3::Y),
        1 => (Vec3::Y, -Vec3::Z, -Vec3::X),
        2 => (Vec3::Z, Vec3::X, Vec3::Y),
        3 => (-Vec3::X, Vec3::Z, Vec3::Y),
        4 => (-Vec3::Y, -Vec3::Z, Vec3::X),
        _ => (-Vec3::Z, -Vec3::X, Vec3::Y),
    }
}

/// The Scale of a UIScale directly under a LayerCollector (1 without one).
fn root_ui_scale(d: &Document, g: Ref) -> f32 {
    child_of_class(d, g, "UIScale").map_or(1.0, |s| num(d, s, "Scale", 1.0))
}


#[cfg(test)]
mod surface_spec_tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::{ustr, InstanceBuilder};

    #[test]
    fn surface_specs_follow_the_journal_and_place_like_before() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.insert(root, InstanceBuilder::new("Workspace"));
        let at = |x: f32| CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity());
        let part = d.insert(ws, InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(4.0, 2.0, 1.0))
            .with_property("CFrame", at(0.0)));
        let other = d.insert(ws, InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(8.0, 2.0, 1.0))
            .with_property("CFrame", at(20.0)));
        let sg = d.insert(part, InstanceBuilder::new("SurfaceGui"));
        let mut gui = Gui::default();
        gui.sync_roots(&mut d);
        assert!(gui.world_roots.contains(&sg));
        let mut cam = Camera::default();
        // In front of the Front face (−Z).
        cam.pos = Vec3::new(0.0, 0.0, -10.0);
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        let Some((Target::Surface { tl, tr, bl, .. }, canvas, dist)) = spec.place(&d, &cam) else { panic!() };
        assert_eq!(canvas, [800.0, 600.0]);
        assert!((dist - (10.0 - 0.5 - mech::GUI_SURFACE_LIFT)).abs() < 1e-4);
        assert!((tl - Vec3::new(2.0, 1.0, -0.5 - mech::GUI_SURFACE_LIFT)).length() < 1e-4, "{tl}");
        assert!((tr - Vec3::new(-2.0, 1.0, -0.5 - mech::GUI_SURFACE_LIFT)).length() < 1e-4, "{tr}");
        assert!((bl - Vec3::new(2.0, -1.0, -0.5 - mech::GUI_SURFACE_LIFT)).length() < 1e-4, "{bl}");
        // From behind the face it is not drawn.
        cam.pos = Vec3::new(0.0, 0.0, 10.0);
        assert!(spec.place(&d, &cam).is_none());
        cam.pos = Vec3::new(0.0, 0.0, -10.0);

        // A property write drops it; so does moving it to another part.
        gui.surface_specs.insert(sg, spec);
        d.set_prop_live(sg, ustr("PixelsPerStud"), Variant::Float32(10.0));
        gui.sync_roots(&mut d);
        assert!(!gui.surface_specs.contains_key(&sg));
        gui.surface_specs.insert(sg, spec);
        // The part's own CFrame and Size are read each frame.
        d.set_prop_live(part, ustr("CFrame"), Variant::CFrame(at(1.0)));
        gui.sync_roots(&mut d);
        assert_eq!(gui.surface_specs.get(&sg), Some(&spec));
        let moved = spec.place(&d, &cam).unwrap();
        assert!(matches!(moved.0, Target::Surface { tl, .. } if (tl.x - 3.0).abs() < 1e-4));
        // `place_kept` gives `place`'s result bit for bit, its kept corners
        // following the part's CFrame and Size.
        let bits = |p: Option<(Target, [f32; 2], f32)>| p.map(|(t, c, dist)| {
            let Target::Surface { tl, tr, bl, .. } = t else { panic!() };
            ([tl, tr, bl].map(|v| v.to_array().map(f32::to_bits)), c.map(f32::to_bits), dist.to_bits())
        });
        let mut geo = None;
        let turned = Xform { pos: Vec3::new(1.5, -2.25, 0.3), rot: Mat3::from_euler(glam::EulerRot::XYZ, 0.3, -1.1, 0.7) }.to_cframe();
        for (cf, size, eye) in [
            (at(1.0), Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.0, 0.0, -10.0)),
            (at(1.0), Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.3, 1.7, -7.1)),
            (at(1.0), Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.0, 0.0, 10.0)),
            (turned, Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.3, 1.7, -7.1)),
            (turned, Vector3::new(3.0, 5.5, 0.2), Vec3::new(-6.0, 2.0, -3.0)),
            (turned, Vector3::new(3.0, 5.5, 0.2), Vec3::new(6.0, -2.0, 3.0)),
        ] {
            d.set_prop_live(part, ustr("CFrame"), Variant::CFrame(cf));
            d.set_prop_live(part, ustr("Size"), Variant::Vector3(size));
            cam.pos = eye;
            assert_eq!(bits(spec.place_kept(&d, &cam, &mut geo)), bits(spec.place(&d, &cam)), "{eye}");
        }
        cam.pos = Vec3::new(0.0, 0.0, -10.0);
        d.set_prop_live(part, ustr("CFrame"), Variant::CFrame(at(1.0)));
        d.set_prop_live(part, ustr("Size"), Variant::Vector3(Vector3::new(4.0, 2.0, 1.0)));
        d.reparent(&[sg], other);
        gui.sync_roots(&mut d);
        assert!(!gui.surface_specs.contains_key(&sg));
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        assert_eq!(spec.host, other);
        // An Adornee that goes away hands the GUI back to its parent.
        gui.surface_specs.insert(sg, spec);
        d.set_prop_live(sg, ustr("Adornee"), Variant::Ref(part));
        gui.sync_roots(&mut d);
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        assert_eq!(spec.host, part);
        assert!(spec.current(&d));
        d.dom.destroy(part);
        assert!(!spec.current(&d));
        assert_eq!(SurfaceSpec::read(&d, sg).map(|s| s.host), Some(other));
    }

    /// Top and Bottom canvases lie as Roblox puts
    /// them: right along −Z on both, the canvas's top toward −X on Top and
    /// +X on Bottom; the sides keep their upright canvases.
    #[test]
    fn top_and_bottom_canvases_turn_like_studio() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.insert(root, InstanceBuilder::new("Workspace"));
        let part = d.insert(ws, InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(4.0, 2.0, 6.0))
            .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())));
        let l = mech::GUI_SURFACE_LIFT;
        let mut corners = |face: u32, eye: Vec3| {
            let sg = d.insert(part, InstanceBuilder::new("SurfaceGui")
                .with_property("Face", rbx_dom_weak::types::Enum::from_u32(face)));
            let spec = SurfaceSpec::read(&d, sg).unwrap();
            let mut cam = Camera::default();
            cam.pos = eye;
            let Some((Target::Surface { tl, tr, bl, .. }, _, _)) = spec.place(&d, &cam) else { panic!("face {face}") };
            [tl, tr, bl]
        };
        let near = |a: [Vec3; 3], b: [Vec3; 3]| a.iter().zip(b).all(|(a, b)| (*a - b).length() < 1e-4);
        let top = corners(1, Vec3::new(0.0, 10.0, 0.0));
        assert!(near(top, [Vec3::new(-2.0, 1.0 + l, 3.0), Vec3::new(-2.0, 1.0 + l, -3.0), Vec3::new(2.0, 1.0 + l, 3.0)]), "{top:?}");
        let bottom = corners(4, Vec3::new(0.0, -10.0, 0.0));
        assert!(near(bottom, [Vec3::new(2.0, -1.0 - l, 3.0), Vec3::new(2.0, -1.0 - l, -3.0), Vec3::new(-2.0, -1.0 - l, 3.0)]), "{bottom:?}");
        let right = corners(0, Vec3::new(10.0, 0.0, 0.0));
        assert!(near(right, [Vec3::new(2.0 + l, 1.0, 3.0), Vec3::new(2.0 + l, 1.0, -3.0), Vec3::new(2.0 + l, -1.0, 3.0)]), "{right:?}");
        let back = corners(2, Vec3::new(0.0, 0.0, 10.0));
        assert!(near(back, [Vec3::new(-2.0, 1.0, 3.0 + l), Vec3::new(2.0, 1.0, 3.0 + l), Vec3::new(-2.0, -1.0, 3.0 + l)]), "{back:?}");
    }

    /// SurfaceGui defaults (LightInfluence = 0, Brightness = 1),
    /// AlwaysOnTop forcing sqrt(LightInfluence) = 0, and GPU normal
    /// reconstruction cross(normalize(bl - tl), normalize(tr - tl)) == xf.rot * n
    /// across every Enum.NormalId face.
    #[test]
    fn surface_light_props_and_gpu_normal_match_studio() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.insert(root, InstanceBuilder::new("Workspace"));
        let rot = glam::Mat3::from_rotation_y(2.7) * glam::Mat3::from_rotation_x(0.4);
        let cf = CFrame::new(
            Vector3::new(1.0, 2.0, -3.0),
            Matrix3::new(
                Vector3::new(rot.x_axis.x, rot.y_axis.x, rot.z_axis.x),
                Vector3::new(rot.x_axis.y, rot.y_axis.y, rot.z_axis.y),
                Vector3::new(rot.x_axis.z, rot.y_axis.z, rot.z_axis.z),
            ),
        );
        let part = d.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(3.0, 2.0, 0.001))
                .with_property("CFrame", cf),
        );
        let sg_default = d.insert(part, InstanceBuilder::new("SurfaceGui"));
        let spec_default = SurfaceSpec::read(&d, sg_default).unwrap();
        assert_eq!(spec_default.light_props, [0.0, 1.0]);

        let sg_top = d.insert(
            part,
            InstanceBuilder::new("SurfaceGui")
                .with_property("AlwaysOnTop", true)
                .with_property("LightInfluence", 1.0_f32)
                .with_property("Brightness", 3.0_f32),
        );
        let spec_top = SurfaceSpec::read(&d, sg_top).unwrap();
        assert_eq!(spec_top.light_props, [0.0, 1.0]);

        for face in 0u32..6 {
            let (local_n, _, _) = surface_face_axes(face);
            let world_n = (rot * local_n).normalize();
            let sg = d.insert(
                part,
                InstanceBuilder::new("SurfaceGui")
                    .with_property("Face", rbx_dom_weak::types::Enum::from_u32(face)),
            );
            let spec = SurfaceSpec::read(&d, sg).unwrap();
            let mut cam = Camera::default();
            cam.pos = Vec3::new(1.0, 2.0, -3.0) + world_n * 10.0;
            let Some((Target::Surface { tl, tr, bl, .. }, _, _)) = spec.place(&d, &cam) else {
                panic!("face {face} not visible");
            };
            let u_dir = (tr - tl).normalize();
            let v_dir = (bl - tl).normalize();
            let gpu_n = v_dir.cross(u_dir).normalize();
            assert!(
                (gpu_n - world_n).length() < 1e-3,
                "face {face}: gpu normal {gpu_n:?} != expected {world_n:?}"
            );
        }
    }
}

#[cfg(test)]
mod surface_job_tests {
    use super::*;

    fn view_at(pos: Vec3) -> (Camera, SurfaceView) {
        let mut cam = Camera::default();
        cam.pos = pos;
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(1280.0, 720.0));
        let view = SurfaceView {
            view_proj: cam.view_proj(rect),
            view_proj_rz: cam.view_proj_reverse_z(rect),
            cam_pos: cam.pos,
            rect,
            ppp: 1.0,
        };
        (cam, view)
    }

    fn rng(mut seed: u32) -> impl FnMut() -> f32 {
        move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        }
    }

    fn quad(x: f32, y: f32, e: f32, texture: egui::TextureId) -> (Rect, Arc<Mesh>) {
        let mut m = Mesh::with_texture(texture);
        for (dx, dy) in [(0.0, 0.0), (e, 0.0), (e, e), (0.0, e)] {
            m.vertices.push(Vertex { pos: Pos2::new(x + dx, y + dy), uv: Pos2::ZERO, color: Color32::WHITE });
        }
        m.indices.extend([0, 1, 2, 0, 2, 3]);
        (Rect::from_min_size(Pos2::new(x, y), egui::vec2(e, e)), Arc::new(m))
    }

    /// The placement the GPU projects a kept SurfaceGui vertex with lands
    /// it where the CPU projection did: the same screen point, reverse-Z
    /// depth, view depth and fog distance; and the GPU's near-plane clip
    /// (clip z ≤ w) keeps exactly what the CPU's cut kept (view depth ≥ NEAR).
    #[test]
    fn surface_placement_maps_canvas_points_as_the_view_does() {
        let (cam, view) = view_at(Vec3::new(3.0, 2.0, -12.0));
        let mut rnd = rng(7);
        let mut checked = (0, 0);
        for k in 0..200 {
            // (some canvases reach behind the camera, through the near plane)
            let o = cam.pos + cam.forward() * (rnd() * 30.0 - 2.0) + cam.right() * (rnd() * 30.0 - 15.0) + cam.up() * (rnd() * 10.0 - 5.0);
            let j = SurfaceJob {
                root: Ref::none(),
                tl: o,
                tr: o + cam.right() * 8.0 + cam.forward() * (6.0 * rnd() - 3.0),
                bl: o - cam.up() * 6.0 + cam.forward() * (30.0 * rnd() - 15.0),
                canvas: [800.0, 600.0],
                light_look: [rnd().sqrt(), 0.5 + rnd()],
                items: Vec::new(),
            };
            let place = view.place(&j);
            assert_eq!(place.rel[0][3], j.light_look[0]);
            assert_eq!(place.rel[1][3], j.light_look[1]);
            for _ in 0..50 {
                let p = Pos2::new(rnd() * 800.0, rnd() * 600.0);
                let at = |c: [[f32; 4]; 3]| glam::Vec4::from(c[0]) * p.x + glam::Vec4::from(c[1]) * p.y + glam::Vec4::from(c[2]);
                let clip = at(place.clip);
                let world = view.point(&j, p);
                let rz = view.view_proj_rz * world.extend(1.0);
                assert!((clip - rz).abs().max_element() <= 1e-3 * rz.abs().max_element().max(1.0), "job {k}: {clip} vs {rz}");
                assert!((at(place.rel).truncate().length() - (world - cam.pos).length()).abs() < 1e-3);
                let Some((screen, w)) = view.project_w(world) else { continue };
                assert!((clip.w - w).abs() <= 1e-4 * w.max(1.0));
                if (w - mech::NEAR).abs() > 1e-3 {
                    assert_eq!(clip.z <= clip.w, w >= mech::NEAR, "job {k}: w {w}");
                }
                if w >= mech::NEAR {
                    let ndc = clip.truncate() / clip.w;
                    let s = Pos2::new(
                        view.rect.min.x + (ndc.x + 1.0) * 0.5 * view.rect.width(),
                        view.rect.min.y + (1.0 - ndc.y) * 0.5 * view.rect.height(),
                    );
                    // (f32: points far off screen, near the near plane, carry its relative error)
                    assert!((s - screen).length() < 0.02 + 2e-5 * screen.to_vec2().length(), "job {k}: {s:?} vs {screen:?}");
                    assert!((ndc.z - rz.z / rz.w).abs() < 1e-5);
                    checked.0 += 1;
                } else {
                    checked.1 += 1;
                }
            }
        }
        assert!(checked.0 > 1000 && checked.1 > 10, "{checked:?}");
    }

    /// A SurfaceGui's kept meshes go to the frame's batches as they are, in
    /// order, once each, those that can't colour a pixel of the view left
    /// out; a batch per run of one GUI and one texture.
    #[test]
    fn surface_jobs_push_their_visible_meshes_in_order() {
        let (cam, view) = view_at(Vec3::new(0.0, 5.0, 0.0));
        let (a, b) = (egui::TextureId::Managed(1), egui::TextureId::Managed(2));
        let mut roots = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
        let (r1, r2) = (roots.insert(roots.root_ref(), rbx_dom_weak::InstanceBuilder::new("SurfaceGui")), roots.insert(roots.root_ref(), rbx_dom_weak::InstanceBuilder::new("SurfaceGui")));
        // A canvas 10 studs ahead, 40 wide: its right end is out of view.
        let o = cam.pos + cam.forward() * 10.0 - cam.right() * 2.0;
        let job = |root, items| SurfaceJob { root, tl: o, tr: o + cam.right() * 40.0, bl: o - cam.up() * 2.0, canvas: [4000.0, 200.0], light_look: [1.0, 1.0], items };
        let jobs = [
            job(r1, vec![quad(10.0, 10.0, 50.0, a), quad(70.0, 10.0, 50.0, a), quad(3900.0, 10.0, 50.0, a), quad(130.0, 10.0, 50.0, b), quad(190.0, 10.0, 50.0, a)]),
            job(r2, vec![quad(10.0, 100.0, 50.0, a)]),
        ];
        let mut out = Vec::new();
        let tris: u64 = jobs.iter().map(|j| view.push(j, &mut out)).sum();
        assert_eq!(tris, 2 * 5);
        let runs: Vec<(Ref, egui::TextureId, Vec<*const Mesh>)> = out
            .iter()
            .map(|g| {
                let s = g.surface.as_ref().expect("a SurfaceGui batch");
                assert!(g.vertices.is_empty() && g.indices.is_empty());
                assert_eq!(s.place, view.place(if s.root == r1 { &jobs[0] } else { &jobs[1] }));
                (s.root, g.texture.expect("texture"), s.meshes.iter().map(Arc::as_ptr).collect())
            })
            .collect();
        let ptr = |j: usize, i: usize| Arc::as_ptr(&jobs[j].items[i].1);
        assert_eq!(
            runs,
            vec![(r1, a, vec![ptr(0, 0), ptr(0, 1)]), (r1, b, vec![ptr(0, 3)]), (r1, a, vec![ptr(0, 4)]), (r2, a, vec![ptr(1, 0)])]
        );
    }
}

#[cfg(test)]
mod billboard_canvas_tests {
    use super::*;

    #[test]
    fn archived_canvas_only_drops_for_a_relevant_property_mark() {
        let d = Document::empty();
        let root = Ref::new();
        let other_root = Ref::new();
        let label = Ref::new();
        let mut gui = Gui {
            roots_doc: d.id,
            ..Gui::default()
        };
        let output = || RootCache {
            key: [24; 13],
            shapes: Vec::new(),
            hits: Vec::new(),
            ui2d: (0, 0),
            vfs: Vec::new(),
            citems: Vec::new(),
            lhits: Vec::new(),
            visual_bounds: None,
        };
        gui.cache.insert(root, output());
        gui.root_boxes.insert(root, Vec::new());
        gui.cache_owned.insert(root, (vec![(label, label)], vec![root]));
        gui.reuse_billboard_canvas(root, [36; 13]);
        gui.cache.insert(other_root, output());
        gui.root_boxes.insert(other_root, Vec::new());
        gui.cache_owned.insert(other_root, (vec![(other_root, other_root)], vec![other_root]));
        gui.reuse_billboard_canvas(other_root, [36; 13]);

        gui.cache_marks(&d, &doc::Marks::Some(vec![
            doc::Mark::Prop(Ref::new(), rbx_dom_weak::ustr("CFrame")),
        ]));
        assert!(gui.billboard_canvases.contains_key(&root));

        gui.cache_marks(&d, &doc::Marks::Some(vec![
            doc::Mark::Prop(label, rbx_dom_weak::ustr("Text")),
        ]));
        assert!(!gui.billboard_canvases.contains_key(&root));
        assert!(!gui.billboard_archive_owner.contains_key(&label));
        assert!(gui.billboard_canvases.contains_key(&other_root));
    }

    #[test]
    fn returning_to_a_canvas_restores_the_layout_and_dependencies() {
        let root = Ref::new();
        let child = Ref::new();
        let make_output = |key| RootCache {
            key, shapes: Vec::new(), hits: Vec::new(), ui2d: (0, 0),
            vfs: Vec::new(), citems: Vec::new(), lhits: Vec::new(),
            visual_bounds: None,
        };
        let mut gui = Gui::default();
        let small_key = [24; 13];
        let large_key = [36; 13];
        let small = GuiBox { size: [24.0, 24.0], ..GuiBox::default() };
        let large = GuiBox { size: [36.0, 36.0], ..GuiBox::default() };
        gui.cache.insert(root, make_output(small_key));
        gui.root_boxes.insert(root, vec![(child, small)]);
        gui.cache_owned.insert(root, (vec![(child, child)], vec![root]));
        gui.reuse_billboard_canvas(root, large_key);

        gui.cache.insert(root, make_output(large_key));
        gui.layout.insert(child, large);
        gui.layout_from.insert(root, vec![child]);
        gui.root_boxes.insert(root, vec![(child, large)]);
        gui.reuse_billboard_canvas(root, small_key);

        assert_eq!(gui.cache[&root].key, small_key);
        assert_eq!(gui.layout[&child], small);
        assert_eq!(gui.cache_owner[&child].0, root);
    }

    fn bb_key(w: f32, h: f32, clipped: bool) -> [u32; 13] {
        let clip = if clipped {
            Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h))
        } else {
            Rect::EVERYTHING
        };
        [0.0, 0.0, w, h, 0.0, 0.0, clip.min.x, clip.min.y, clip.max.x, clip.max.y, 1.0, 1.0, 2.0]
            .map(f32::to_bits)
    }

    #[test]
    fn scale_match_reuses_modest_yaw_resizes_and_rejects_large_or_structural_changes() {
        let base = bb_key(100.0, 20.0, false);
        assert!(billboard_key_scale_match(base, bb_key(105.0, 21.0, false)));
        assert!(billboard_key_scale_match(base, bb_key(80.0, 16.0, false)));
        assert!(billboard_key_scale_match(bb_key(100.0, 20.0, true), bb_key(115.0, 23.0, true)));
        // Rejects clip mismatch, scale outside [0.78, 1.20], and aspect-ratio drift.
        assert!(!billboard_key_scale_match(base, bb_key(100.0, 20.0, true)));
        assert!(!billboard_key_scale_match(base, bb_key(130.0, 26.0, false)));
        assert!(!billboard_key_scale_match(base, bb_key(70.0, 14.0, false)));
        assert!(!billboard_key_scale_match(base, bb_key(118.0, 18.0, false)));
    }

    #[test]
    fn billboard_archive_evicts_lru_above_capacity() {
        let mut gui = Gui::default();
        let make_output = |key| RootCache {
            key, shapes: Vec::new(), hits: Vec::new(), ui2d: (0, 0),
            vfs: Vec::new(), citems: Vec::new(), lhits: Vec::new(),
            visual_bounds: None,
        };
        let first = Ref::new();
        let second = Ref::new();
        let mut roots = vec![first, second];
        for _ in 2..513 {
            roots.push(Ref::new());
        }
        let k1 = bb_key(100.0, 20.0, false);
        let k2 = bb_key(200.0, 40.0, false);
        for &r in &roots[..512] {
            gui.cache.insert(r, make_output(k1));
            gui.root_boxes.insert(r, Vec::new());
            gui.cache_owned.insert(r, (vec![(r, r)], vec![r]));
            gui.reuse_billboard_canvas(r, k2);
        }
        assert_eq!(gui.billboard_canvases.len(), 512);
        // Touch `first` so `second` becomes the LRU entry.
        gui.cache.insert(first, make_output(k2));
        gui.reuse_billboard_canvas(first, bb_key(205.0, 41.0, false));

        // Archiving root #513 must evict `second`, keeping `first`.
        let extra = roots[512];
        gui.cache.insert(extra, make_output(k1));
        gui.root_boxes.insert(extra, Vec::new());
        gui.cache_owned.insert(extra, (vec![(extra, extra)], vec![extra]));
        gui.reuse_billboard_canvas(extra, k2);

        assert_eq!(gui.billboard_canvases.len(), 512);
        assert!(gui.billboard_canvases.contains_key(&first));
        assert!(!gui.billboard_canvases.contains_key(&second));
        assert!(gui.billboard_canvases.contains_key(&extra));
    }

    #[test]
    fn visual_bounds_culls_offscreen_unclipped_billboards_without_clipping_overflow() {
        // Canvas 100x20, child overflows 40px past the right edge (x = 0..140).
        let items = vec![(
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(140.0, 20.0)),
            Arc::new(Mesh::default()),
        )];
        let vb = BillboardVisualBounds::from_items(&items, [100.0, 20.0]);
        let viewport = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        // Centered at x = -70: canvas ends at -20 (off-screen), but the +40px
        // overflow reaches x = +20 (on-screen) so it MUST NOT be culled.
        assert!(vb.projected_rect(Pos2::new(-70.0, 300.0), [100.0, 20.0], 1.0).intersects(viewport));
        // Centered at x = -200: even with overflow it ends well left of 0.
        assert!(!vb.projected_rect(Pos2::new(-200.0, 300.0), [100.0, 20.0], 1.0).intersects(viewport));
    }

    #[test]
    fn unclipped_billboard_reuses_scaled_cache_on_yaw_and_culls_offscreen() {
        use rbx_dom_weak::types::{CFrame, Matrix3, UDim, UDim2, Vector3};
        use rbx_dom_weak::InstanceBuilder;

        let mut d = Document::new_place();
        let ws = d.workspace().expect("Workspace");
        let part = d.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, -30.0), Matrix3::identity())),
        );
        let bb = d.insert(
            part,
            InstanceBuilder::new("BillboardGui")
                .with_property("Size", UDim2::new(UDim::new(4.0, 0), UDim::new(1.0, 0)))
                .with_property("ClipsDescendants", false)
                .with_property("AlwaysOnTop", true),
        );
        let _frame = d.insert(
            bb,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let draw_at = |gui: &mut Gui, d: &mut Document, store: &mut AssetStore, yaw_deg: f32, playing: bool| {
            let mut cam = Camera::default();
            cam.pos = Vec3::ZERO;
            cam.yaw = yaw_deg.to_radians();
            cam.pitch = 0.0;
            gui.sync_roots(d);
            let mut shapes_drawn = 0usize;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter().clone();
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc: d,
                        cam: &cam,
                        rect,
                        store,
                        doc_dir: None,
                        playing,
                        fixed_step: false,
                        roots: Roots::View,
                    },
                );
                shapes_drawn = ui.ctx().graphics(|g| g.get(painter.layer_id()).map_or(0, |l| l.all_entries().count()));
            });
            out.textures_delta.clear();
            shapes_drawn
        };

        // Never-walked unclipped billboard far off-screen at 80° in Play mode:
        // culled by the generous fallback without walking or populating cache!
        assert_eq!(draw_at(&mut gui, &mut d, &mut store, 80.0, true), 0);
        assert!(!gui.cache.contains_key(&bb), "far off-screen billboard should not walk before entering view");

        // Frame 1: straight ahead (yaw=0°) -> walks once, caches key + visual_bounds.
        assert!(draw_at(&mut gui, &mut d, &mut store, 0.0, true) > 0);
        let first_key = gui.cache[&bb].key;
        assert!(gui.cache[&bb].visual_bounds.is_some());

        // Frame 2: turn 18° -> view-space depth shrinks (~5% larger canvas),
        // should scale-reuse the existing cache entry without re-walking!
        assert!(draw_at(&mut gui, &mut d, &mut store, 18.0, true) > 0);
        assert_eq!(gui.cache[&bb].key, first_key, "modest yaw turn should scale-reuse cached billboard");

        // Frame 3: turn 75° in both Play and Edit modes -> billboard is still in
        // front hemisphere (clip.w > 0) but off-screen -> culled, cache kept!
        assert_eq!(draw_at(&mut gui, &mut d, &mut store, 75.0, true), 0, "off-screen unclipped billboard should be culled in Play mode");
        assert_eq!(draw_at(&mut gui, &mut d, &mut store, 75.0, false), 0, "off-screen unclipped billboard should be culled in Edit mode");
        assert_eq!(gui.cache[&bb].key, first_key, "off-screen unclipped billboard should be culled without re-walking");
    }
}

#[cfg(test)]
mod edit_screen_gui_tests {
    use super::*;
    use rbx_dom_weak::types::{UDim, UDim2};
    use rbx_dom_weak::InstanceBuilder;

    /// Editing, a StarterGui ScreenGui (IgnoreGuiInset false, ScreenInsets
    /// CoreUISafeInsets) covers the whole view: no 58 px top bar in the edit
    /// DataModel (checks/gui-layout/studio captures: GetGuiInset 0, the
    /// ScreenGui at 0, 0 the viewport's size). It must be drawn where its
    /// AbsolutePosition says, as the CoreGui overlay Roblox's UIEditor draws
    /// its outline in (Roots::CoreGui, no inset), or the outline sits 58 px
    /// above the frame.
    #[test]
    fn edit_screen_gui_draws_at_its_absolute_position() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let sg = d.find_child(root, "StarterGui").expect("StarterGui");
        let screen = d.insert(sg, InstanceBuilder::new("ScreenGui"));
        let at = |x: i32, y: i32| UDim2::new(UDim::new(0.0, x), UDim::new(0.0, y));
        let b = d.insert(
            screen,
            InstanceBuilder::new("TextButton").with_property("Position", at(10, 20)).with_property("Size", at(100, 40)),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::new(300.0, 100.0), egui::vec2(800.0, 600.0));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter().clone();
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn { render_state: None, doc: &d, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Roots::View },
            );
        });
        out.textures_delta.clear();
        let laid = gui.layout.get(&b).copied().expect("laid out");
        assert_eq!(laid.pos, [10.0, 20.0]);
        let c = gui.screen_center(b).expect("drawn");
        assert!((c.x - (300.0 + 10.0 + 50.0)).abs() < 0.5 && (c.y - (100.0 + 20.0 + 20.0)).abs() < 0.5, "drawn at {c:?}");
    }

    #[test]
    fn edit_starter_gui_renders_screen_gui_inside_folder() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let sg = d.find_child(root, "StarterGui").expect("StarterGui");
        let folder = d.insert(sg, InstanceBuilder::new("Folder").with_name("Menus"));
        let screen = d.insert(folder, InstanceBuilder::new("ScreenGui").with_name("Hud"));
        let at = |x: i32, y: i32| UDim2::new(UDim::new(0.0, x), UDim::new(0.0, y));
        let frame = d.insert(
            screen,
            InstanceBuilder::new("Frame").with_property("Position", at(20, 30)).with_property("Size", at(100, 50)),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter().clone();
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn { render_state: None, doc: &d, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Roots::View },
            );
        });
        out.textures_delta.clear();
        let laid = gui.layout.get(&frame).copied().expect("ScreenGui inside Folder in StarterGui should lay out");
        assert_eq!(laid.pos, [20.0, 30.0]);
        assert_eq!(laid.size, [100.0, 50.0]);
    }
}

#[cfg(test)]
mod device_screen_tests {
    use super::*;
    use crate::ltypes::LRect;
    use rbx_dom_weak::{types::{Color3, Enum, UDim, UDim2}, InstanceBuilder};

    #[test]
    fn none_screen_gui_covers_the_notch() {
        // iPhone 14 landscape (measured): the safe area is 749 wide, 47 in
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(843.0, 389.0));
        let rect = Rect::from_min_max(Pos2::new(47.0, 0.0), Pos2::new(796.0, 389.0));
        let bar = LRect { min: glam::Vec2::new(164.0, 0.0), max: glam::Vec2::new(749.0, 58.0) };
        let (_, canvas, off) = screen_root(rect, screen, Some(0), 0.0, bar);
        assert_eq!((canvas, off), ([843.0, 389.0], [-47.0, -58.0]));
        let (_, canvas, off) = screen_root(rect, screen, Some(1), 0.0, bar);
        assert_eq!((canvas, off), ([749.0, 389.0], [0.0, -58.0]));
        let (_, canvas, off) = screen_root(rect, screen, Some(2), 58.0, bar);
        assert_eq!((canvas, off), ([749.0, 331.0], [0.0, 0.0]));
        // no device: the screen is the view, as before
        let (_, canvas, off) = screen_root(rect, rect, Some(0), 0.0, bar);
        assert_eq!((canvas, off), ([749.0, 389.0], [0.0, -58.0]));
    }

    #[test]
    fn fullscreen_extension_extends_scrim_beyond_safe_area() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d
            .find_child(root, "CoreGui")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        let rg = d.insert(
            cg,
            InstanceBuilder::new("ScreenGui")
                .with_name("RobloxGui")
                .with_property("ScreenInsets", Variant::Enum(Enum::from_u32(2)))
                .with_property("ClipToDeviceSafeArea", Variant::Bool(true))
                .with_property("SafeAreaCompatibility", Variant::Enum(Enum::from_u32(1))),
        );
        let shield = d.insert(
            rg,
            InstanceBuilder::new("Frame")
                .with_name("SettingsClippingShield")
                .with_property("ClipsDescendants", Variant::Bool(true))
                .with_property("BackgroundTransparency", Variant::Float32(1.0))
                .with_property("Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, -58)))
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 58))),
        );
        let _bg = d.insert(
            shield,
            InstanceBuilder::new("Frame")
                .with_name("DarkenBackground")
                .with_property("BackgroundTransparency", Variant::Float32(0.5))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.0, 0.0, 0.0)))
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );

        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(843.0, 389.0));
        let safe = Rect::from_min_max(Pos2::new(47.0, 0.0), Pos2::new(796.0, 389.0));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.device = Some(crate::gui::DeviceFrame { screen, scale: 1.0 });
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut clip_rect_drawn = Rect::NOTHING;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut painter = ui.painter().clone();
            painter.set_clip_rect(screen);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect: safe,
                    store: &mut store,
                    doc_dir: None,
                    playing: true,
                    fixed_step: true,
                    roots: Roots::View,
                },
            );
        });
        out.textures_delta.clear();
        for cs in &out.shapes {
            if let egui::Shape::Mesh(m) = &cs.shape {
                for v in &m.vertices {
                    min_x = min_x.min(v.pos.x);
                    max_x = max_x.max(v.pos.x);
                }
                clip_rect_drawn = cs.clip_rect;
            }
        }
        assert!(
            min_x <= 0.5 && max_x >= 842.5,
            "scrim should extend to full screen (0..843), got {min_x}..{max_x} clip={clip_rect_drawn:?}"
        );
        assert!(
            clip_rect_drawn.min.x <= 0.5 && clip_rect_drawn.max.x >= 842.5,
            "clip rect should cover full screen, got {clip_rect_drawn:?}"
        );
    }

    #[test]
    fn core_gui_renders_above_high_display_order_player_gui() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d.find_child(root, "Players").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        d.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(lp));
        let pg = d.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let admin_sg = d.insert(
            pg,
            InstanceBuilder::new("ScreenGui")
                .with_name("AdminGui")
                .with_property("DisplayOrder", Variant::Int32(999)),
        );
        let admin_btn = d.insert(
            admin_sg,
            InstanceBuilder::new("TextButton")
                .with_name("AdminBtn")
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 40))),
        );
        let core = d.find_child(root, "CoreGui").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        let pl_sg = d.insert(
            core,
            InstanceBuilder::new("ScreenGui")
                .with_name("PlayerList")
                .with_property("DisplayOrder", Variant::Int32(1)),
        );
        let pl_btn = d.insert(
            pl_sg,
            InstanceBuilder::new("TextButton")
                .with_name("PlayerListRow")
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 40))),
        );

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut painter = ui.painter().clone();
            painter.set_clip_rect(rect);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect,
                    store: &mut store,
                    doc_dir: None,
                    playing: true,
                    fixed_step: true,
                    roots: Roots::View,
                },
            );
        });
        out.textures_delta.clear();
        assert_eq!(
            gui.object_at(Pos2::new(50.0, 75.0)),
            Some(pl_btn),
            "CoreGui ScreenGui (DisplayOrder 1) must sit above PlayerGui ScreenGui (DisplayOrder 999); admin_btn={admin_btn:?}"
        );
    }

    /// A Global ScreenGui's pointer hits follow its drawing order, ZIndex
    /// across the whole GUI: a window's close button (ZIndex 1000, in a
    /// Folder under a ZIndex 102 frame) takes the press from the title
    /// bar's full-width button (ZIndex 500). Under Sibling the close frame
    /// sits below that button, which takes it.
    #[test]
    fn global_zindex_orders_pointer_hits() {
        let hit_at = |behavior: u32| {
            let mut d = Document::new_place();
            let root = d.dom.root_ref();
            let players = d.find_child(root, "Players").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players").with_name("Players")));
            let lp = d.insert(players, InstanceBuilder::new("Player").with_name("Local"));
            d.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(lp));
            let pg = d.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
            let sg = d.insert(
                pg,
                InstanceBuilder::new("ScreenGui")
                    .with_name("Window")
                    .with_property("ZIndexBehavior", Enum::from_u32(behavior)),
            );
            let px = |x: i32, y: i32| UDim2::new(UDim::new(0.0, x), UDim::new(0.0, y));
            let topbar = d.insert(
                sg,
                InstanceBuilder::new("Frame").with_name("Topbar").with_property("Size", px(200, 40)).with_property("ZIndex", 100),
            );
            let bar = d.insert(
                topbar,
                InstanceBuilder::new("TextButton").with_name("Bar").with_property("Size", px(200, 40)).with_property("ZIndex", 500),
            );
            let buttons = d.insert(topbar, InstanceBuilder::new("Folder").with_name("Buttons"));
            let close = d.insert(
                buttons,
                InstanceBuilder::new("Frame")
                    .with_name("Close")
                    .with_property("Position", px(160, 0))
                    .with_property("Size", px(40, 40))
                    .with_property("ZIndex", 102),
            );
            let hit = d.insert(
                close,
                InstanceBuilder::new("TextButton").with_name("Hit").with_property("Size", px(40, 40)).with_property("ZIndex", 1000),
            );
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut painter = ui.painter().clone();
                painter.set_clip_rect(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc: &d,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
            let p = Pos2::new(180.0, mech::GUI_TOP_INSET + 20.0);
            (gui.object_at(p), bar, hit)
        };
        let (got, _, hit) = hit_at(0);
        assert_eq!(got, Some(hit), "Global: the ZIndex 1000 close button is on top");
        let (got, bar, _) = hit_at(1);
        assert_eq!(got, Some(bar), "Sibling: the ZIndex 500 title bar button is on top");
    }

    #[test]
    fn humanoid_overhead_nameplate_draws_and_skips_local_player() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.workspace().expect("workspace");
        let npc = d.insert(ws, InstanceBuilder::new("Model").with_name("Spawn Shop"));
        let cam = Camera::default();
        let head_pos = cam.pos + cam.forward() * 20.0;
        let _head = d.insert(
            npc,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property(
                    "CFrame",
                    Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(head_pos.x, head_pos.y, head_pos.z),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                )
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(2.0, 1.0, 1.0))),
        );
        let hum = d.insert(
            npc,
            InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_property("DisplayDistanceType", Variant::Enum(Enum::from_u32(0))),
        );

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.sync_roots(&mut d);
        let mut store = AssetStore::default();
        let mut draw_once = |gui: &mut Gui, d: &Document| -> (usize, usize) {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut painter = ui.painter().clone();
                painter.set_clip_rect(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc: d,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
            (gui.drawn, gui.world_batches.len())
        };
        assert!(!gui.humanoid_roots.is_empty(), "sync_roots must track Workspace Humanoids (roots_doc={} doc_id={})", gui.roots_doc, d.id);
        let (overlay, batches) = draw_once(&mut gui, &d);
        assert!(overlay > 0 && batches == 0, "Humanoid overhead nameplate must draw over 3D parts in overlay layer (overlay={overlay}, batches={batches})");

        // DisplayDistanceType = None (2) hides the nameplate.
        d.set_prop_live(hum, "DisplayDistanceType".into(), Variant::Enum(Enum::from_u32(2)));
        assert_eq!(draw_once(&mut gui, &d), (0, 0), "DisplayDistanceType=None must hide nameplate");

        // Re-enable, then mark as LocalPlayer.Character -> hidden.
        d.set_prop_live(hum, "DisplayDistanceType".into(), Variant::Enum(Enum::from_u32(0)));
        let players = d.find_child(root, "Players").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        d.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(lp));
        d.set_prop_live(lp, "Character".into(), Variant::Ref(npc));
        assert_eq!(draw_once(&mut gui, &d), (0, 0), "LocalPlayer's own Humanoid nameplate must be hidden");
    }

    #[test]
    fn active_child_frame_does_not_block_parent_button_clicks() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d
            .find_child(root, "CoreGui")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        let sg = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("MenuGui"));
        let btn = d.insert(
            sg,
            InstanceBuilder::new("ImageButton")
                .with_name("ThemeButton")
                .with_property("Active", Variant::Bool(true))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 30)))),
        );
        let _hover = d.insert(
            btn,
            InstanceBuilder::new("Frame")
                .with_name("Hover")
                .with_property("Active", Variant::Bool(true))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))),
        );

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let cam = Camera::default();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        gui.sync_roots(&mut d);
        let mut store = AssetStore::default();
        let click_pos = Pos2::new(60.0, 35.0);

        let mut step = |events: Vec<egui::Event>| {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(rect);
            raw.events = events;
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show_inside(ui, |ui| {
                        let resp = ui.interact(rect, egui::Id::new("view"), egui::Sense::click_and_drag());
                        let mut painter = ui.painter().clone();
                        painter.set_clip_rect(rect);
                        gui.draw(
                            ui.ctx(),
                            &painter,
                            DrawIn {
                                render_state: None,
                                doc: &d,
                                cam: &cam,
                                rect,
                                store: &mut store,
                                doc_dir: None,
                                playing: false,
                                fixed_step: true,
                                roots: Roots::CoreGui,
                            },
                        );
                        gui.input(ui.ctx(), &resp, rect);
                    });
            });
            out.textures_delta.clear();
            std::mem::take(&mut gui.events)
        };

        // Warm up egui's response hover registration and hover the button first.
        let _ = step(vec![egui::Event::PointerMoved(click_pos)]);
        let _ = step(vec![egui::Event::PointerMoved(click_pos)]);

        // Press then release over the button while its Active=true Hover Frame covers it.
        let down_events = step(vec![
            egui::Event::PointerMoved(click_pos),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        assert!(
            down_events.iter().any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Down", _) if *r == btn)),
            "Active=true child Frame must not block MouseButton1Down on parent ImageButton: {down_events:?}"
        );

        let up_events = step(vec![
            egui::Event::PointerMoved(click_pos),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        assert!(
            up_events.iter().any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Click", _) if *r == btn)),
            "Active=true child Frame must not block MouseButton1Click on parent ImageButton: {up_events:?}"
        );
    }

    #[test]
    fn global_zindex_hit_order_and_nested_coregui_screengui() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d
            .find_child(root, "CoreGui")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        // Global ZIndexBehavior (0, default): Handle (ZIndex=1) has child HandleDot (ZIndex=0, Active=false).
        let handles_gui = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("BTHandles"));
        let handle = d.insert(
            handles_gui,
            InstanceBuilder::new("ImageButton")
                .with_name("Top")
                .with_property("Active", Variant::Bool(true))
                .with_property("ZIndex", Variant::Int32(1))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 50))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 12), UDim::new(0.0, 12)))),
        );
        let _dot = d.insert(
            handle,
            InstanceBuilder::new("ImageButton")
                .with_name("TopDot")
                .with_property("Active", Variant::Bool(false))
                .with_property("ZIndex", Variant::Int32(0))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 4), UDim::new(0.0, 4))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 4), UDim::new(0.0, 4)))),
        );
        // Nested ScreenGui inside CoreGui ScreenGui (F3X ColorPicker / ToolManualWindow / ExportDialog).
        let main_gui = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("F3XUI"));
        let popup_gui = d.insert(
            main_gui,
            InstanceBuilder::new("ScreenGui")
                .with_name("Popup")
                .with_property("DisplayOrder", Variant::Int32(1)),
        );
        let popup_btn = d.insert(
            popup_gui,
            InstanceBuilder::new("TextButton")
                .with_name("OkButton")
                .with_property("Text", Variant::String("OK".into()))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 24)))),
        );

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let cam = Camera::default();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        gui.sync_roots(&mut d);
        let mut store = AssetStore::default();

        let mut step = |events: Vec<egui::Event>| {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(rect);
            raw.events = events;
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show_inside(ui, |ui| {
                        let resp = ui.interact(rect, egui::Id::new("view"), egui::Sense::click_and_drag());
                        let mut painter = ui.painter().clone();
                        painter.set_clip_rect(rect);
                        gui.draw(
                            ui.ctx(),
                            &painter,
                            DrawIn {
                                render_state: None,
                                doc: &d,
                                cam: &cam,
                                rect,
                                store: &mut store,
                                doc_dir: None,
                                playing: false,
                                fixed_step: true,
                                roots: Roots::CoreGui,
                            },
                        );
                        gui.input(ui.ctx(), &resp, rect);
                    });
            });
            out.textures_delta.clear();
            std::mem::take(&mut gui.events)
        };

        // 1. Clicking dead-center of Handle (56, 56) over lower-ZIndex child TopDot must hit Handle, not TopDot.
        let center = Pos2::new(56.0, 56.0);
        let _ = step(vec![egui::Event::PointerMoved(center)]);
        let _ = step(vec![egui::Event::PointerMoved(center)]);
        let down = step(vec![
            egui::Event::PointerMoved(center),
            egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        assert!(
            down.iter().any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Down", _) if *r == handle)),
            "ZIndex=1 parent Handle must receive dead-center click over ZIndex=0 child TopDot: {down:?}"
        );
        let _ = step(vec![
            egui::Event::PointerMoved(center),
            egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]);

        // 2. Button inside nested ScreenGui under CoreGui must be drawn and clickable.
        let ok_pos = Pos2::new(230.0, 112.0);
        let _ = step(vec![egui::Event::PointerMoved(ok_pos)]);
        let down2 = step(vec![
            egui::Event::PointerMoved(ok_pos),
            egui::Event::PointerButton {
                pos: ok_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        assert!(
            down2.iter().any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Down", _) if *r == popup_btn)),
            "Nested ScreenGui under CoreGui must draw and receive clicks: {down2:?}"
        );
    }

    /// Regression test: focusing a Roblox TextBox (Play mode) or Edit-mode inline
    /// TextLabel/TextBox must populate `PlatformOutput::ime` and
    /// `mutable_text_under_cursor` (so web/mobile browsers open the soft keyboard),
    /// apply mobile IME `Commit` + `DeleteSurrounding` events, publish unobscured
    /// web text hit rects, and clear IME output on blur.
    #[test]
    fn textbox_and_inline_edit_publish_ime_and_handle_mobile_ime_events() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d
            .find_child(root, "CoreGui")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        let sg = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("ExperienceChat"));
        let group = d.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("InputGroup")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 16), UDim::new(0.0, 200))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 260), UDim::new(0.0, 38)))),
        );
        let tb = d.insert(
            group,
            InstanceBuilder::new("TextBox")
                .with_name("TextBox")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 16), UDim::new(0.0, 0))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(1.0, -56), UDim::new(1.0, 0))))
                .with_property("Text", Variant::String("helo".into())),
        );
        let _send = d.insert(
            group,
            InstanceBuilder::new("TextButton")
                .with_name("SendButton")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(1.0, -35), UDim::new(0.0, 3))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 32), UDim::new(0.0, 32)))),
        );

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(480.0, 320.0));
        let cam = Camera::default();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        gui.sync_roots(&mut d);
        let mut store = AssetStore::default();

        // 1. Draw once in Play mode and verify web_text_hit_rects includes the
        //    TextBox/pill while excluding SendButton on the right edge.
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(rect);
        let mut out0 = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                let mut painter = ui.painter().clone();
                painter.set_clip_rect(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc: &d,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
                let (single, double) = gui.web_text_hit_rects(
                    &d,
                    ui.ctx(),
                    Some(ui.layer_id()),
                    true,
                    None,
                );
                assert!(!single.is_empty(), "Play-mode TextBox must appear in single-tap web rects");
                assert!(double.is_empty(), "Play mode must not populate double-tap Edit-mode rects");
                // Every single-tap rect must stop before SendButton (left edge at 16 + 260 - 35 = 241).
                for r in &single {
                    assert!(
                        r[2] <= 241.5,
                        "TextBox web rect must exclude overlapping SendButton on right edge: {r:?}"
                    );
                }
            });
        });
        out0.textures_delta.clear();
        assert!(out0.platform_output.ime.is_none(), "unfocused TextBox should not emit IME");

        // 2. Tap the left padding of the chat InputGroup pill via multi-touch:
        //    chat_pill_hit should focus `tb` and keyboard() should emit PlatformOutput::ime.
        let pill_left_tap = Pos2::new(22.0, 219.0 + mech::GUI_TOP_INSET);
        let mut raw1 = egui::RawInput::default();
        raw1.screen_rect = Some(rect);
        let mut out1 = ctx.run_ui(raw1, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                let _ = gui.input_touches(ui.ctx(), rect, &[(1, 0, pill_left_tap)]);
                assert_eq!(gui.focus, Some(tb), "tapping chat pill padding must focus TextBox");
                assert!(gui.keyboard(ui.ctx(), &d));
            });
        });
        out1.textures_delta.clear();
        assert!(
            out1.platform_output.ime.is_some(),
            "focused Play-mode TextBox must publish PlatformOutput::ime for mobile web keyboard"
        );
        assert!(
            out1.platform_output.mutable_text_under_cursor,
            "focused Play-mode TextBox must set mutable_text_under_cursor"
        );

        // 3. Move cursor to end, then apply mobile IME DeleteSurrounding + Commit
        //    (e.g. Android Gboard / iOS autocorrect: "helo|" -> "hello!").
        let mut raw2 = egui::RawInput::default();
        raw2.screen_rect = Some(rect);
        raw2.events = vec![
            egui::Event::Key {
                key: egui::Key::End,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Ime(egui::ImeEvent::DeleteSurrounding {
                before_chars: 1,
                after_chars: 0,
            }),
            egui::Event::Ime(egui::ImeEvent::Commit("lo!".into())),
        ];
        let mut out2 = ctx.run_ui(raw2, |ui| {
            assert!(gui.keyboard(ui.ctx(), &d));
        });
        out2.textures_delta.clear();
        let last_text = gui.events.iter().rev().find_map(|ev| match ev {
            GuiEvent::TextBoxUpdate { r, text: Some(t), .. } if *r == tb => Some(t.clone()),
            _ => None,
        });
        assert_eq!(last_text.as_deref(), Some("hello!"), "IME DeleteSurrounding + Commit must edit TextBox");
        assert!(out2.platform_output.ime.is_some());

        // 4. External blur clears focus and stops emitting IME.
        let mut raw3 = egui::RawInput::default();
        raw3.screen_rect = Some(rect);
        let mut out3 = ctx.run_ui(raw3, |ui| {
            gui.blur_focus(ui.ctx());
            assert!(!gui.keyboard(ui.ctx(), &d));
        });
        out3.textures_delta.clear();
        assert!(out3.platform_output.ime.is_none(), "blurred TextBox must stop emitting IME");

        // 5. Edit-mode inline text edit on a TextLabel also publishes IME and handles IME Commit.
        let lbl = d.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_name("Title")
                .with_property("Text", Variant::String("Hi".into())),
        );
        let mut raw4 = egui::RawInput::default();
        raw4.screen_rect = Some(rect);
        let mut out4 = ctx.run_ui(raw4, |ui| {
            gui.focus_inline_edit(ui.ctx(), &d, lbl, None, false);
        });
        out4.textures_delta.clear();
        assert!(
            out4.platform_output.ime.is_some(),
            "focus_inline_edit must emit PlatformOutput::ime on the opening frame"
        );
        let mut raw5 = egui::RawInput::default();
        raw5.screen_rect = Some(rect);
        raw5.events = vec![
            egui::Event::Ime(egui::ImeEvent::DeleteSurrounding {
                before_chars: 1,
                after_chars: 0,
            }),
            egui::Event::Ime(egui::ImeEvent::Commit("ey".into())),
        ];
        let mut inline_res = InlineEditResult::default();
        let mut out5 = ctx.run_ui(raw5, |ui| {
            inline_res = gui.inline_edit_keyboard(ui.ctx(), &d, lbl, false);
        });
        out5.textures_delta.clear();
        assert_eq!(inline_res.text.as_deref(), Some("Hey"));
        assert!(out5.platform_output.ime.is_some());
        gui.blur_inline_edit(lbl);
    }

    #[test]
    fn core_gui_button_receives_touch_tap_without_hover() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let core = d.find_child(root, "CoreGui").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui")));
        let sg = d.insert(core, InstanceBuilder::new("ScreenGui").with_name("PluginOverlay"));
        let btn = d.insert(
            sg,
            InstanceBuilder::new("TextButton")
                .with_name("NewAnim")
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 160), UDim::new(0.0, 44))))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40))))
                .with_property("Text", Variant::String("NEW ANIMATION".into())),
        );
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        gui.defer_screen_shapes = true;
        let tap_pos = Pos2::new(100.0, 60.0);
        let touch_dev = egui::TouchDeviceId(1);
        let touch_id = egui::TouchId(7);

        // Frame 1: touch-down without prior PointerMoved hover.
        let mut raw1 = egui::RawInput::default();
        raw1.screen_rect = Some(rect);
        raw1.events = vec![
            egui::Event::Touch {
                device_id: touch_dev,
                id: touch_id,
                phase: egui::TouchPhase::Start,
                pos: tap_pos,
                force: None,
            },
            egui::Event::PointerButton {
                pos: tap_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut took1 = false;
        let mut out1 = ctx.run_ui(raw1, |ui| {
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect,
                    store: &mut store,
                    doc_dir: None,
                    playing: false,
                    fixed_step: true,
                    roots: Roots::CoreGui,
                },
            );
            took1 = gui.input(ui.ctx(), &resp, rect);
            gui.flush_deferred_screen(&painter);
        });
        out1.textures_delta.clear();
        assert!(took1, "CoreGui button must take touch-down without hover");

        // Frame 2: touch-release (egui clears hover_pos on PointerGone/End).
        let mut raw2 = egui::RawInput::default();
        raw2.screen_rect = Some(rect);
        raw2.events = vec![
            egui::Event::Touch {
                device_id: touch_dev,
                id: touch_id,
                phase: egui::TouchPhase::End,
                pos: tap_pos,
                force: None,
            },
            egui::Event::PointerButton {
                pos: tap_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerGone,
        ];
        let mut took2 = false;
        let mut out2 = ctx.run_ui(raw2, |ui| {
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect,
                    store: &mut store,
                    doc_dir: None,
                    playing: false,
                    fixed_step: true,
                    roots: Roots::CoreGui,
                },
            );
            took2 = gui.input(ui.ctx(), &resp, rect);
            gui.flush_deferred_screen(&painter);
        });
        out2.textures_delta.clear();
        assert!(took2, "CoreGui button must take touch-release without hover");
        let fired: Vec<&str> = gui
            .events
            .iter()
            .filter_map(|e| match e {
                GuiEvent::Fire(r, name, _) if *r == btn => Some(*name),
                _ => None,
            })
            .collect();
        assert!(fired.contains(&"MouseButton1Down"), "expected MouseButton1Down, got {fired:?}");
        assert!(fired.contains(&"MouseButton1Click"), "expected MouseButton1Click, got {fired:?}");
        assert!(fired.contains(&"Activated"), "expected Activated, got {fired:?}");
    }

    #[test]
    fn core_gui_tap_passes_through_joystick_overlay_layer() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
        let sg = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("F3XPanel"));
        let btn = d.insert(
            sg,
            InstanceBuilder::new("TextButton")
                .with_name("LocalBtn")
                .with_property("BackgroundTransparency", Variant::Float32(1.0))
                .with_property("Text", Variant::String(String::new()))
                .with_property("Position", Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                    rbx_dom_weak::types::UDim::new(0.0, 60),
                    rbx_dom_weak::types::UDim::new(0.0, 260),
                )))
                .with_property("Size", Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                    rbx_dom_weak::types::UDim::new(0.0, 80),
                    rbx_dom_weak::types::UDim::new(0.0, 32),
                ))),
        );
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        let joy_id = egui::Id::new("edit_fly_joystick_area");
        gui.pass_through_layers.push(egui::LayerId::new(egui::Order::Middle, joy_id));
        let mut store = AssetStore::default();
        let cam = rustudio_render::camera::Camera::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 480.0));
        let tap_pos = Pos2::new(90.0, 275.0);
        let ctx = egui::Context::default();
        let touch_dev = egui::TouchDeviceId(1);
        let touch_id = egui::TouchId(7);

        // Frame 0: paint both the CoreGui button and an Order::Middle overlay area covering it.
        let mut raw0 = egui::RawInput::default();
        raw0.screen_rect = Some(rect);
        let mut out0 = ctx.run_ui(raw0, |ui| {
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None, doc: &d, cam: &cam, rect,
                store: &mut store, doc_dir: None, playing: false,
                fixed_step: true, roots: Roots::CoreGui,
            });
            let _ = gui.input(ui.ctx(), &resp, rect);
            egui::Area::new(joy_id)
                .order(egui::Order::Middle)
                .fixed_pos(Pos2::new(0.0, 200.0))
                .show(ui.ctx(), |ui| {
                    let _ = ui.allocate_exact_size(egui::vec2(260.0, 260.0), egui::Sense::click_and_drag());
                });
        });
        out0.textures_delta.clear();
        assert_eq!(gui.core_hit_at(tap_pos), Some(btn), "core_hit_at must find transparent TextButton");

        // A full-screen non-active ViewportFrame overlay in CoreGui (like Brushtool 2.1's
        // brush preview) must NOT block clicks or report over_gui via core_hit_at.
        let vf = d.dom.insert(
            sg,
            InstanceBuilder::new("ViewportFrame")
                .with_name("BrushPreviewOverlay")
                .with_property("Active", Variant::Bool(false))
                .with_property("BackgroundTransparency", Variant::Float32(1.0))
                .with_property(
                    "Size",
                    Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                        rbx_dom_weak::types::UDim::new(1.0, 0),
                        rbx_dom_weak::types::UDim::new(1.0, 0),
                    )),
                ),
        );
        let _part = d.dom.insert(vf, InstanceBuilder::new("Part").with_name("Ring"));
        gui.vf_tex.insert(vf, (egui::TextureId::Managed(1), [800, 480]));
        let mut raw_vf = egui::RawInput::default();
        raw_vf.screen_rect = Some(rect);
        let mut out_vf = ctx.run_ui(raw_vf, |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect,
                    store: &mut store,
                    doc_dir: None,
                    playing: false,
                    fixed_step: true,
                    roots: Roots::CoreGui,
                },
            );
        });
        out_vf.textures_delta.clear();
        assert_eq!(
            gui.core_hit_at(Pos2::new(400.0, 240.0)),
            None,
            "non-Active full-screen CoreGui ViewportFrame must pass clicks through to PluginMouse"
        );
        assert_eq!(
            gui.core_hit_at(tap_pos),
            Some(btn),
            "TextButton underneath non-Active ViewportFrame must still hit core_hit_at"
        );

        // Frame 1: touch-down on the F3X button while previous frame's Middle overlay still covers tap_pos.
        let mut raw1 = egui::RawInput::default();
        raw1.screen_rect = Some(rect);
        raw1.events = vec![
            egui::Event::Touch { device_id: touch_dev, id: touch_id, phase: egui::TouchPhase::Start, pos: tap_pos, force: None },
            egui::Event::PointerButton { pos: tap_pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
        ];
        let mut took1 = false;
        let mut out1 = ctx.run_ui(raw1, |ui| {
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None, doc: &d, cam: &cam, rect,
                store: &mut store, doc_dir: None, playing: false,
                fixed_step: true, roots: Roots::CoreGui,
            });
            took1 = gui.input(ui.ctx(), &resp, rect);
        });
        out1.textures_delta.clear();
        assert!(took1, "CoreGui button tap must pass through idle joystick overlay layer on frame 1");
    }
}

/// Translates `egui::Event::Text` / `egui::Event::Ime(ImeEvent::Commit)` into
/// `TextBox` edit actions.
///
/// Software keyboards and IMEs (notably iOS/iPadOS UIKit `insertText("\n")`,
/// mobile Web Safari `text_agent`, and CJK/dictation IMEs) often deliver the
/// Return key as a `\n` or `\r` inside a `Text` or `ImeEvent::Commit` event
/// rather than a `Key::Enter` press:
/// - For single-line boxes (`!multi_line`), insert any printable text before
///   the line break and emit `EditAction::Enter` (unless `saw_enter_key` is
///   already set for this frame, avoiding double-submission on desktop).
/// - For multi-line boxes (`multi_line`), normalize `\r\n` / `\r` to `\n`,
///   skipping a pure-newline commit when paired with a `Key::Enter` press in
///   the same frame so desktop doesn't insert two newlines.
fn push_text_or_commit_actions(
    s: &str,
    multi_line: bool,
    saw_enter_key: bool,
    actions: &mut Vec<textbox::EditAction>,
) {
    if !multi_line {
        let mut clean = String::new();
        let mut saw_newline = false;
        for c in s.chars() {
            if c == '\n' || c == '\r' {
                saw_newline = true;
                break;
            }
            // Drop ASCII control characters (Ctrl+A/C/X/V on some platforms send \x01/\x03/\x18/\x16).
            if !c.is_control() || c == '\t' {
                clean.push(c);
            }
        }
        if !clean.is_empty() {
            actions.push(textbox::EditAction::InsertText(clean));
        }
        if saw_newline && !saw_enter_key {
            actions.push(textbox::EditAction::Enter);
        }
        return;
    }

    if saw_enter_key && !s.is_empty() && s.chars().all(|c| c == '\n' || c == '\r') {
        return;
    }
    let mut clean = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            clean.push('\n');
        } else if !c.is_control() || c == '\t' || c == '\n' {
            clean.push(c);
        }
    }
    if !clean.is_empty() {
        actions.push(textbox::EditAction::InsertText(clean));
    }
}

#[cfg(test)]
mod image_waiter_tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    /// A GUI drawn without an image is kept until that image lands, then
    /// walked again; one still decoding keeps waiting.
    #[test]
    fn a_gui_waiting_on_an_image_is_walked_again_when_it_lands() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let g = d.insert(root, InstanceBuilder::new("ScreenGui"));
        let label = d.insert(g, InstanceBuilder::new("ImageLabel"));
        let mut gui = Gui::default();
        let mut store = AssetStore::default();
        for id in ["rbxassetid://1", "rbxassetid://2"] {
            gui.image_waiters.insert(id.into(), vec![(g, label)]);
            gui.images_decoding.insert(id.into());
        }
        gui.wake_image_waiters(&d, &mut store, None);
        assert_eq!(gui.image_waiters.len(), 2, "nothing landed yet");
        gui.images_decoding.remove("rbxassetid://1");
        gui.images.insert("rbxassetid://1".into(), Img::Failed);
        gui.wake_image_waiters(&d, &mut store, None);
        assert!(!gui.image_waiters.contains_key("rbxassetid://1"));
        assert!(gui.image_waiters.contains_key("rbxassetid://2"));
    }

    #[test]
    fn text_or_commit_newline_submits_single_line_and_deduplicates_enter() {
        // Pure newline / CR / CRLF submits a single-line TextBox.
        for raw in ["\n", "\r", "\r\n"] {
            let mut acts = Vec::new();
            push_text_or_commit_actions(raw, false, false, &mut acts);
            assert_eq!(acts, vec![textbox::EditAction::Enter], "raw={raw:?}");
        }

        // Combined text + newline inserts text first, then submits.
        let mut acts = Vec::new();
        push_text_or_commit_actions("hello\n", false, false, &mut acts);
        assert_eq!(
            acts,
            vec![
                textbox::EditAction::InsertText("hello".into()),
                textbox::EditAction::Enter,
            ]
        );

        // When Key::Enter is already present in the same frame, don't double-submit.
        let mut acts = Vec::new();
        push_text_or_commit_actions("\n", false, true, &mut acts);
        assert!(acts.is_empty(), "must not duplicate Key::Enter: {acts:?}");

        let mut acts = Vec::new();
        push_text_or_commit_actions("hello\n", false, true, &mut acts);
        assert_eq!(acts, vec![textbox::EditAction::InsertText("hello".into())]);

        // Multi-line normalizes \r\n and \r to \n and skips pure-newline duplicate with Key::Enter.
        let mut acts = Vec::new();
        push_text_or_commit_actions("a\r\nb\rc", true, false, &mut acts);
        assert_eq!(acts, vec![textbox::EditAction::InsertText("a\nb\nc".into())]);

        let mut acts = Vec::new();
        push_text_or_commit_actions("\r\n", true, true, &mut acts);
        assert!(acts.is_empty(), "multi-line pure newline with Key::Enter must not double-insert");
    }

    /// End-to-end regression test for iOS/iPadOS software keyboard Return:
    /// `Event::Text("\n")`, `Event::Text("\r")`, `Event::Ime(Commit("\n"))`,
    /// and `Event::Text("hello\n")` must submit single-line TextBoxes (emitting
    /// FocusLost with `enter = true` and keyboard Return InputObject), never
    /// double-fire when paired with `Key::Enter`, preserve `MultiLine = true`
    /// newline insertion, and submit Edit-mode inline edits.
    #[test]
    fn ios_virtual_keyboard_return_submits_single_line_textbox_and_chat() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d
            .find_child(root, "CoreGui")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        let sg = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("ExperienceChat"));
        let tb = d.insert(
            sg,
            InstanceBuilder::new("TextBox")
                .with_name("ChatBox")
                .with_property("MultiLine", Variant::Bool(false))
                .with_property("Text", Variant::String("hello".into())),
        );
        let tb_multi = d.insert(
            sg,
            InstanceBuilder::new("TextBox")
                .with_name("MultiBox")
                .with_property("MultiLine", Variant::Bool(true))
                .with_property("Text", Variant::String("line1".into())),
        );
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(480.0, 320.0));
        let ctx = egui::Context::default();

        // Helper: focus `target`, send `events`, return (focus_events_for_target, last_text_update, still_focused).
        let run_case = |d: &mut Document, target: Ref, initial: &str, events: Vec<egui::Event>| {
            if let Some(inst) = d.dom.get_by_ref_mut(target) {
                inst.properties.insert(rbx_dom_weak::ustr("Text"), Variant::String(initial.into()));
            }
            let mut gui = Gui::default();
            gui.focus = Some(target);
            gui.tb_cursor = (initial.len() + 1) as i32;
            gui.tb_sel = -1;
            {
                let mut sh = super::share();
                sh.focus_events.retain(|e| e.0 != target);
                sh.focus = Some(target);
            }
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(rect);
            raw.events = events;
            let mut out = ctx.run_ui(raw, |ui| {
                assert!(gui.keyboard(ui.ctx(), d));
            });
            out.textures_delta.clear();
            let last_text = std::mem::take(&mut gui.events).into_iter().rev().find_map(|e| match e {
                GuiEvent::TextBoxUpdate { r, text: Some(t), .. } if r == target => Some(t),
                _ => None,
            });
            let focus_evs = std::mem::take(&mut gui.test_focus_events);
            (focus_evs, last_text, gui.focus.is_some())
        };

        // 1. iOS/web Event::Text("\n") on single-line chat box with "hello".
        let (evs, _, still) = run_case(&mut d, tb, "hello", vec![egui::Event::Text("\n".into())]);
        assert!(!still, "single-line TextBox must lose focus on Text(\"\\n\")");
        assert_eq!(evs, vec![(tb, false, true, Some((0, 0.0, 0.0)))]);

        // 2. Event::Ime(Commit("\n")) submits single-line chat box.
        let (evs, _, still) = run_case(
            &mut d,
            tb,
            "hello",
            vec![egui::Event::Ime(egui::ImeEvent::Commit("\n".into()))],
        );
        assert!(!still, "single-line TextBox must lose focus on Ime::Commit(\"\\n\")");
        assert_eq!(evs, vec![(tb, false, true, Some((0, 0.0, 0.0)))]);

        // 3. Combined IME commit "hello\n" updates text to "hello" AND submits.
        let (evs, text, still) = run_case(
            &mut d,
            tb,
            "",
            vec![egui::Event::Ime(egui::ImeEvent::Commit("hello\n".into()))],
        );
        assert!(!still);
        assert_eq!(text.as_deref(), Some("hello"));
        assert_eq!(evs, vec![(tb, false, true, Some((0, 0.0, 0.0)))]);

        // 4. Desktop sending both Key::Enter and Text("\n") fires FocusLost exactly once.
        let (evs, _, still) = run_case(
            &mut d,
            tb,
            "hello",
            vec![
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Text("\n".into()),
            ],
        );
        assert!(!still);
        assert_eq!(evs.len(), 1, "must fire FocusLost exactly once when both Key::Enter and Text(\"\\n\") arrive");
        assert_eq!(evs[0], (tb, false, true, Some((0, 0.0, 0.0))));

        // 5. MultiLine TextBox inserts '\n' and stays focused.
        let (evs, text, still) = run_case(
            &mut d,
            tb_multi,
            "line1",
            vec![egui::Event::Ime(egui::ImeEvent::Commit("\r\n".into()))],
        );
        assert!(still, "MultiLine TextBox must stay focused on newline commit");
        assert!(evs.is_empty());
        assert_eq!(text.as_deref(), Some("line1\n"));

        // 6. Edit-mode inline_edit_keyboard submits single-line on Text("title\n").
        let lbl = d.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_name("Lbl")
                .with_property("Text", Variant::String(String::new())),
        );
        let mut gui = Gui::default();
        let mut raw_f = egui::RawInput::default();
        raw_f.screen_rect = Some(rect);
        let mut out_f = ctx.run_ui(raw_f, |ui| {
            gui.focus_inline_edit(ui.ctx(), &d, lbl, None, false);
        });
        out_f.textures_delta.clear();
        let mut raw_e = egui::RawInput::default();
        raw_e.screen_rect = Some(rect);
        raw_e.events = vec![egui::Event::Text("title\n".into())];
        let mut inline_res = InlineEditResult::default();
        let mut out_e = ctx.run_ui(raw_e, |ui| {
            inline_res = gui.inline_edit_keyboard(ui.ctx(), &d, lbl, false);
        });
        out_e.textures_delta.clear();
        assert_eq!(inline_res.text.as_deref(), Some("title"));
        assert_eq!(inline_res.finish, Some(true));
        gui.blur_inline_edit(lbl);
    }

    #[test]
    fn touch_drags_draggable_slot_inside_scrolling_frame() {
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        let sf = Ref::new();
        let slot = Ref::new();
        let sf_rect = Rect::from_min_max(Pos2::new(100.0, 100.0), Pos2::new(400.0, 300.0));
        let slot_rect = Rect::from_min_max(Pos2::new(120.0, 120.0), Pos2::new(180.0, 180.0));
        let quad = |r: Rect| [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
        gui.hits = vec![
            Hit {
                r: sf,
                quad: quad(sf_rect),
                clip: None,
                corner: [0.0; 4],
                local_rect: sf_rect,
                inv_aff: None,
                button: false,
                textbox: false,
                sink: true,
                scrolling: true,
                scroll_left: false,
                scroll_thickness: 12.0,
                page_layout: None,
                drag: false,
                painted: true,
            },
            Hit {
                r: slot,
                quad: quad(slot_rect),
                clip: Some(quad(sf_rect)),
                corner: [0.0; 4],
                local_rect: slot_rect,
                inv_aff: None,
                button: true,
                textbox: false,
                sink: true,
                scrolling: false,
                scroll_left: false,
                scroll_thickness: 0.0,
                page_layout: None,
                drag: true,
                painted: true,
            },
        ];

        let ctx = egui::Context::default();
        let view = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 600.0));
        {
            let mut sh = super::share();
            sh.drags.clear();
            sh.touch_dragging = false;
        }

        // Finger down on the Draggable inventory slot inside ScrollingFrame.
        let r0 = gui.input_touches(&ctx, view, &[(7, 0, Pos2::new(150.0, 150.0))]);
        assert_eq!(r0, vec![(7, true)]);
        assert!(super::share().touch_dragging);

        // Drag slot out of inventory down to hotbar.
        let r1 = gui.input_touches(&ctx, view, &[(7, 1, Pos2::new(260.0, 520.0))]);
        assert_eq!(r1, vec![(7, true)]);
        assert!(super::share().touch_dragging);

        // Release slot on hotbar.
        let r2 = gui.input_touches(&ctx, view, &[(7, 2, Pos2::new(260.0, 520.0))]);
        assert_eq!(r2, vec![(7, true)]);
        assert!(!super::share().touch_dragging);

        let drags = std::mem::take(&mut super::share().drags);
        assert_eq!(
            drags,
            vec![
                (slot, 0, 150.0, 150.0),
                (slot, 1, 260.0, 520.0),
                (slot, 2, 260.0, 520.0),
            ],
            "touch drag must emit begin/move/end into share().drags"
        );
        // Must NOT have scrolled the parent ScrollingFrame or fired a click after dragging.
        assert!(
            !gui.events.iter().any(|e| matches!(e, GuiEvent::TouchScroll(..))),
            "dragging a Draggable slot must not steal gesture for ScrollingFrame touch scroll"
        );
        assert!(
            !gui.events
                .iter()
                .any(|e| matches!(e, GuiEvent::Fire(_, "MouseButton1Click" | "Activated", _))),
            "dragging past slop must not fire MouseButton1Click / Activated on release"
        );

        // Zero-movement tap on a Draggable = true slot (e.g. tapping an expanded
        // Backpack inventory slot to equip it, or double-tapping to move to hotbar)
        // must emit DragBegin + DragStopped AND fire MouseButton1Click / Activated
        // when the finger did not drag past slop.
        gui.events.clear();
        let _ = gui.input_touches(&ctx, view, &[(8, 0, Pos2::new(150.0, 150.0))]);
        let _ = gui.input_touches(&ctx, view, &[(8, 2, Pos2::new(150.0, 150.0))]);
        let tap_drags = std::mem::take(&mut super::share().drags);
        assert_eq!(tap_drags, vec![(slot, 0, 150.0, 150.0), (slot, 2, 150.0, 150.0)]);
        assert!(
            gui.events
                .iter()
                .any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Click", _) if *r == slot)),
            "stationary tap on a Draggable GuiButton must fire MouseButton1Click"
        );
        assert!(
            gui.events
                .iter()
                .any(|e| matches!(e, GuiEvent::Fire(r, "Activated", _) if *r == slot)),
            "stationary tap on a Draggable GuiButton must fire Activated"
        );
        assert!(
            gui.events.iter().any(|e| matches!(e, GuiEvent::Fire(r, "TouchTap", _) if *r == slot)),
            "stationary touch tap must still fire GuiObject.TouchTap"
        );
    }

    #[test]
    fn global_zindex_preserves_dom_order_for_equal_zindex_descendants() {
        use rbx_dom_weak::{InstanceBuilder, types::{Enum, UDim, UDim2, Variant}};
        use rustudio_render::camera::Camera;
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d
            .find_child(root, "Players")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        d.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(lp));
        let pg = d.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        // Global ZIndexBehavior (0): DragBar (ZIndex=5) comes BEFORE Container (ZIndex=1)
        // which holds CloseButton (ZIndex=5). In DOM order, CloseButton is after DragBar
        // with the same ZIndex, so CloseButton must hit-test on top of DragBar.
        let sg = d.insert(
            pg,
            InstanceBuilder::new("ScreenGui")
                .with_name("AdminWindow")
                .with_property("IgnoreGuiInset", Variant::Bool(true))
                .with_property("ZIndexBehavior", Variant::Enum(Enum::from_u32(0))),
        );
        let drag_bar = d.insert(
            sg,
            InstanceBuilder::new("TextButton")
                .with_name("DragBar")
                .with_property("ZIndex", Variant::Int32(5))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 30)))),
        );
        let container = d.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("Controls")
                .with_property("ZIndex", Variant::Int32(1))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 30)))),
        );
        let close_btn = d.insert(
            container,
            InstanceBuilder::new("TextButton")
                .with_name("Close")
                .with_property("ZIndex", Variant::Int32(5))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 170), UDim::new(0.0, 0))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 30), UDim::new(0.0, 30)))),
        );
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let cam = Camera::default();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        gui.sync_roots(&mut d);
        let mut store = rustudio_core::assets::AssetStore::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect,
                    store: &mut store,
                    doc_dir: None,
                    playing: true,
                    fixed_step: true,
                    roots: Roots::View,
                },
            );
        });
        out.textures_delta.clear();
        let click_pos = Pos2::new(190.0, 25.0);
        let _ = gui.input_touches(&ctx, rect, &[(1, 0, click_pos)]);
        let _ = gui.input_touches(&ctx, rect, &[(1, 2, click_pos)]);
        assert!(
            gui.events.iter().any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Click", _) if *r == close_btn)),
            "Close button inside lower-ZIndex container must win equal-ZIndex hit over earlier DragBar ({drag_bar:?}): {:?}",
            gui.events
        );
    }

    #[test]
    fn rounded_corner_hit_test_excludes_transparent_corners() {
        use rbx_dom_weak::{InstanceBuilder, types::{UDim, UDim2, Variant}};
        use rustudio_render::camera::Camera;
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d
            .find_child(root, "Players")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        d.dom.get_by_ref_mut(players).unwrap().properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        let pg = d.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let sg = d.insert(
            pg,
            InstanceBuilder::new("ScreenGui")
                .with_property("IgnoreGuiInset", Variant::Bool(true)),
        );
        let btn = d.insert(
            sg,
            InstanceBuilder::new("TextButton")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))),
        );
        d.insert(
            btn,
            InstanceBuilder::new("UICorner")
                .with_property("CornerRadius", Variant::UDim(UDim::new(0.5, 0))),
        );
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        let cam = Camera::default();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.input_inset = Some(0.0);
        gui.sync_roots(&mut d);
        let mut store = rustudio_core::assets::AssetStore::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(
                ui.ctx(),
                &painter,
                DrawIn {
                    render_state: None,
                    doc: &d,
                    cam: &cam,
                    rect,
                    store: &mut store,
                    doc_dir: None,
                    playing: true,
                    fixed_step: true,
                    roots: Roots::View,
                },
            );
        });
        out.textures_delta.clear();
        // Center (150, 150) is inside the circle; corner (102, 102) is outside the 50px radius circle!
        assert_eq!(gui.object_at(Pos2::new(150.0, 150.0)), Some(btn));
        assert_eq!(gui.object_at(Pos2::new(102.0, 102.0)), None);
    }

    #[test]
    fn surface_gui_max_distance_uses_closest_point_and_curved_shape() {
        use rbx_dom_weak::{InstanceBuilder, types::{CFrame, Enum, Matrix3, Variant, Vector3}};
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.insert(root, InstanceBuilder::new("Workspace"));
        let part = d.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(20.0, 4.0, 1.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
        );
        let sg = d.insert(
            part,
            InstanceBuilder::new("SurfaceGui")
                .with_property("MaxDistance", Variant::Float32(5.0))
                .with_property("Shape", Variant::Enum(Enum::from_u32(1)))
                .with_property("HorizontalCurvature", Variant::Float32(60.0)),
        );
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        let mut cam = Camera::default();
        // Near the right edge (x=9.5, z=-3.5): 3 studs from the face, >10 studs from center (0,0,-0.5).
        cam.pos = Vec3::new(9.5, 0.0, -3.5);
        let Some((Target::Surface { curvature_deg, .. }, _, _)) = spec.place(&d, &cam) else {
            panic!("wide SurfaceGui must stay visible when camera is within MaxDistance of the face edge");
        };
        assert!((curvature_deg - 60.0).abs() < 1e-3);
        // Farther than MaxDistance from the entire face: hidden.
        cam.pos = Vec3::new(9.5, 0.0, -8.0);
        assert!(spec.place(&d, &cam).is_none());
    }

    #[test]
    fn billboard_gui_model_obb_center_and_distance_limits() {
        use rbx_dom_weak::{InstanceBuilder, types::{CFrame, Matrix3, UDim, UDim2, Variant, Vector3}};
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.insert(root, InstanceBuilder::new("Workspace"));
        let mdl = d.insert(ws, InstanceBuilder::new("Model"));
        // 3 parts at x=0 and 1 big part at x=10: unweighted mean is x=2.5, OBB center is x=5.0.
        for _ in 0..3 {
            d.insert(
                mdl,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                    .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
            );
        }
        d.insert(
            mdl,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(10.0, 0.0, 0.0), Matrix3::identity())),
        );
        let bb = d.insert(
            mdl,
            InstanceBuilder::new("BillboardGui")
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(4.0, 0), UDim::new(2.0, 0))))
                .with_property("DistanceUpperLimit", Variant::Float32(10.0)),
        );
        let mut cam = Camera::default();
        cam.pos = Vec3::new(5.0, 0.0, 20.0);
        cam.yaw = 0.0;
        cam.pitch = 0.0;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let vp = cam.view_proj(rect);
        let mut centers = HashMap::new();
        let (Target::Billboard(_, p), canvas_clamped, _) = place_3d(&d, &cam, &vp, rect, bb, &mut centers).unwrap() else {
            panic!("expected Billboard");
        };
        assert!((p.x - 5.0).abs() < 1e-3, "Model BillboardGui must anchor at OBB center x=5, got {}", p.x);
        // With DistanceUpperLimit=10 at depth=20, rendered size matches depth=10 (2x larger than unclamped).
        d.dom.get_by_ref_mut(bb).unwrap().properties.insert(rbx_dom_weak::ustr("DistanceUpperLimit"), Variant::Float32(-1.0));
        let (_, canvas_unclamped, _) = place_3d(&d, &cam, &vp, rect, bb, &mut centers).unwrap();
        assert!(canvas_clamped[0] > canvas_unclamped[0] * 1.8, "clamped={canvas_clamped:?} unclamped={canvas_unclamped:?}");
    }

    #[test]
    fn input_touches_does_not_let_active_frame_above_button_steal_touch() {
        let mut gui = Gui::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let quad = [
            Pos2::new(100.0, 100.0),
            Pos2::new(200.0, 100.0),
            Pos2::new(200.0, 200.0),
            Pos2::new(100.0, 200.0),
        ];
        let prompt_btn = Ref::new();
        let thumb_frame = Ref::new();
        gui.hits.push(Hit {
            r: prompt_btn,
            quad,
            clip: None,
            corner: [0.0; 4],
            local_rect: Rect::NOTHING,
            inv_aff: None,
            button: true,
            textbox: false,
            sink: true,
            scrolling: false,
            scroll_left: false,
            scroll_thickness: 0.0,
            page_layout: None,
            drag: false,
            painted: true,
        });
        gui.hits.push(Hit {
            r: thumb_frame,
            quad,
            clip: None,
            corner: [0.0; 4],
            local_rect: Rect::NOTHING,
            inv_aff: None,
            button: false,
            textbox: false,
            sink: true,
            scrolling: false,
            scroll_left: false,
            scroll_thickness: 0.0,
            page_layout: None,
            drag: false,
            painted: true,
        });
        let ctx = egui::Context::default();
        let res = gui.input_touches(&ctx, rect, &[(1, 0, Pos2::new(150.0, 150.0))]);
        assert_eq!(res, vec![(1, true)]);
        let began_targets: Vec<Ref> = gui
            .events
            .iter()
            .filter_map(|e| match e {
                GuiEvent::Fire(r, "InputBegan", _) => Some(*r),
                _ => None,
            })
            .collect();
        assert!(began_targets.contains(&prompt_btn), "button must receive InputBegan");
        assert!(
            !began_targets.contains(&thumb_frame),
            "Active-only Frame above button must not steal InputBegan: {began_targets:?}"
        );
    }
}
