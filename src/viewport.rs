//! The 3D viewport tab: rendering, camera input, picking, selection boxes and
//! the move / scale / rotate gizmos.

use egui::{Color32, PointerButton, Pos2, Rect, Sense, Stroke, Vec2};
use glam::{Mat3, Mat4, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use crate::app::{Editor, Tool};
use rustudio_core::math::{snap, Xform};
use rustudio_core::mech;
use rustudio_render::render::LineVertex;
use rustudio_render::scene::{self, ScenePart};
use rustudio_engine::theme;

pub const AXIS_COLORS: [Color32; 3] = [
    Color32::from_rgb(232, 76, 61),
    Color32::from_rgb(98, 204, 92),
    Color32::from_rgb(66, 136, 240),
];
const HOVER_COLOR: Color32 = Color32::from_rgb(255, 214, 92);

fn selection_sig(sel: &[Ref]) -> (usize, u64) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sel.hash(&mut h);
    (sel.len(), h.finish())
}

/// A gizmo handle: which axis, which end, which tool.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Handle {
    pub tool: Tool,
    pub axis: usize,
    pub sign: f32,
}

#[derive(Debug, Clone)]
pub struct ExtraGizmoHandle {
    pub touch_id: egui::TouchId,
    pub handle: Handle,
    pub start_param: f32,
    pub last_angle: f32,
    pub turned: f32,
    pub start_ring_angle: f32,
    pub amount: f32,
    pub amount_base: f32,
    pub last_good: f32,
    pub last_pos: Pos2,
}

#[derive(Debug, Clone)]
pub struct GizmoDrag {
    undo_parts: Option<Vec<(Ref, Xform, Vec3)>>,
    undo_attachments: Option<Vec<(Ref, Xform, Xform)>>,
    undo_pivots: Option<Vec<crate::part_drag::PivotSnapshot>>,
    pivots: Vec<crate::part_drag::PivotSnapshot>,
    pub handle: Handle,
    origin: Vec3,
    axes: Mat3,
    start_param: f32,
    last_angle: f32,
    /// Accumulated screen-space turn in radians (unwrapped).
    turned: f32,
    /// Starting grab angle (radians) in the rotation ring's `(u, v)` plane.
    start_ring_angle: f32,
    center_px: Pos2,
    parts: Vec<(Ref, Xform, Vec3)>,
    /// Selected Attachments the drag turns too: (ref, world frame at the
    /// press, its parent's frame) — the parent turns a dragged world frame
    /// back into the attachment's local CFrame.
    attachments: Vec<(Ref, Xform, Xform)>,
    /// The applied amount (studs or degrees) for the status readout.
    pub amount: f32,
    /// Accumulated scale handle delta from prior modifier phases in this drag
    /// so the readout stays continuous when Alt/Ctrl are toggled mid-drag.
    amount_base: f32,
    /// Last `(symmetric, uniform)` modifier state applied during a Scale drag;
    /// toggling either rebases `parts`/`start_param` onto the live doc instead
    /// of resetting previously scaled axes or jumping the part's center.
    scale_mods: Option<(bool, bool)>,
    /// Collisions: the last amount that didn't overlap anything
    /// (`_lastGoodGeometricTransform`).
    last_good: f32,
    /// True if any primary or secondary handle in this drag was `Tool::Scale`,
    /// so `finish_drag` always records `Size` changes even if the Scale handle
    /// was released before a companion Move/Rotate handle.
    had_scale: bool,
    /// Touch ID driving the primary `handle` (`None` for mouse-driven drags).
    pub primary_touch: Option<egui::TouchId>,
    /// Last screen position of the primary handle pointer/finger.
    primary_last_pos: Pos2,
    /// Optional second handle dragged simultaneously by a second touch finger
    /// (e.g. both blue Scale handles at once, or two axes at once).
    pub extra: Option<ExtraGizmoHandle>,
    /// Physical mode (`DraggerMovementMode.Physical`) IK solver session for Move/Rotate handles.
    ik: Option<crate::part_drag::IkSession>,
    /// Original CFrames of all parts moved by IK (including pushed unanchored mechanisms).
    ik_originals: std::collections::HashMap<Ref, Variant>,
    /// Outsider joints broken / tracked at drag start (`PartMover._prepareJoints`).
    prepared_joints: crate::part_drag::PreparedDragJoints,
    /// Live Join Surfaces face highlights rendered during handle drag.
    pub joint_highlights: Vec<crate::part_drag::JointHighlight>,
    /// Studio `SoftSnapper` state for Move and Scale handles (`PartSnapEnabled`).
    pub soft_snapper: crate::part_drag::SoftSnapper,
    /// Rebased grid increment origin on Move/Scale handles: resets to the snapped
    /// distance whenever a Snap-to-Parts soft snap engages so subsequent grid steps
    /// advance in `move_inc` increments from the snapped position.
    snap_origin: f32,
    /// True once any drag motion actually modified a part or attachment.
    moved: bool,
}

/// Two-finger pinch-to-scale gesture in main editing (replaces pinch-to-zoom).
#[derive(Debug, Clone)]
pub struct PinchScaleDrag {
    pub touches: (egui::TouchId, egui::TouchId),
    pub pos: (Pos2, Pos2),
    pub start_dist: f32,
    pub start_center: Pos2,
    pub last_center: Pos2,
    /// True once finger separation changed enough to lock into uniform scaling.
    pub engaged: bool,
    /// True once parallel 2-finger movement locked into camera panning instead.
    pub locked_pan: bool,
    pub origin: Vec3,
    pub axes: Mat3,
    pub base_extent: f32,
    pub parts: Vec<(Ref, Xform, Vec3)>,
    pub(crate) pivots: Vec<crate::part_drag::PivotSnapshot>,
    pub last_good_factor: f32,
    pub current_factor: f32,
}

pub fn fly_boost_at(held: f32) -> f32 {
    let ticks = held * mech::FLY_TICK_HZ;
    if ticks <= mech::FLY_RAMP_AFTER_TICKS {
        return 1.0;
    }
    (ticks / mech::FLY_RAMP_TICKS_PER_STUD).min(mech::FLY_STEP_CAP) / mech::FLY_BASE_STEP
}

/// World-space axis-aligned bounds of a part.
pub fn part_aabb(p: &ScenePart) -> (Vec3, Vec3) {
    let h = p.size * 0.5;
    let r = p.xf.rot;
    let ext = Vec3::new(
        r.x_axis.x.abs() * h.x + r.y_axis.x.abs() * h.y + r.z_axis.x.abs() * h.z,
        r.x_axis.y.abs() * h.x + r.y_axis.y.abs() * h.y + r.z_axis.y.abs() * h.z,
        r.x_axis.z.abs() * h.x + r.y_axis.z.abs() * h.y + r.z_axis.z.abs() * h.z,
    );
    (p.xf.pos - ext, p.xf.pos + ext)
}

fn box_corners(xf: &Xform, size: Vec3) -> [Vec3; 8] {
    let h = size * 0.5;
    let mut out = [Vec3::ZERO; 8];
    for (i, o) in out.iter_mut().enumerate() {
        let l = Vec3::new(
            if i & 1 == 0 { -h.x } else { h.x },
            if i & 2 == 0 { -h.y } else { h.y },
            if i & 4 == 0 { -h.z } else { h.z },
        );
        *o = xf.pos + xf.rot * l;
    }
    out
}

const BOX_EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    (a + ab * t - p).length()
}

/// Hit-tests a Move arrow from shaft start `a` to shaft end `b` (with a 24 px
/// arrowhead extending past `b`). Rejects points behind `a` so arrows never
/// bleed inward into the part's center free-drag zone, uses a tight perpendicular
/// radius on the 6 px shaft, and keeps a generous grab radius on the arrowhead.
fn move_handle_hit(a: Pos2, b: Pos2, p: Pos2, shaft_hit_px: f32, head_hit_px: f32) -> Option<f32> {
    let ab = b - a;
    let len = ab.length();
    if len < 1e-3 {
        return None;
    }
    let dir = ab / len;
    let rel = p - a;
    let along = rel.dot(dir);
    if along < 0.0 {
        return None;
    }
    let head_tip = b + dir * 24.0;
    let head_d = dist_to_segment(p, b, head_tip);
    if head_d < head_hit_px {
        let perp = (rel - dir * along).length();
        return Some(if along <= len { perp.min(head_d) } else { head_d });
    }
    if along <= len {
        let perp = (rel - dir * along).length();
        if perp < shaft_hit_px {
            return Some(perp);
        }
    }
    None
}

const MARQUEE_GRID_COLS: usize = 32;
const MARQUEE_GRID_ROWS: usize = 32;
const MARQUEE_GRID_CELLS: usize = MARQUEE_GRID_COLS * MARQUEE_GRID_ROWS;

#[derive(Clone, Copy)]
struct MarqueeScreenPoint {
    x: f32,
    y: f32,
    target: Ref,
}

/// 2D uniform screen-space grid of projected marquee targets, rebuilt only
/// when the camera, viewport rect, or world-space target list changes.
struct MarqueeScreenGrid {
    key: Option<(u64, [u32; 4], [u32; 16])>,
    rect: Rect,
    inv_w: f32,
    inv_h: f32,
    /// CSR offsets into `points` (`MARQUEE_GRID_CELLS + 1` entries when built).
    cell_offsets: Vec<u32>,
    points: Vec<MarqueeScreenPoint>,
    /// Points in front of the camera that projected outside `rect`.
    offscreen: Vec<MarqueeScreenPoint>,
    /// Scratch buffer reused across grid rebuilds.
    build_tmp: Vec<(u16, MarqueeScreenPoint)>,
}

impl Default for MarqueeScreenGrid {
    fn default() -> Self {
        Self {
            key: None,
            rect: Rect::NOTHING,
            inv_w: 0.0,
            inv_h: 0.0,
            cell_offsets: Vec::new(),
            points: Vec::new(),
            offscreen: Vec::new(),
            build_tmp: Vec::new(),
        }
    }
}

/// World-space targets and cached 2D screen-space spatial index for box selection.
#[derive(Default)]
pub(crate) struct MarqueeCentres {
    doc_id: u64,
    journal: u64,
    show_constraints: bool,
    valid: bool,
    generation: u64,
    targets: Vec<(Ref, Vec3)>,
    grid: MarqueeScreenGrid,
    /// Cached hash set of `marquee_base` for Shift/Ctrl-extended box selection.
    base_set: rustc_hash::FxHashSet<Ref>,
    /// Reusable query scratch buffer to avoid allocating a `Vec<Ref>` every move.
    scratch: Vec<Ref>,
    /// Last live-drag query `(area_bits, rect_bits, vp_bits, centres_gen)` to skip
    /// redundant work when the pointer and camera haven't moved.
    last_live_query: Option<([u32; 4], [u32; 4], [u32; 16], u64)>,
}

impl MarqueeCentres {
    pub(crate) fn begin_drag(&mut self, base: &[Ref]) {
        self.base_set.clear();
        if !base.is_empty() {
            self.base_set.reserve(base.len());
            self.base_set.extend(base.iter().copied());
        }
        self.last_live_query = None;
    }

    pub(crate) fn clear_live_query(&mut self) {
        self.last_live_query = None;
    }
}

fn query_marquee_grid(
    g: &MarqueeScreenGrid,
    area: Rect,
    base: &[Ref],
    base_set: &rustc_hash::FxHashSet<Ref>,
    out: &mut Vec<Ref>,
) {
    out.clear();
    out.extend_from_slice(base);
    let has_base = !base_set.is_empty();
    let x0 = area.min.x;
    let x1 = area.max.x;
    let y0 = area.min.y;
    let y1 = area.max.y;
    if g.cell_offsets.len() == MARQUEE_GRID_CELLS + 1
        && x1 >= g.rect.min.x
        && x0 <= g.rect.max.x
        && y1 >= g.rect.min.y
        && y0 <= g.rect.max.y
    {
        let cx0 = (((x0 - g.rect.min.x).max(0.0) * g.inv_w) as usize).min(MARQUEE_GRID_COLS - 1);
        let cx1 = (((x1 - g.rect.min.x).max(0.0) * g.inv_w) as usize).min(MARQUEE_GRID_COLS - 1);
        let cy0 = (((y0 - g.rect.min.y).max(0.0) * g.inv_h) as usize).min(MARQUEE_GRID_ROWS - 1);
        let cy1 = (((y1 - g.rect.min.y).max(0.0) * g.inv_h) as usize).min(MARQUEE_GRID_ROWS - 1);
        for cy in cy0..=cy1 {
            let row_base = cy * MARQUEE_GRID_COLS;
            let y_interior = cy > cy0 && cy < cy1;
            for cx in cx0..=cx1 {
                let cell = row_base + cx;
                let start = g.cell_offsets[cell] as usize;
                let end = g.cell_offsets[cell + 1] as usize;
                if start == end {
                    continue;
                }
                let slice = &g.points[start..end];
                if y_interior && cx > cx0 && cx < cx1 {
                    if !has_base {
                        out.extend(slice.iter().map(|p| p.target));
                    } else {
                        for p in slice {
                            if !base_set.contains(&p.target) {
                                out.push(p.target);
                            }
                        }
                    }
                } else if !has_base {
                    for p in slice {
                        if p.x >= x0 && p.x <= x1 && p.y >= y0 && p.y <= y1 {
                            out.push(p.target);
                        }
                    }
                } else {
                    for p in slice {
                        if p.x >= x0
                            && p.x <= x1
                            && p.y >= y0
                            && p.y <= y1
                            && !base_set.contains(&p.target)
                        {
                            out.push(p.target);
                        }
                    }
                }
            }
        }
    }
    if !g.offscreen.is_empty()
        && (x0 < g.rect.min.x || x1 > g.rect.max.x || y0 < g.rect.min.y || y1 > g.rect.max.y)
    {
        if !has_base {
            for p in &g.offscreen {
                if p.x >= x0 && p.x <= x1 && p.y >= y0 && p.y <= y1 {
                    out.push(p.target);
                }
            }
        } else {
            for p in &g.offscreen {
                if p.x >= x0
                    && p.x <= x1
                    && p.y >= y0
                    && p.y <= y1
                    && !base_set.contains(&p.target)
                {
                    out.push(p.target);
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct HoverPick {
    key: Option<HoverKey>,
    hit: Option<Ref>,
}

/// A pickable 3D adornment marker drawn in the current frame (Attachment,
/// Bone, Constraint, or Weld link), tested in `Editor::pick`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum AdornPick {
    Sphere { r: Ref, center: Vec3, radius: f32, always_on_top: bool },
    Segment { r: Ref, a: Vec3, b: Vec3, radius: f32, always_on_top: bool },
}

impl AdornPick {
    fn target(self) -> Ref {
        match self {
            AdornPick::Sphere { r, .. } | AdornPick::Segment { r, .. } => r,
        }
    }

    fn always_on_top(self) -> bool {
        match self {
            AdornPick::Sphere { always_on_top, .. } | AdornPick::Segment { always_on_top, .. } => always_on_top,
        }
    }

    fn ray_hit(self, ray: &rustudio_core::math::Ray) -> Option<f32> {
        match self {
            AdornPick::Sphere { center, radius, .. } => {
                let oc = center - ray.origin;
                let along = oc.dot(ray.dir);
                if along < 0.0 {
                    return None;
                }
                let scale = (along * 0.014).clamp(1.0, 3.0);
                let r = radius * scale;
                let dist_sq = oc.length_squared() - along * along;
                if dist_sq <= r * r {
                    Some((along - (r * r - dist_sq).max(0.0).sqrt()).max(0.0))
                } else {
                    None
                }
            }
            AdornPick::Segment { a, b, radius, .. } => {
                let u = ray.dir;
                let v = b - a;
                let w0 = ray.origin - a;
                let c = v.dot(v);
                let (t, s) = if c < 1e-8 {
                    ((-w0.dot(u)).max(0.0), 0.0)
                } else {
                    let b_uv = u.dot(v);
                    let d_uw = u.dot(w0);
                    let e_vw = v.dot(w0);
                    let denom = c - b_uv * b_uv;
                    let (mut t, mut s) = if denom.abs() > 1e-6 {
                        ((b_uv * e_vw - c * d_uw) / denom, (e_vw - b_uv * d_uw) / denom)
                    } else {
                        (0.0, (e_vw / c).clamp(0.0, 1.0))
                    };
                    if s < 0.0 {
                        s = 0.0;
                        t = (-d_uw).max(0.0);
                    } else if s > 1.0 {
                        s = 1.0;
                        t = (b_uv - d_uw).max(0.0);
                    } else if t < 0.0 {
                        t = 0.0;
                        s = (e_vw / c).clamp(0.0, 1.0);
                    }
                    (t, s)
                };
                if t < 0.0 {
                    return None;
                }
                // Compute distance relative to `a` (`w0 = ray.origin - a`) to avoid
                // world-space add-before-subtract cancellation far from the origin.
                let diff = w0 + u * t - v * s;
                let scale = (t * 0.014).clamp(1.0, 3.0);
                let r = radius * scale;
                (diff.length_squared() <= r * r).then_some(t)
            }
        }
    }
}

/// Workspace attachments, bones, constraints, and rigid welds cached by
/// document revision so `collect_attachment_gizmos` walks the DOM only on edits.
#[derive(Default)]
pub(crate) struct VisibleAttachments {
    tree_key: Option<(u64, u64)>,
    prop_key: Option<(u64, u64)>,
    visible_attachments: Vec<Ref>,
    all_attachments: Vec<Ref>,
    bones: Vec<Ref>,
    constraints: Vec<Ref>,
    welds: Vec<Ref>,
}

#[derive(PartialEq)]
struct HoverKey {
    doc: u64,
    journal: u64,
    rect: Rect,
    point: Pos2,
    view_proj: Mat4,
    raw: bool,
    lock_tool: bool,
    show_welds: bool,
    show_constraint_details: bool,
    draw_constraints_on_top: bool,
}

fn enter_obb_normal(
    ray: &rustudio_core::math::Ray,
    xf: &Xform,
    size: Vec3,
) -> Option<(f32, Vec3)> {
    let t = ray.enter_obb(xf, size)?;
    let inv = xf.rot.transpose();
    let local = inv * (ray.origin - xf.pos) + (inv * ray.dir) * t;
    let half = (size * 0.5).max(Vec3::splat(1e-6));
    let i = (0..3)
        .max_by(|a, b| (local[*a].abs() / half[*a]).total_cmp(&(local[*b].abs() / half[*b])))
        .unwrap_or(1);
    let n = xf.rot.col(i) * local[i].signum();
    Some((t, n))
}

/// Exact raycast against a `ScenePart`'s true geometry (matching Studio's viewport
/// picking: exact Wedge, CornerWedge, Ball, Cylinder, and loaded MeshPart/Union BVH
/// instead of a full bounding box). Returns `(distance, world_normal)`.
pub(crate) fn ray_scene_part(
    doc: &rustudio_core::doc::Document,
    ray: &rustudio_core::math::Ray,
    sp: &rustudio_render::scene::ScenePart,
) -> Option<(f32, Vec3)> {
    let Some(class) = doc.class_of(sp.r) else {
        return enter_obb_normal(ray, &sp.xf, sp.size);
    };
    if class == "MeshPart" || class.ends_with("Operation") {
        let gxf = Xform {
            pos: sp.xf.pos + sp.xf.rot * sp.draw_offset,
            rot: sp.xf.rot,
        };
        ray.hit_obb(&gxf, sp.size)?;
        if let Some(bvh) = sp
            .mesh_asset
            .as_ref()
            .filter(|a| !a.id.is_empty())
            .and_then(|a| rustudio_core::mesh_bvh::for_mesh(&a.id))
        {
            let inv = gxf.rot.transpose();
            let size = sp.size.max(Vec3::splat(1e-4));
            let o = (inv * (ray.origin - gxf.pos)) / size;
            let dl = (inv * ray.dir) / size;
            let (t, n) = bvh.ray_normal(o, dl)?;
            let wn = (gxf.rot * (n / size)).normalize_or_zero();
            return Some((t, wn));
        }
        return enter_obb_normal(ray, &gxf, sp.size);
    }
    let kind = rustudio_physics::query_shapes::kind_of(doc, sp.r, &class);
    if kind != rustudio_physics::query_shapes::BOX {
        return rustudio_physics::query_shapes::ray_part(&sp.xf, sp.size, kind, ray.origin, ray.dir);
    }
    enter_obb_normal(ray, &sp.xf, sp.size)
}

impl Editor {
    /// All ScreenGui GuiObjects drawn under `p` in the edit view, topmost first.
    pub(crate) fn screen_guis_at(&self, p: Pos2) -> Vec<Ref> {
        if !self.ui.show_gui {
            return Vec::new();
        }
        let doc = &self.game.doc;
        self.game
            .gui
            .objects_at(p)
            .into_iter()
            .filter(|&r| {
                let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
                while let Some(a) = cur.filter(|a| a.is_some()) {
                    let Some(inst) = doc.dom.get_by_ref(a) else { return false };
                    if inst.class == "ScreenGui" {
                        return true;
                    }
                    cur = Some(inst.parent());
                }
                false
            })
            .collect()
    }

    /// The ScreenGui object drawn under `p` in the edit view, if the GUI is
    /// shown. ScreenGuis draw over world GUIs, so the topmost hit is a
    /// ScreenGui's whenever one is there.
    pub(crate) fn screen_gui_at(&self, p: Pos2) -> Option<Ref> {
        if !self.ui.show_gui {
            return None;
        }
        let r = self.game.gui.object_at(p)?;
        let doc = &self.game.doc;
        let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
        while let Some(a) = cur.filter(|a| a.is_some()) {
            let inst = doc.dom.get_by_ref(a)?;
            if inst.class == "ScreenGui" {
                return Some(r);
            }
            cur = Some(inst.parent());
        }
        None
    }

    /// Fly speed multiplier over the base step, Studio's rule:
    /// the base step until 120 ticks held, then ticks / 240 studs, capped at 15
    /// (×30 base, reached after about 25 s).
    pub fn fly_boost(&self) -> f32 {
        fly_boost_at(self.fly_held)
    }

    /// Exact raycast against a `ScenePart`'s true geometry (Block, Ball, Cylinder,
    /// Wedge, CornerWedge, or loaded MeshPart/Union BVH), returning `(distance, world_normal)`.
    pub(crate) fn ray_part(
        &self,
        ray: &rustudio_core::math::Ray,
        sp: &rustudio_render::scene::ScenePart,
    ) -> Option<(f32, Vec3)> {
        ray_scene_part(&self.game.doc, ray, sp)
    }

    /// Distance along a ray to the nearest visible part (locked ones count).
    pub fn ray_distance(&self, ray: &rustudio_core::math::Ray) -> Option<f32> {
        let mut best = f32::INFINITY;
        self.game.scene.raycast_candidates(ray.origin, ray.dir, best, |_idx, sp, max_t| {
            if sp.draw.alpha <= 0.02 {
                return max_t;
            }
            if let Some((t, _)) = self.ray_part(ray, sp) {
                if t > 0.0 && t < max_t {
                    best = t;
                    return t;
                }
            }
            max_t
        });
        best.is_finite().then_some(best)
    }

    /// Closest hit among currently drawn 3D adornment markers matching `filter`.
    /// Returns `(ray_t, always_on_top, target_ref)`.
    fn pick_adorn(&self, ray: &rustudio_core::math::Ray, filter: impl Fn(Ref) -> bool) -> Option<(f32, bool, Ref)> {
        let mut best_top: Option<(f32, Ref)> = None;
        let mut best_depth: Option<(f32, Ref)> = None;
        for &marker in &self.adorn_picks {
            let r = marker.target();
            if !filter(r) {
                continue;
            }
            let Some(t) = marker.ray_hit(ray) else {
                continue;
            };
            let slot = if marker.always_on_top() { &mut best_top } else { &mut best_depth };
            if slot.is_none_or(|(bt, _)| t < bt) {
                *slot = Some((t, r));
            }
        }
        if let Some((t, r)) = best_top {
            Some((t, true, r))
        } else {
            best_depth.map(|(t, r)| (t, false, r))
        }
    }

    pub fn pick(&self, rect: Rect, p: Pos2, raw: bool) -> Option<Ref> {
        let _p = rustudio_core::bench::scope("viewport_pick");
        let ray = self.game.cam.ray(rect, p);
        let adorn = self.pick_adorn(&ray, |_| true);
        let mut best: Option<(f32, Ref)> = None;
        // Studio DraggerSchemaCore.getMouseTarget: Workspace:Raycast with
        // BruteForceAllSlow = true and CollisionGroup = "StudioSelectable"
        // hits every unlocked BasePart regardless of Transparency or CanCollide
        // (parts containing the camera are skipped by `ray_part` / `enter_obb`).
        self.game.scene.raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_idx, sp, max_t| {
            if sp.locked {
                return max_t;
            }
            if let Some((t, _)) = self.ray_part(&ray, sp) {
                if t < max_t && best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, sp.r));
                    return t;
                }
            }
            max_t
        });
        if let Some((at, on_top, ar)) = adorn {
            if on_top || best.is_none_or(|(bt, _)| at < bt) {
                return Some(ar);
            }
        }
        let r = best?.1;
        Some(if raw { r } else { self.selection_target(r) })
    }

    /// Raycasts the 3D scene and returns both the hit instance and the exact
    /// world-space surface intersection point (used by `C` Comment Cursor mode
    /// so `WorkspaceAnnotation.AdorneeOffset` pins right where the user clicked).
    pub fn pick_with_hit(&self, rect: Rect, p: Pos2, raw: bool) -> Option<(Ref, glam::Vec3)> {
        let ray = self.game.cam.ray(rect, p);
        let mut best: Option<(f32, Ref)> = None;
        self.game.scene.raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_idx, sp, max_t| {
            if sp.locked {
                return max_t;
            }
            if let Some((t, _)) = self.ray_part(&ray, sp) {
                if t < max_t && best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, sp.r));
                    return t;
                }
            }
            max_t
        });
        let (t, r) = best?;
        let world_pos = ray.origin + ray.dir * t;
        let target = if raw { r } else { self.selection_target(r) };
        Some((target, world_pos))
    }

    /// Raycast for the Lock Tool: hits both locked and unlocked `BasePart`s so
    /// locked parts (such as the Baseplate) can be hovered and unlocked.
    /// Holding Alt (`raw = true`) targets an individual part inside a Model.
    pub fn pick_lock_target(&self, rect: Rect, p: Pos2, raw: bool) -> Option<Ref> {
        let _p = rustudio_core::bench::scope("viewport_pick_lock");
        let ray = self.game.cam.ray(rect, p);
        let mut best: Option<(f32, Ref)> = None;
        self.game.scene.raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_idx, sp, max_t| {
            if let Some((t, _)) = self.ray_part(&ray, sp) {
                if t < max_t && best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, sp.r));
                    return t;
                }
            }
            max_t
        });
        let r = best?.1;
        Some(if raw { r } else { self.selection_target(r) })
    }

    /// All `BasePart` referents affected when locking/unlocking `target`
    /// (the part itself, or every `BasePart` descendant of a Model).
    pub(crate) fn lock_target_parts(&self, target: Ref) -> Vec<Ref> {
        if self.game.doc.dom.get_by_ref(target).is_none() {
            return Vec::new();
        }
        let mut parts = Vec::new();
        if self.game.doc.class_of(target).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
            parts.push(target);
        }
        for inst in self.game.doc.dom.descendants_of(target) {
            if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart") {
                parts.push(inst.referent());
            }
        }
        parts
    }

    /// True when `target` contains at least one `BasePart` and every one is locked.
    pub(crate) fn is_lock_target_locked(&self, target: Ref) -> bool {
        let parts = self.lock_target_parts(target);
        !parts.is_empty()
            && parts
                .iter()
                .all(|&r| matches!(self.game.doc.prop(r, "Locked"), Some(Variant::Bool(true))))
    }

    /// Toggles `Locked` on all `BasePart`s belonging to `target` as one undo step.
    pub(crate) fn toggle_lock_on_target(&mut self, target: Ref) -> Option<bool> {
        let parts = self.lock_target_parts(target);
        if parts.is_empty() {
            return None;
        }
        let all_locked = parts
            .iter()
            .all(|&r| matches!(self.game.doc.prop(r, "Locked"), Some(Variant::Bool(true))));
        let next_locked = !all_locked;
        let edits: Vec<_> = parts
            .into_iter()
            .map(|r| (r, ustr("Locked"), Variant::Bool(next_locked)))
            .collect();
        self.game
            .doc
            .set_props(if next_locked { "Lock" } else { "Unlock" }, edits, None);
        Some(next_locked)
    }

    fn hover_pick(&mut self, rect: Rect, point: Pos2, raw: bool) -> Option<Ref> {
        let lock_tool = self.tool == Tool::Lock;
        let key = HoverKey {
            doc: self.game.doc.id,
            journal: self.game.doc.journal_end(),
            rect,
            point,
            view_proj: self.game.cam.view_proj(rect),
            raw,
            lock_tool,
            show_welds: self.show_welds,
            show_constraint_details: self.show_constraint_details,
            draw_constraints_on_top: self.draw_constraints_on_top,
        };
        if self.game.is_playing() || self.hover_pick.key.as_ref() != Some(&key) {
            let hit = if lock_tool {
                self.pick_lock_target(rect, point, raw)
            } else {
                self.pick(rect, point, raw)
            };
            self.hover_pick = HoverPick { key: Some(key), hit };
        }
        self.hover_pick.hit
    }

    fn sync_hover_refs(&mut self, hover: Ref) {
        let key = (hover, self.game.doc.id, self.game.doc.journal_end());
        if self.hover_outline_refs.0 != Some(key) {
            let refs = if self.game.doc.dom.get_by_ref(hover).is_some() {
                std::iter::once(hover)
                    .chain(self.game.doc.dom.descendants_of(hover).map(|i| i.referent()))
                    .filter(|&r| self.game.scene.get(r).is_some())
                    .collect()
            } else {
                Vec::new()
            };
            self.hover_outline_refs = (Some(key), refs);
        }
    }

    /// Clicking a part inside a Model selects the outermost Model below Workspace.
    fn selection_target(&self, r: Ref) -> Ref {
        let stop = self.game.doc.default_parent();
        let mut target = r;
        let mut cur = r;
        loop {
            let Some(parent) = self.game.doc.dom.get_by_ref(cur).map(|i| i.parent()) else {
                break;
            };
            if parent.is_none() || parent == stop || parent == self.game.doc.dom.root_ref() {
                break;
            }
            if self.game.doc.class_of(parent).is_some_and(|c| c == "Model") {
                target = parent;
            }
            cur = parent;
        }
        target
    }

    /// The selected Attachment and Bone instances (`doc::is_a(c, "Attachment")`).
    pub(crate) fn selected_attachments(&self) -> Vec<Ref> {
        let doc = &self.game.doc;
        let mut out = Vec::new();
        for &r in &doc.selection {
            if doc.class_of(r).is_some_and(|c| rustudio_core::doc::is_a(&c, "Attachment"))
                && !out.contains(&r)
            {
                out.push(r);
            }
        }
        out
    }

    fn gizmo_frame(&self) -> Option<(Vec3, Mat3, Vec3)> {
        let parts = self.selected_parts_shared();
        if parts.is_empty() {
            // Only Attachments: the gizmo sits at their world position (the
            // first one's frame in Local space); they have no size, so the
            // handles start at the attachment itself.
            let frames: Vec<Xform> = self
                .selected_attachments()
                .iter()
                .filter_map(|&r| rustudio_core::attachment::world(&self.game.doc, r, true))
                .collect();
            let first = *frames.first()?;
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = Vec3::splat(f32::NEG_INFINITY);
            for xf in &frames {
                lo = lo.min(xf.pos);
                hi = hi.max(xf.pos);
            }
            let rot = if self.game.local_space { first.rot } else { Mat3::IDENTITY };
            return Some(((lo + hi) * 0.5, rot, Vec3::ZERO));
        }
        if self.game.doc.selection.len() == 1 {
            if let Some(pivot) = crate::part_drag::editor_model_pivot(&self.game.doc, self.game.doc.selection[0]) {
                let (mn, mx) = self.selection_bounds()?;
                let half = (mx - pivot.pos).abs().max((mn - pivot.pos).abs());
                return Some((pivot.pos, if self.game.local_space { pivot.rot } else { Mat3::IDENTITY }, half));
            }
        }
        if parts.len() == 1 || self.game.local_space {
            let p = self.game.scene.get(parts[0])?;
            if self.game.local_space || self.tool == Tool::Scale {
                return Some((p.xf.pos, p.xf.rot, p.size * 0.5));
            }
        }
        let (mn, mx) = self.selection_bounds()?;
        Some(((mn + mx) * 0.5, Mat3::IDENTITY, (mx - mn) * 0.5))
    }

    /// Screen-space handle shapes for the active tool, sorted back-to-front by
    /// camera-space depth so closer handles always paint on top of farther ones
    /// (never drawing a back-facing up/down handle over a closer horizontal handle).
    fn handles(&self, rect: Rect) -> Vec<(Handle, Vec<Pos2>)> {
        let mut with_depth = if self.tool == Tool::Transform {
            [Tool::Move, Tool::Scale, Tool::Rotate]
                .into_iter()
                .flat_map(|tool| self.handles_for_tool_with_depth(rect, tool))
                .collect()
        } else {
            self.handles_for_tool_with_depth(rect, self.tool)
        };
        // Farthest (largest depth along camera forward) first, closest last.
        with_depth.sort_by(|a, b| b.2.total_cmp(&a.2));
        with_depth.into_iter().map(|(h, pts, _)| (h, pts)).collect()
    }

    fn handles_for_tool_with_depth(&self, rect: Rect, tool: Tool) -> Vec<(Handle, Vec<Pos2>, f32)> {
        let mut out = Vec::new();
        if matches!(tool, Tool::Select | Tool::None | Tool::Lock) {
            return out;
        }
        // Attachments have no size: only Move and Rotate have handles for
        // an attachment-only selection.
        if tool == Tool::Scale && !self.has_selected_parts() {
            return out;
        }
        let Some((origin, axes, half)) = self.gizmo_frame() else {
            return out;
        };
        let cam_pos = self.game.cam.pos;
        let cam_pos_d = self.game.cam.pos_d();
        let cam_fwd = self.game.cam.forward();
        let origin_rel = (origin.as_dvec3() - cam_pos_d).as_vec3();
        let depth_of = |pt_rel: Vec3| pt_rel.dot(cam_fwd);
        let wpp = self.game.cam.world_per_px(rect, origin);
        let bbox_move = tool == Tool::Move
            && crate::studio_settings::flag("Studio", "Use Bounding Box Move Handles", false);
        for axis in 0..3 {
            let dir = axes.col(axis);
            match tool {
                Tool::Move => {
                    for sign in [1.0f32, -1.0] {
                        let offset = if bbox_move {
                            half[axis] + 12.0 * wpp
                        } else {
                            34.0 * wpp
                        };
                        let base_rel = origin_rel + dir * sign * offset;
                        let tip_rel = base_rel + dir * sign * (mech::GIZMO_ARROW_PX * 0.55 * wpp);
                        if let (Some(a), Some(b)) = (
                            self.game.cam.project_rel(rect, base_rel),
                            self.game.cam.project_rel(rect, tip_rel),
                        ) {
                            out.push((Handle { tool, axis, sign }, vec![a, b], depth_of(tip_rel)));
                        }
                    }
                }
                Tool::Scale => {
                    for sign in [1.0f32, -1.0] {
                        let base_rel = origin_rel + dir * sign * (half[axis] + 12.0 * wpp);
                        let tip_rel = base_rel + dir * sign * (48.0 * wpp);
                        if let (Some(a), Some(b)) = (
                            self.game.cam.project_rel(rect, base_rel),
                            self.game.cam.project_rel(rect, tip_rel),
                        ) {
                            out.push((Handle { tool, axis, sign }, vec![a, b], depth_of(tip_rel)));
                        }
                    }
                }
                Tool::Rotate => {
                    let radius = mech::GIZMO_RING_PX * wpp;
                    let (u, v) = (axes.col((axis + 1) % 3), axes.col((axis + 2) % 3));
                    let pts: Vec<Pos2> = (0..=96)
                        .filter_map(|i| {
                            let a = i as f32 / 96.0 * std::f32::consts::TAU;
                            self.game.cam.project_rel(rect, origin_rel + (u * a.cos() + v * a.sin()) * radius)
                        })
                        .collect();
                    if pts.len() > 2 {
                        out.push((
                            Handle {
                                tool,
                                axis,
                                sign: 1.0,
                            },
                            pts,
                            depth_of(origin_rel),
                        ));
                    }
                }
                Tool::Select | Tool::None | Tool::Transform | Tool::Lock => {}
            }
        }
        let _ = cam_pos;
        out
    }

    fn handle_at(&self, rect: Rect, handles: &[(Handle, Vec<Pos2>)], p: Pos2) -> Option<Handle> {
        self.handle_at_excluding(rect, handles, p, None)
    }

    fn handle_at_excluding(
        &self,
        rect: Rect,
        handles: &[(Handle, Vec<Pos2>)],
        p: Pos2,
        exclude: Option<Handle>,
    ) -> Option<Handle> {
        let touch = cfg!(any(target_os = "android", target_os = "ios"))
            || rustudio_core::rustudio_settings::mobile_ui()
            || rustudio_core::rustudio_settings::touch_device();
        let hit_px = if touch {
            mech::GIZMO_HIT_PX.max(43.2)
        } else {
            mech::GIZMO_HIT_PX
        };
        // Center free-drag deadzone: clicking near the pivot/middle of a
        // selected part takes precedence for free-dragging instead of grabbing
        // foreshortened Move arrows or edge-on Rotate rings.
        let center_deadzone = if touch { 28.0 } else { 22.0 };
        let in_center_zone = self.has_selected_parts()
            && self
                .gizmo_frame()
                .and_then(|(o, _, _)| self.game.cam.project(rect, o))
                .is_some_and(|c| (p - c).length() <= center_deadzone);
        // Tight hit half-width on Move arrow shafts (drawn 6 px wide) so
        // clicking the part body between arrows starts a free drag, while the
        // 24 px arrowhead keeps the full `hit_px` grab radius.
        let shaft_hit_px = if touch { 21.6 } else { 9.6 };
        let scale_bonus = if touch { 14.4 } else { 9.6 };
        // `handles` is sorted back-to-front (higher index = closer to camera).
        // If the pointer is directly inside a handle's drawn visual, the frontmost
        // such handle wins so tapping overlapping handles picks the one on top.
        let mut best_direct: Option<Handle> = None;
        let mut best: Option<(f32, usize, Handle)> = None;
        for (idx, (h, pts)) in handles.iter().enumerate() {
            if exclude == Some(*h) {
                continue;
            }
            let (d, direct) = match h.tool {
                Tool::Scale => {
                    let raw = (pts[1] - p).length();
                    let dist = raw - scale_bonus;
                    (if dist < hit_px { Some(dist) } else { None }, raw <= 15.0)
                }
                Tool::Move => {
                    if in_center_zone {
                        (None, false)
                    } else {
                        let hit = move_handle_hit(pts[0], pts[1], p, shaft_hit_px, hit_px);
                        let direct = move_handle_hit(pts[0], pts[1], p, 6.0, 14.0).is_some();
                        (hit, direct)
                    }
                }
                Tool::Rotate => {
                    if in_center_zone {
                        (None, false)
                    } else {
                        let dist = pts
                            .windows(2)
                            .map(|w| dist_to_segment(p, w[0], w[1]))
                            .fold(f32::MAX, f32::min);
                        (if dist < hit_px { Some(dist) } else { None }, dist <= 6.0)
                    }
                }
                _ => {
                    let dist = pts
                        .windows(2)
                        .map(|w| dist_to_segment(p, w[0], w[1]))
                        .fold(f32::MAX, f32::min);
                    (if dist < hit_px { Some(dist) } else { None }, false)
                }
            };
            if direct {
                best_direct = Some(*h);
            }
            if let Some(d) = d {
                // Prefer closer 2D distance; break near-ties (within 4 px) in
                // favor of the handle closer to the camera (higher `idx`).
                let better = match best {
                    None => true,
                    Some((bd, bidx, _)) => d < bd - 4.0 || ((d - bd).abs() <= 4.0 && idx > bidx),
                };
                if better {
                    best = Some((d, idx, *h));
                }
            }
        }
        best_direct.or_else(|| best.map(|b| b.2))
    }

    pub(crate) fn start_drag(&mut self, rect: Rect, handle: Handle, p: Pos2) {
        self.start_drag_with_touch(rect, handle, p, None);
    }

    fn compute_ring_angle(&self, rect: Rect, origin: Vec3, axes: Mat3, handle: Handle, p: Pos2) -> f32 {
        if handle.tool != Tool::Rotate {
            return 0.0;
        }
        let ray = self.game.cam.ray(rect, p);
        let axis = axes.col(handle.axis);
        let u = axes.col((handle.axis + 1) % 3);
        let v = axes.col((handle.axis + 2) % 3);
        let denom = ray.dir.dot(axis);
        if denom.abs() > 1e-4 {
            let t = (origin - ray.origin).dot(axis) / denom;
            let hit = (ray.origin - origin) + ray.dir * t;
            hit.dot(v).atan2(hit.dot(u))
        } else {
            let radius = mech::GIZMO_RING_PX * self.game.cam.world_per_px(rect, origin);
            let origin_rel = (origin.as_dvec3() - self.game.cam.pos_d()).as_vec3();
            (0..96)
                .filter_map(|i| {
                    let a = i as f32 / 96.0 * std::f32::consts::TAU;
                    let pt = self.game.cam.project_rel(rect, origin_rel + (u * a.cos() + v * a.sin()) * radius)?;
                    Some((a, (pt - p).length_sq()))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(a, _)| a)
                .unwrap_or(0.0)
        }
    }

    pub(crate) fn start_drag_with_touch(
        &mut self,
        rect: Rect,
        handle: Handle,
        p: Pos2,
        touch_id: Option<egui::TouchId>,
    ) {
        let Some((origin, axes, box_half)) = self.gizmo_frame() else {
            return;
        };
        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
        let parts: Vec<(Ref, Xform, Vec3)> = self
            .selected_parts()
            .into_iter()
            .filter_map(|r| self.game.scene.get(r).map(|sp| (r, sp.xf, sp.size)))
            .collect();
        // Directly selected Attachments and Bones move and turn too. One under
        // a part or ancestor Attachment/Bone that is already moving with the
        // selection is left alone: its parent carries it.
        let part_refs: rustc_hash::FxHashSet<Ref> = parts.iter().map(|(r, _, _)| *r).collect();
        let sel_atts = self.selected_attachments();
        let att_refs: rustc_hash::FxHashSet<Ref> = sel_atts.iter().copied().collect();
        let attachments: Vec<(Ref, Xform, Xform)> = sel_atts
            .into_iter()
            .filter(|&r| {
                let doc = &self.game.doc;
                let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
                while let Some(parent) = cur.filter(|p| p.is_some()) {
                    if part_refs.contains(&parent) || att_refs.contains(&parent) {
                        return false;
                    }
                    cur = doc.dom.get_by_ref(parent).map(|i| i.parent());
                }
                true
            })
            .filter_map(|r| {
                let doc = &self.game.doc;
                let world = rustudio_core::attachment::world(doc, r, true)?;
                let parent = rustudio_core::attachment::parent(doc, r, true)
                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                Some((r, world, parent))
            })
            .collect();
        let ray = self.game.cam.ray(rect, p);
        let dir = axes.col(handle.axis) * handle.sign;
        let start_param = ray.closest_on_line(origin, dir).unwrap_or(0.0);
        let center_px = self.game.cam.project(rect, origin).unwrap_or(p);
        let last_angle = (p.y - center_px.y).atan2(p.x - center_px.x);
        let start_ring_angle = self.compute_ring_angle(rect, origin, axes, handle, p);
        let part_refs_vec: Vec<Ref> = parts.iter().map(|(r, _, _)| *r).collect();
        let use_ik = self.physical_drag
            && matches!(handle.tool, Tool::Move | Tool::Rotate)
            && !part_refs_vec.is_empty();
        let prepared_joints = self.prepare_drag_joints(&part_refs_vec, !use_ik);
        let ik = if use_ik {
            Some(crate::part_drag::IkSession::new(
                rustudio_physics::ik::IkDragger::new(&self.game.doc, &part_refs_vec, origin),
            ))
        } else {
            None
        };
        let mut soft_snapper = crate::part_drag::SoftSnapper::default();
        if matches!(handle.tool, Tool::Move | Tool::Scale) && !self.collisions && !parts.is_empty() {
            let carried: std::collections::HashSet<Ref> = part_refs_vec.iter().copied().collect();
            soft_snapper.snaps = self.compute_axis_soft_snaps(
                origin,
                axes,
                box_half * 2.0,
                dir,
                &carried,
                handle.tool == Tool::Scale,
            );
        }
        self.drag = Some(GizmoDrag {
            undo_parts: None,
            undo_attachments: None,
            undo_pivots: None,
            pivots: crate::part_drag::selected_model_pivots(&self.game.doc),
            handle,
            origin,
            axes,
            start_param,
            last_angle,
            turned: 0.0,
            start_ring_angle,
            center_px,
            parts,
            attachments,
            amount: 0.0,
            amount_base: 0.0,
            scale_mods: None,
            last_good: 0.0,
            had_scale: handle.tool == Tool::Scale,
            primary_touch: touch_id,
            primary_last_pos: p,
            extra: None,
            ik,
            ik_originals: std::collections::HashMap::new(),
            prepared_joints,
            joint_highlights: Vec::new(),
            soft_snapper,
            snap_origin: 0.0,
            moved: false,
        });
    }

    /// Rebase the active gizmo drag's working snapshot onto the live document
    /// while preserving the original pre-drag undo baseline. Used when adding
    /// or releasing a second simultaneous touch handle so transitions never jump.
    fn rebase_drag_live(&mut self, rect: Rect) {
        let live_frame = self.gizmo_frame();
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        if drag.undo_parts.is_none() {
            drag.undo_parts = Some(drag.parts.clone());
        }
        if drag.undo_attachments.is_none() {
            drag.undo_attachments = Some(drag.attachments.clone());
        }
        if drag.undo_pivots.is_none() {
            drag.undo_pivots = Some(drag.pivots.clone());
        }
        for (r, xf, size) in &mut drag.parts {
            if let Some(inst) = self.game.doc.dom.get_by_ref(*r) {
                if let Some(Variant::CFrame(cf)) = inst.properties.get(&ustr("CFrame")) {
                    *xf = Xform::from_cframe(cf);
                }
                if let Some(Variant::Vector3(v)) = inst.properties.get(&ustr("Size")) {
                    *size = rustudio_core::math::v3(*v);
                }
            }
        }
        for (r, world, parent) in &mut drag.attachments {
            if let Some(w) = rustudio_core::attachment::world(&self.game.doc, *r, true) {
                *world = w;
            }
            if let Some(p) = rustudio_core::attachment::parent(&self.game.doc, *r, true) {
                *parent = p;
            }
        }
        drag.pivots = crate::part_drag::selected_model_pivots(&self.game.doc);
        if let Some((origin, axes, _)) = live_frame {
            drag.origin = origin;
            drag.axes = axes;
        }
        let origin = drag.origin;
        let axes = drag.axes;
        let handle = drag.handle;
        let p = drag.primary_last_pos;
        let ray = self.game.cam.ray(rect, p);
        let dir = axes.col(handle.axis) * handle.sign;
        drag.start_param = ray.closest_on_line(origin, dir).unwrap_or(0.0);
        drag.center_px = self.game.cam.project(rect, origin).unwrap_or(p);
        drag.last_angle = (p.y - drag.center_px.y).atan2(p.x - drag.center_px.x);
        drag.turned = 0.0;
        drag.amount_base += drag.last_good;
        drag.last_good = 0.0;
        let ring = self.compute_ring_angle(rect, origin, axes, handle, p);
        if let Some(drag) = self.drag.as_mut() {
            drag.start_ring_angle = ring;
        }
    }

    /// Attach a second simultaneous gizmo handle to the active drag (e.g. two
    /// opposite blue Scale handles, or two axes at once).
    pub(crate) fn attach_second_gizmo(
        &mut self,
        rect: Rect,
        handle2: Handle,
        touch_id: egui::TouchId,
        p2: Pos2,
    ) {
        if self.drag.is_none() {
            return;
        }
        self.rebase_drag_live(rect);
        let Some((origin, axes, center_px)) = self
            .drag
            .as_ref()
            .map(|d| (d.origin, d.axes, d.center_px))
        else {
            return;
        };
        let ray = self.game.cam.ray(rect, p2);
        let dir = axes.col(handle2.axis) * handle2.sign;
        let start_param = ray.closest_on_line(origin, dir).unwrap_or(0.0);
        let last_angle = (p2.y - center_px.y).atan2(p2.x - center_px.x);
        let start_ring_angle = self.compute_ring_angle(rect, origin, axes, handle2, p2);
        if let Some(drag) = self.drag.as_mut() {
            if handle2.tool == Tool::Scale {
                drag.had_scale = true;
            }
            drag.extra = Some(ExtraGizmoHandle {
                touch_id,
                handle: handle2,
                start_param,
                last_angle,
                turned: 0.0,
                start_ring_angle,
                amount: 0.0,
                amount_base: 0.0,
                last_good: 0.0,
                last_pos: p2,
            });
        }
        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
    }

    /// Release one touch finger from a touch-driven gizmo drag; if another
    /// gizmo finger is still down, seamlessly continue dragging with it.
    pub(crate) fn release_gizmo_touch(&mut self, rect: Rect, touch_id: egui::TouchId) {
        let Some((is_primary, is_extra)) = self.drag.as_ref().map(|d| {
            (
                d.primary_touch == Some(touch_id),
                d.extra.as_ref().is_some_and(|e| e.touch_id == touch_id),
            )
        }) else {
            return;
        };
        if is_extra {
            if let Some(d) = self.drag.as_mut() {
                d.extra = None;
            }
            self.rebase_drag_live(rect);
        } else if is_primary {
            let promoted = self.drag.as_mut().and_then(|d| {
                let ex = d.extra.take()?;
                d.handle = ex.handle;
                d.primary_touch = Some(ex.touch_id);
                d.primary_last_pos = ex.last_pos;
                d.amount = ex.amount;
                d.amount_base = ex.amount_base;
                d.last_good = ex.last_good;
                d.turned = ex.turned;
                d.start_ring_angle = ex.start_ring_angle;
                Some(())
            });
            if promoted.is_some() {
                self.rebase_drag_live(rect);
            } else {
                self.finish_drag();
            }
        }
    }

    /// Update a simultaneous 2-gizmo touch drag using both fingers' live positions.
    pub(crate) fn update_dual_gizmo_drag(
        &mut self,
        rect: Rect,
        symmetric: bool,
        uniform: bool,
        no_snap: bool,
    ) {
        let move_inc = if self.game.snap_move && !no_snap && self.game.move_inc > 0.0 {
            self.game.move_inc
        } else {
            0.0
        };
        let rotate_inc = if self.game.snap_rotate && !no_snap && self.game.rotate_inc > 0.0 {
            self.game.rotate_inc
        } else {
            0.0
        };
        let Some((h1, p1, h2, p2, origin, axes, center_px)) = self.drag.as_ref().and_then(|d| {
            let ex = d.extra.as_ref()?;
            Some((d.handle, d.primary_last_pos, ex.handle, ex.last_pos, d.origin, d.axes, d.center_px))
        }) else {
            return;
        };
        let dir1 = axes.col(h1.axis) * h1.sign;
        let dir2 = axes.col(h2.axis) * h2.sign;
        let ray1 = self.game.cam.ray(rect, p1);
        let ray2 = self.game.cam.ray(rect, p2);
        let cam_pos = self.game.cam.pos;

        let Some(drag) = self.drag.as_mut() else { return };
        let wanted1 = match h1.tool {
            Tool::Move => {
                let Some(t) = ray1.closest_on_line(origin, dir1) else { return };
                snap(t - drag.start_param, move_inc)
            }
            Tool::Scale => {
                let Some(t) = ray1.closest_on_line(origin, dir1) else { return };
                let raw_delta = t - drag.start_param;
                if let Some(extent) = drag_scale_extent_for(drag, h1.axis, dir1, uniform) {
                    crate::part_drag::snap_scale_delta(extent, raw_delta, move_inc, false)
                } else {
                    snap(raw_delta, move_inc)
                }
            }
            Tool::Rotate => {
                let a = (p1.y - center_px.y).atan2(p1.x - center_px.x);
                let pi = std::f32::consts::PI;
                drag.turned += (a - drag.last_angle + pi).rem_euclid(2.0 * pi) - pi;
                drag.last_angle = a;
                let axis = axes.col(h1.axis);
                let mut deg = drag.turned.to_degrees();
                if axis.dot(cam_pos - origin) > 0.0 {
                    deg = -deg;
                }
                snap(deg, rotate_inc)
            }
            Tool::Select | Tool::None | Tool::Transform | Tool::Lock => return,
        };
        let ext2 = if h2.tool == Tool::Scale {
            drag_scale_extent_for(drag, h2.axis, dir2, uniform)
        } else {
            None
        };
        let Some(ex) = drag.extra.as_mut() else { return };
        let wanted2 = match h2.tool {
            Tool::Move => {
                let Some(t) = ray2.closest_on_line(origin, dir2) else { return };
                snap(t - ex.start_param, move_inc)
            }
            Tool::Scale => {
                let Some(t) = ray2.closest_on_line(origin, dir2) else { return };
                let raw_delta = t - ex.start_param;
                if let Some(extent) = ext2 {
                    crate::part_drag::snap_scale_delta(extent, raw_delta, move_inc, false)
                } else {
                    snap(raw_delta, move_inc)
                }
            }
            Tool::Rotate => {
                let a = (p2.y - center_px.y).atan2(p2.x - center_px.x);
                let pi = std::f32::consts::PI;
                ex.turned += (a - ex.last_angle + pi).rem_euclid(2.0 * pi) - pi;
                ex.last_angle = a;
                let axis = axes.col(h2.axis);
                let mut deg = ex.turned.to_degrees();
                if axis.dot(cam_pos - origin) > 0.0 {
                    deg = -deg;
                }
                snap(deg, rotate_inc)
            }
            Tool::Select | Tool::None | Tool::Transform | Tool::Lock => return,
        };

        let prev1 = drag.amount;
        let prev2 = ex.amount;
        let base1 = drag.amount_base;
        let base2 = ex.amount_base;
        let last1 = drag.last_good;
        let last2 = ex.last_good;
        let drag_snap = drag.clone();
        let make = |d1: f32, d2: f32| gizmo_updates_pair(&drag_snap, h2, d1, d2, symmetric, uniform);

        let (amount1, amount2) = if self.collisions {
            let alpha = crate::part_drag::safe_amount(0.0, 1.0, 1e-3, |t| {
                let d1 = last1 + (wanted1 - last1) * t;
                let d2 = last2 + (wanted2 - last2) * t;
                self.overlaps_others(&make(d1, d2))
            });
            (last1 + (wanted1 - last1) * alpha, last2 + (wanted2 - last2) * alpha)
        } else {
            (wanted1, wanted2)
        };

        let total1 = base1 + amount1;
        let total2 = base2 + amount2;
        let snapped1 = match h1.tool {
            Tool::Move | Tool::Scale => move_inc > 0.0,
            Tool::Rotate => rotate_inc > 0.0,
            _ => false,
        };
        let snapped2 = match h2.tool {
            Tool::Move | Tool::Scale => move_inc > 0.0,
            Tool::Rotate => rotate_inc > 0.0,
            _ => false,
        };
        if (snapped1 && (total1 - prev1).abs() > 1e-3) || (snapped2 && (total2 - prev2).abs() > 1e-3) {
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
        }
        if let Some(d) = self.drag.as_mut() {
            d.amount = total1;
            d.last_good = amount1;
            if let Some(e) = d.extra.as_mut() {
                e.amount = total2;
                e.last_good = amount2;
            }
        }
        let updates = make(amount1, amount2);
        let any_scale = h1.tool == Tool::Scale || h2.tool == Tool::Scale;
        if !any_scale {
            if let (Some((_, old, _)), Some((_, new, _))) = (drag_snap.parts.first(), updates.first()) {
                let rot = new.rot * old.rot.transpose();
                crate::part_drag::apply_model_pivots_about(
                    &mut self.game.doc,
                    &drag_snap.pivots,
                    old.pos,
                    new.pos,
                    rot,
                );
            }
        }
        for (r, xf, size) in updates {
            self.game.doc.set_prop_live(r, ustr("CFrame"), Variant::CFrame(xf.to_cframe()));
            if any_scale {
                self.game.doc.set_prop_live(r, ustr("Size"), Variant::Vector3(rustudio_core::math::rv3(size)));
            }
        }
        for (r, world) in gizmo_attachment_updates_pair(&drag_snap, h2, amount1, amount2) {
            let Some((_, _, parent)) = drag_snap.attachments.iter().find(|(ar, _, _)| *ar == r) else {
                continue;
            };
            let local = parent.to_local(&world);
            self.game.doc.set_prop_live(r, ustr("CFrame"), Variant::CFrame(local.to_cframe()));
        }
    }

    /// Begin a two-finger pinch-to-scale gesture on the selected part(s).
    fn start_pinch_scale(&mut self, t1: (egui::TouchId, Pos2), t2: (egui::TouchId, Pos2)) {
        let Some((origin, axes, half)) = self.gizmo_frame() else {
            return;
        };
        let parts: Vec<(Ref, Xform, Vec3)> = self
            .selected_parts()
            .into_iter()
            .filter_map(|r| self.game.scene.get(r).map(|sp| (r, sp.xf, sp.size)))
            .collect();
        if parts.is_empty() {
            return;
        }
        let start_dist = (t2.1 - t1.1).length().max(24.0);
        let start_center = Pos2::new((t1.1.x + t2.1.x) * 0.5, (t1.1.y + t2.1.y) * 0.5);
        let base_extent = (half * 2.0).max_element().max(rustudio_core::mech::MIN_PART_SIZE);
        self.pinch_scale = Some(PinchScaleDrag {
            touches: (t1.0, t2.0),
            pos: (t1.1, t2.1),
            start_dist,
            start_center,
            last_center: start_center,
            engaged: false,
            locked_pan: false,
            origin,
            axes,
            base_extent,
            parts,
            pivots: crate::part_drag::selected_model_pivots(&self.game.doc),
            last_good_factor: 1.0,
            current_factor: 1.0,
        });
    }

    /// Update the active two-finger pinch-to-scale gesture (or 2-finger pan if
    /// the fingers are moving parallel without changing separation).
    fn update_pinch_scale(&mut self, p1: Pos2, p2: Pos2, no_snap: bool) {
        let cur_dist = (p2 - p1).length().max(1.0);
        let cur_center = Pos2::new((p1.x + p2.x) * 0.5, (p1.y + p2.y) * 0.5);
        let Some(ps) = self.pinch_scale.as_mut() else { return };
        ps.pos = (p1, p2);
        let prev_center = ps.last_center;
        ps.last_center = cur_center;

        if !ps.engaged && !ps.locked_pan {
            let dist_delta = (cur_dist - ps.start_dist).abs();
            let ratio_delta = (cur_dist / ps.start_dist - 1.0).abs();
            let center_drift = (cur_center - ps.start_center).length();
            if dist_delta >= 10.0 || ratio_delta >= 0.06 {
                ps.engaged = true;
                // Absorb the engagement deadzone so the first engaged frame
                // starts smoothly near 1.0x without a sudden jump.
                let sign = (cur_dist - ps.start_dist).signum();
                ps.start_dist = (ps.start_dist + sign * (dist_delta * 0.75).min(8.0)).max(20.0);
                crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
            } else if center_drift >= 14.0 && dist_delta < 8.0 {
                ps.locked_pan = true;
            } else {
                return;
            }
        }

        if ps.locked_pan {
            let pan_delta = cur_center - prev_center;
            if pan_delta != Vec2::ZERO {
                self.game.cam.pan(pan_delta.x, pan_delta.y, &crate::studio_settings::camera_prefs());
            }
            return;
        }

        let ps_snap = ps.clone();
        let raw_factor = (cur_dist / ps_snap.start_dist).clamp(0.05, 25.0);
        let min_dim = ps_snap
            .parts
            .iter()
            .map(|(_, _, s)| s.min_element())
            .fold(f32::INFINITY, f32::min)
            .max(1e-6);
        let min_factor = rustudio_core::mech::MIN_PART_SIZE / min_dim;
        let move_inc = if self.game.snap_move && !no_snap && self.game.move_inc > 0.0 {
            self.game.move_inc
        } else {
            0.0
        };
        let wanted_factor = if move_inc > 0.0 {
            let raw_half = ps_snap.base_extent * (raw_factor - 1.0) * 0.5;
            let snapped_half =
                crate::part_drag::snap_scale_delta(ps_snap.base_extent, raw_half, move_inc, true);
            ((ps_snap.base_extent + 2.0 * snapped_half) / ps_snap.base_extent).max(min_factor)
        } else {
            raw_factor.max(min_factor)
        };
        let make = |f: f32| pinch_scale_updates(&ps_snap.parts, ps_snap.origin, f);
        let factor = if self.collisions {
            let eps = (mech::COLLISION_EPS / ps_snap.base_extent.max(1.0)).max(1e-4);
            crate::part_drag::safe_amount(ps_snap.last_good_factor, wanted_factor, eps, |f| {
                self.overlaps_others(&make(f))
            })
        } else {
            wanted_factor
        };
        if move_inc > 0.0 && (factor - ps_snap.current_factor).abs() > 1e-3 {
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
        }
        if let Some(ps) = self.pinch_scale.as_mut() {
            ps.last_good_factor = factor;
            ps.current_factor = factor;
        }
        for (r, xf, size) in make(factor) {
            self.game.doc.set_prop_live(r, ustr("CFrame"), Variant::CFrame(xf.to_cframe()));
            self.game.doc.set_prop_live(r, ustr("Size"), Variant::Vector3(rustudio_core::math::rv3(size)));
        }
    }

    /// Commit any engaged pinch-to-scale gesture as a single `Resize` undo step.
    pub(crate) fn finish_pinch_scale(&mut self) {
        let Some(ps) = self.pinch_scale.take() else { return };
        if !ps.engaged {
            return;
        }
        let mut changes = Vec::new();
        for (r, xf, size) in &ps.parts {
            let old_cf = Some(Variant::CFrame(xf.to_cframe()));
            if let Some(new_cf) = self
                .game
                .doc
                .dom
                .get_by_ref(*r)
                .and_then(|i| i.properties.get(&ustr("CFrame")).cloned())
            {
                changes.push((*r, ustr("CFrame"), old_cf, new_cf));
            }
            if let Some(new_size) = self
                .game
                .doc
                .dom
                .get_by_ref(*r)
                .and_then(|i| i.properties.get(&ustr("Size")).cloned())
            {
                changes.push((
                    *r,
                    ustr("Size"),
                    Some(Variant::Vector3(rustudio_core::math::rv3(*size))),
                    new_size,
                ));
            }
        }
        changes.extend(crate::part_drag::pivot_changes(&self.game.doc, &ps.pivots));
        self.game.doc.record_props("Resize", changes);
    }

    /// Rebase a Scale drag's working snapshot onto the current live part
    /// transforms/sizes so toggling Alt (uniform) or Ctrl (symmetric) mid-drag
    /// continues smoothly from the current dimensions without resetting or
    /// jumping, while preserving the original pre-drag undo baseline.
    fn rebase_scale_drag(&mut self, current_param: f32, mods: (bool, bool)) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        if drag.undo_parts.is_none() {
            drag.undo_parts = Some(drag.parts.clone());
        }
        if drag.undo_pivots.is_none() {
            drag.undo_pivots = Some(drag.pivots.clone());
        }
        for (r, xf, size) in &mut drag.parts {
            if let Some(inst) = self.game.doc.dom.get_by_ref(*r) {
                if let Some(Variant::CFrame(cf)) = inst.properties.get(&ustr("CFrame")) {
                    *xf = Xform::from_cframe(cf);
                }
                if let Some(Variant::Vector3(v)) = inst.properties.get(&ustr("Size")) {
                    *size = rustudio_core::math::v3(*v);
                }
            }
        }
        drag.amount_base += drag.last_good;
        drag.start_param = current_param;
        drag.last_good = 0.0;
        drag.snap_origin = 0.0;
        drag.scale_mods = Some(mods);
    }

    pub(crate) fn update_drag(&mut self, rect: Rect, p: Pos2, symmetric: bool, uniform: bool) {
        self.update_drag_with_modifiers(rect, p, symmetric, uniform, false);
    }

    pub(crate) fn update_drag_with_modifiers(
        &mut self,
        rect: Rect,
        p: Pos2,
        symmetric: bool,
        uniform: bool,
        no_snap: bool,
    ) {
        if let Some(d) = self.drag.as_mut() {
            d.primary_last_pos = p;
        }
        let Some((h, origin, axes, prev_scale_mods)) = self
            .drag
            .as_ref()
            .map(|d| (d.handle, d.origin, d.axes, d.scale_mods))
        else {
            return;
        };
        let dir = axes.col(h.axis) * h.sign;
        let ray = self.game.cam.ray(rect, p);
        let scale_t = if h.tool == Tool::Scale {
            let Some(t) = ray.closest_on_line(origin, dir) else {
                return;
            };
            let mods = (symmetric, uniform);
            match prev_scale_mods {
                None => {
                    if let Some(d) = self.drag.as_mut() {
                        d.scale_mods = Some(mods);
                    }
                }
                Some(prev) if prev != mods => {
                    self.rebase_scale_drag(t, mods);
                }
                Some(_) => {}
            }
            Some(t)
        } else {
            None
        };
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let move_inc = if self.game.snap_move && !no_snap && self.game.move_inc > 0.0 {
            self.game.move_inc
        } else {
            0.0
        };
        let rotate_inc = if self.game.snap_rotate && !no_snap && self.game.rotate_inc > 0.0 {
            self.game.rotate_inc
        } else {
            0.0
        };
        let cam_pos = self.game.cam.pos;
        let cam_fwd = self.game.cam.forward();
        let cam_fov = self.game.cam.fov_deg;
        let part_snap_on = self.part_snap && !no_snap;
        // The wanted amount (studs or degrees), snapped (with SoftSnapper & increment rebasing).
        let wanted = match h.tool {
            Tool::Move => {
                let Some(t) = ray.closest_on_line(drag.origin, dir) else {
                    return;
                };
                let raw_delta = t - drag.start_param;
                let grid_val = if move_inc > 0.0 {
                    drag.snap_origin + snap(raw_delta - drag.snap_origin, move_inc)
                } else {
                    raw_delta
                };
                if part_snap_on {
                    let grid_err = (move_inc > 0.0).then(|| (grid_val - raw_delta).abs());
                    if let Some(snap_d) = drag.soft_snapper.update_current_snap(
                        raw_delta,
                        grid_err,
                        (move_inc > 0.0).then_some(move_inc),
                        cam_pos,
                        cam_fwd,
                        cam_fov,
                    ) {
                        drag.snap_origin = snap_d;
                        snap_d
                    } else {
                        grid_val
                    }
                } else {
                    drag.soft_snapper.active = None;
                    grid_val
                }
            }
            Tool::Scale => {
                let t = scale_t.unwrap();
                let raw_delta = t - drag.start_param;
                let min_d = min_scale_delta(drag, h.axis, dir, symmetric, uniform);
                let clamp_min = |v: f32| min_d.map_or(v, |m| v.max(m));
                let grid_val = if let Some(extent) = drag_scale_extent(drag, dir, uniform) {
                    clamp_min(crate::part_drag::snap_scale_delta_from(
                        extent,
                        raw_delta,
                        move_inc,
                        symmetric,
                        drag.snap_origin,
                    ))
                } else {
                    let gv = if move_inc > 0.0 {
                        drag.snap_origin + snap(raw_delta - drag.snap_origin, move_inc)
                    } else {
                        raw_delta
                    };
                    clamp_min(gv)
                };
                if part_snap_on {
                    let grid_err = (move_inc > 0.0).then(|| (grid_val - raw_delta).abs());
                    if let Some(snap_d) = drag.soft_snapper.update_current_snap(
                        raw_delta,
                        grid_err,
                        (move_inc > 0.0).then_some(move_inc),
                        cam_pos,
                        cam_fwd,
                        cam_fov,
                    ) {
                        let clamped = clamp_min(snap_d);
                        // Never rebase `snap_origin` to a MIN_PART_SIZE-clamped value
                        // (e.g. -extent + 0.001), which would poison all subsequent
                        // grid steps with `.001` residue when pulling back out.
                        if min_d.is_none_or(|m| snap_d >= m + 1e-4) {
                            drag.snap_origin = clamped;
                        }
                        clamped
                    } else {
                        grid_val
                    }
                } else {
                    drag.soft_snapper.active = None;
                    grid_val
                }
            }
            Tool::Rotate => {
                // Keep `center_px` synced with the live camera so flying or
                // looking mid-rotate doesn't spin around a stale screen pixel.
                if let Some(live_center) = self.game.cam.project(rect, drag.origin) {
                    if (live_center - drag.center_px).length_sq() > 0.25 {
                        drag.center_px = live_center;
                        drag.last_angle = (p.y - live_center.y).atan2(p.x - live_center.x);
                    }
                }
                let a = (p.y - drag.center_px.y).atan2(p.x - drag.center_px.x);
                let pi = std::f32::consts::PI;
                drag.turned += (a - drag.last_angle + pi).rem_euclid(2.0 * pi) - pi;
                drag.last_angle = a;
                let axis = drag.axes.col(h.axis);
                // Screen y points down, so a clockwise screen turn is a
                // counter-clockwise turn about an axis that faces the camera.
                let facing = axis.dot(self.game.cam.pos - drag.origin) > 0.0;
                let mut deg = drag.turned.to_degrees();
                if facing {
                    deg = -deg;
                }
                snap(deg, rotate_inc)
            }
            Tool::Select | Tool::None | Tool::Transform | Tool::Lock => return,
        };
        let prev_amount = drag.amount;
        let amount_base = drag.amount_base;
        let ik_session = drag.ik.clone();
        let drag = drag.clone();
        let part_refs: Vec<Ref> = drag.parts.iter().map(|(r, _, _)| *r).collect();
        let already_connected = drag.prepared_joints.already_connected.clone();

        // Physical mode (`TransformHandlesImplementation._transformInverseKinematics`):
        // Move & Rotate handles drive Studio's IK solver directly.
        if let Some(ik_sess) = ik_session.filter(|_| matches!(h.tool, Tool::Move | Tool::Rotate)) {
            let (target_delta, t_stiff, r_stiff) = match h.tool {
                Tool::Move => (
                    Xform { pos: dir * wanted, rot: Mat3::IDENTITY },
                    mech::IK_MOVE_TRANSLATE_STIFFNESS,
                    mech::IK_MOVE_ROTATE_STIFFNESS,
                ),
                Tool::Rotate => {
                    let r = Mat3::from_axis_angle(drag.axes.col(h.axis), wanted.to_radians());
                    (
                        Xform { pos: drag.origin - r * drag.origin, rot: r },
                        mech::IK_ROTATE_TRANSLATE_STIFFNESS,
                        mech::IK_ROTATE_ROTATE_STIFFNESS,
                    )
                }
                _ => unreachable!(),
            };
            let (achieved_delta, moved_parts, orig_cframes, anchored) = {
                let Ok(mut ik) = ik_sess.0.lock() else { return };
                if ik.is_anchored() {
                    (Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }, Vec::new(), Vec::new(), true)
                } else {
                    let (delta, moved) = ik.move_to(target_delta, t_stiff, r_stiff, self.collisions);
                    let origs: Vec<(Ref, Xform)> = moved
                        .iter()
                        .filter_map(|(r, _)| ik.original_cframes().get(r).map(|cf| (*r, *cf)))
                        .collect();
                    (delta, moved, origs, false)
                }
            };
            if !anchored {
                for (r, cf) in &moved_parts {
                    self.game
                        .doc
                        .set_prop_live(*r, ustr("CFrame"), Variant::CFrame(cf.to_cframe()));
                }
                if h.tool == Tool::Rotate {
                    crate::part_drag::apply_model_pivots_about(
                        &mut self.game.doc,
                        &drag.pivots,
                        drag.origin,
                        drag.origin + achieved_delta.pos - (drag.origin - achieved_delta.rot * drag.origin),
                        achieved_delta.rot,
                    );
                } else {
                    crate::part_drag::apply_model_pivots(&mut self.game.doc, &drag.pivots, achieved_delta);
                }
                let achieved_amount = match h.tool {
                    Tool::Move => achieved_delta.pos.dot(dir),
                    Tool::Rotate => {
                        let q = glam::Quat::from_mat3(&achieved_delta.rot).normalize();
                        let (ax, ang) = q.to_axis_angle();
                        let sign = if ax.dot(drag.axes.col(h.axis)) >= 0.0 { 1.0 } else { -1.0 };
                        let wrapped = ang.to_degrees() * sign;
                        // Unwrap continuously past +/-180 deg relative to `drag.last_good`.
                        let diff = ((wrapped - drag.last_good + 180.0).rem_euclid(360.0)) - 180.0;
                        drag.last_good + diff
                    }
                    _ => wanted,
                };
                for (r, world) in gizmo_attachment_updates(&drag, dir, achieved_amount) {
                    let Some((_, _, parent)) = drag.attachments.iter().find(|(ar, _, _)| *ar == r) else {
                        continue;
                    };
                    let local = parent.to_local(&world);
                    self.game.doc.set_prop_live(r, ustr("CFrame"), Variant::CFrame(local.to_cframe()));
                }
                let (joint_highlights, computed_asm) = if self.join_surfaces {
                    let asm = drag.prepared_joints.same_assembly.clone().unwrap_or_else(|| {
                        std::rc::Rc::new(
                            crate::part_drag::rigid_assembly(&self.game.doc, &part_refs)
                                .into_iter()
                                .collect(),
                        )
                    });
                    let hl = self.compute_joint_preview(&part_refs, &already_connected, Some(&asm)).highlights;
                    (hl, Some(asm))
                } else {
                    (Vec::new(), None)
                };
                let total_amount = amount_base + achieved_amount;
                let snapped = match h.tool {
                    Tool::Move => move_inc > 0.0,
                    Tool::Rotate => rotate_inc > 0.0,
                    _ => false,
                };
                if snapped && (total_amount - prev_amount).abs() > 1e-3 {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                }
                if let Some(d) = self.drag.as_mut() {
                    d.amount = total_amount;
                    d.last_good = achieved_amount;
                    d.joint_highlights = joint_highlights;
                    if let Some(asm) = computed_asm {
                        d.prepared_joints.same_assembly = Some(asm);
                    }
                    for (r, orig_cf) in orig_cframes {
                        d.ik_originals
                            .entry(r)
                            .or_insert_with(|| Variant::CFrame(orig_cf.to_cframe()));
                    }
                    d.moved |= achieved_delta.pos.length() > 1e-4
                        || !achieved_delta.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5)
                        || !moved_parts.is_empty();
                }
            }
            return;
        }

        let make = |d: f32| gizmo_updates(&drag, dir, d, symmetric, uniform);
        // Collisions: stop cleanly flush at contact without overlapping
        // (TransformHandlesImplementation._safelyTransformParts /
        // ExtrudeHandles._binarySearchForGoodPartSize). When `wanted` overlaps
        // at `COLLISION_OVERLAP`, bisect with a tight `1e-5` tolerance (if the
        // start position isn't already penetrating) so moving/scaling into a
        // wall lands cleanly at `6.0` instead of overshooting to `6.001`.
        let amount = if self.collisions {
            let eps = if h.tool == Tool::Rotate { mech::COLLISION_EPS.to_degrees() } else { mech::COLLISION_EPS };
            if !self.overlaps_others(&make(wanted)) {
                wanted
            } else {
                let tight_tol = 1e-5;
                let start = if self.overlaps_others(&make(drag.last_good)) && !self.overlaps_others(&make(0.0)) {
                    0.0
                } else {
                    drag.last_good
                };
                let use_tight = !self.overlaps_others_tol(&make(start), tight_tol);
                let tol = if use_tight { tight_tol } else { mech::COLLISION_OVERLAP };
                let hits = |d: f32| self.overlaps_others_tol(&make(d), tol);
                let res = crate::part_drag::safe_amount(start, wanted, eps.min(1e-4), hits);
                // If snapping is on and a clean grid step sits within `eps` of
                // the bisected contact without overlapping, land exactly on it.
                let step = match h.tool {
                    Tool::Move | Tool::Scale if move_inc > 0.0 => move_inc,
                    Tool::Rotate if rotate_inc > 0.0 => rotate_inc,
                    _ => 0.0,
                };
                if step > 0.0 {
                    let cand = drag.snap_origin + snap(res - drag.snap_origin, step);
                    if (cand - res).abs() <= 2e-3 && !hits(cand) {
                        cand
                    } else {
                        res
                    }
                } else {
                    res
                }
            }
        } else {
            wanted
        };
        let total_amount = amount_base + amount;
        let snapped = match h.tool {
            Tool::Move | Tool::Scale => move_inc > 0.0,
            Tool::Rotate => rotate_inc > 0.0,
            _ => false,
        };
        if snapped && (total_amount - prev_amount).abs() > 1e-3 {
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
        }
        let updates = make(amount);
        if h.tool != Tool::Scale {
            if let (Some((_, old, _)), Some((_, new, _))) = (drag.parts.first(), updates.first()) {
                let rot = new.rot * old.rot.transpose();
                crate::part_drag::apply_model_pivots_about(&mut self.game.doc, &drag.pivots, old.pos, new.pos, rot);
            }
        }
        for (r, xf, size) in updates {
            self.game.doc
                .set_prop_live(r, ustr("CFrame"), Variant::CFrame(xf.to_cframe()));
            if h.tool == Tool::Scale {
                self.game.doc
                    .set_prop_live(r, ustr("Size"), Variant::Vector3(rustudio_core::math::rv3(size)));
            }
        }
        // Attachments use the same amount; their world frame turns back into
        // the local CFrame the parent's frame wants.
        for (r, world) in gizmo_attachment_updates(&drag, dir, amount) {
            let Some((_, _, parent)) = drag.attachments.iter().find(|(ar, _, _)| *ar == r) else {
                continue;
            };
            let local = parent.to_local(&world);
            self.game.doc.set_prop_live(r, ustr("CFrame"), Variant::CFrame(local.to_cframe()));
        }
        let (joint_highlights, computed_asm) = if self.join_surfaces && !part_refs.is_empty() {
            let asm = drag.prepared_joints.same_assembly.clone().unwrap_or_else(|| {
                std::rc::Rc::new(
                    crate::part_drag::rigid_assembly(&self.game.doc, &part_refs)
                        .into_iter()
                        .collect(),
                )
            });
            let hl = self.compute_joint_preview(&part_refs, &already_connected, Some(&asm)).highlights;
            (hl, Some(asm))
        } else {
            (Vec::new(), None)
        };
        if let Some(d) = self.drag.as_mut() {
            d.amount = total_amount;
            d.last_good = amount;
            d.joint_highlights = joint_highlights;
            if let Some(asm) = computed_asm {
                d.prepared_joints.same_assembly = Some(asm);
            }
            d.moved |= amount.abs() > 1e-4 || amount_base.abs() > 1e-4;
        }
    }

    pub(crate) fn duplicate_handle_drag(&mut self, map: &std::collections::HashMap<Ref, Ref>) {
        let Some(d) = self.drag.as_mut() else { return };
        d.parts.retain_mut(|(r, _, _)| {
            if let Some(copy) = map.get(r) { *r = *copy; true } else { false }
        });
        d.attachments.retain_mut(|(r, _, _)| {
            if let Some(copy) = map.get(r) { *r = *copy; true } else { false }
        });
        d.pivots.retain_mut(|p| { if let Some(copy) = map.get(&p.r) { p.r = *copy; true } else { false } });
        d.undo_pivots = Some(crate::part_drag::pivot_undo_baseline(&self.game.doc, &d.pivots));
        d.undo_parts = Some(d.parts.iter().filter_map(|(r, _, _)| {
            let props = &self.game.doc.dom.get_by_ref(*r)?.properties;
            let Variant::CFrame(cf) = props.get(&ustr("CFrame"))? else { return None };
            let Variant::Vector3(size) = props.get(&ustr("Size"))? else { return None };
            Some((*r, Xform::from_cframe(cf), rustudio_core::math::v3(*size)))
        }).collect());
        d.prepared_joints = crate::part_drag::PreparedDragJoints::default();
        d.joint_highlights.clear();
        d.ik_originals.clear();
        d.moved = false;
        let rebuild_ik = d.ik.is_some().then(|| {
            // Rebase drag origin/param/angle onto the copies' current live
            // transforms so the fresh IkDragger starts at zero delta instead
            // of double-applying the offset dragged prior to Ctrl+D.
            if d.handle.tool == Tool::Move {
                let dir = d.axes.col(d.handle.axis) * d.handle.sign;
                d.origin += dir * d.last_good;
                // Keep start_param aligned with the shifted origin (line `origin + t * dir`
                // shifted by `last_good * dir` decreases `closest_on_line` by `last_good`,
                // so `raw_delta = t_new - start_param_new = (t_old - last_good) - start_param_old`
                // starts at 0 without shifting start_param!).
            } else if d.handle.tool == Tool::Rotate {
                d.turned = 0.0;
            }
            d.amount_base += d.last_good;
            d.last_good = 0.0;
            d.snap_origin = 0.0;
            (d.parts.iter().map(|(r, _, _)| *r).collect::<Vec<_>>(), d.origin)
        });
        if let Some((part_refs, origin)) = rebuild_ik {
            let new_ik = crate::part_drag::IkSession::new(
                rustudio_physics::ik::IkDragger::new(&self.game.doc, &part_refs, origin),
            );
            if let Some(d) = self.drag.as_mut() {
                d.ik = Some(new_ik);
            }
        }
    }

    pub(crate) fn finish_drag(&mut self) {
        let Some(drag) = self.drag.take() else { return };
        if !drag.moved && drag.undo_parts.is_none() && drag.amount.abs() < 1e-4 {
            self.restore_drag_joints(drag.prepared_joints);
            return;
        }
        let mut seen_cf: std::collections::HashSet<Ref> = std::collections::HashSet::new();
        let mut changes = Vec::new();
        for (r, xf, size) in drag.undo_parts.as_ref().unwrap_or(&drag.parts) {
            let old_cf = Some(Variant::CFrame(xf.to_cframe()));
            if let Some(new_cf) = self.game
                .doc
                .dom
                .get_by_ref(*r)
                .and_then(|i| i.properties.get(&ustr("CFrame")).cloned())
            {
                seen_cf.insert(*r);
                changes.push((*r, ustr("CFrame"), old_cf, new_cf));
            }
            if drag.handle.tool == Tool::Scale || drag.had_scale {
                if let Some(new_size) = self.game
                    .doc
                    .dom
                    .get_by_ref(*r)
                    .and_then(|i| i.properties.get(&ustr("Size")).cloned())
                {
                    changes.push((
                        *r,
                        ustr("Size"),
                        Some(Variant::Vector3(rustudio_core::math::rv3(*size))),
                        new_size,
                    ));
                }
            }
        }
        for (r, old_cf) in &drag.ik_originals {
            if !seen_cf.insert(*r) {
                continue;
            }
            if let Some(new_cf) = self
                .game
                .doc
                .dom
                .get_by_ref(*r)
                .and_then(|i| i.properties.get(&ustr("CFrame")).cloned())
            {
                changes.push((*r, ustr("CFrame"), Some(old_cf.clone()), new_cf));
            }
        }
        // The Attachments the drag moved: their local CFrame before and now.
        for (r, world, parent) in drag.undo_attachments.as_ref().unwrap_or(&drag.attachments) {
            let old_local = parent.to_local(world);
            if let Some(new_cf) = self
                .game
                .doc
                .dom
                .get_by_ref(*r)
                .and_then(|i| i.properties.get(&ustr("CFrame")).cloned())
            {
                changes.push((*r, ustr("CFrame"), Some(Variant::CFrame(old_local.to_cframe())), new_cf));
            }
        }
        changes.extend(self.apply_motor6d_fixups(&drag.prepared_joints));
        let part_refs: Vec<Ref> = drag.parts.iter().map(|(r, _, _)| *r).collect();
        let created_joints = if self.join_surfaces && !part_refs.is_empty() {
            let preview = self.compute_joint_preview(
                &part_refs,
                &drag.prepared_joints.already_connected,
                drag.prepared_joints.same_assembly.as_deref(),
            );
            self.create_preview_joints(&preview)
        } else {
            Vec::new()
        };
        let label = if drag.had_scale {
            "Resize"
        } else {
            match drag.handle.tool {
                Tool::Move => "Move",
                Tool::Scale => "Resize",
                Tool::Rotate => "Rotate",
                Tool::Select | Tool::None | Tool::Transform | Tool::Lock => "Edit",
            }
        };
        changes.extend(crate::part_drag::pivot_changes(&self.game.doc, drag.undo_pivots.as_ref().unwrap_or(&drag.pivots)));
        self.game
            .doc
            .record_drag_with_removed(label, changes, created_joints, drag.prepared_joints.broken);
    }

    pub fn viewport_ui(&mut self, ui: &mut egui::Ui) {
        self.viewport_ui_inner(ui, false);
    }

    pub(crate) fn immersive_viewport_ui(&mut self, ui: &mut egui::Ui) {
        self.viewport_ui_inner(ui, true);
    }

    fn viewport_ui_inner(&mut self, ui: &mut egui::Ui, immersive: bool) {
        let full = ui.available_rect_before_wrap();
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        // Test > Device Simulator: its bar over the view; the 3D view, its
        // tools and picking live in the simulated device's screen; the rest
        // of the panel is letterbox (presses there do nothing).
        // On Mobile UI, the floating glass Device Simulator bar is drawn in
        // `mobile_editor_ui` so it sits cleanly below the floating mobile HUD
        // instead of underneath it.
        let mut sim_actions = Vec::new();
        let panel = if self.device_sim.shown && !immersive {
            if mobile {
                self.mobile_device_sim_panel(full, ui.ctx(), self.game.is_playing())
            } else {
                let bar = Rect::from_min_size(full.min, egui::vec2(full.width(), mech::DEVICE_BAR_HEIGHT));
                let playing = self.game.is_playing();
                sim_actions = crate::device_sim::toolbar::toolbar(ui, bar, &self.device_sim, playing, &mut self.ui_rects);
                Rect::from_min_max(egui::pos2(full.min.x, bar.max.y), full.max)
            }
        } else {
            full
        };
        self.game.view_panel = panel;
        let view_area = if mobile {
            panel
        } else {
            Rect::from_min_max(panel.min, egui::pos2(panel.max.x - mech::DEVICE_SCROLLBAR, panel.max.y))
        };
        self.game.device = if immersive { None } else { self.device_sim.view(view_area, ui.ctx().pixels_per_point()) };
        self.game.controller_on = !immersive && self.device_sim.controller;
        let frame_art = self.game.device.as_ref().and_then(|v| rustudio_core::devices::frame_art(&v.device.id));
        let rect = match &self.game.device {
            Some(v) => {
                // (a device bigger than the panel: its scroll bar and the
                // wheel over the letterbox scroll it)
                let over = self.device_sim.overflow(v, view_area);
                let track = crate::device_sim::frames::scrollbar_track(panel);
                let bar = ui.interact(track, egui::Id::new("devsim_scroll"), Sense::drag());
                let mut scroll = self.device_sim.scroll;
                if bar.dragged() && over.y > 0.0 {
                    scroll.y += bar.drag_delta().y * (track.height() + over.y) / track.height();
                }
                let wheel = ui.input(|i| i.smooth_scroll_delta);
                let on_letterbox = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| panel.contains(p) && !v.screen_win.contains(p));
                if on_letterbox && over != Vec2::ZERO {
                    scroll -= wheel;
                }
                scroll = scroll.clamp(Vec2::ZERO, over);
                if scroll != self.device_sim.scroll {
                    self.device_sim.scroll = scroll;
                    ui.ctx().request_repaint();
                }
                if mobile {
                    ui.painter_at(full).rect_filled(full, 0.0, theme::panel_dark());
                    let p = ui.painter_at(panel);
                    if over.y > 0.0 {
                        crate::device_sim::frames::paint_letterbox(&p, panel, scroll.y, over.y);
                    }
                    if let Some(art) = &frame_art {
                        crate::device_sim::frames::paint_body(&p, v, art);
                    }
                } else {
                    let p = ui.painter_at(panel);
                    crate::device_sim::frames::paint_letterbox(&p, panel, scroll.y, over.y);
                    if let Some(art) = &frame_art {
                        crate::device_sim::frames::paint_body(&p, v, art);
                    }
                }
                v.screen_win
            }
            None => if mobile { full } else { panel },
        };
        self.game.viewport_rect = rect;
        self.game.native_safe_insets = crate::android_bridge::play_safe_insets_for(ui.ctx());
        rustudio_render::grass_temporal::tick(&mut self.game.cam, ui.ctx());
        let selector = self.view_selector_rect(ui.ctx(), rect);
        let native_view_selector = !immersive
            && !self.mobile_chrome_hidden()
            && self.native_tool_loaded(crate::plugin_host::builtin_suite::VIEW_SELECTOR_ID)
            && self.ui.show_view_selector;
        let inspecting_pixel = rustudio_core::profiler::pixel_inspect::armed();
        let driving_play = self.game.play_game_input() && !inspecting_pixel;
        let ctx = ui.ctx().clone();
        let vp_layer = ui.layer_id();
        let modal_open = ctx.memory(|m| m.top_modal_layer()).is_some();
        let game_settings_open = self.cloud.settings_open;
        let ui_popup_open = !immersive && (modal_open
            || self.mobile_ui.menu_open
            || self.mobile_ui.insert_open
            || self.mobile_ui.open_dropdown.is_some()
            || self.mobile_ui.context_popover.is_some()
            || self.device_sim.popup.is_some()
            || self.device_sim.calibrating.is_some()
            || self.device_sim.manage.is_some()
            || self.ui.insert_popup.is_some()
            || self.ui.studio_settings.open
            || self.ui.beta_features.is_some()
            || (rustudio_core::rustudio_settings::mobile_ui()
                && (self.props.number_seq_editor.is_some() || self.props.color_seq_editor.is_some()))
            || game_settings_open
            || self.game.account.open
            || self.cloud.settings_open
            || self.plugin_store.ui.open
            || (self.mobile_ui.open_drawer == Some(crate::mobile_ui::MobileDrawer::Scripts)
                && self.mobile_ui.scripts_fullscreen)
            || (self
                .mobile_ui
                .open_drawer
                .is_some_and(crate::mobile_ui::MobileDrawer::is_wide_bottom_in_landscape)
                && self.mobile_ui.wide_drawer_fullscreen));
        let joy_layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("edit_fly_joystick_area"));
        let alt_layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("edit_fly_altitude_area"));
        let mobile_ui_on = rustudio_core::rustudio_settings::mobile_ui();
        let is_viewport_layer = |ed: &Editor, p: Pos2| -> bool {
            if modal_open && !immersive {
                return false;
            }
            match ctx.layer_id_at(p) {
                None => true,
                Some(l) => {
                    l == vp_layer
                        || l.order == egui::Order::Background
                        || ((l == joy_layer || l == alt_layer)
                            && !ed.mobile_ui.joystick_active
                            && ed.mobile_ui.altitude_touch.is_none()
                            && ((!mobile_ui_on && (ed.drag.is_some() || ed.part_drag.is_some()))
                                || ed.gui_gizmo.is_dragging()
                                || ed.gui_gizmo_wants_pointer(rect, p)
                                || ed.plugin_ui.core_gui_at(p)
                                || ed.plugin_ui.core_adornment_at(p, 14.0)))
                }
            }
        };
        let (ptr_hover, ptr_interact, ptr_press_origin, raw_touch_pos) = ctx.input(|i| {
            let touch_p = i.events.iter().rev().find_map(|ev| match *ev {
                egui::Event::Touch {
                    phase: egui::TouchPhase::Start | egui::TouchPhase::Move,
                    pos,
                    ..
                } => Some(pos),
                _ => None,
            });
            (
                i.pointer.hover_pos(),
                i.pointer.interact_pos(),
                i.pointer.press_origin(),
                touch_p,
            )
        });
        // On iOS/Android `Event::PointerGone` is stripped so `ptr_hover` stays
        // pinned to the last tapped Ribbon/Explorer button until overwritten.
        // Prefer live press/touch positions over stale hover so touching the 3D
        // viewport after clicking Move/Scale/Rotate never locks into `Sense::hover()`.
        let active_ptr = ptr_press_origin
            .or(raw_touch_pos)
            .or(ptr_interact)
            .or(ptr_hover);
        let vp_drag_active = self.drag.is_some()
            || self.pinch_scale.is_some()
            || self.part_drag.is_some()
            || self.marquee.is_some()
            || self.mobile_ui.look_touch.is_some()
            || self.game.look_grab.is_some();
        let over_comment = active_ptr.is_some_and(|p| self.part_comments.hit_test_pin(p));
        let over_ui_layer = ui_popup_open
            || over_comment
            || ptr_press_origin.is_some_and(|p| !is_viewport_layer(self, p))
            || (!vp_drag_active && active_ptr.is_some_and(|p| !is_viewport_layer(self, p)));
        let over_selector = native_view_selector
            && !driving_play
            && !over_ui_layer
            && active_ptr
                .is_some_and(|p| selector.contains(p) && !self.plugin_ui.core_gui_at(p));
        // Keep `Sense::click_and_drag()` across idle frames even when stale
        // `ptr_hover` sits over a HUD button (on iOS/Android `PointerGone` is
        // stripped): downgrading to `Sense::hover()` on idle frames causes
        // egui's next-frame `interact()` pass to drop the very next tap on the
        // 3D viewport. Top UI layers still win layer hit-testing, and
        // `over_ui_layer` / `is_viewport_layer` guard live pointer handling.
        let resp = ui.allocate_rect(
            rect,
            if over_selector || ui_popup_open || over_comment {
                Sense::hover()
            } else {
                Sense::click_and_drag()
            },
        );
        let context_menu_open = self.ui.viewport_menu_pos.is_some();
        let dt = ctx.input(|i| i.stable_dt).min(0.1);

        if !driving_play && self.game.cam.advance_view(dt) { ctx.request_repaint(); }

        // ---------------------------------------------------------- camera
        let (scroll, alt, ctrl, shift, delta) = ctx.input(|i| {
            (
                i.smooth_scroll_delta.y,
                i.modifiers.alt,
                i.modifiers.command,
                i.modifiers.shift,
                i.pointer.delta(),
            )
        });
        let _ = scroll;
        // While playing (the client's view), the mouse and keys belong to the
        // game: its camera scripts turn and zoom the view.
        let driving = self.game.play_game_input();
        let wheel = crate::game_view::wheel_events(&ctx);
        let notches: f32 = wheel.iter().sum();
        if !driving && (self.game.game_grab.is_some() || self.game.game_cursor_hidden) {
            self.game.release_game_mouse(&ctx);
        }
        let exclusive_user_plugin = !driving && self.plugins.has_exclusive_user_plugin();
        if driving {
            self.game.update_game_mouse(&ctx, &resp, delta, &wheel);
        } else if !context_menu_open
            && !over_selector
            && !over_ui_layer
            && resp.hovered()
            && notches != 0.0
            && !(exclusive_user_plugin && (ctrl || shift || alt))
        {
            if let Some(p) = resp.hover_pos() {
                let ray = self.game.cam.ray(rect, p);
                let hit = self.ray_distance(&ray);
                let prefs = crate::studio_settings::camera_prefs();
                if self.game.cam.mode == rustudio_render::camera::CameraMode::Orbit {
                    self.game.cam.orbit_wheel(notches, shift, &prefs);
                } else {
                    self.game.cam.zoom_toward(ray.dir, notches, shift, &prefs);
                }
                self.last_zoom = Some((ray.dir, hit));
            }
        }
        if !driving && !over_selector && !over_ui_layer {
            let prefs = crate::studio_settings::camera_prefs();
            let look = self.game.update_look_grab(&ctx, &resp, delta);
            if let Some(d) = look {
                self.game.cam.rotate(d.x, d.y, &prefs);
            }
            if resp.dragged_by(PointerButton::Middle) {
                if delta != egui::Vec2::ZERO {
                    self.game.cam.mode = rustudio_render::camera::CameraMode::Fly;
                }
                self.game.cam.pan(delta.x, delta.y, &prefs);
            }
            if alt
                && resp.dragged_by(PointerButton::Primary)
                && self.drag.is_none()
                && self.part_drag.is_none()
                && self.marquee.is_none()
                && self.gui_gizmo.drag.is_none()
                && !self.terrain_ed.stroke_active()
                && !self.plugin_ui.press_taken
                && !exclusive_user_plugin
            {
                // Don't orbit on the first frame of an Alt+handle drag (e.g.
                // Alt+Scale), which starts later in this frame at `start_drag`.
                let starting_on_handle = (ctx.input(|i| i.pointer.primary_pressed())
                    || resp.drag_started_by(PointerButton::Primary))
                    && self.tool != Tool::None
                    && !self.native_plugins_own_viewport()
                    && ctx
                        .input(|i| i.pointer.press_origin())
                        .or_else(|| resp.hover_pos())
                        .is_some_and(|p| {
                            let hs = self.handles(rect);
                            self.handle_at(rect, &hs, p).is_some()
                        });
                if !starting_on_handle {
                    self.game.cam.orbit(delta.x, delta.y, &prefs);
                }
            }
        } else if self.game.look_grab.is_some() {
            self.game.release_look_grab(&ctx);
        }
        // WASD / Q / E fly the camera wherever the mouse is (Studio), except
        // while a text field or the script editor has the keyboard, a game
        // TextBox is focused, the game has the input (Play), an in-app Client
        // window is focused, or Ctrl is held.
        let client_window_focused = self.game.is_multi_window() && self.game.focused_play_client().is_some();
        let keyboard_ok = !driving
            && !client_window_focused
            && !context_menu_open
            && !ctx.egui_wants_keyboard_input()
            && !self.props.enum_popup_open
            && self.game.gui.focus.is_none()
            && !self.plugin_ui.has_text_focus()
            && self.ui.insert_popup.is_none()
            && self.explorer.renaming.is_none()
            && !ctrl;
        let dt = self.game.fixed_dt.unwrap_or(dt);
        let mut moving = false;
        let mut ramp_mag = 0.0_f32;
        if !driving && !context_menu_open {
            let mut kb_dir = Vec3::ZERO;
            if keyboard_ok {
                use egui::Key;
                if self.game.phys.down(Key::W) {
                    kb_dir.z += 1.0;
                }
                if self.game.phys.down(Key::S) {
                    kb_dir.z -= 1.0;
                }
                if self.game.phys.down(Key::D) {
                    kb_dir.x += 1.0;
                }
                if self.game.phys.down(Key::A) {
                    kb_dir.x -= 1.0;
                }
                if self.game.phys.down(Key::E) {
                    kb_dir.y += 1.0;
                }
                if self.game.phys.down(Key::Q) {
                    kb_dir.y -= 1.0;
                }
            }
            let move_vec = kb_dir.normalize_or_zero() + self.mobile_ui.fly_vec;
            let mag = move_vec.length();
            if mag > 1e-4 {
                moving = true;
                ramp_mag = mag;
                self.game.cam.mode = rustudio_render::camera::CameraMode::Fly;
                self.game.cam.fly(
                    move_vec,
                    dt,
                    shift,
                    self.fly_boost() * mag,
                    &crate::studio_settings::camera_prefs(),
                );
                ctx.request_repaint();
            }
        }
        // Holding movement keys ramps the speed up. Studio clears its hold
        // counter as soon as no movement key is down, and while Shift is held.
        // For analog touch joystick creeping (< 0.75x), don't ramp up speed so
        // fine positioning stays slow and controllable.
        if moving && !shift && ramp_mag >= 0.75 {
            self.fly_held += dt;
            self.fly_idle = 0.0;
        } else if moving {
            self.fly_held = (self.fly_held - dt * 4.0).max(0.0);
            self.fly_idle = 0.0;
        } else {
            self.fly_idle += dt;
            self.fly_held = 0.0;
        }

        // ---------------------------------------------------------- render
        let vf_snaps = rustudio_engine::gui::vf_snap_pending();
        {
            let _s = rustudio_core::bench::scope("vp_scene_sync");
            self.game.scene.sync(&mut self.game.doc);
            // The parts of the ViewportFrames the GUI drew last frame
            // (plus Toolbox detail previews, plugin widgets, and pending
            // ViewportFrame:CaptureSnapshotAsync requests).
            self.toolbox_vf = if self.native_tool_loaded(crate::plugin_host::builtin_suite::TOOLBOX_ID) {
                self.toolbox.preview.frames(&mut self.game.doc)
            } else {
                Default::default()
            };
            let mut roots = self.game.gui.viewport_frames().clone();
            roots.extend(self.toolbox_vf.keys().copied());
            self.plugin_ui.collect_viewport_frames(&mut roots);
            for &(_, vf) in &vf_snaps {
                roots.insert(vf);
            }
            self.game.vf_scene.set_viewport_frames(&self.game.doc, &roots);
            self.game.vf_scene.sync(&mut self.game.doc);
        }
        // Publish unobstructed viewport rect + blocked overlay zones so the
        // unified virtual cursor engine knows when RMB over the 3D viewport
        // should lock cursor position for 3D camera orbit.
        let vm_rect = self.virtual_mouse.active_rect();
        // UIKit draws the actual hardware pointer; it still needs desktop
        // hover picking and direct part drags in the mobile editor.
        let vm_active = crate::virtual_mouse::is_virtual_mouse_active()
            || (cfg!(target_os = "ios") && crate::virtual_mouse::is_physical_mouse_active());
        {
            let mut vm_blocked = Vec::new();
            if let Some(r) = vm_rect {
                vm_blocked.push(r);
            }
            if self.mobile_ui.virtual_keyboard.panel_rect.is_positive() {
                vm_blocked.push(self.mobile_ui.virtual_keyboard.panel_rect);
            }
            if self.mobile_ui.joystick_zone_rect.is_positive() {
                vm_blocked.push(self.mobile_ui.joystick_zone_rect);
            }
            if self.mobile_ui.altitude_zone_rect.is_positive() {
                vm_blocked.push(self.mobile_ui.altitude_zone_rect);
            }
            if native_view_selector && !driving && selector.is_positive() {
                vm_blocked.push(selector);
            }
            let vm_vp = if ui_popup_open || over_comment || (modal_open && !immersive) {
                Rect::NOTHING
            } else {
                rect
            };
            ctx.data_mut(|d| {
                d.insert_temp(
                    egui::Id::new(crate::virtual_mouse::VM_VIEWPORT_ZONES_KEY),
                    (vm_vp, vm_blocked),
                );
            });
        }
        // On touchscreens `hover_pos()` is `None` on touch-down and touch-release,
        // so fall back to `interact_pointer_pos()` and always compute gizmo handles
        // while any touch is active so tap-to-select and gizmo drags never miss.
        let pointer = if over_ui_layer {
            None
        } else {
            resp.interact_pointer_pos()
                .or_else(|| resp.hover_pos())
                .filter(|&p| is_viewport_layer(self, p))
        };
        let has_touch = !over_ui_layer && ctx.input(|i| i.any_touches() || i.pointer.any_down());
        let plugin_owns_viewport = self.native_plugins_own_viewport();
        let pre_handles_computed = !immersive
            && !plugin_owns_viewport
            && self.marquee.is_none()
            && self.weld_place.is_none()
            && (pointer.is_some() || has_touch || resp.drag_started_by(PointerButton::Primary));
        let handles = if pre_handles_computed {
            self.handles(rect)
        } else {
            Vec::new()
        };
        let pre_handles_state = (pre_handles_computed
            && !self.game.is_playing()
            && self.drag.is_none()
            && self.part_drag.is_none())
        .then(|| {
            (
                selection_sig(&self.game.doc.selection),
                self.game.doc.journal_end(),
                self.tool,
                self.game.local_space,
                self.game.cam.pos.to_array().map(f32::to_bits),
                self.game.cam.yaw.to_bits(),
                self.game.cam.pitch.to_bits(),
            )
        });
        let hover_handle = if self.drag.is_none() {
            pointer.and_then(|p| self.handle_at(rect, &handles, p))
        } else {
            None
        };
        // (No hover outline while driving the live client game view, as in Studio,
        // nor on touchscreens where fingers don't hover and dragging the camera
        // would otherwise flash hover highlights over every part under the thumb.)
        let in_play = driving;
        let touch_ui = cfg!(any(target_os = "android", target_os = "ios"))
            || rustudio_core::rustudio_settings::mobile_ui()
            || rustudio_core::rustudio_settings::touch_device();
        let roblox_dragger_idle = !self.native_tool_loaded(crate::plugin_host::builtin_suite::DRAGGERS_ID)
            && self.tool == Tool::None
            && self.weld_place.is_none();
        self.hover = if hover_handle.is_none()
            && self.drag.is_none()
            && self.part_drag.is_none()
            && self.marquee.is_none()
            && !in_play
            && (!touch_ui || vm_active)
            && !self.clean_view
            && !immersive
            && !roblox_dragger_idle
            && !plugin_owns_viewport
            && !inspecting_pixel
        {
            pointer
                .filter(|p| self.tool == Tool::Lock || self.weld_place.is_some() || self.screen_gui_at(*p).is_none())
                .and_then(|p| {
                    if self.weld_place.is_some() {
                        self.hover_pick(rect, p, true).filter(|&r| {
                            self.game
                                .doc
                                .class_of(r)
                                .as_deref()
                                .is_some_and(|c| rustudio_core::doc::is_a(c, "BasePart"))
                        })
                    } else {
                        self.hover_pick(rect, p, alt)
                    }
                })
        } else {
            None
        };

        self.game.sync_view_draws(&ctx);
        self.sync_bee_preview(immersive);
        let mut lines: Vec<LineVertex> = Vec::new();
        // (RUSTUDIO_NO_GRID hides it for lighting comparisons with Studio;
        // Studio's Play view has none, tools/fidelity demo shots.)
        if self.show_grid
            && !driving
            && self.game.doc.kind == rustudio_core::doc::DocKind::Place
            && std::env::var_os("RUSTUDIO_NO_GRID").is_none()
            && !self.clean_view
            && !immersive
        {
            scene::grid_lines_at(&mut lines, self.ui.grid_size, [self.game.cam.pos.x, self.game.cam.pos.z]);
        }
        if !immersive {
            self.native_plugins_viewport_lines(&mut lines);
            if !self.clean_view && !driving {
                self.append_light_guide_lines(&mut lines);
                self.append_explosion_guide_lines(&mut lines);
                self.append_debug_gizmo_lines(&mut lines);
            }
        }
        let painter = ui.painter_at(rect);
        self.game.show_wireframe = self.show_wireframe && !self.clean_view;
        if immersive {
            // Render at the real viewport's physical size (respecting user
            // Performance resolution, bypassing any device/test size override).
            let previous = self.game.view_render_size.take();
            self.game.draw_world(&ctx, &painter, rect, lines, self.harness.run.started);
            self.game.view_render_size = previous;
        } else {
            self.game.draw_world(&ctx, &painter, rect, lines, self.harness.run.started);
        }
        self.hud.viewport_drawn |= self.game.viewport_drawn;
        self.hud.viewport_layer = Some(resp.layer_id);

        let playing = self.game.is_playing();
        let show_gui = self.ui.show_gui;
        self.game.show_core_gui = self.ui.show_core_gui;
        let gui_took = self.game.draw_view_gui(&ctx, &painter, rect, &resp, show_gui);
        // What plugins put in CoreGui, over the edit view, and the edit-mode
        // input plugins hear (src/plugin_host/widgets_ui.rs); a press a
        // CoreGui button, a handle or an active plugin's mouse took is not
        // the selection tool's.
        let plugin_took = if !immersive && !playing && show_gui && !inspecting_pixel {
            let took = self.plugin_viewport(&ctx, &painter, rect, &resp);
            self.plugin_keys(&ctx);
            took
        } else {
            false
        };
        {
            let mut extra = self.toolbox_vf.clone();
            self.plugin_ui.collect_vf_requests(&self.game.doc, &mut extra);
            for &(_, vf) in &vf_snaps {
                let laid = self.game.gui.vf_size_of(vf).or_else(|| self.plugin_ui.vf_size_of(vf));
                let size = rustudio_engine::gui::vf_snapshot_size(&self.game.doc, vf, laid);
                if let Some(req) = rustudio_engine::gui::vf_request_for(&self.game.doc, vf, size) {
                    extra.insert(vf, req);
                }
            }
            self.game.render_viewport_frames(&extra);
            if let (Some(r), Some(rs)) = (self.game.renderer.as_ref(), self.game.render_state.as_ref()) {
                self.toolbox.preview.set_texture(|vf| r.vf_texture(vf));
                self.plugin_ui.set_vf_textures(|vf| r.vf_texture(vf));
                for &(snap_id, vf) in &vf_snaps {
                    if !extra.contains_key(&vf) {
                        rustudio_engine::gui::vf_snap_complete(snap_id, String::new());
                    } else if let Some(png) = r.readback_vf_png(rs, vf) {
                        let uri = format!("rbxtemp://rustudio/vf_snap_{snap_id}.png");
                        rustudio_core::assets::register_generated(&uri, png);
                        rustudio_engine::gui::vf_snap_complete(snap_id, uri);
                    }
                }
            } else {
                for &(snap_id, _) in &vf_snaps {
                    rustudio_engine::gui::vf_snap_complete(snap_id, String::new());
                }
            }
        }
        if immersive {
            let adorn = std::mem::take(&mut self.game.extra_adorn);
            let highlights = std::mem::take(&mut self.game.extra_highlights);
            self.game.finish_view_gui(&ctx, rect, dt);
            self.game.extra_adorn = adorn;
            self.game.extra_highlights = highlights;
            // Same game input path, without editor gizmos, selection, context
            // menus or native plugin tools intercepting clicks.
            self.game.game_viewport(ui, rect, &resp, gui_took);
            return;
        }
        if self.game.play.is_none() {
            self.game
                .extra_adorn
                .extend(self.plugin_ui.core.collect_depth_tested_adornments(&self.game.doc));
        }
        self.game.finish_view_gui(&ctx, rect, dt);
        // The frame's rounded screen corners and cut-out, over the picture.
        if let (Some(v), Some(art)) = (&self.game.device, &frame_art) {
            crate::device_sim::frames::paint_over(&ui.painter_at(panel), v, art);
        }
        if !mobile {
            self.device_sim_windows(&ctx, panel, sim_actions);
        }

        // Team Create collaborator camera name labels (Studio 0.748        // CloudEditAdornable): projected sphere center,
        // zero offset, centered X/Y, 14px, white text with black outline, no
        // background box, hidden when behind camera.
        if !self.cloud.collaborator_labels.is_empty() {
            let label_painter = painter.with_clip_rect(rect);
            let font = egui::FontId::new(14.0, egui::FontFamily::Name("bold".into()));
            for (world, name) in &self.cloud.collaborator_labels {
                let Some(point) = self.game.cam.project(rect, *world) else { continue; };
                if !rect.contains(point) {
                    continue;
                }
                for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    label_painter.text(
                        point + egui::vec2(dx, dy),
                        egui::Align2::CENTER_CENTER,
                        name,
                        font.clone(),
                        Color32::BLACK,
                    );
                }
                label_painter.text(point, egui::Align2::CENTER_CENTER, name, font.clone(), Color32::WHITE);
            }
        }

        // Playing: clicks, keys and the hotbar go to the game.
        // (a press a plugin took keeps its release and drag: not the editor's click)
        let (pressed, held) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
        if pressed {
            self.plugin_ui.press_taken = plugin_took;
        }
        let press_taken = self.plugin_ui.press_taken;
        if !held && !pressed {
            self.plugin_ui.press_taken = false;
        }
        // Gizmo handles on a part selected in Explorer stay usable even in
        // Client Play view (including Alt+Scale), without sending a game click underneath them.
        let over_handle = self.drag.is_some()
            || (self.tool != Tool::None
                && self.weld_place.is_none()
                && pointer.is_some_and(|p| self.handle_at(rect, &handles, p).is_some()));
        let in_game = self.game.game_viewport(ui, rect, &resp, gui_took || over_handle) || plugin_took;
        if let Some(Some(p0)) = self.weld_place {
            let valid = self.game.doc.exists(p0)
                && self
                    .game
                    .doc
                    .class_of(p0)
                    .as_deref()
                    .is_some_and(|c| rustudio_core::doc::is_a(c, "BasePart"));
            if !valid {
                self.weld_place = Some(None);
            }
        }
        let picking_ref = self.props.ref_pick.is_some();
        if picking_ref && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.props.ref_pick = None;
        }
        if inspecting_pixel && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            rustudio_core::profiler::pixel_inspect::set_armed(false);
            ctx.request_repaint();
        }
        if self.part_comments.cursor_mode
            && !ctx.egui_wants_keyboard_input()
            && !self.plugin_ui.has_text_focus()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.part_comments.cursor_mode = false;
            ctx.request_repaint();
        }
        if self.weld_place.is_some()
            && !ctx.egui_wants_keyboard_input()
            && !self.plugin_ui.has_text_focus()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.weld_place = None;
            ctx.request_repaint();
        }
        let inspecting_pixel = rustudio_core::profiler::pixel_inspect::armed();
        let picking_ref = self.props.ref_pick.is_some();
        let comment_pick = self.part_comments.cursor_mode;
        let weld_pick = self.weld_place.is_some();
        let modal_pick = picking_ref || inspecting_pixel || comment_pick || weld_pick;
        if !modal_pick
            && !in_game
            && self.tool == Tool::Lock
            && !ctx.egui_wants_keyboard_input()
            && !self.plugin_ui.has_text_focus()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.exit_lock_tool();
        }
        if modal_pick && resp.hovered() && !in_game {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }

        #[cfg(test)]
        let mobile_on = gizmo_tests::test_mobile_ui_override()
            .unwrap_or_else(rustudio_core::rustudio_settings::mobile_ui);
        #[cfg(not(test))]
        let mobile_on = rustudio_core::rustudio_settings::mobile_ui();
        let touch_dev = rustudio_core::rustudio_settings::touch_device();
        let desktop_fly_pad = !mobile_on && rustudio_core::rustudio_settings::desktop_fly_pad();
        let has_raw_touch = ctx.input(|i| {
            i.any_touches() || i.events.iter().any(|ev| matches!(ev, egui::Event::Touch { .. }))
        });
        let touch_look_mode = cfg!(any(target_os = "android", target_os = "ios"))
            || mobile_on
            || touch_dev
            || (desktop_fly_pad && has_raw_touch);
        let plugin_on_pad = (touch_look_mode || desktop_fly_pad)
            && (self.mobile_ui.joystick_active
                || self.mobile_ui.altitude_touch.is_some()
                || ptr_press_origin.or(pointer).is_some_and(|p| {
                    self.mobile_ui.joystick_zone_rect.contains(p)
                        || self.mobile_ui.altitude_zone_rect.contains(p)
                        || vm_rect.is_some_and(|r| r.contains(p))
                }));
        let mut plugin_resp = resp.clone();
        if plugin_on_pad || over_ui_layer {
            plugin_resp.sense = Sense::hover();
        }

        // Modular native plugins that own viewport picking/draggers (such as
        // the Animation Editor) get the left button before normal Studio tools.
        let native_plugin_dragging = !in_game
            && !alt
            && !modal_pick
            && self.native_plugins_viewport_ui(&ctx, &painter, rect, &plugin_resp);
        let native_plugin_blocked = native_plugin_dragging || (!in_game && !alt && plugin_owns_viewport);

        // The Terrain Editor's brush has the left button while one is picked
        // (and an already-started stroke stays owned even if Alt is pressed mid-stroke).
        let terrain_brushing = !native_plugin_blocked
            && !in_game
            && (!alt || self.terrain_ed.stroke_active())
            && !modal_pick
            && self.native_tool_loaded(crate::plugin_host::builtin_suite::TERRAIN_EDITOR_ID)
            && self.terrain_brush_ui(&ctx, rect, &resp, pointer, &painter);
        let brushing = native_plugin_blocked || terrain_brushing;

        if self.part_drag.is_some() {
            for (key, tilt) in [(egui::Key::R, false), (egui::Key::T, true)] {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key)) {
                    self.rotate_part_drag(tilt);
                }
            }
        }
        if self.part_drag.is_some() || self.drag.is_some() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::H)) {
                crate::part_drag::HOTKEY_HELP_HIDDEN.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        // Studio Shift+C toggles Snap to Parts; Shift+X toggles Grid Snap;
        // plain C toggles Comment Cursor (Roblox Studio's Toggle Comment Cursor).
        if !ctx.egui_wants_keyboard_input() && !self.plugin_ui.has_text_focus() && !driving {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::C)) {
                self.part_snap = !self.part_snap;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::X)) {
                self.game.snap_move = !self.game.snap_move;
            }
            if !in_game
                && !exclusive_user_plugin
                && !ctx.input(|i| i.pointer.secondary_down())
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::C))
            {
                self.part_comments.toggle_cursor_mode();
                ctx.request_repaint();
            }
        }
        // -------------------------------------------------- select & gizmo
        let customizing = self.mobile_ui.customize_mode || self.mobile_ui.desktop_fly_customize;
        let gui_gizmo_took = self.gui_gizmo_input(
            &ctx,
            rect,
            &resp,
            pointer,
            customizing || in_game || press_taken || brushing || modal_pick || self.tool == Tool::Lock,
        );
        let box_select_active = touch_look_mode && self.mobile_ui.box_select_mode;

        // Multi-touch gizmo routing: allows pressing 2 gizmos at once (e.g.
        // scaling both opposite blue handles simultaneously, or two axes at once)
        // and cleanly hands off when either finger lifts first.
        // Copy touch events out of `ctx.input` first — calling `ctx.layer_id_at`
        // inside `ctx.input` deadlocks egui's RwLock.
        let raw_touch_events: Vec<(egui::TouchId, egui::TouchPhase, Pos2)> = if touch_look_mode {
            ctx.input(|i| {
                i.events
                    .iter()
                    .filter_map(|ev| match *ev {
                        egui::Event::Touch { id, phase, pos, .. } => Some((id, phase, pos)),
                        _ => None,
                    })
                    .collect()
            })
        } else {
            Vec::new()
        };
        let mut gizmo_touch_ids_used: Vec<egui::TouchId> = Vec::new();
        if touch_look_mode
            && !customizing
            && !driving
            && !over_selector
            && !ui_popup_open
            && !context_menu_open
            && !brushing
            && !modal_pick
            && !self.plugin_ui.adorn_or_gui_taken
            && !gui_gizmo_took
            && !self.gui_gizmo.is_dragging()
            && !self.gui_gizmo.is_editing_text()
            && !box_select_active
            && !matches!(self.tool, Tool::None | Tool::Lock)
        {
            let stick_zone = self.mobile_ui.joystick_zone_rect;
            let alt_zone = self.mobile_ui.altitude_zone_rect;
            let in_pad_zone = |p: Pos2| stick_zone.contains(p) || alt_zone.contains(p);
            let pad_ids = [
                self.mobile_ui.joystick_touch.map(|(id, _, _)| id),
                self.mobile_ui.altitude_touch.map(|(id, _)| id),
            ];
            let mut gizmo_touch_moved = false;
            for &(id, phase, pos) in &raw_touch_events {
                if pad_ids.contains(&Some(id)) {
                    continue;
                }
                match phase {
                    egui::TouchPhase::Start => {
                        let pad_busy = self.mobile_ui.joystick_active || self.mobile_ui.altitude_touch.is_some();
                        if !rect.contains(pos)
                            || self.plugin_ui.core_gui_at(pos)
                            || self.plugin_ui.core_adornment_at(pos, 14.0)
                            || self.gui_gizmo_wants_pointer(rect, pos)
                        {
                            continue;
                        }
                        // Allow grabbing a visible Move/Scale/Rotate gizmo handle even if it
                        // overlaps the idle fly pad zone in a compact Desktop viewport.
                        let hit_handle = (self.drag.is_none() && self.pinch_scale.is_none())
                            .then(|| self.handle_at(rect, &handles, pos))
                            .flatten();
                        if let Some(h) = hit_handle.filter(|_| !pad_busy && (is_viewport_layer(self, pos) || in_pad_zone(pos))) {
                            self.mobile_ui.context_popover = None;
                            self.mobile_ui.look_touch = None;
                            self.mobile_ui.long_press = None;
                            self.start_drag_with_touch(rect, h, pos, Some(id));
                            gizmo_touch_ids_used.push(id);
                            continue;
                        }
                        if !is_viewport_layer(self, pos) || in_pad_zone(pos) {
                            continue;
                        }
                        if self.drag.is_none() && self.pinch_scale.is_none() {
                            if let Some(h) = hit_handle {
                                self.mobile_ui.context_popover = None;
                                self.mobile_ui.look_touch = None;
                                self.mobile_ui.long_press = None;
                                self.start_drag_with_touch(rect, h, pos, Some(id));
                                gizmo_touch_ids_used.push(id);
                            }
                        } else if let Some((h1, primary_tid, has_extra)) = self
                            .drag
                            .as_ref()
                            .map(|d| (d.handle, d.primary_touch, d.extra.is_some()))
                        {
                            if !has_extra && primary_tid != Some(id) {
                                let live_handles = self.handles(rect);
                                if let Some(h2) =
                                    self.handle_at_excluding(rect, &live_handles, pos, Some(h1))
                                {
                                    self.mobile_ui.context_popover = None;
                                    self.mobile_ui.look_touch = None;
                                    self.mobile_ui.long_press = None;
                                    self.attach_second_gizmo(rect, h2, id, pos);
                                    gizmo_touch_ids_used.push(id);
                                }
                            }
                        }
                    }
                    egui::TouchPhase::Move => {
                        if let Some(d) = self.drag.as_mut() {
                            if d.primary_touch == Some(id) {
                                d.primary_last_pos = pos;
                                gizmo_touch_moved = true;
                                gizmo_touch_ids_used.push(id);
                            } else if let Some(ex) = d.extra.as_mut().filter(|e| e.touch_id == id) {
                                ex.last_pos = pos;
                                gizmo_touch_moved = true;
                                gizmo_touch_ids_used.push(id);
                            }
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        let owned = self.drag.as_ref().is_some_and(|d| {
                            d.primary_touch == Some(id)
                                || d.extra.as_ref().is_some_and(|e| e.touch_id == id)
                        });
                        if owned {
                            gizmo_touch_ids_used.push(id);
                            self.release_gizmo_touch(rect, id);
                            if self.drag.is_none() && !self.mobile_ui.viewport_touches.is_empty() {
                                self.mobile_ui.suppress_look_until_no_touches = true;
                            }
                        }
                    }
                }
            }
            if gizmo_touch_moved {
                if self.drag.as_ref().is_some_and(|d| d.extra.is_some()) {
                    self.update_dual_gizmo_drag(rect, ctrl, alt, shift);
                } else if let Some(pos) = self
                    .drag
                    .as_ref()
                    .filter(|d| d.primary_touch.is_some())
                    .map(|d| d.primary_last_pos)
                {
                    self.update_drag_with_modifiers(rect, pos, ctrl, alt, shift);
                }
            }
            if self.drag.as_ref().is_some_and(|d| d.primary_touch.is_some())
                && ctx.input(|i| !i.any_touches() && !i.pointer.any_down())
            {
                self.finish_drag();
            }
        } else if self.drag.as_ref().is_some_and(|d| d.primary_touch.is_some())
            && (ui_popup_open || customizing || driving)
        {
            self.finish_drag();
        }

        let mouse_primary_active = (self.drag.as_ref().is_some_and(|d| d.primary_touch.is_none())
            || self.part_drag.is_some()
            || self.marquee.is_some())
            && ctx.input(|i| i.pointer.primary_down());
        let primary_drag = (resp.dragged_by(PointerButton::Primary) || mouse_primary_active)
            && !customizing
            && !gui_gizmo_took
            && (!alt || self.drag.is_some() || self.part_drag.is_some() || self.marquee.is_some())
            && (!in_game || self.drag.is_some())
            && !brushing
            && !modal_pick;
        // Grab gizmo handles immediately on LMB press (before egui's mouse-drag
        // distance threshold) so clicking a handle and flying with WASD without
        // moving the mouse first keeps the grab instead of losing the handle
        // once the camera moves.
        if pressed
            && !has_raw_touch
            && resp.is_pointer_button_down_on()
            && !customizing
            && !gui_gizmo_took
            && !matches!(self.tool, Tool::None | Tool::Lock)
            && !press_taken
            && !brushing
            && !modal_pick
            && self.drag.is_none()
            && self.pinch_scale.is_none()
        {
            if let Some(p) = ctx.input(|i| i.pointer.press_origin()).or(pointer) {
                let on_pad = self.mobile_ui.joystick_zone_rect.contains(p)
                    || self.mobile_ui.altitude_zone_rect.contains(p);
                if !(on_pad && (touch_look_mode || desktop_fly_pad) && !in_game) {
                    if let Some(h) = self.handle_at(rect, &handles, p) {
                        self.mobile_ui.context_popover = None;
                        self.start_drag(rect, h, p);
                    }
                }
            }
        }
        if resp.drag_started_by(PointerButton::Primary)
            && !customizing
            && !gui_gizmo_took
            && !matches!(self.tool, Tool::None | Tool::Lock)
            && !press_taken
            && !brushing
            && !modal_pick
            && self.drag.is_none()
            && self.pinch_scale.is_none()
        {
            if let Some(p) = ctx.input(|i| i.pointer.press_origin()).or(pointer) {
                let on_pad = self.mobile_ui.joystick_zone_rect.contains(p)
                    || self.mobile_ui.altitude_zone_rect.contains(p);
                // A handle takes the press even with Alt held (Alt = scale all axes),
                // and even during Client Play view when a part is selected.
                if on_pad && (touch_look_mode || desktop_fly_pad) && !in_game {
                    // Yield to the Edit fly joystick / altitude buttons.
                } else if let Some(h) = self.handle_at(rect, &handles, p) {
                    self.mobile_ui.context_popover = None;
                    self.start_drag(rect, h, p);
                } else if in_game || alt {
                } else if box_select_active {
                    self.mobile_ui.context_popover = None;
                    self.marquee = Some(p);
                    self.marquee_base = if ctrl || shift || self.mobile_ui.multi_select_add {
                        self.game.doc.selection.clone()
                    } else {
                        Vec::new()
                    };
                    self.marquee_centres.begin_drag(&self.marquee_base);
                } else if touch_look_mode && !(vm_active && !has_raw_touch) {
                    // On touchscreens / Mobile UI, only allow instant 1-finger free-drag
                    // of a selected part in `Tool::Select`. In Move/Scale/Rotate/Transform,
                    // gizmo handles manipulate the part while dragging anywhere off a handle
                    // (even over the selected part body) cleanly orbits the camera.
                    let can_touch_drag_part = !self.mobile_ui.joystick_active
                        && self.mobile_ui.altitude_touch.is_none()
                        && self.mobile_ui.viewport_touches.len() <= 1
                        && self.screen_gui_at(p).is_none()
                        && self.tool == Tool::Select
                        && self.is_selected_draggable_at(rect, p);
                    if can_touch_drag_part && self.start_part_drag(rect, p, false) {
                        self.mobile_ui.context_popover = None;
                        self.mobile_ui.look_touch = None;
                        self.mobile_ui.long_press = None;
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    }
                } else if self.screen_gui_at(p).is_some() {
                    // A ScreenGui object under the pointer blocks 3D part drag /
                    // 3D marquee (UIEditor handles GUI dragging when active).
                    // SurfaceGuis / BillboardGuis on parts don't: the part under
                    // them still drags and hovers.
                } else if matches!(self.tool, Tool::Select | Tool::Move | Tool::Scale | Tool::Rotate | Tool::Transform)
                    && self.start_part_drag(rect, p, ctrl || shift)
                {
                    // Studio: pressing on a part and dragging moves it (src/part_drag.rs).
                } else {
                    self.marquee = Some(p);
                    self.marquee_base = if ctrl || shift { self.game.doc.selection.clone() } else { Vec::new() };
                    self.marquee_centres.begin_drag(&self.marquee_base);
                }
            }
        }
        if primary_drag {
            let drag_pos = self
                .game
                .look_grab
                .as_ref()
                .map(|g| g.start)
                .or_else(|| ctx.input(|i| i.pointer.interact_pos()))
                .or_else(|| self.drag.as_ref().map(|d| d.primary_last_pos));
            if let Some(p) = drag_pos {
                if self.drag.as_ref().is_some_and(|d| d.primary_touch.is_none()) {
                    self.update_drag_with_modifiers(rect, p, ctrl, alt, shift);
                } else if let Some(d) = self.part_drag.as_mut() {
                    // Shift held: no grid snapping (DraggerContext.shouldGridSnap).
                    d.shift = shift;
                    // Alt held: keep the starting orientation (no Align Dragged Objects).
                    d.alt = alt;
                    self.update_part_drag(rect, p);
                } else if let Some(start) = self.marquee {
                    // Studio highlights what the box holds while it is dragged.
                    // From 3 px of mouse travel (DragSelector.updateDrag).
                    if (p - start).length() >= mech::DRAG_SELECT_MIN_PX {
                        self.marquee_pick_live(rect, Rect::from_two_pos(start, p));
                    }
                }
            }
        }
        let mut suppress_click_after_long_press = false;
        let mut touch_tap_pick_pos: Option<Pos2> = None;
        // Touch / Mobile UI Edit camera look-around, pinch-to-scale (main editing),
        // 2-finger pan, and stationary long-press Quick Context Popover.
        // Only lock touch look when the press hit a plugin's 3D adornment or 2D
        // CoreGui (`adorn_or_gui_taken`), NOT on `press_taken` (which is true for
        // any active PluginMouse like SelectDragger even on empty sky).
        let plugin_adorn_dragging = self.plugin_ui.adorn_or_gui_taken;
        if ui_popup_open
            || native_plugin_dragging
            || plugin_adorn_dragging
            || gui_gizmo_took
            || self.gui_gizmo.is_dragging()
            || self.gui_gizmo.is_editing_text()
        {
            self.mobile_ui.look_touch = None;
            self.mobile_ui.look_touch_origin = None;
            self.mobile_ui.look_touch_engaged = false;
            self.mobile_ui.touch_tap_origin = None;
            self.mobile_ui.long_press = None;
            self.mobile_ui.viewport_touches.clear();
            self.mobile_ui.two_finger_tap.cancel();
            if ctx.input(|i| !i.any_touches() && !i.pointer.any_down()) {
                self.mobile_ui.suppress_look_until_no_touches = false;
            }
            self.finish_pinch_scale();
            if self.part_drag.is_some() {
                self.finish_part_drag();
            }
        }
        if touch_look_mode
            && !customizing
            && !driving
            && !over_selector
            && !ui_popup_open
            && !context_menu_open
            && !terrain_brushing
            && !native_plugin_dragging
            && !plugin_adorn_dragging
            && !gui_gizmo_took
            && !self.gui_gizmo.is_dragging()
            && !self.gui_gizmo.is_editing_text()
        {
            let stick_zone = self.mobile_ui.joystick_zone_rect;
            let alt_zone = self.mobile_ui.altitude_zone_rect;
            let vk_rect = self.mobile_ui.virtual_keyboard.panel_rect;
            let in_pad_zone = |p: Pos2| {
                stick_zone.contains(p)
                    || alt_zone.contains(p)
                    || vm_rect.is_some_and(|r| r.contains(p))
                    || vk_rect.contains(p)
            };
            let pad_ids = [
                self.mobile_ui.joystick_touch.map(|(id, _, _)| id),
                self.mobile_ui.altitude_touch.map(|(id, _)| id),
            ];

            // Stationary long-press (~420ms, <12dp drift from initial touch-down) opens the
            // quick action / insert popover. Once a touch drifts, pinches, drags, or uses
            // the fly joystick, it stays Cancelled until lifted so pausing mid-camera-move
            // never opens the menu.
            use crate::mobile_ui::LongPressPhase;
            let allow_long_press = if mobile_on {
                self.mobile_ui.layout.long_press_menu && !self.mobile_ui.hud_hidden
            } else {
                rustudio_core::rustudio_settings::touch_device() || !raw_touch_events.is_empty()
            };
            if allow_long_press && !box_select_active && !plugin_owns_viewport && !exclusive_user_plugin {
                let (primary_down, primary_pressed, cur_pos, multi_touch) = ctx.input(|i| (
                    i.pointer.primary_down(),
                    i.pointer.primary_pressed(),
                    i.pointer.interact_pos(),
                    i.multi_touch().is_some(),
                ));
                // Note: do NOT treat `look_touch.is_some()` as `multi_active` here —
                // every single-finger viewport touch starts a `look_touch` on TouchPhase::Start
                // before any drag movement happens. Camera movement cancels long-press via the
                // 12dp drift check below so stationary holds work reliably everywhere.
                let multi_active = multi_touch
                    || self.mobile_ui.viewport_touches.len() >= 2
                    || raw_touch_events
                        .iter()
                        .filter(|&&(_, ph, _)| ph == egui::TouchPhase::Start)
                        .count()
                        >= 2
                    || self.pinch_scale.is_some()
                    || self.mobile_ui.joystick_active
                    || self.mobile_ui.altitude_touch.is_some()
                    || self.mobile_ui.suppress_look_until_no_touches;
                let gesture_busy = multi_active
                    || self.drag.is_some()
                    || self.part_drag.is_some()
                    || self.marquee.is_some()
                    || self.plugin_ui.adorn_or_gui_taken;
                if primary_down {
                    if let Some((started_at, origin, phase)) = &mut self.mobile_ui.long_press {
                        let origin = *origin;
                        let drifted = cur_pos.is_some_and(|p| (p - origin).length() > 16.0);
                        if gesture_busy || drifted {
                            if *phase == LongPressPhase::Pending {
                                *phase = LongPressPhase::Cancelled;
                            }
                        } else if *phase == LongPressPhase::Pending {
                            if started_at.elapsed().as_millis() >= 380 {
                                *phase = LongPressPhase::Fired;
                                let pos = cur_pos.unwrap_or(origin);
                                self.mobile_ui.look_touch = None;
                                self.mobile_ui.suppress_look_until_no_touches = true;
                                crate::android_bridge::haptic(crate::android_bridge::HapticKind::Heavy);
                                let hit = self.pick(rect, pos, false);
                                if let Some(r) = hit {
                                    if !self.game.doc.selection.contains(&r) {
                                        self.game.doc.selection = vec![r];
                                    }
                                }
                                if mobile_on {
                                    let ray = self.game.cam.ray(rect, pos);
                                    let dist = self.ray_distance(&ray).unwrap_or_else(|| {
                                        if ray.dir.y.abs() > 1e-3 && (0.0 - ray.origin.y) / ray.dir.y > 0.0 {
                                            ((0.0 - ray.origin.y) / ray.dir.y).min(80.0)
                                        } else {
                                            18.0
                                        }
                                    });
                                    let world_pos = ray.origin + ray.dir * dist.clamp(4.0, 80.0);
                                    self.mobile_ui.context_popover = Some(crate::mobile_ui::TouchContextPopover {
                                        screen_pos: pos,
                                        hit_part: hit,
                                        world_pos,
                                    });
                                    log::info!("mobile_ctx: popover opened (hit={})", hit.is_some());
                                } else {
                                    // Desktop UI on touchscreen: open Studio's full right-click
                                    // context menu (Cut/Copy/Paste/Duplicate/Delete/Group/Insert...).
                                    self.ui.viewport_menu_pos = Some(pos);
                                    self.ui.viewport_menu_rect = None;
                                }
                            } else {
                                ctx.request_repaint_after(std::time::Duration::from_millis(40));
                            }
                        }
                    } else if primary_pressed && !gesture_busy && resp.is_pointer_button_down_on() {
                        if let Some(pos) = cur_pos {
                            if rect.contains(pos)
                                && is_viewport_layer(self, pos)
                                && !in_pad_zone(pos)
                                && !self.plugin_ui.core_gui_at(pos)
                                && !self.plugin_ui.core_adornment_at(pos, 14.0)
                                && !self.gui_gizmo_wants_pointer(rect, pos)
                                && self.handle_at(rect, &handles, pos).is_none()
                            {
                                self.mobile_ui.long_press = Some((
                                    rustudio_core::time::Instant::now(),
                                    pos,
                                    LongPressPhase::Pending,
                                ));
                                ctx.request_repaint_after(std::time::Duration::from_millis(60));
                            }
                        }
                    }
                } else {
                    if self.mobile_ui.long_press.is_some_and(|(_, _, phase)| phase == LongPressPhase::Fired) {
                        suppress_click_after_long_press = true;
                    }
                    self.mobile_ui.long_press = None;
                }
            } else {
                self.mobile_ui.long_press = None;
            }

            let long_press_fired = suppress_click_after_long_press
                || self.mobile_ui.long_press.is_some_and(|(_, _, phase)| phase == LongPressPhase::Fired);
            let long_press_holding_still = self.mobile_ui.long_press.is_some_and(|(_, origin, phase)| {
                phase == LongPressPhase::Pending
                    && !self.mobile_ui.joystick_active
                    && ptr_interact.is_none_or(|p| (p - origin).length() <= 5.0)
            });
            let mut secondary_look_delta = Vec2::ZERO;
            let mut secondary_look_active = false;
            let mut two_finger_undo_fired = false;
            let touch_now = ctx.input(|i| i.time);
            let pad_touch_starting_now = raw_touch_events
                .iter()
                .any(|&(_, phase, pos)| phase == egui::TouchPhase::Start && in_pad_zone(pos));
            let vk = &self.mobile_ui.virtual_keyboard;
            let vm = &self.virtual_mouse;
            self.mobile_ui
                .viewport_touches
                .retain(|(tid, _)| !pad_ids.contains(&Some(*tid)) && !vk.is_touch_owned(*tid) && !vm.is_touch_owned(*tid));
            if in_game
                || self.mobile_ui.joystick_active
                || self.mobile_ui.joystick_touch.is_some()
                || self.mobile_ui.altitude_touch.is_some()
                || pad_touch_starting_now
                || self.drag.is_some()
                || self.part_drag.is_some()
                || self.pinch_scale.as_ref().is_some_and(|p| p.engaged)
            {
                self.mobile_ui.two_finger_tap.invalidate();
            }
            for &(id, phase, pos) in &raw_touch_events {
                if pad_ids.contains(&Some(id))
                    || self.virtual_mouse.is_touch_owned(id)
                    || self.mobile_ui.virtual_keyboard.is_touch_owned(id)
                    || gizmo_touch_ids_used.contains(&id)
                {
                    self.mobile_ui.two_finger_tap.invalidate();
                    continue;
                }
                let drag_owns = self.drag.as_ref().is_some_and(|d| {
                    d.primary_touch == Some(id) || d.extra.as_ref().is_some_and(|e| e.touch_id == id)
                });
                if drag_owns {
                    self.mobile_ui.two_finger_tap.invalidate();
                    continue;
                }
                match phase {
                    egui::TouchPhase::Start => {
                        if rect.contains(pos)
                            && is_viewport_layer(self, pos)
                            && !in_pad_zone(pos)
                            && !self.plugin_ui.core_gui_at(pos)
                            && !self.plugin_ui.core_adornment_at(pos, 14.0)
                            && !self.gui_gizmo_wants_pointer(rect, pos)
                            && self.drag.is_none()
                            && self.part_drag.is_none()
                            && self.handle_at(rect, &handles, pos).is_none()
                        {
                            if let Some(slot) = self.mobile_ui.viewport_touches.iter_mut().find(|(tid, _)| *tid == id) {
                                slot.1 = pos;
                            } else {
                                self.mobile_ui.viewport_touches.push((id, pos));
                            }
                            if !in_game
                                && !box_select_active
                                && !self.mobile_ui.joystick_active
                                && self.mobile_ui.altitude_touch.is_none()
                            {
                                self.mobile_ui.two_finger_tap.on_start(id, pos, touch_now);
                            }
                            let on_selected_part = !in_game
                                && !box_select_active
                                && !self.mobile_ui.joystick_active
                                && self.mobile_ui.altitude_touch.is_none()
                                && self.tool == Tool::Select
                                && self.screen_gui_at(pos).is_none()
                                && self.is_selected_draggable_at(rect, pos);
                            if self.mobile_ui.viewport_touches.len() == 1 {
                                self.mobile_ui.touch_tap_origin = Some(pos);
                            } else {
                                self.mobile_ui.touch_tap_origin = None;
                            }
                            if self.mobile_ui.look_touch.is_none()
                                && self.mobile_ui.viewport_touches.len() == 1
                                && !self.mobile_ui.suppress_look_until_no_touches
                                && !on_selected_part
                                && !self.plugin_ui.adorn_or_gui_taken
                                && !exclusive_user_plugin
                            {
                                self.mobile_ui.look_touch = Some((id, pos));
                                self.mobile_ui.look_touch_origin = Some(pos);
                                self.mobile_ui.look_touch_engaged = false;
                            }
                        }
                    }
                    egui::TouchPhase::Move => {
                        self.mobile_ui.two_finger_tap.on_move(id, pos);
                        if let Some(slot) = self.mobile_ui.viewport_touches.iter_mut().find(|(tid, _)| *tid == id) {
                            slot.1 = pos;
                        }
                        if let Some((lid, prev)) = &mut self.mobile_ui.look_touch {
                            if *lid == id {
                                const LOOK_DEADZONE_DP: f32 = 10.0;
                                let origin = self.mobile_ui.look_touch_origin.unwrap_or(*prev);
                                if !self.mobile_ui.look_touch_engaged {
                                    let offset = pos - origin;
                                    let dist = offset.length();
                                    if dist > LOOK_DEADZONE_DP {
                                        self.mobile_ui.look_touch_engaged = true;
                                        secondary_look_delta += offset * ((dist - LOOK_DEADZONE_DP) / dist);
                                        *prev = pos;
                                        secondary_look_active = true;
                                    }
                                } else {
                                    secondary_look_delta += pos - *prev;
                                    *prev = pos;
                                    secondary_look_active = true;
                                }
                            }
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        if phase == egui::TouchPhase::End && !self.mobile_ui.look_touch_engaged {
                            touch_tap_pick_pos = self.mobile_ui.touch_tap_origin;
                        }
                        if self
                            .mobile_ui
                            .two_finger_tap
                            .on_end(id, phase == egui::TouchPhase::Cancel, touch_now)
                        {
                            two_finger_undo_fired = true;
                            suppress_click_after_long_press = true;
                            self.mobile_ui.last_tap = None;
                            self.mobile_ui.context_popover = None;
                            self.mobile_ui.long_press = None;
                        }
                        self.mobile_ui.viewport_touches.retain(|(tid, _)| *tid != id);
                        if self.mobile_ui.look_touch.is_some_and(|(lid, _)| lid == id) {
                            self.mobile_ui.look_touch = None;
                            self.mobile_ui.look_touch_origin = None;
                            self.mobile_ui.look_touch_engaged = false;
                        }
                    }
                }
            }
            if two_finger_undo_fired && !in_game && !driving && !customizing {
                if self.mobile_anim_split_active() {
                    self.anim_history_step(true);
                } else {
                    self.undo();
                }
                crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
            }
            let (vp_focus_lost, vp_no_touches) = ctx.input(|i| {
                let fl = i
                    .events
                    .iter()
                    .any(|ev| matches!(ev, egui::Event::WindowFocused(false)));
                (fl, fl || (!i.any_touches() && !i.pointer.any_down()))
            });
            if vp_no_touches {
                #[cfg(any(target_os = "android", target_os = "ios"))]
                if vp_focus_lost
                    && (self.mobile_ui.look_touch.is_some()
                        || !self.mobile_ui.viewport_touches.is_empty())
                {
                    rustudio_core::android_telemetry::push(
                        "input",
                        &format!(
                            "touch_reset kind=viewport focus_lost=true look={} vp_touches={}",
                            self.mobile_ui.look_touch.is_some(),
                            self.mobile_ui.viewport_touches.len(),
                        ),
                    );
                }
                let _ = vp_focus_lost;
                self.mobile_ui.look_touch = None;
                self.mobile_ui.look_touch_origin = None;
                self.mobile_ui.look_touch_engaged = false;
                self.mobile_ui.touch_tap_origin = None;
                self.mobile_ui.viewport_touches.clear();
                self.mobile_ui.two_finger_tap.cancel();
                self.mobile_ui.suppress_look_until_no_touches = false;
            }
            let pad_busy_now = self.mobile_ui.joystick_active
                || self.mobile_ui.joystick_touch.is_some()
                || self.mobile_ui.altitude_touch.is_some()
                || pad_touch_starting_now;
            let multi_touch = ctx.input(|i| i.multi_touch());
            let two_finger_viewport_gesture = !pad_busy_now
                && self.drag.is_none()
                && self.mobile_ui.viewport_touches.len() >= 2
                && multi_touch.is_some_and(|mt| is_viewport_layer(self, mt.center_pos));
            let split_cam = self.mobile_anim_split_active();
            let raw_two_fingers = !pad_busy_now
                && self.drag.is_none()
                && !in_game
                && !box_select_active
                && self.mobile_ui.viewport_touches.len() >= 2;

            if self.drag.is_some() || self.part_drag.is_some() {
                // Active gizmo drag or touch free-part drag locks camera orbit & pinch-scale.
                self.mobile_ui.look_touch = None;
                self.finish_pinch_scale();
            } else if !split_cam && raw_two_fingers {
                // Main editing: 2-finger pinch scales selected parts ONLY when the
                // Scale tool is active; otherwise 2-finger pinch zooms the camera
                // normally and parallel 2-finger drag pans.
                self.mobile_ui.look_touch = None;
                self.mobile_ui.long_press = None;
                self.mobile_ui.context_popover = None;
                let t1 = self.mobile_ui.viewport_touches[0];
                let t2 = self.mobile_ui.viewport_touches[1];
                let can_pinch_scale = self.tool == Tool::Scale && self.has_selected_parts();
                let matches_existing = can_pinch_scale
                    && self
                        .pinch_scale
                        .as_ref()
                        .is_some_and(|ps| ps.touches == (t1.0, t2.0));
                if !matches_existing {
                    self.finish_pinch_scale();
                    if can_pinch_scale {
                        self.start_pinch_scale(t1, t2);
                    }
                }
                if self.pinch_scale.is_some() {
                    self.update_pinch_scale(t1.1, t2.1, shift);
                } else if let Some(mt) = multi_touch {
                    let prefs = crate::studio_settings::camera_prefs();
                    if mt.translation_delta != Vec2::ZERO {
                        self.game.cam.pan(mt.translation_delta.x, mt.translation_delta.y, &prefs);
                    }
                    if (mt.zoom_delta - 1.0).abs() > 1e-3 {
                        if self.game.cam.mode == rustudio_render::camera::CameraMode::Orbit {
                            self.game.cam.orbit_zoom(mt.zoom_delta);
                        } else {
                            let notches = (mt.zoom_delta - 1.0) * 14.0;
                            let ray = self.game.cam.ray(rect, rect.center());
                            self.game.cam.zoom_toward(ray.dir, notches, false, &prefs);
                        }
                    }
                }
            } else {
                if self.pinch_scale.is_some() {
                    self.finish_pinch_scale();
                    if !self.mobile_ui.viewport_touches.is_empty() {
                        self.mobile_ui.suppress_look_until_no_touches = true;
                        self.mobile_ui.look_touch = None;
                    }
                }
                if two_finger_viewport_gesture {
                    if let Some(mt) = multi_touch {
                        let prefs = crate::studio_settings::camera_prefs();
                        if mt.translation_delta != Vec2::ZERO {
                            self.game.cam.pan(mt.translation_delta.x, mt.translation_delta.y, &prefs);
                        }
                        if (mt.zoom_delta - 1.0).abs() > 1e-3 {
                            if split_cam
                                || self.game.cam.mode == rustudio_render::camera::CameraMode::Orbit
                            {
                                self.game.cam.orbit_zoom(mt.zoom_delta);
                            } else {
                                let notches = (mt.zoom_delta - 1.0) * 14.0;
                                let ray = self.game.cam.ray(rect, rect.center());
                                self.game.cam.zoom_toward(ray.dir, notches, false, &prefs);
                            }
                        }
                    }
                } else if self.mobile_ui.look_touch.is_some()
                    && !self.mobile_ui.suppress_look_until_no_touches
                {
                    // Dedicated touch look finger: keep rotating smoothly whether the
                    // fly joystick is held, just released, or never touched (releasing
                    // the joystick drops egui's primary pointer, so relying on
                    // `resp.dragged_by(Primary)` would stall camera look mid-drag).
                    if secondary_look_active
                        && secondary_look_delta != Vec2::ZERO
                        && !long_press_fired
                        && !long_press_holding_still
                        && !self.plugin_ui.adorn_or_gui_taken
                        && self.drag.is_none()
                        && self.part_drag.is_none()
                        && self.marquee.is_none()
                        && !box_select_active
                    {
                        self.mobile_ui.context_popover = None;
                        let prefs = crate::studio_settings::camera_prefs();
                        if split_cam {
                            if self.mobile_ui.split_cam_pan_default {
                                self.game.cam.pan(secondary_look_delta.x, secondary_look_delta.y, &prefs);
                            } else {
                                self.game.cam.orbit(secondary_look_delta.x, secondary_look_delta.y, &prefs);
                            }
                        } else {
                            self.game.cam.rotate(secondary_look_delta.x, secondary_look_delta.y, &prefs);
                        }
                    }
                } else if !self.mobile_ui.joystick_active
                    && !self.mobile_ui.suppress_look_until_no_touches
                    && !exclusive_user_plugin
                    && !over_ui_layer
                    && !box_select_active
                    && !long_press_fired
                    && !long_press_holding_still
                    && resp.dragged_by(PointerButton::Primary)
                    && !press_taken
                    && self.drag.is_none()
                    && self.part_drag.is_none()
                    && self.marquee.is_none()
                    && delta != Vec2::ZERO
                {
                    let press_on_pad = ptr_press_origin.is_some_and(in_pad_zone);
                    let press_on_ui = ptr_press_origin.is_some_and(|p| !is_viewport_layer(self, p));
                    let press_on_plugin = ptr_press_origin.is_some_and(|p| {
                        self.plugin_ui.core_gui_at(p) || self.plugin_ui.core_adornment_at(p, 14.0)
                    });
                    let press_on_gui = ptr_press_origin.is_some_and(|p| self.gui_gizmo_wants_pointer(rect, p));
                    if !press_on_pad && !press_on_ui && !press_on_plugin && !press_on_gui {
                        self.mobile_ui.context_popover = None;
                        let prefs = crate::studio_settings::camera_prefs();
                        if split_cam {
                            if self.mobile_ui.split_cam_pan_default {
                                self.game.cam.pan(delta.x, delta.y, &prefs);
                            } else {
                                self.game.cam.orbit(delta.x, delta.y, &prefs);
                            }
                        } else {
                            self.game.cam.rotate(delta.x, delta.y, &prefs);
                        }
                    }
                }
            }
        } else if self.pinch_scale.is_some() {
            self.finish_pinch_scale();
        }
        let mouse_drag_active = self.drag.as_ref().is_some_and(|d| d.primary_touch.is_none());
        let primary_down = ctx.input(|i| i.pointer.primary_down());
        let finished_gizmo_drag = !primary_down && mouse_drag_active;
        // Only finish mouse drags when LMB is actually released (pressing RMB for
        // camera rotation while holding LMB can fire `drag_stopped_by(Primary)` in
        // egui even though LMB is still held down).
        if !primary_down && (mouse_drag_active || self.marquee.is_some() || self.part_drag.is_some()) {
            if mouse_drag_active {
                self.finish_drag();
            }
            if self.part_drag.is_some() {
                self.finish_part_drag();
                if !self.mobile_ui.viewport_touches.is_empty() {
                    self.mobile_ui.suppress_look_until_no_touches = true;
                    self.mobile_ui.look_touch = None;
                }
            }
            if let Some(start) = self.marquee.take() {
                self.marquee_centres.clear_live_query();
                if let Some(end) = ctx.input(|i| i.pointer.interact_pos()) {
                    self.marquee_select(rect, Rect::from_two_pos(start, end));
                }
            }
        }
        let primary_clicked = resp.clicked_by(PointerButton::Primary);
        let click_pointer = if touch_look_mode {
            touch_tap_pick_pos
                .filter(|op| rect.contains(*op) && is_viewport_layer(self, *op))
                .or(pointer)
        } else {
            pointer
        };
        if primary_clicked && inspecting_pixel {
            if let Some(p) = click_pointer.filter(|p| rect.contains(*p)) {
                if rect.width() > 0.0 && rect.height() > 0.0 {
                    let u = ((p.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
                    let v = ((p.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
                    rustudio_core::profiler::pixel_inspect::request_pick(
                        rustudio_core::profiler::pixel_inspect::PixelPickRequest {
                            uv: [u, v],
                            include_shader_probe: rustudio_core::profiler::pixel_inspect::include_shader_probe(),
                        },
                    );
                    ctx.request_repaint();
                }
            }
        } else if primary_clicked && !finished_gizmo_drag && !suppress_click_after_long_press && !customizing && !in_game && !press_taken && !brushing && picking_ref {
            if let Some(p) = click_pointer {
                let ray = self.game.cam.ray(rect, p);
                let adorn_chosen = self
                    .pick_adorn(&ray, |r| self.ref_pick_accepts(r))
                    .map(|(_, _, r)| r);
                let raw = adorn_chosen.or_else(|| self.pick(rect, p, true));
                let top = adorn_chosen.or_else(|| self.pick(rect, p, false));
                let chosen = match (adorn_chosen, raw, top) {
                    (Some(r), _, _) => Some(r),
                    (_, Some(r), _) if self.ref_pick_accepts(r) => Some(r),
                    (_, _, Some(t)) if self.ref_pick_accepts(t) => Some(t),
                    _ => None,
                };
                if let Some(r) = chosen {
                    self.commit_ref_pick(r);
                } else if raw.is_none() {
                    self.props.ref_pick = None;
                } else if let Some(pk) = self.props.ref_pick.as_ref() {
                    self.warn(format!("Cannot assign to {}: expected {}", pk.prop, pk.expected_class));
                }
            }
        } else if primary_clicked && !finished_gizmo_drag && !suppress_click_after_long_press && !customizing && !in_game && !press_taken && !brushing && comment_pick {
            if let Some(p) = click_pointer {
                if let Some((hit, world_pos)) = self.pick_with_hit(rect, p, true) {
                    self.part_comments.open_composer_at(hit, Some(world_pos));
                } else if let Some(hit) = self.pick(rect, p, true).or_else(|| self.pick(rect, p, false)) {
                    self.part_comments.open_composer(hit);
                } else {
                    self.part_comments.cursor_mode = false;
                }
                ctx.request_repaint();
            }
        } else if primary_clicked
            && !finished_gizmo_drag
            && !suppress_click_after_long_press
            && !customizing
            && !in_game
            && !press_taken
            && !brushing
            && weld_pick
        {
            if let Some(p) = click_pointer {
                self.mobile_ui.context_popover = None;
                self.mobile_ui.open_dropdown = None;
                let hit = self.pick(rect, p, true).filter(|&r| {
                    self.game
                        .doc
                        .class_of(r)
                        .as_deref()
                        .is_some_and(|c| rustudio_core::doc::is_a(c, "BasePart"))
                });
                if let Some(target) = hit {
                    match self.weld_place {
                        Some(None) => {
                            self.weld_place = Some(Some(target));
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                            ctx.request_repaint();
                        }
                        Some(Some(p0)) if target != p0 => {
                            if let Some(w) = rustudio_core::constraint::insert_between(
                                &mut self.game.doc,
                                "WeldConstraint",
                                p0,
                                target,
                            ) {
                                self.select(vec![w]);
                                crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                                self.show_mobile_toast(
                                    "link-plus",
                                    "Welded",
                                    crate::mobile_ui::ActionToastTone::Neutral,
                                );
                            }
                            self.weld_place = None;
                            ctx.request_repaint();
                        }
                        _ => {}
                    }
                }
            }
        } else if primary_clicked
            && !finished_gizmo_drag
            && !suppress_click_after_long_press
            && !customizing
            && self.tool == Tool::Lock
            && !in_game
            && !press_taken
            && !brushing
        {
            if let Some(p) = click_pointer {
                self.mobile_ui.context_popover = None;
                self.mobile_ui.open_dropdown = None;
                if let Some(target) = self.pick_lock_target(rect, p, alt) {
                    if let Some(locked) = self.toggle_lock_on_target(target) {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        self.show_mobile_toast(
                            "lock",
                            if locked { "Locked" } else { "Unlocked" },
                            crate::mobile_ui::ActionToastTone::Neutral,
                        );
                    }
                }
            }
        } else if primary_clicked
            && !finished_gizmo_drag
            && !suppress_click_after_long_press
            && !customizing
            && !gui_gizmo_took
            && self.tool != Tool::None
            && !in_game
            && !press_taken
            && !brushing
        {
            if let Some(p) = click_pointer {
                self.mobile_ui.context_popover = None;
                self.mobile_ui.open_dropdown = None;
                // A ScreenGui object under the cursor is picked first, as in Studio.
                // SurfaceGuis / BillboardGuis on parts fall through to 3D part selection.
                // Alt+Click over overlapping ScreenGui objects cycles through the stack.
                let gui_hit = if self.ui.show_gui {
                    if alt {
                        let stack = self.screen_guis_at(p);
                        if stack.len() > 1 {
                            let cur = self.game.doc.selection.last().copied();
                            let next = cur
                                .and_then(|c| stack.iter().position(|&r| r == c))
                                .map(|i| stack[(i + 1) % stack.len()])
                                .unwrap_or(stack[0]);
                            Some(next)
                        } else {
                            self.screen_gui_at(p)
                        }
                    } else {
                        self.screen_gui_at(p)
                    }
                } else {
                    None
                };
                let hit = gui_hit.or_else(|| self.pick(rect, p, alt));
                let add_mode = ctrl
                    || shift
                    || (touch_look_mode
                        && (self.mobile_ui.multi_select_add
                            || (!mobile_on && self.explorer.multi_select)));
                let is_double_tap = touch_look_mode
                    && self.mobile_ui.layout.double_tap_focus
                    && hit.is_some()
                    && self.mobile_ui.last_tap.is_some_and(|(t, prev_p, prev_hit)| {
                        t.elapsed().as_millis() <= 340
                            && (p - prev_p).length() <= 28.0
                            && prev_hit == hit
                    });
                if touch_look_mode {
                    self.mobile_ui.last_tap = Some((rustudio_core::time::Instant::now(), p, hit));
                }
                match (hit, add_mode) {
                    (Some(r), true) => {
                        if let Some(pos) = self.game.doc.selection.iter().position(|s| *s == r) {
                            self.game.doc.selection.remove(pos);
                        } else {
                            self.game.doc.selection.push(r);
                        }
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    }
                    (Some(r), false) => {
                        self.select(vec![r]);
                        if is_double_tap {
                            self.focus_selection();
                            self.mobile_ui.last_tap = None;
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                        } else {
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        }
                    }
                    (None, false) => self.game.doc.selection.clear(),
                    (None, true) => {}
                }
            }
        }

        // In Mobile UI mode, non-drag RMB click (from Virtual Mouse or hardware
        // mouse) opens our touch Quick Context Popover at the pointer position;
        // in Desktop UI mode, egui's desktop context menu handles RMB.
        if mobile_on {
            if resp.clicked_by(PointerButton::Secondary)
                && self.game.look_grab.is_none()
                && !self.game.look_grab_ended
                && !customizing
                && !in_game
                && !press_taken
                && !over_ui_layer
            {
                if let Some(p) = resp.interact_pointer_pos().or(pointer) {
                    let hit = self.pick(rect, p, alt);
                    if let Some(r) = hit {
                        if !self.game.doc.selection.contains(&r) {
                            self.select(vec![r]);
                        }
                    }
                    let ray = self.game.cam.ray(rect, p);
                    let dist = self.ray_distance(&ray).unwrap_or(18.0);
                    let world_pos = ray.origin + ray.dir * dist.clamp(4.0, 80.0);
                    self.mobile_ui.context_popover = Some(crate::mobile_ui::TouchContextPopover {
                        screen_pos: p,
                        hit_part: hit,
                        world_pos,
                    });
                    self.mobile_ui.open_dropdown = None;
                    self.mobile_ui.tool_settings_popover = None;
                }
            }
        } else {
            self.viewport_context_menu(ui, &resp);
        }

        // ------------------------------------------------------- overlays
        self.game.scene.sync(&mut self.game.doc);
        let _overlays = rustudio_core::bench::scope("viewport_overlays");
        let gpu_px_per_pt = self
            .game
            .renderer
            .as_ref()
            .and_then(|r| r.display_size())
            .filter(|_| self.game.render_state.is_some())
            .map(|size| size[0] as f32 / rect.width().max(1.0));
        let mut gpu_sel: Option<(std::rc::Rc<Vec<Ref>>, [f32; 4], f32)> = None;
        let mut gpu_hover: Option<([f32; 4], f32)> = None;
        let color_rgba = |c: Color32| [c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0, c.a() as f32 / 255.0];
        // Comparison captures show the scene alone (clean_view).
        // When a hosted native plugin draws its own per-part/joint selection
        // adornments (e.g. Animation Editor), suppress Studio's whole-model outline.
        let suppress_studio_selection = self.native_plugins_suppress_selection();
        if !self.clean_view && !suppress_studio_selection {
            let _s = rustudio_core::bench::scope("vp_selection_outline");
            if let Some(px_per_pt) = gpu_px_per_pt {
                let refs = self.selected_parts_shared();
                let stroke_px = crate::studio_settings::selection_outline_px();
                if stroke_px > 0.0 && !refs.is_empty() {
                    let col = crate::studio_settings::color("Studio", "Select Color", theme::select());
                    gpu_sel = Some((refs, color_rgba(col), (stroke_px * px_per_pt).max(0.5)));
                }
                self.draw_primary_part_boxes(&painter, rect);
            } else {
                self.draw_selection(&painter, rect);
            }
        }
        if let Some(pick) = self.props.ref_pick.as_ref() {
            let msg = if cfg!(any(target_os = "android", target_os = "ios")) || rustudio_core::rustudio_settings::mobile_ui() {
                format!("Pick {} for {} — tap in Explorer or Viewport", pick.expected_class, pick.prop)
            } else {
                format!(
                    "Pick {} for {} — click in Explorer or Viewport (Esc to cancel)",
                    pick.expected_class, pick.prop
                )
            };
            let font = egui::FontId::proportional(12.0);
            let gal = painter.layout_no_wrap(msg, font, Color32::WHITE);
            let pill = Rect::from_center_size(
                egui::pos2(rect.center().x, rect.min.y + 20.0),
                gal.size() + egui::vec2(20.0, 10.0),
            );
            painter.rect_filled(pill, 6.0, Color32::from_rgba_unmultiplied(24, 52, 110, 230));
            painter.rect_stroke(pill, 6.0, egui::Stroke::new(1.0, Color32::from_rgb(90, 155, 255)), egui::StrokeKind::Inside);
            painter.galley(pill.center() - gal.size() * 0.5, gal, Color32::WHITE);
        }
        let mut gpu_weld_p0: Option<([Ref; 1], [f32; 4], f32)> = None;
        if let Some(weld_state) = self.weld_place {
            let mobile_hint = cfg!(any(target_os = "android", target_os = "ios"))
                || rustudio_core::rustudio_settings::mobile_ui();
            let msg = match weld_state {
                None => {
                    if mobile_hint {
                        "Weld: tap a part for Part0".to_string()
                    } else {
                        "Weld: click a part for Part0 (Esc to cancel)".to_string()
                    }
                }
                Some(p0) => {
                    let name = self
                        .game
                        .doc
                        .dom
                        .get_by_ref(p0)
                        .map(|i| i.name.as_str())
                        .unwrap_or("Part");
                    if mobile_hint {
                        format!("Weld: tap a second part to weld to \"{name}\"")
                    } else {
                        format!("Weld: click a second part to weld to \"{name}\" (Esc to cancel)")
                    }
                }
            };
            let font = egui::FontId::proportional(12.0);
            let gal = painter.layout_no_wrap(msg, font, Color32::WHITE);
            let pill = Rect::from_center_size(
                egui::pos2(rect.center().x, rect.min.y + 20.0),
                gal.size() + egui::vec2(20.0, 10.0),
            );
            let p0_col = Color32::from_rgb(176, 118, 255);
            painter.rect_filled(pill, 6.0, Color32::from_rgba_unmultiplied(46, 32, 86, 232));
            painter.rect_stroke(pill, 6.0, egui::Stroke::new(1.0, p0_col), egui::StrokeKind::Inside);
            painter.galley(pill.center() - gal.size() * 0.5, gal, Color32::WHITE);

            if let Some(p0) = weld_state {
                let p0_px = crate::studio_settings::hover_outline_px().max(2.5);
                if let Some(px_per_pt) = gpu_px_per_pt {
                    if self.game.scene.get(p0).is_some() {
                        gpu_weld_p0 = Some(([p0], color_rgba(p0_col), (p0_px * px_per_pt).max(0.5)));
                    }
                } else {
                    self.draw_outline_union(&painter, rect, &[p0], Stroke::new(p0_px, p0_col), false);
                }
                if let Some(xf0) = rustudio_core::doc::xform_of(&self.game.doc, p0) {
                    if let Some(a) = self.game.cam.project(rect, xf0.pos) {
                        let hovered_p1 = self.hover.filter(|&h| h != p0);
                        let b = hovered_p1
                            .and_then(|h| rustudio_core::doc::xform_of(&self.game.doc, h))
                            .and_then(|xf1| self.game.cam.project(rect, xf1.pos))
                            .or(pointer);
                        if let Some(b) = b {
                            let line_col = if hovered_p1.is_some() {
                                p0_col
                            } else {
                                Color32::from_rgba_unmultiplied(176, 118, 255, 175)
                            };
                            painter.line_segment([a, b], Stroke::new(2.0, line_col));
                            painter.circle_filled(a, 4.5, p0_col);
                            painter.circle_stroke(a, 4.5, Stroke::new(1.0, Color32::WHITE));
                            if hovered_p1.is_some() {
                                let p1_col = Color32::from_rgb(80, 196, 255);
                                painter.circle_filled(b, 4.5, p1_col);
                                painter.circle_stroke(b, 4.5, Stroke::new(1.0, Color32::WHITE));
                            }
                        }
                    }
                }
            }
        }
        // Studio's hover outline (DraggerService.HoverThickness); none while
        // dragging (only the Ready state renders hover).
        // Studio Settings > Selection: Show Hover Over, Hover Over Color,
        // Hover Line Thickness.
        let show_hover = self.tool == Tool::Lock
            || weld_pick
            || crate::studio_settings::flag("Studio", "Show Hover Over", true);
        if let Some(h) = self.hover.filter(|&h| {
            show_hover
                && !self.clean_view
                && !plugin_owns_viewport
                && self.part_drag.is_none()
                && self.drag.is_none()
                && (!weld_pick || self.weld_place != Some(Some(h)))
                // As in Roblox Studio, don't paint a second hover outline on top of an
                // already-selected target (except in Lock/Weld tool, which highlights candidates).
                && (self.tool == Tool::Lock
                    || weld_pick
                    || suppress_studio_selection
                    || !self.selection_contains(h))
        }) {
            let _s = rustudio_core::bench::scope("vp_hover_outline");
            self.sync_hover_refs(h);
            let stroke_color = if self.tool == Tool::Lock {
                if self.is_lock_target_locked(h) {
                    Color32::from_rgb(245, 130, 56)
                } else {
                    Color32::from_rgb(66, 170, 255)
                }
            } else if weld_pick {
                Color32::from_rgb(80, 196, 255)
            } else {
                crate::studio_settings::color("Studio", "Hover Over Color", theme::hover_3d())
            };
            let stroke_px = if self.tool == Tool::Lock || weld_pick {
                crate::studio_settings::hover_outline_px().max(2.0)
            } else {
                crate::studio_settings::hover_outline_px()
            };
            if let Some(px_per_pt) = gpu_px_per_pt {
                if stroke_px > 0.0 && !self.hover_outline_refs.1.is_empty() {
                    gpu_hover = Some((color_rgba(stroke_color), (stroke_px * px_per_pt).max(0.5)));
                }
            } else {
                const HOVER_OUTLINE_MAX_PARTS: usize = 256;
                let stroke = Stroke::new(stroke_px, stroke_color);
                if self.hover_outline_refs.1.len() > HOVER_OUTLINE_MAX_PARTS {
                    let mut lo = Vec3::splat(f32::INFINITY);
                    let mut hi = Vec3::splat(f32::NEG_INFINITY);
                    let mut found = false;
                    for &r in &self.hover_outline_refs.1 {
                        if let Some(p) = self.game.scene.get(r) {
                            let (mn, mx) = part_aabb(p);
                            lo = lo.min(mn);
                            hi = hi.max(mx);
                            found = true;
                        }
                    }
                    if found {
                        let xf = Xform { pos: (lo + hi) * 0.5, rot: Mat3::IDENTITY };
                        self.draw_box(&painter, rect, &xf, hi - lo, stroke);
                    }
                } else {
                    let refs = std::mem::take(&mut self.hover_outline_refs.1);
                    self.draw_outline_union(&painter, rect, &refs, stroke, false);
                    self.hover_outline_refs.1 = refs;
                }
            }
        }
        if gpu_sel.is_some() || gpu_hover.is_some() || gpu_weld_p0.is_some() {
            let mut gpu_outlines: Vec<rustudio_render::highlight::HighlightDrawRef<'_>> = Vec::with_capacity(3);
            if let Some((ref refs, outline, outline_px)) = gpu_sel {
                gpu_outlines.push(rustudio_render::highlight::HighlightDrawRef {
                    items: refs,
                    fill: [0.0; 4],
                    outline,
                    on_top: true,
                    outline_px,
                    include_invisible: true,
                });
            }
            if let Some((ref refs, outline, outline_px)) = gpu_weld_p0 {
                gpu_outlines.push(rustudio_render::highlight::HighlightDrawRef {
                    items: refs,
                    fill: [0.0; 4],
                    outline,
                    on_top: true,
                    outline_px,
                    include_invisible: true,
                });
            }
            if let Some((outline, outline_px)) = gpu_hover {
                gpu_outlines.push(rustudio_render::highlight::HighlightDrawRef {
                    items: &self.hover_outline_refs.1,
                    fill: [0.0; 4],
                    outline,
                    on_top: true,
                    outline_px,
                    include_invisible: true,
                });
            }
            if let (Some(r), Some(rs)) = (self.game.renderer.as_mut(), self.game.render_state.as_ref()) {
                r.draw_highlights_borrowed(rs, &gpu_outlines);
            }
        }
        self.game.finish_pixel_inspect();
        self.game.poll_pixel_inspect(&ctx);
        // A free drag hides the handles (Studio draws only the pivot then).
        let handles = if self.part_drag.is_some() || plugin_owns_viewport || self.weld_place.is_some() {
            Vec::new()
        } else if pre_handles_state.is_some_and(|pre| {
            !self.game.is_playing()
                && self.drag.is_none()
                && self.pinch_scale.is_none()
                && self.part_drag.is_none()
                && pre
                    == (
                        selection_sig(&self.game.doc.selection),
                        self.game.doc.journal_end(),
                        self.tool,
                        self.game.local_space,
                        self.game.cam.pos.to_array().map(f32::to_bits),
                        self.game.cam.yaw.to_bits(),
                        self.game.cam.pitch.to_bits(),
                    )
        }) {
            handles
        } else {
            self.handles(rect)
        };
        // A grab point per handle: arrow/handle tips, and 45° along each ring
        // (where no other ring crosses it).
        self.gizmo_points = handles
            .iter()
            .map(|(h, pts)| {
                (
                    *h,
                    if h.tool == Tool::Rotate {
                        pts[pts.len() / 8]
                    } else {
                        pts[pts.len() - 1]
                    },
                )
            })
            .collect();
        let extra_handle = self.drag.as_ref().and_then(|d| d.extra.as_ref().map(|e| e.handle));
        let dual_drag_active = extra_handle.is_some();
        // Dragging a Move arrow: Studio draws only the dragged arrow(s), a white
        // guide along each active axis through the pivot, and the distance pill.
        let moving = self.drag.as_ref().filter(|d| d.handle.tool == Tool::Move).map(|d| (d.handle, d.origin, d.axes.col(d.handle.axis), d.amount));
        let moving_extra = self.drag.as_ref().and_then(|d| {
            let ex = d.extra.as_ref().filter(|e| e.handle.tool == Tool::Move)?;
            Some((ex.handle, d.origin, d.axes.col(ex.handle.axis), ex.amount))
        });
        // Dragging a Scale ball: show the scale delta pill beside each dragged
        // handle, matching Move's distance pill.
        let scaling = self.drag.as_ref().filter(|d| d.handle.tool == Tool::Scale).map(|d| (d.handle, d.amount));
        let scaling_extra = self.drag.as_ref().and_then(|d| {
            let ex = d.extra.as_ref().filter(|e| e.handle.tool == Tool::Scale)?;
            Some((ex.handle, ex.amount))
        });
        // Dragging a Rotate ring: Studio draws only the dragged ring(s), radial snap
        // increment ticks anchored at the grab angle, a swept sector wedge,
        // start/current spokes, and the rotated angle pill.
        let rotating = self.drag.as_ref().filter(|d| d.handle.tool == Tool::Rotate).map(|d| (d.handle, d.origin, d.axes, d.start_ring_angle, d.amount));
        let rotating_extra = self.drag.as_ref().and_then(|d| {
            let ex = d.extra.as_ref().filter(|e| e.handle.tool == Tool::Rotate)?;
            Some((ex.handle, d.origin, d.axes, ex.start_ring_angle, ex.amount))
        });
        let active_rotate_inc = if self.game.snap_rotate && !shift && self.game.rotate_inc > 0.0 {
            self.game.rotate_inc
        } else {
            0.0
        };
        let idle_gizmo_frame = if rotating.is_none() && rotating_extra.is_none() && active_rotate_inc > 0.0 {
            self.gizmo_frame().map(|(o, axes, _)| (o, axes))
        } else {
            None
        };
        let active_dragger_color = crate::studio_settings::color("Studio", "DraggerActiveColor", HOVER_COLOR);
        let passive_dragger_color = crate::studio_settings::color("Studio", "DraggerPassiveColor", Color32::WHITE);
        let show_measurement = crate::studio_settings::flag("Studio", "DraggerShowMeasurement", true);
        for mv in [moving, moving_extra].into_iter().flatten() {
            let (_, o, axis, _) = mv;
            // Clip the move guide segment against the camera near plane in
            // camera-relative space so it stays visible even when one end is
            // behind the camera or far from the world origin.
            let o_rel = (o.as_dvec3() - self.game.cam.pos_d()).as_vec3();
            let mut p0 = o_rel - axis * 1000.0;
            let mut p1 = o_rel + axis * 1000.0;
            let fwd = self.game.cam.forward();
            let d0 = p0.dot(fwd);
            let d1 = p1.dot(fwd);
            let near = rustudio_core::mech::NEAR + 0.05;
            if d0 > near || d1 > near {
                if d0 < near {
                    let t = (near - d0) / (d1 - d0);
                    p0 = p0 + (p1 - p0) * t;
                } else if d1 < near {
                    let t = (near - d1) / (d0 - d1);
                    p1 = p1 + (p0 - p1) * t;
                }
                if let (Some(a), Some(b)) = (self.game.cam.project_rel(rect, p0), self.game.cam.project_rel(rect, p1)) {
                    painter.with_clip_rect(rect).line_segment([a, b], Stroke::new(1.0, passive_dragger_color));
                }
            }
        }
        let is_dragged_handle = |h: Handle| {
            self.drag.as_ref().is_some_and(|d| {
                d.handle == h || d.extra.as_ref().is_some_and(|e| e.handle == h)
            })
        };
        for (h, pts) in handles.iter().filter(|_| !self.clean_view) {
            if !dual_drag_active
                && (moving.is_some_and(|(mh, ..)| mh != *h) || rotating.is_some_and(|(rh, ..)| rh != *h))
            {
                continue;
            }
            if dual_drag_active
                && (moving.is_some() || moving_extra.is_some() || rotating.is_some() || rotating_extra.is_some())
                && !is_dragged_handle(*h)
                && h.tool != Tool::Scale
            {
                continue;
            }
            let active = (hover_handle == Some(*h) && self.drag.is_none())
                || (dual_drag_active && is_dragged_handle(*h));
            let c = if active {
                active_dragger_color
            } else {
                AXIS_COLORS[h.axis]
            };
            match h.tool {
                Tool::Move => {
                    painter.line_segment([pts[0], pts[1]], Stroke::new(6.0, c));
                    let d = (pts[1] - pts[0]).normalized();
                    let n = Vec2::new(-d.y, d.x);
                    painter.add(egui::Shape::convex_polygon(
                        vec![pts[1] + d * 24.0, pts[1] + n * 12.0, pts[1] - n * 12.0],
                        c,
                        Stroke::NONE,
                    ));
                }
                Tool::Scale => {
                    painter.line_segment([pts[0], pts[1]], Stroke::new(4.0, c));
                    painter.circle_filled(pts[1], 14.0, c);
                }
                Tool::Rotate => {
                    let matched_rot = [rotating, rotating_extra]
                        .into_iter()
                        .flatten()
                        .find(|(rh, ..)| *rh == *h);
                    if let Some((_, origin, axes, start_angle, amount_deg)) = matched_rot {
                        self.draw_rotate_protractor(
                            &painter,
                            rect,
                            origin,
                            axes,
                            h.axis,
                            start_angle,
                            amount_deg,
                            active_rotate_inc,
                            c,
                        );
                    } else if let Some((origin, axes)) = idle_gizmo_frame {
                        self.draw_rotate_ticks(
                            &painter,
                            rect,
                            origin,
                            axes,
                            h.axis,
                            0.0,
                            active_rotate_inc,
                            c,
                            active,
                        );
                    }
                    painter.add(egui::Shape::line(
                        pts.clone(),
                        Stroke::new(if active || matched_rot.is_some() { 6.5 } else { 5.0 }, c),
                    ));
                }
                Tool::Select | Tool::None | Tool::Transform | Tool::Lock => {}
            }
        }
        if show_measurement {
            let draw_distance_pill = |handle: Handle, amount: f32| {
                if self.clean_view {
                    return;
                }
                if let Some((_, pts)) = handles.iter().find(|(h, _)| *h == handle) {
                    let text = format_dragger_distance(amount);
                    let tip = pts[pts.len() - 1] + Vec2::new(-35.0, 30.0);
                    let galley = painter.layout_no_wrap(text, egui::FontId::proportional(15.0), Color32::WHITE);
                    let r = Rect::from_center_size(tip, galley.size() + Vec2::new(10.0, 8.0));
                    painter.rect_filled(r, 3.0, Color32::from_rgb(30, 30, 30));
                    painter.rect_stroke(r, 3.0, Stroke::new(1.0, Color32::from_rgb(90, 90, 90)), egui::StrokeKind::Inside);
                    painter.galley(r.min + Vec2::new(5.0, 4.0), galley, Color32::WHITE);
                }
            };
            for (mh, _, _, amount) in [moving, moving_extra].into_iter().flatten() {
                draw_distance_pill(mh, amount);
            }
            for (sh, amount) in [scaling, scaling_extra].into_iter().flatten() {
                draw_distance_pill(sh, amount);
            }
            for rot_info in [rotating, rotating_extra].into_iter().flatten() {
                if self.clean_view {
                    continue;
                }
                let (rh, origin, axes, start_angle, amount_deg) = rot_info;
                let radius = mech::GIZMO_RING_PX * self.game.cam.world_per_px(rect, origin);
                let u = axes.col((rh.axis + 1) % 3);
                let v = axes.col((rh.axis + 2) % 3);
                let cur_angle = start_angle + amount_deg.to_radians();
                let cur_dir = u * cur_angle.cos() + v * cur_angle.sin();
                if let (Some(c_px), Some(p_px)) = (
                    self.game.cam.project(rect, origin),
                    self.game.cam.project(rect, origin + cur_dir * (radius * 1.18)),
                ) {
                    let mut rounded = (amount_deg * 100.0).round() / 100.0;
                    if rounded == 0.0 {
                        rounded = 0.0;
                    }
                    let text = format!("{rounded}°");
                    let out_dir = (p_px - c_px).normalized();
                    let badge_pos = p_px + out_dir * 18.0;
                    let galley = painter.layout_no_wrap(text, egui::FontId::proportional(15.0), Color32::WHITE);
                    let r = Rect::from_center_size(badge_pos, galley.size() + Vec2::new(10.0, 8.0));
                    painter.rect_filled(r, 3.0, Color32::from_rgb(30, 30, 30));
                    painter.rect_stroke(r, 3.0, Stroke::new(1.0, Color32::from_rgb(90, 90, 90)), egui::StrokeKind::Inside);
                    painter.galley(r.min + Vec2::new(5.0, 4.0), galley, Color32::WHITE);
                }
            }
            if let Some(ps) = self.pinch_scale.as_ref().filter(|p| p.engaged && !self.clean_view) {
                let badge_pos = self
                    .game
                    .cam
                    .project(rect, ps.origin)
                    .map(|c| c + Vec2::new(0.0, -34.0))
                    .unwrap_or(ps.last_center + Vec2::new(0.0, -34.0));
                let pct = (ps.current_factor * 100.0).round() / 100.0;
                let text = if ps.parts.len() == 1 {
                    let (_, _, s0) = ps.parts[0];
                    let s = s0 * ps.current_factor;
                    let fmt = |v: f32| {
                        let r = (v * 100.0).round() / 100.0;
                        format!("{r}")
                    };
                    format!("{pct:.2}×  ({} × {} × {})", fmt(s.x), fmt(s.y), fmt(s.z))
                } else {
                    format!("{pct:.2}×")
                };
                let galley = painter.layout_no_wrap(text, egui::FontId::proportional(14.0), Color32::WHITE);
                let r = Rect::from_center_size(badge_pos, galley.size() + Vec2::new(12.0, 8.0));
                painter.rect_filled(r, 5.0, Color32::from_rgba_unmultiplied(24, 24, 28, 225));
                painter.rect_stroke(r, 5.0, Stroke::new(1.0, active_dragger_color), egui::StrokeKind::Inside);
                painter.galley(r.min + Vec2::new(6.0, 4.0), galley, Color32::WHITE);
            }
        }
        // The pivot: a white dot ringed in Select Color at the handles'
        // centre (Move / Scale / Rotate / Transform, also mid free drag).
        if !matches!(self.tool, Tool::Select | Tool::None | Tool::Lock) {
            if let Some(c) = self.gizmo_frame().and_then(|(o, _, _)| self.game.cam.project(rect, o)) {
                painter.circle_filled(c, 7.0, theme::select());
                painter.circle_filled(c, 4.0, Color32::WHITE);
            }
        }
        // Roblox Studio-style Lock Tool padlock cursor badge: closed padlock
        // over locked parts (click to unlock), open padlock over unlocked parts
        // (click to lock), neutral padlock over empty viewport space.
        if self.tool == Tool::Lock
            && !self.clean_view
            && !in_game
            && !picking_ref
            && !customizing
            && !touch_ui
            && !plugin_owns_viewport
            && resp.hovered()
        {
            if let Some(p) = pointer {
                let target_locked = self.hover.map(|h| self.is_lock_target_locked(h));
                let (icon_name, accent, border) = match target_locked {
                    Some(true) => (
                        "lock",
                        Color32::from_rgb(255, 162, 82),
                        Color32::from_rgb(245, 130, 56),
                    ),
                    Some(false) => (
                        "lock-open",
                        Color32::from_rgb(100, 195, 255),
                        Color32::from_rgb(66, 170, 255),
                    ),
                    None => (
                        "lock",
                        Color32::from_rgb(215, 220, 232),
                        Color32::from_rgba_unmultiplied(180, 188, 204, 180),
                    ),
                };
                if target_locked.is_some() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let center = egui::pos2(
                    (p.x + 16.0).clamp(rect.min.x + 13.0, rect.max.x - 13.0),
                    (p.y + 18.0).clamp(rect.min.y + 13.0, rect.max.y - 13.0),
                );
                let badge = Rect::from_center_size(center, Vec2::splat(22.0));
                painter.rect_filled(badge, 5.0, Color32::from_rgba_unmultiplied(22, 25, 32, 225));
                painter.rect_stroke(badge, 5.0, Stroke::new(1.25, border), egui::StrokeKind::Inside);
                rustudio_engine::ti::paint(&painter, Rect::from_center_size(center, Vec2::splat(15.0)), icon_name, accent);
            }
        }
        // Native 2D GUI gizmos (hover/selection outlines, single & multi-select
        // handles, rotation handle, AnchorPoint, snap/gap guides, rulers, and inline text).
        if !self.clean_view {
            self.draw_gui_gizmos(&ctx, &painter, rect, pointer);
        }
        if !self.clean_view && self.ui.addon_host.has_viewport_overlays() {
            self.ui.addon_host.render_viewport_overlays(
                &painter,
                rect,
                &self.game.cam,
                &self.game.scene,
            );
            self.apply_addon_doc_commands();
        }
        if let (Some(start), Some(end), false) = (self.marquee, pointer, self.clean_view) {
            if (end - start).length() > mech::DRAG_SELECT_MIN_PX {
                let r = Rect::from_two_pos(start, end);
                painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(90, 170, 255, 30));
                painter.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, Color32::from_rgb(90, 170, 255)),
                    egui::StrokeKind::Inside,
                );
            }
        }
        // Studio's Client Play view shows the game alone: no tool readout, axis
        // compass or border; Server view and Run mode keep editing overlays.
        if !driving && !self.clean_view {
            let _s = rustudio_core::bench::scope("vp_view_selector");
            self.draw_drag_overlays(&painter, rect);
            self.draw_viewport_hud(ui, rect);
            self.draw_drag_hotkeys(&painter, rect);
            let author_name = self
                .game
                .account
                .names()
                .map(|(u, _)| u)
                .unwrap_or_else(|| "Local".to_string());
            let author_id = self.game.account.user_id().unwrap_or(0);
            let is_live_tc = self.is_live_annotations_active();
            if let Some(clicked_ref) = self.part_comments.draw_viewport_overlay(
                ui,
                rect,
                &mut self.game.doc,
                &self.game.cam,
                &author_name,
                author_id,
                is_live_tc,
            ) {
                self.select(vec![clicked_ref]);
            }
            self.flush_annotation_rpcs();
        }
        // Paint CoreGui 2D ScreenGuis (floating plugin windows, dialogs, menus)
        // above Studio's 3D gizmos, selection boxes, and ViewCube, matching
        // Roblox Studio's layer order.
        if !immersive && !playing && show_gui {
            self.plugin_ui.flush_core_gui(&painter);
        }
        self.game.draw_pixel_inspect_overlay(&ctx, &painter, rect, pointer);
        // A Toolbox card dragged here: preview and drop (src/toolbox/glue.rs).
        if !driving
            && self.native_tool_loaded(crate::plugin_host::builtin_suite::TOOLBOX_ID)
        {
            self.toolbox_viewport_drop(ui, rect, &resp);
        }
    }

    pub(crate) fn draw_box(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        xf: &Xform,
        size: Vec3,
        stroke: Stroke,
    ) {
        let corners = box_corners(xf, size);
        let pts: Vec<Option<Pos2>> = corners.iter().map(|c| self.game.cam.project(rect, *c)).collect();
        for (a, b) in BOX_EDGES {
            if let (Some(pa), Some(pb)) = (pts[a], pts[b]) {
                painter.line_segment([pa, pb], stroke);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rotate_ticks(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        origin: Vec3,
        axes: Mat3,
        axis: usize,
        base_angle: f32,
        inc_deg: f32,
        color: Color32,
        emphasized: bool,
    ) {
        let Some((minor_deg, major_deg)) = rotate_tick_step(inc_deg) else {
            return;
        };
        let radius = mech::GIZMO_RING_PX * self.game.cam.world_per_px(rect, origin);
        let u = axes.col((axis + 1) % 3);
        let v = axes.col((axis + 2) % 3);
        let count = (360.0 / minor_deg).round().max(1.0) as usize;
        let bright = Color32::from_rgb(
            color.r().saturating_add((255 - color.r()) / 2),
            color.g().saturating_add((255 - color.g()) / 2),
            color.b().saturating_add((255 - color.b()) / 2),
        );
        let major_col = if emphasized {
            bright
        } else {
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 235)
        };
        let minor_col = if emphasized {
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 235)
        } else {
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 185)
        };
        let p = painter.with_clip_rect(rect);
        for i in 0..count {
            let deg = i as f32 * minor_deg;
            let is_major = i == 0
                || (major_deg > minor_deg + 1e-3
                    && ((deg / major_deg) - (deg / major_deg).round()).abs() < 1e-3);
            let (r0, r1, w, col) = match (emphasized, is_major) {
                (true, true) => (radius * 0.84, radius * 1.10, 2.4, major_col),
                (true, false) => (radius * 0.90, radius * 1.05, 1.5, minor_col),
                (false, true) => (radius * 0.86, radius * 1.00, 2.2, major_col),
                (false, false) => (radius * 0.92, radius * 1.00, 1.4, minor_col),
            };
            let a = base_angle + deg.to_radians();
            let dir = u * a.cos() + v * a.sin();
            if let (Some(a_px), Some(b_px)) = (
                self.game.cam.project(rect, origin + dir * r0),
                self.game.cam.project(rect, origin + dir * r1),
            ) {
                p.line_segment([a_px, b_px], Stroke::new(w, col));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rotate_protractor(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        origin: Vec3,
        axes: Mat3,
        axis: usize,
        start_angle: f32,
        amount_deg: f32,
        inc_deg: f32,
        color: Color32,
    ) {
        let radius = mech::GIZMO_RING_PX * self.game.cam.world_per_px(rect, origin);
        let u = axes.col((axis + 1) % 3);
        let v = axes.col((axis + 2) % 3);
        let p = painter.with_clip_rect(rect);

        // 1. Translucent swept sector from start_angle to current_angle.
        let sweep_rad = amount_deg.to_radians().clamp(-std::f32::consts::TAU, std::f32::consts::TAU);
        if sweep_rad.abs() > 1e-3 {
            if let Some(center_px) = self.game.cam.project(rect, origin) {
                let steps = ((sweep_rad.abs() / std::f32::consts::TAU) * 64.0).ceil().clamp(4.0, 64.0) as usize;
                let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 52);
                let mut mesh = egui::Mesh::default();
                mesh.colored_vertex(center_px, fill);
                let mut prev_idx: Option<u32> = None;
                for i in 0..=steps {
                    let a = start_angle + sweep_rad * (i as f32 / steps as f32);
                    let pt = origin + (u * a.cos() + v * a.sin()) * radius;
                    if let Some(px) = self.game.cam.project(rect, pt) {
                        let idx = mesh.vertices.len() as u32;
                        mesh.colored_vertex(px, fill);
                        if let Some(prev) = prev_idx {
                            mesh.add_triangle(0, prev, idx);
                        }
                        prev_idx = Some(idx);
                    } else {
                        prev_idx = None;
                    }
                }
                if !mesh.indices.is_empty() {
                    p.add(egui::Shape::mesh(mesh));
                }
            }
        }

        // 2. Radial increment ticks anchored at the grab angle.
        self.draw_rotate_ticks(painter, rect, origin, axes, axis, start_angle, inc_deg, color, true);

        // 3. Start (0°) reference spoke and current angle spoke.
        let start_dir = u * start_angle.cos() + v * start_angle.sin();
        let cur_angle = start_angle + amount_deg.to_radians();
        let cur_dir = u * cur_angle.cos() + v * cur_angle.sin();
        if let Some(c_px) = self.game.cam.project(rect, origin) {
            if let Some(s_px) = self.game.cam.project(rect, origin + start_dir * (radius * 1.08)) {
                p.line_segment(
                    [c_px, s_px],
                    Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 180)),
                );
            }
            if let Some(e_px) = self.game.cam.project(rect, origin + cur_dir * (radius * 1.12)) {
                p.line_segment([c_px, e_px], Stroke::new(2.2, Color32::WHITE));
            }
            if let Some(dot_px) = self.game.cam.project(rect, origin + cur_dir * radius) {
                p.circle_filled(dot_px, 4.5, Color32::WHITE);
            }
        }
    }

    pub(crate) fn draw_outline(&self, painter: &egui::Painter, rect: Rect, sp: &ScenePart, stroke: Stroke) {
        self.draw_outline_union(painter, rect, &[sp.r], stroke, false);
    }

    fn draw_outline_union(&self, painter: &egui::Painter, rect: Rect, refs: &[Ref], stroke: Stroke, selection: bool) {
        // Nothing to outline: no mask (building and scanning one costs about
        // 50 M instructions at a 952x569 view, and an empty one has no edges).
        if refs.is_empty() {
            return;
        }
        let vp = self.game.cam.view_proj(rect);
        let vp_rel = self.game.cam.view_proj_rel(rect);
        let eye_d = self.game.cam.pos_d();
        let reuse = !self.game.is_playing();
        // Nothing the per-part key reads has changed since a cached outline
        // of these parts (QuickKey): replay it without walking the parts.
        if reuse {
            let quick = self.outline_quick_key(rect, vp);
            let mut cache = self.outline_cache.borrow_mut();
            if let Some(i) = cache.entries.iter().position(|e| e.2 == Some(quick) && e.0.refs == refs) {
                let _s = rustudio_core::bench::scope("ol_quick_replay");
                let e = cache.entries.remove(i);
                painter.extend(e.1.iter().map(|edge| egui::Shape::line_segment(*edge, stroke)));
                cache.entries.push(e);
                return;
            }
        }
        // A camera turn changes projection, while the selection's meshes and
        // transforms usually stay fixed. Keep the gathered jobs for big selections.
        let prepare = reuse && selection && refs.len() >= 128;
        if prepare {
            let quick = self.outline_quick_key(rect, vp);
            let mut cache = self.outline_cache.borrow_mut();
            let cache = &mut *cache;
            if let Some(prepared) = &mut cache.prepared {
                if prepared.refs == refs
                    && prepared.inputs.same_geometry(quick)
                    && (prepared.inputs.journal == quick.journal || self.only_camera_motion_since(prepared.inputs.journal))
                {
                    if prepared.inputs.vp != quick.vp || prepared.inputs.rect != quick.rect {
                        prepared.edges = visible_outline_edges(
                            rect, vp_rel, eye_d, prepared, &mut cache.scratch, &mut cache.extra,
                        );
                    }
                    prepared.inputs = quick;
                    painter.extend(prepared.edges.iter().map(|edge| egui::Shape::line_segment(*edge, stroke)));
                    return;
                }
            }
        }
        let _key_scope = rustudio_core::bench::scope("ol_key");
        // What the outline is made from (OutlineKey): the view, the parts and
        // their drawn transforms, sizes, shapes and loaded meshes, and the
        // document's change journal (Bone, Motor6D and property edits). A
        // still selection reuses last frame's edges. While playing, skinned
        // poses move without journal marks: no reuse then.
        let mut parts = Vec::with_capacity(refs.len());
        let mut sources = Vec::with_capacity(refs.len());
        // (each mesh looked up once per outline, by its id's address: many
        // parts share a mesh, and one not parsed yet is read from disk again
        // on every lookup; equal ids at two addresses are just looked up twice)
        #[allow(clippy::type_complexity)]
        let mut meshes: rustc_hash::FxHashMap<(usize, usize), (Option<std::sync::Arc<Vec<[Vec3; 3]>>>, Option<std::sync::Arc<rustudio_render::skin::Base>>)> =
            rustc_hash::FxHashMap::default();
        for r in refs {
            let Some(sp) = self.game.scene.get(*r) else {
                parts.push(None);
                continue;
            };
            let d = self.game.renderer.as_ref().and_then(|renderer| renderer.item_draws(*r))
                .and_then(|draws| draws.first()).unwrap_or(&sp.draw);
            let (asset, skin) = match &sp.mesh_asset {
                Some(a) => meshes
                    .entry((a.id.as_ptr() as usize, a.id.len()))
                    .or_insert_with(|| (rustudio_core::assets::mesh_triangles(&a.id), rustudio_render::skin::cached_base(&a.id)))
                    .clone(),
                None => (None, None),
            };
            let bits = |v: Vec3| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
            parts.push(Some(PartSig {
                pos: bits(d.xf.pos),
                rot: [bits(d.xf.rot.x_axis), bits(d.xf.rot.y_axis), bits(d.xf.rot.z_axis)],
                size: bits(d.size),
                mesh: d.mesh,
                asset: asset.as_ref().map_or(0, |a| std::sync::Arc::as_ptr(a) as usize),
                skin: skin.as_ref().map_or(0, |b| std::sync::Arc::as_ptr(b) as usize),
            }));
            sources.push((*r, sp, d, asset, skin.is_some()));
        }
        let key = OutlineKey {
            rect: [rect.min.x, rect.min.y, rect.max.x, rect.max.y],
            vp: vp.to_cols_array(),
            refs: refs.to_vec(),
            parts,
            journal: self.game.doc.journal_end(),
        };
        drop(_key_scope);
        // (after the key: reading it can parse a mesh, which bumps the
        // generation, and the key saw that mesh)
        let quick = reuse.then(|| self.outline_quick_key(rect, vp));
        let mut cache = self.outline_cache.borrow_mut();
        let cache = &mut *cache;
        if reuse {
            let _hit_scope = rustudio_core::bench::scope("ol_hit_lookup");
            if let Some(i) = cache.entries.iter().position(|e| e.0 == key) {
                drop(_hit_scope);
                let _s = rustudio_core::bench::scope("ol_hit_replay");
                let mut e = cache.entries.remove(i);
                painter.extend(e.1.iter().map(|edge| egui::Shape::line_segment(*edge, stroke)));
                e.2 = quick;
                cache.entries.push(e);
                return;
            }
        }
        let _mask_scope = rustudio_core::bench::scope("ol_mask");
        // What gets rasterized: each part's triangles, skipping parts wholly
        // outside the view (every triangle would be rejected on its own).
        let mut jobs: Vec<OutlineJob> = Vec::with_capacity(sources.len());
        for (r, sp, d, asset, skinned) in &sources {
            // A skinned mesh: its deformed triangles (Studio's selection
            // box and Highlight trace the drawn shape). Only a mesh with a
            // parsed skinning base can have them (posed_triangles).
            let posed = sp.mesh_asset.as_ref().filter(|_| *skinned).and_then(|a| rustudio_render::skin::posed_triangles(&self.game.doc, *r, &a.id));
            let (bounds, tris) = match posed {
                Some(v) => (triangle_bounds(&v), std::sync::Arc::new(IndexedTris::unshared(&v))),
                None => {
                    let t = asset.as_deref().map(Vec::as_slice).unwrap_or_else(|| rustudio_render::render::outline_triangles(d.mesh));
                    let e = cache.bounds
                        .entry((t.as_ptr() as usize, t.len()))
                        .or_insert_with(|| (triangle_bounds(t), std::sync::Arc::new(IndexedTris::new(t)), asset.clone()));
                    (e.0, e.1.clone())
                }
            };
            if !prepare && bounds.is_some_and(|(lo, hi)| part_outside_frustum(vp_rel, eye_d, d.xf, d.size, lo, hi)) {
                continue;
            }
            jobs.push((tris, d.xf, d.size));
        }
        drop(_mask_scope);
        if prepare {
            // Posed skinned vertices can read more than the renderer's draw
            // transforms. Only reuse static triangle lists between turns.
            if !sources.iter().any(|(_, _, _, _, skinned)| *skinned) {
                let mut prepared = PreparedOutline {
                    inputs: self.outline_quick_key(rect, vp),
                    refs: refs.to_vec(),
                    jobs,
                    sorted_from: None,
                    edges: Vec::new(),
                };
                prepared.edges = visible_outline_edges(
                    rect, vp_rel, eye_d, &mut prepared, &mut cache.scratch, &mut cache.extra,
                );
                painter.extend(prepared.edges.iter().map(|edge| egui::Shape::line_segment(*edge, stroke)));
                cache.prepared = Some(prepared);
                return;
            }
            jobs.retain(|(tris, xf, size)| {
                !tris.bounds.is_some_and(|(lo, hi)| part_outside_frustum(vp_rel, eye_d, *xf, *size, lo, hi))
            });
        }
        sort_outline_jobs(self.game.cam.pos, &mut jobs);
        let threads = outline_thread_count(jobs.iter().map(|j| j.0.corners.len()).sum());
        let edges = union_edges(rect, vp_rel, eye_d, &jobs, &mut cache.scratch, &mut cache.extra, threads);

        painter.extend(edges.iter().map(|edge| egui::Shape::line_segment(*edge, stroke)));
        if reuse {
            // The selection's and a few hovered parts' (moving the mouse
            // across parts and back doesn't redo each one).
            if cache.entries.len() >= OUTLINE_CACHE_ENTRIES {
                cache.entries.remove(0);
            }
            cache.entries.push((key, edges, quick));
        }
    }

    fn draw_selection(&self, painter: &egui::Painter, rect: Rect) {
        // Studio Settings > Selection: Selection Color, Selection Line Thickness.
        let refs = self.selected_parts_shared();
        self.draw_outline_union(painter, rect, &refs,
            Stroke::new(crate::studio_settings::selection_outline_px(), crate::studio_settings::color("Studio", "Select Color", theme::select())), true);
        self.draw_primary_part_boxes(painter, rect);
    }

    fn draw_primary_part_boxes(&self, painter: &egui::Painter, rect: Rect) {
        // Studio Settings > PrimaryPart: highlight the PrimaryPart of any selected Model.
        let primary_color = crate::studio_settings::color(
            "Studio",
            "Select/Hover Color",
            Color32::from_rgb(128, 128, 128),
        );
        let primary_thick = (crate::studio_settings::studio("Line Thickness", 0.04) as f32 * 40.0).clamp(1.0, 4.0);
        let primary_stroke = Stroke::new(primary_thick, primary_color);
        for &r in &self.game.doc.selection {
            if self.game.doc.class_of(r).as_deref() != Some("Model") {
                continue;
            }
            if let Some(Variant::Ref(pp)) = self.game.doc.prop(r, "PrimaryPart") {
                if let Some(sp) = self.game.scene.get(pp) {
                    self.draw_box(painter, rect, &sp.xf, sp.size, primary_stroke);
                }
            }
        }
    }

    /// Appends non-interactive 3D wireframe light guides (`PointLight`, `SpotLight`,
    /// `SurfaceLight`) for selected lights when `Studio["Show Light Guides"]` is
    /// enabled and Roblox's `LightGuides.rbxm` built-in plugin is not running.
    pub(crate) fn append_light_guide_lines(&self, lines: &mut Vec<LineVertex>) {
        use rustudio_core::doc::{self, enum_u32, f32_of, vec3_of, xform_of};

        if !crate::studio_settings::flag("Studio", "Show Light Guides", true)
            || self.roblox_builtin_running("LightGuides")
        {
            return;
        }
        let doc = &self.game.doc;
        let push_seg = |lines: &mut Vec<LineVertex>, a: Vec3, b: Vec3, color: [f32; 4]| {
            lines.push(LineVertex { pos: a.to_array(), color });
            lines.push(LineVertex { pos: b.to_array(), color });
        };
        let push_circle = |lines: &mut Vec<LineVertex>, center: Vec3, u: Vec3, v: Vec3, r: f32, segs: usize, color: [f32; 4]| {
            if r <= 1e-4 {
                return;
            }
            let mut prev = center + u * r;
            for i in 1..=segs {
                let a = (i as f32 / segs as f32) * std::f32::consts::TAU;
                let next = center + (u * a.cos() + v * a.sin()) * r;
                push_seg(lines, prev, next, color);
                prev = next;
            }
        };
        let face_basis = |fid: u32| -> (Vec3, Vec3, Vec3, usize, usize, usize) {
            // (normal, u, v, normal_axis, u_axis, v_axis)
            match fid {
                0 => (Vec3::X, Vec3::Y, Vec3::Z, 0, 1, 2),       // Right
                1 => (Vec3::Y, Vec3::X, Vec3::Z, 1, 0, 2),       // Top
                2 => (Vec3::Z, Vec3::X, Vec3::Y, 2, 0, 1),       // Back
                3 => (-Vec3::X, Vec3::Y, Vec3::Z, 0, 1, 2),      // Left
                4 => (-Vec3::Y, Vec3::X, Vec3::Z, 1, 0, 2),      // Bottom
                _ => (-Vec3::Z, Vec3::X, Vec3::Y, 2, 0, 1),      // Front (5)
            }
        };

        for &r in &doc.selection {
            let Some(cls_u) = doc.class_of(r) else { continue };
            let cls = cls_u.as_str();
            if !matches!(cls, "PointLight" | "SpotLight" | "SurfaceLight") {
                continue;
            }
            let Some(host) = doc.dom.get_by_ref(r).map(|i| i.parent()) else { continue };
            let Some(hcls) = doc.class_of(host) else { continue };
            let (pos, rot, size) = if doc::is_a(hcls.as_str(), "BasePart") {
                let Some(xf) = self.game.scene.get(host).map(|p| p.xf).or_else(|| xform_of(doc, host)) else {
                    continue;
                };
                let sz = self
                    .game
                    .scene
                    .get(host)
                    .map(|p| p.size)
                    .or_else(|| vec3_of(doc.prop(host, "Size")))
                    .unwrap_or(Vec3::ONE);
                (xf.pos, xf.rot, sz)
            } else if doc::is_a(hcls.as_str(), "Attachment") {
                let Some(xf) = rustudio_core::attachment::world(doc, host, true) else { continue };
                (xf.pos, xf.rot, Vec3::ZERO)
            } else {
                continue;
            };

            let enabled = !matches!(doc.prop(r, "Enabled"), Some(Variant::Bool(false)));
            let default_range = if cls == "PointLight" { 8.0 } else { 16.0 };
            let range = f32_of(doc.prop(r, "Range")).unwrap_or(default_range).clamp(0.0, mech::LIGHT_MAX_RANGE);
            if range <= 1e-3 {
                continue;
            }
            let base_rgb = match doc.prop(r, "Color") {
                Some(Variant::Color3(c)) => [c.r, c.g, c.b],
                Some(Variant::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
                _ => [1.0, 1.0, 1.0],
            };
            // Keep black lights legible in the viewport, dim disabled lights.
            let max_c = base_rgb[0].max(base_rgb[1]).max(base_rgb[2]);
            let rgb = if max_c < 0.2 { [0.65, 0.65, 0.65] } else { base_rgb };
            let alpha = if enabled { 0.85 } else { 0.35 };
            let col = [rgb[0], rgb[1], rgb[2], alpha];
            let dim_col = [rgb[0], rgb[1], rgb[2], alpha * 0.45];

            match cls {
                "PointLight" => {
                    push_circle(lines, pos, rot.x_axis, rot.y_axis, range, 48, col);
                    push_circle(lines, pos, rot.x_axis, rot.z_axis, range, 48, col);
                    push_circle(lines, pos, rot.y_axis, rot.z_axis, range, 48, col);
                    let mark = (range * 0.08).clamp(0.15, 0.5);
                    push_seg(lines, pos - rot.x_axis * mark, pos + rot.x_axis * mark, dim_col);
                    push_seg(lines, pos - rot.y_axis * mark, pos + rot.y_axis * mark, dim_col);
                    push_seg(lines, pos - rot.z_axis * mark, pos + rot.z_axis * mark, dim_col);
                }
                "SpotLight" => {
                    let fid = enum_u32(doc.prop(r, "Face")).unwrap_or(5);
                    let (ln, lu, lv, _, _, _) = face_basis(fid);
                    let dir = (rot * ln).normalize_or_zero();
                    let u = (rot * lu).normalize_or_zero();
                    let v = (rot * lv).normalize_or_zero();
                    // SpotLight emits from the host part's center (or attachment
                    // world position), matching lighting.rs and Studio's LightGuides.
                    let apex = pos;
                    let angle_deg = f32_of(doc.prop(r, "Angle")).unwrap_or(90.0).clamp(0.0, mech::LIGHT_MAX_ANGLE);
                    let half_rad = angle_deg.to_radians() * 0.5;
                    let far_dist = range * half_rad.cos();
                    let far_r = range * half_rad.sin();
                    let far_center = apex + dir * far_dist;
                    push_circle(lines, far_center, u, v, far_r, 48, col);
                    push_circle(lines, apex + dir * (far_dist * 0.5), u, v, far_r * 0.5, 32, dim_col);
                    for &(cu, cv) in &[(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                        let rim = far_center + (u * cu + v * cv) * far_r;
                        push_seg(lines, apex, rim, col);
                    }
                    push_seg(lines, apex, apex + dir * range, dim_col);
                }
                "SurfaceLight" => {
                    let fid = enum_u32(doc.prop(r, "Face")).unwrap_or(5);
                    let (ln, lu, lv, n_ax, u_ax, v_ax) = face_basis(fid);
                    let dir = (rot * ln).normalize_or_zero();
                    let u = (rot * lu).normalize_or_zero();
                    let v = (rot * lv).normalize_or_zero();
                    let face_center = pos + dir * (size[n_ax] * 0.5);
                    let hu = size[u_ax] * 0.5;
                    let hv = size[v_ax] * 0.5;
                    let angle_deg = f32_of(doc.prop(r, "Angle")).unwrap_or(90.0).clamp(0.0, mech::LIGHT_MAX_ANGLE);
                    let half_rad = angle_deg.to_radians() * 0.5;
                    // Radial range from the emitting face at half-angle θ/2 gives
                    // axial height R·cos(θ/2) and lateral spread R·sin(θ/2).
                    let far_dist = range * half_rad.cos();
                    let spread = range * half_rad.sin();
                    let far_center = face_center + dir * far_dist;
                    let near = [
                        face_center + u * hu + v * hv,
                        face_center - u * hu + v * hv,
                        face_center - u * hu - v * hv,
                        face_center + u * hu - v * hv,
                    ];
                    if hu > 1e-4 || hv > 1e-4 {
                        for i in 0..4 {
                            let j = (i + 1) % 4;
                            push_seg(lines, near[i], near[j], col);
                        }
                    }
                    // Far perimeter: straight edges parallel to the emitting face
                    // joined by quarter-circle arcs of radius `spread` at the four
                    // corners, so every point on the rim lies at exact distance
                    // `range` and angle `θ/2` from its closest point on the face.
                    if hu > 1e-4 {
                        let fu = u * hu;
                        let fv = v * (hv + spread);
                        push_seg(lines, far_center - fu + fv, far_center + fu + fv, col);
                        push_seg(lines, far_center - fu - fv, far_center + fu - fv, col);
                    }
                    if hv > 1e-4 {
                        let fu = u * (hu + spread);
                        let fv = v * hv;
                        push_seg(lines, far_center + fu - fv, far_center + fu + fv, col);
                        push_seg(lines, far_center - fu - fv, far_center - fu + fv, col);
                    }
                    let corner_signs = [(1.0_f32, 1.0_f32), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)];
                    if spread > 1e-4 {
                        const ARC_SEGS: usize = 8;
                        for (idx, &(su, sv)) in corner_signs.iter().enumerate() {
                            let corner_far = far_center + u * (su * hu) + v * (sv * hv);
                            let a0 = (idx as f32) * std::f32::consts::FRAC_PI_2;
                            let mut prev = corner_far + (u * a0.cos() + v * a0.sin()) * spread;
                            for s in 1..=ARC_SEGS {
                                let a = a0 + (s as f32 / ARC_SEGS as f32) * std::f32::consts::FRAC_PI_2;
                                let next = corner_far + (u * a.cos() + v * a.sin()) * spread;
                                push_seg(lines, prev, next, col);
                                prev = next;
                            }
                            // Diagonal corner ray from emitting corner to arc midpoint (length = range).
                            let mid_a = a0 + std::f32::consts::FRAC_PI_4;
                            let mid_pt = corner_far + (u * mid_a.cos() + v * mid_a.sin()) * spread;
                            push_seg(lines, near[idx], mid_pt, dim_col);
                        }
                    } else {
                        for idx in 0..4 {
                            push_seg(lines, near[idx], near[idx] + dir * far_dist, dim_col);
                        }
                    }
                    // Edge-midpoint rays (each length = range) + center axial range line.
                    push_seg(lines, face_center + u * hu, far_center + u * (hu + spread), dim_col);
                    push_seg(lines, face_center - u * hu, far_center - u * (hu + spread), dim_col);
                    push_seg(lines, face_center + v * hv, far_center + v * (hv + spread), dim_col);
                    push_seg(lines, face_center - v * hv, far_center - v * (hv + spread), dim_col);
                    push_seg(lines, face_center, face_center + dir * range, dim_col);
                }
                _ => {}
            }
        }
    }

    /// Appends wireframe BlastRadius spheres for selected `Explosion` instances
    /// in Studio.
    pub(crate) fn append_explosion_guide_lines(&self, lines: &mut Vec<LineVertex>) {
        use rustudio_core::doc::{f32_of, vec3_of};
        let doc = &self.game.doc;
        let push_circle = |lines: &mut Vec<LineVertex>, center: Vec3, u: Vec3, v: Vec3, r: f32, segs: usize, color: [f32; 4]| {
            if r <= 1e-4 {
                return;
            }
            let mut prev = center + u * r;
            for i in 1..=segs {
                let a = (i as f32 / segs as f32) * std::f32::consts::TAU;
                let next = center + (u * a.cos() + v * a.sin()) * r;
                lines.push(LineVertex { pos: prev.to_array(), color });
                lines.push(LineVertex { pos: next.to_array(), color });
                prev = next;
            }
        };
        const COL: [f32; 4] = [1.0, 0.5, 0.15, 0.85];
        for &r in &doc.selection {
            if doc.class_of(r).as_deref() != Some("Explosion") {
                continue;
            }
            let pos = vec3_of(doc.prop(r, "Position")).unwrap_or(Vec3::ZERO);
            let radius = f32_of(doc.prop(r, "BlastRadius"))
                .unwrap_or(4.0)
                .clamp(0.0, mech::EXPLOSION_BLAST_RADIUS_MAX);
            if radius <= 1e-3 {
                continue;
            }
            push_circle(lines, pos, Vec3::X, Vec3::Y, radius, 48, COL);
            push_circle(lines, pos, Vec3::X, Vec3::Z, radius, 48, COL);
            push_circle(lines, pos, Vec3::Y, Vec3::Z, radius, 48, COL);
        }
    }

    /// Appends optional Studio Settings debug/display gizmos:
    /// `RenderSettings.ShowBoundingBoxes` and `PhysicsSettings.AreAnchorsShown`.
    pub(crate) fn append_debug_gizmo_lines(&self, lines: &mut Vec<LineVertex>) {
        let show_bboxes = crate::studio_settings::flag("RenderSettings", "ShowBoundingBoxes", false);
        let show_anchors = crate::studio_settings::flag("PhysicsSettings", "AreAnchorsShown", false);
        if !show_bboxes && !show_anchors {
            return;
        }
        let push_seg = |lines: &mut Vec<LineVertex>, a: Vec3, b: Vec3, color: [f32; 4]| {
            lines.push(LineVertex { pos: a.to_array(), color });
            lines.push(LineVertex { pos: b.to_array(), color });
        };
        if show_bboxes {
            const BBOX_COL: [f32; 4] = [0.25, 0.85, 1.0, 0.7];
            const EDGES: [(usize, usize); 12] = [
                (0, 1), (1, 3), (3, 2), (2, 0),
                (4, 5), (5, 7), (7, 6), (6, 4),
                (0, 4), (1, 5), (2, 6), (3, 7),
            ];
            for sp in self.game.scene.parts.iter().take(2048) {
                let (mn, mx) = part_aabb(sp);
                let c = [
                    Vec3::new(mn.x, mn.y, mn.z),
                    Vec3::new(mx.x, mn.y, mn.z),
                    Vec3::new(mn.x, mx.y, mn.z),
                    Vec3::new(mx.x, mx.y, mn.z),
                    Vec3::new(mn.x, mn.y, mx.z),
                    Vec3::new(mx.x, mn.y, mx.z),
                    Vec3::new(mn.x, mx.y, mx.z),
                    Vec3::new(mx.x, mx.y, mx.z),
                ];
                for &(a, b) in &EDGES {
                    push_seg(lines, c[a], c[b], BBOX_COL);
                }
            }
        }
        if show_anchors {
            const ANCHOR_COL: [f32; 4] = [0.68, 0.72, 0.78, 0.9];
            for sp in self.game.scene.parts.iter().take(2048) {
                if !matches!(self.game.doc.prop(sp.r, "Anchored"), Some(Variant::Bool(true))) {
                    continue;
                }
                let p = sp.xf.pos;
                let s = (sp.size.min_element() * 0.25).clamp(0.25, 1.25);
                // 3D diamond / anchor cross at anchored part center.
                let px = p + Vec3::X * s;
                let nx = p - Vec3::X * s;
                let py = p + Vec3::Y * s;
                let ny = p - Vec3::Y * s;
                let pz = p + Vec3::Z * s;
                let nz = p - Vec3::Z * s;
                for (a, b) in [
                    (py, px), (py, nx), (py, pz), (py, nz),
                    (ny, px), (ny, nx), (ny, pz), (ny, nz),
                    (px, pz), (pz, nx), (nx, nz), (nz, px),
                ] {
                    push_seg(lines, a, b, ANCHOR_COL);
                }
            }
        }
    }

    /// Keeps `self.visible_attachments` up to date with `self.game.doc`,
    /// preserving the cache across camera-only journal marks.
    fn sync_visible_attachments(&mut self) {
        use rustudio_core::doc;
        let doc = &self.game.doc;
        let tree_key = (doc.id, doc.place_tree_revision);
        let prop_key = (doc.id, doc.journal_end());
        if self.visible_attachments.tree_key != Some(tree_key) {
            let mut visible_attachments = Vec::new();
            let mut all_attachments = Vec::new();
            let mut bones = Vec::new();
            let mut constraints = Vec::new();
            let mut welds = Vec::new();
            if let Some(ws) = doc.workspace() {
                for inst in doc.dom.descendants_of(ws) {
                    let r = inst.referent();
                    let cls = inst.class.as_str();
                    if cls == "Attachment" {
                        all_attachments.push(r);
                        if matches!(doc.prop(r, "Visible"), Some(Variant::Bool(true))) {
                            visible_attachments.push(r);
                        }
                    } else if cls == "Bone" {
                        bones.push(r);
                    } else {
                        if doc::is_a(cls, "Constraint") || cls == "NoCollisionConstraint" {
                            constraints.push(r);
                        }
                        if matches!(
                            cls,
                            "WeldConstraint"
                                | "Weld"
                                | "ManualWeld"
                                | "Snap"
                                | "Glue"
                                | "ManualGlue"
                                | "Motor"
                                | "Motor6D"
                                | "RigidConstraint"
                        ) {
                            welds.push(r);
                        }
                    }
                }
            }
            self.visible_attachments = VisibleAttachments {
                tree_key: Some(tree_key),
                prop_key: Some(prop_key),
                visible_attachments,
                all_attachments,
                bones,
                constraints,
                welds,
            };
        } else if let Some((prev_id, prev_journal)) = self.visible_attachments.prop_key {
            if prev_id != prop_key.0 || (prev_journal != prop_key.1 && !self.only_camera_motion_since(prev_journal)) {
                let doc = &self.game.doc;
                self.visible_attachments.visible_attachments.clear();
                for &r in &self.visible_attachments.all_attachments {
                    if matches!(doc.prop(r, "Visible"), Some(Variant::Bool(true))) {
                        self.visible_attachments.visible_attachments.push(r);
                    }
                }
            }
            self.visible_attachments.prop_key = Some(prop_key);
        }
    }

    /// Appends 3D adornment draws for Attachments, Bones, Welds (`ShowWelds`),
    /// and Constraints (`Visible` / `ShowConstraintDetails` / selected) to
    /// `self.game.extra_adorn`, and updates `self.adorn_picks` for single-click
    /// 3D viewport picking and `RefPick`.
    pub(crate) fn collect_attachment_gizmos(&mut self) {
        use rustudio_core::doc::{self, enum_u32, f32_of, vec3_of, xform_of};
        use rustudio_render::adorn::{self, ConstraintVizParams};

        let _p = rustudio_core::bench::scope("vp_attachment_gizmos");
        self.adorn_picks.clear();
        let on_top = self.draw_constraints_on_top;
        let show_details = self.show_constraint_details;
        let show_welds = self.show_welds;
        let picking_attachment = self.props.ref_pick.as_ref().is_some_and(|pk| {
            pk.expected_class == "Attachment" || doc::is_a(&pk.expected_class, "Attachment")
        });

        self.sync_visible_attachments();
        let selected_set = self.selection_set_shared();
        let (draws, picks) = {
            let doc = &self.game.doc;
            let mut draws = Vec::new();
            let mut picks = Vec::new();

            // 1. Attachments (non-Bone): sphere when Visible / selected / details / RefPick;
            //    yellow Axis + orange SecondaryAxis arrows when selected or ShowConstraintDetails.
            let mut drawn_atts: rustc_hash::FxHashSet<Ref> = rustc_hash::FxHashSet::default();
            for &r in &doc.selection {
                if doc.class_of(r).as_deref() != Some("Attachment") || !drawn_atts.insert(r) {
                    continue;
                }
                if let Some(xf) = rustudio_core::attachment::world(doc, r, true) {
                    for mut d in adorn::attachment_gizmo_draws(xf) {
                        d.always_on_top = on_top;
                        draws.push(d);
                    }
                    picks.push(AdornPick::Sphere {
                        r,
                        center: xf.pos,
                        radius: 0.26,
                        always_on_top: on_top,
                    });
                }
            }
            let att_iter: &[Ref] = if show_details || picking_attachment {
                &self.visible_attachments.all_attachments
            } else {
                &self.visible_attachments.visible_attachments
            };
            for &r in att_iter {
                if !drawn_atts.insert(r) {
                    continue;
                }
                if let Some(xf) = rustudio_core::attachment::world(doc, r, true) {
                    if show_details {
                        for mut d in adorn::attachment_gizmo_draws(xf) {
                            d.always_on_top = on_top;
                            draws.push(d);
                        }
                    } else {
                        let mut d = adorn::attachment_sphere_draw(xf);
                        d.always_on_top = on_top;
                        draws.push(d);
                    }
                    picks.push(AdornPick::Sphere {
                        r,
                        center: xf.pos,
                        radius: 0.26,
                        always_on_top: on_top,
                    });
                }
            }

            // 2. Bones: tapered bone prisms to child Bones (or joint sphere on leaf).
            //    Drawn when Visible, selected, ShowConstraintDetails, RefPick expecting Attachment,
            //    or an ancestor part/model is selected.
            for &r in &self.visible_attachments.bones {
                let is_sel = selected_set.contains(&r);
                let visible = is_sel
                    || show_details
                    || picking_attachment
                    || matches!(doc.prop(r, "Visible"), Some(Variant::Bool(true)))
                    || (!selected_set.is_empty() && {
                        let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
                        let mut anc_sel = false;
                        while let Some(p) = cur {
                            if p.is_none() {
                                break;
                            }
                            if selected_set.contains(&p) {
                                anc_sel = true;
                                break;
                            }
                            cur = doc.dom.get_by_ref(p).map(|i| i.parent());
                        }
                        anc_sel
                    });
                if !visible {
                    continue;
                }
                let Some(xf) = rustudio_core::attachment::world(doc, r, true) else {
                    continue;
                };
                let child_positions: Vec<Vec3> = doc
                    .dom
                    .get_by_ref(r)
                    .map(|inst| {
                        inst.children()
                            .iter()
                            .copied()
                            .filter(|&c| doc.class_of(c).as_deref() == Some("Bone"))
                            .filter_map(|c| rustudio_core::attachment::world(doc, c, true).map(|cx| cx.pos))
                            .collect()
                    })
                    .unwrap_or_default();
                draws.extend(adorn::bone_gizmo_draws(xf, &child_positions, is_sel, on_top));
                picks.push(AdornPick::Sphere {
                    r,
                    center: xf.pos,
                    radius: 0.22,
                    always_on_top: on_top,
                });
                for &cp in &child_positions {
                    picks.push(AdornPick::Segment {
                        r,
                        a: xf.pos,
                        b: cp,
                        radius: 0.14,
                        always_on_top: on_top,
                    });
                }
            }

            // 3. Welds (`ShowWelds` Alt+W, or selected weld/joint).
            for &r in &self.visible_attachments.welds {
                if !show_welds && !selected_set.contains(&r) {
                    continue;
                }
                let Some((p0, p1)) = rustudio_core::body::joint_parts(doc, r) else {
                    continue;
                };
                let (pos0, pos1) = if doc.class_of(r).as_deref() == Some("RigidConstraint") {
                    let refp = |k: &str| match doc.prop(r, k) {
                        Some(Variant::Ref(x)) if x.is_some() => Some(x),
                        _ => None,
                    };
                    let a0 = refp("Attachment0").and_then(|a| rustudio_core::attachment::world(doc, a, true));
                    let a1 = refp("Attachment1").and_then(|a| rustudio_core::attachment::world(doc, a, true));
                    match (a0, a1) {
                        (Some(x0), Some(x1)) => (x0.pos, x1.pos),
                        _ => match (xform_of(doc, p0), xform_of(doc, p1)) {
                            (Some(x0), Some(x1)) => (x0.pos, x1.pos),
                            _ => continue,
                        },
                    }
                } else {
                    match (xform_of(doc, p0), xform_of(doc, p1)) {
                        (Some(x0), Some(x1)) => (x0.pos, x1.pos),
                        _ => continue,
                    }
                };
                let enabled = rustudio_core::body::joint_enabled(doc, r);
                let is_rigid = doc.class_of(r).as_deref() == Some("RigidConstraint");
                draws.extend(adorn::weld_gizmo_draws(pos0, pos1, enabled, is_rigid, on_top));
                picks.push(AdornPick::Segment {
                    r,
                    a: pos0,
                    b: pos1,
                    radius: 0.16,
                    always_on_top: on_top,
                });
            }

            // 4. Mechanical, Mover, and NoCollision constraints (`Visible`, `ShowConstraintDetails`, or selected).
            for &r in &self.visible_attachments.constraints {
                let is_sel = selected_set.contains(&r);
                let visible = is_sel
                    || show_details
                    || matches!(doc.prop(r, "Visible"), Some(Variant::Bool(true)));
                if !visible {
                    continue;
                }
                let Some(class_u) = doc.class_of(r) else {
                    continue;
                };
                let class = class_u.as_str();
                let (a0, a1) = if class == "NoCollisionConstraint" {
                    let Some((p0, p1)) = rustudio_core::body::joint_parts(doc, r) else {
                        continue;
                    };
                    let (Some(x0), Some(x1)) = (xform_of(doc, p0), xform_of(doc, p1)) else {
                        continue;
                    };
                    (x0, Some(x1))
                } else {
                    let refp = |k: &str| match doc.prop(r, k) {
                        Some(Variant::Ref(x)) if x.is_some() => Some(x),
                        _ => None,
                    };
                    let Some(att0) = refp("Attachment0") else {
                        continue;
                    };
                    let Some(x0) = rustudio_core::attachment::world(doc, att0, true) else {
                        continue;
                    };
                    let x1 = refp("Attachment1")
                        .and_then(|att1| rustudio_core::attachment::world(doc, att1, true));
                    (x0, x1)
                };

                let color = match doc.prop(r, "Color") {
                    Some(Variant::BrickColor(b)) => {
                        let rgb = scene::brick_rgb(b);
                        [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0]
                    }
                    _ => match class {
                        "NoCollisionConstraint" => [0.95, 0.35, 0.25],
                        "AnimationConstraint" => [0.20, 0.85, 0.90],
                        _ => [0.95, 0.78, 0.20],
                    },
                };
                let num = |k: &str, d: f32| f32_of(doc.prop(r, k)).unwrap_or(d);
                let flag = |k: &str, d: bool| match doc.prop(r, k) {
                    Some(Variant::Bool(b)) => b,
                    _ => d,
                };
                let enu = |k: &str, d: u32| enum_u32(doc.prop(r, k)).unwrap_or(d);
                let enabled = rustudio_core::body::joint_enabled(doc, r);

                let length = if class == "RopeConstraint" && flag("WinchEnabled", false) {
                    num("WinchTarget", num("Length", 5.0))
                } else {
                    num("Length", 5.0)
                };
                let vector = match class {
                    "VectorForce" => vec3_of(doc.prop(r, "Force")).unwrap_or(Vec3::ZERO),
                    "Torque" => vec3_of(doc.prop(r, "Torque")).unwrap_or(Vec3::ZERO),
                    "LinearVelocity" => vec3_of(doc.prop(r, "VectorVelocity")).unwrap_or(Vec3::ZERO),
                    "AngularVelocity" => vec3_of(doc.prop(r, "AngularVelocity")).unwrap_or(Vec3::ZERO),
                    _ => Vec3::ZERO,
                };
                let target_pos = match class {
                    "AlignPosition" if enu("Mode", 1) == 0 => vec3_of(doc.prop(r, "Position")),
                    "AlignOrientation" if enu("Mode", 1) == 0 => {
                        vec3_of(doc.prop(r, "LookAtPosition"))
                            .or_else(|| xform_of(doc, r).map(|x| x.pos))
                    }
                    _ => None,
                };

                let vis_prop = flag("Visible", false);
                let (lower_limit, upper_limit) = match class {
                    "HingeConstraint" => (num("LowerAngle", -45.0), num("UpperAngle", 45.0)),
                    "BallSocketConstraint" => (0.0, num("UpperAngle", 45.0)),
                    "UniversalConstraint" | "TorsionSpringConstraint" => (0.0, num("MaxAngle", 45.0)),
                    "SpringConstraint" => (num("MinLength", 0.0), num("MaxLength", 5.0)),
                    _ => (num("LowerLimit", 0.0), num("UpperLimit", 5.0)),
                };
                let rel_to = enu("RelativeTo", 0);
                let vec_world = match class {
                    "VectorForce" | "Torque" | "LinearVelocity" | "AngularVelocity" => {
                        match rel_to {
                            0 => a0.rot * vector,
                            1 => a1.map(|x| x.rot * vector).unwrap_or(vector),
                            _ => vector,
                        }
                    }
                    _ => vector,
                };
                let magnitude = match class {
                    "LineForce" => num("Magnitude", 10.0),
                    "LinearVelocity" => num("LineVelocity", 0.0),
                    _ => 0.0,
                };
                let length = if class == "SpringConstraint" {
                    num("FreeLength", 1.0)
                } else {
                    length
                };
                let params = ConstraintVizParams {
                    enabled,
                    visible: vis_prop,
                    radius: num("Radius", 0.15),
                    size: num("Size", 0.15),
                    thickness: num("Thickness", 0.1),
                    limits_enabled: flag("LimitsEnabled", false),
                    lower_limit,
                    upper_limit,
                    twist_limits_enabled: flag("TwistLimitsEnabled", false),
                    twist_lower_angle: num("TwistLowerAngle", -45.0),
                    twist_upper_angle: num("TwistUpperAngle", 45.0),
                    limit_angle0: num("LimitAngle0", 90.0),
                    limit_angle1: num("LimitAngle1", 90.0),
                    actuator_type: enu("ActuatorType", 0),
                    angular_actuator_type: enu("AngularActuatorType", 0),
                    inclination_angle: num("InclinationAngle", 0.0),
                    rotation_axis_visible: flag("RotationAxisVisible", false),
                    coils: num("Coils", 3.0),
                    length,
                    vector: vec_world,
                    target_pos,
                    magnitude,
                };
                draws.extend(adorn::constraint_gizmo_draws(
                    class,
                    a0,
                    a1,
                    color,
                    &params,
                    show_details || is_sel,
                    on_top,
                ));

                picks.push(AdornPick::Sphere {
                    r,
                    center: a0.pos,
                    radius: 0.24,
                    always_on_top: on_top,
                });
                if let Some(x1) = a1 {
                    if (x1.pos - a0.pos).length_squared() > 0.01 {
                        picks.push(AdornPick::Segment {
                            r,
                            a: a0.pos,
                            b: x1.pos,
                            radius: 0.18,
                            always_on_top: on_top,
                        });
                    }
                }
            }

            (draws, picks)
        };
        self.adorn_picks = picks;
        self.game.extra_adorn.extend(draws);
    }

    /// Releasing the box keeps what it held (with Shift / Ctrl, added to
    /// the selection it started from).
    fn marquee_select(&mut self, rect: Rect, area: Rect) {
        if area.size().length() < mech::DRAG_SELECT_MIN_PX {
            return;
        }
        let picked = self.marquee_pick(rect, area);
        self.select(picked);
    }

    /// Live-drag box update: skips work when pointer/camera are unchanged and
    /// reuses the scratch buffer so dragging 1 px without crossing a target
    /// never reallocates or invalidates downstream selection caches.
    fn marquee_pick_live(&mut self, rect: Rect, area: Rect) {
        let _p = rustudio_core::bench::scope("marquee_pick");
        let vp_rel = self.game.cam.view_proj_rel(rect);
        let cam_pos_d = self.game.cam.pos_d();
        let view_proj_key = self.game.cam.view_proj(rect);
        self.ensure_marquee_grid(rect, vp_rel, cam_pos_d, view_proj_key);
        let rect_bits = [
            rect.min.x.to_bits(),
            rect.min.y.to_bits(),
            rect.max.x.to_bits(),
            rect.max.y.to_bits(),
        ];
        let area_bits = [
            area.min.x.to_bits(),
            area.min.y.to_bits(),
            area.max.x.to_bits(),
            area.max.y.to_bits(),
        ];
        let vp_bits = view_proj_key.to_cols_array().map(f32::to_bits);
        let query_key = (area_bits, rect_bits, vp_bits, self.marquee_centres.generation);
        if !self.game.is_playing() && self.marquee_centres.last_live_query == Some(query_key) {
            return;
        }
        self.marquee_centres.last_live_query = Some(query_key);
        let mc = &mut self.marquee_centres;
        query_marquee_grid(&mc.grid, area, &self.marquee_base, &mc.base_set, &mut mc.scratch);
        if self.game.doc.selection != mc.scratch {
            self.game.doc.selection.clear();
            self.game.doc.selection.extend_from_slice(&mc.scratch);
        }
    }

    /// The box's selection, as Studio's DraggerSchemaCore.beginBoxSelect and
    /// DragSelector.updateDrag / getSelectionFrustum: every unlocked part
    /// stands for its selectable (its top Model, else itself), and a
    /// selectable is in the box when its centre — a Model's bounding box
    /// centre, a part's position — is inside the four planes through the
    /// camera and the box's corners (the same as projecting inside the box,
    /// in front of the camera). Added to the base selection (Shift / Ctrl).
    fn marquee_pick(&mut self, rect: Rect, area: Rect) -> Vec<Ref> {
        let _p = rustudio_core::bench::scope("marquee_pick");
        let vp_rel = self.game.cam.view_proj_rel(rect);
        let cam_pos_d = self.game.cam.pos_d();
        let view_proj_key = self.game.cam.view_proj(rect);
        self.ensure_marquee_grid(rect, vp_rel, cam_pos_d, view_proj_key);
        let mc = &mut self.marquee_centres;
        if mc.base_set.len() != self.marquee_base.len()
            || !self.marquee_base.iter().all(|r| mc.base_set.contains(r))
        {
            mc.base_set.clear();
            mc.base_set.extend(self.marquee_base.iter().copied());
        }
        let mut picked = Vec::new();
        query_marquee_grid(&mc.grid, area, &self.marquee_base, &mc.base_set, &mut picked);
        picked
    }

    /// Ensures both the world-space selectable centres and the 2D screen-space
    /// uniform grid are current for `(rect, vp_rel, cam_pos_d)`.
    fn ensure_marquee_grid(&mut self, rect: Rect, vp_rel: Mat4, cam_pos_d: glam::DVec3, view_proj_key: Mat4) {
        let doc_id = self.game.doc.id;
        let journal = self.game.doc.journal_end();
        let show_constraints = self.show_constraint_details;
        let playing = self.game.is_playing();
        let world_valid = !playing
            && self.marquee_centres.valid
            && self.marquee_centres.doc_id == doc_id
            && self.marquee_centres.show_constraints == show_constraints
            && (self.marquee_centres.journal == journal
                || self.only_camera_motion_since(self.marquee_centres.journal));
        if world_valid {
            self.marquee_centres.journal = journal;
        } else {
            let targets = self.collect_marquee_centres();
            let mc = &mut self.marquee_centres;
            mc.doc_id = doc_id;
            mc.journal = journal;
            mc.show_constraints = show_constraints;
            mc.valid = true;
            mc.generation = mc.generation.wrapping_add(1);
            mc.targets = targets;
            mc.grid.key = None;
        }
        let rect_bits = [
            rect.min.x.to_bits(),
            rect.min.y.to_bits(),
            rect.max.x.to_bits(),
            rect.max.y.to_bits(),
        ];
        let vp_bits = view_proj_key.to_cols_array().map(f32::to_bits);
        let grid_key = (self.marquee_centres.generation, rect_bits, vp_bits);
        if self.marquee_centres.grid.key == Some(grid_key) {
            return;
        }
        let mc = &mut self.marquee_centres;
        let g = &mut mc.grid;
        g.key = Some(grid_key);
        g.rect = rect;
        let rw = rect.width().max(1.0);
        let rh = rect.height().max(1.0);
        let inv_w = MARQUEE_GRID_COLS as f32 / rw;
        let inv_h = MARQUEE_GRID_ROWS as f32 / rh;
        g.inv_w = inv_w;
        g.inv_h = inv_h;
        g.offscreen.clear();
        g.build_tmp.clear();
        g.build_tmp.reserve(mc.targets.len());
        let mut counts = [0u32; MARQUEE_GRID_CELLS];
        let half_w = 0.5 * rect.width();
        let half_h = 0.5 * rect.height();
        for &(target, centre) in &mc.targets {
            let rel = (centre.as_dvec3() - cam_pos_d).as_vec3();
            let clip = vp_rel * rel.extend(1.0);
            if clip.w <= 1e-4 {
                continue;
            }
            let inv_clip_w = 1.0 / clip.w;
            let px = rect.min.x + (clip.x * inv_clip_w + 1.0) * half_w;
            let py = rect.min.y + (1.0 - clip.y * inv_clip_w) * half_h;
            let sp = MarqueeScreenPoint { x: px, y: py, target };
            if px >= rect.min.x && px <= rect.max.x && py >= rect.min.y && py <= rect.max.y {
                let cx = (((px - rect.min.x) * inv_w) as usize).min(MARQUEE_GRID_COLS - 1);
                let cy = (((py - rect.min.y) * inv_h) as usize).min(MARQUEE_GRID_ROWS - 1);
                let cell = cy * MARQUEE_GRID_COLS + cx;
                counts[cell] += 1;
                g.build_tmp.push((cell as u16, sp));
            } else {
                g.offscreen.push(sp);
            }
        }
        g.cell_offsets.resize(MARQUEE_GRID_CELLS + 1, 0);
        let mut sum = 0u32;
        for cell in 0..MARQUEE_GRID_CELLS {
            g.cell_offsets[cell] = sum;
            sum += counts[cell];
        }
        g.cell_offsets[MARQUEE_GRID_CELLS] = sum;
        g.points.resize(sum as usize, MarqueeScreenPoint { x: 0.0, y: 0.0, target: Ref::none() });
        let mut cursor = [0u32; MARQUEE_GRID_CELLS];
        cursor.copy_from_slice(&g.cell_offsets[..MARQUEE_GRID_CELLS]);
        for &(cell, sp) in &g.build_tmp {
            let idx = cursor[cell as usize] as usize;
            cursor[cell as usize] += 1;
            g.points[idx] = sp;
        }
    }

    fn collect_marquee_centres(&mut self) -> Vec<(Ref, Vec3)> {
        let _p = rustudio_core::bench::scope("marquee_centres");
        self.sync_visible_attachments();
        let doc = &self.game.doc;
        let dom = &doc.dom;
        let stop = doc.default_parent();
        let root = dom.root_ref();
        let k_locked = rustudio_core::doc::key("Locked");
        let k_visible = rustudio_core::doc::key("Visible");

        // Memoize parent -> outermost Model below Workspace so parts sharing a
        // Model or Folder never re-walk their ancestor chain.
        let mut parent_model: rustc_hash::FxHashMap<Ref, Ref> = rustc_hash::FxHashMap::default();
        let mut targets: Vec<(Ref, Vec3)> = Vec::with_capacity(self.game.scene.parts.len());
        let mut model_bounds: rustc_hash::FxHashMap<Ref, (Vec3, Vec3)> = rustc_hash::FxHashMap::default();
        let mut model_order: Vec<Ref> = Vec::new();

        for sp in &self.game.scene.parts {
            let Some(inst) = dom.get_by_ref(sp.r) else {
                continue;
            };
            if matches!(inst.properties.get(&k_locked), Some(Variant::Bool(true))) {
                continue;
            }
            let parent = inst.parent();
            let top_model = if parent.is_none() || parent == stop || parent == root {
                Ref::none()
            } else if let Some(&cached) = parent_model.get(&parent) {
                cached
            } else {
                let mut found = Ref::none();
                let mut cur = parent;
                while cur.is_some() && cur != stop && cur != root {
                    let Some(ci) = dom.get_by_ref(cur) else { break };
                    if ci.class == "Model" {
                        found = cur;
                    }
                    cur = ci.parent();
                }
                parent_model.insert(parent, found);
                found
            };
            if top_model.is_none() {
                targets.push((sp.r, sp.xf.pos));
                continue;
            }
            let m = sp.xf.rot;
            let half = (m.x_axis.abs() * sp.size.x + m.y_axis.abs() * sp.size.y + m.z_axis.abs() * sp.size.z) * 0.5;
            let (lo, hi) = (sp.xf.pos - half, sp.xf.pos + half);
            match model_bounds.get_mut(&top_model) {
                Some((a, b)) => {
                    *a = a.min(lo);
                    *b = b.max(hi);
                }
                None => {
                    model_order.push(top_model);
                    model_bounds.insert(top_model, (lo, hi));
                }
            }
        }
        targets.reserve(model_order.len());
        for m in model_order {
            let (lo, hi) = model_bounds[&m];
            targets.push((m, (lo + hi) * 0.5));
        }
        // Studio's beginBoxSelect also lists visible Attachments and Bones
        // (and all Attachments/Bones while ShowConstraintDetails is on), each
        // by its WorldPosition — read directly from the cached attachment lists
        // instead of scanning every descendant of Workspace.
        let att_list: &[Ref] = if self.show_constraint_details {
            &self.visible_attachments.all_attachments
        } else {
            &self.visible_attachments.visible_attachments
        };
        for &r in att_list {
            if let Some(xf) = rustudio_core::attachment::world(doc, r, true) {
                targets.push((r, xf.pos));
            }
        }
        for &r in &self.visible_attachments.bones {
            if !self.show_constraint_details {
                let vis = dom
                    .get_by_ref(r)
                    .is_some_and(|i| matches!(i.properties.get(&k_visible), Some(Variant::Bool(true))));
                if !vis {
                    continue;
                }
            }
            if let Some(xf) = rustudio_core::attachment::world(doc, r, true) {
                targets.push((r, xf.pos));
            }
        }
        targets
    }

    pub(crate) fn view_selector_rect(&self, ctx: &egui::Context, rect: Rect) -> Rect {
        if rustudio_core::rustudio_settings::mobile_ui() {
            if self.device_sim.shown && self.game.device.is_some() {
                let sz = (rect.width().min(rect.height()) * 0.22).clamp(44.0, 68.0);
                return Rect::from_min_size(egui::pos2(rect.right() - sz - 8.0, rect.top() + 8.0), Vec2::splat(sz));
            }
            let screen = ctx.content_rect();
            let portrait = screen.height() > screen.width();
            let insets = crate::android_bridge::safe_insets_for(ctx);
            let slide = if !portrait { self.mobile_ui.drawer_slide() } else { 0.0 };
            let drawer_w = if slide > 0.005 {
                ((screen.width() * 0.38).clamp(250.0, 360.0) + 8.0) * slide
            } else {
                0.0
            };
            let devsim_shift = if self.device_sim.shown && !self.mobile_ui.hud_hidden { 42.0 } else { 0.0 };
            let bounds = [
                screen.min.x + insets[0].max(4.0),
                screen.min.y + insets[1].max(4.0) + devsim_shift,
                (screen.max.x - insets[2].max(4.0) - drawer_w).max(screen.min.x + 160.0),
                screen.max.y - insets[3].max(4.0),
            ];
            if let Some(w) = self.mobile_ui.layout.widget("view_cube") {
                let pl = w.placement(portrait);
                let base_sz = match w.kind {
                    rustudio_core::mobile_layout::WidgetKind::ViewCube { size } => size,
                    _ => 84.0,
                };
                let sz = (base_sz * pl.scale * if portrait { 0.90 } else { 1.0 }).clamp(52.0, 128.0);
                let [mut x, y] = pl.resolve_top_left(bounds, [sz, sz]);
                if !self.mobile_ui.customize_mode {
                    let hide = self.mobile_ui.hud_hide_eased();
                    if hide > 0.001 {
                        x += (screen.max.x + 24.0 - x) * hide;
                    }
                }
                return Rect::from_min_size(egui::pos2(x, y), Vec2::splat(sz));
            }
        }
        Rect::from_min_size(egui::pos2(rect.right() - 100.0, rect.top() + 8.0), Vec2::splat(92.0))
    }

    fn draw_viewport_hud(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let area = self.view_selector_rect(ui.ctx(), rect);
        let p = ui.painter().clone();
        if let Some(drag) = &self.drag {
            let unit = if drag.handle.tool == Tool::Rotate { "°" } else { " studs" };
            p.text(rect.min + Vec2::splat(10.0), egui::Align2::LEFT_TOP,
                format!("{}: {:+.2}{unit}", drag.handle.tool.label(), drag.amount),
                egui::FontId::proportional(13.0), theme::text());
        }
        if !self.native_tool_loaded(crate::plugin_host::builtin_suite::VIEW_SELECTOR_ID)
            || !self.ui.show_view_selector
        {
            return;
        }
        if rustudio_core::rustudio_settings::mobile_ui() {
            if self.mobile_chrome_hidden()
                || (!self.mobile_ui.customize_mode && self.mobile_ui.hud_hide_eased() >= 0.995)
            {
                return;
            }
            let portrait = ui.ctx().content_rect().height() > ui.ctx().content_rect().width();
            if let Some(w) = self.mobile_ui.layout.widget("view_cube") {
                if !w.placement(portrait).visible && !self.mobile_ui.customize_mode {
                    return;
                }
            }
        }
        let view = self.game.cam.view();
        let center = area.center() - Vec2::new(0.0, 5.0 * (area.width() / 92.0));
        let cube_scale = 29.0 * (area.width() / 92.0);
        let project = |v: Vec3| { let v = view.transform_vector3(v); center + Vec2::new(v.x, -v.y) * cube_scale };
        // The selector's meshes depend only on the view's rotation and where
        // it sits: kept until either changes (SelectorCache).
        let rot = glam::Mat3::from_mat4(view);
        let view_key: [u32; 11] = {
            let c = rot.to_cols_array();
            let mut k = [0u32; 11];
            for (i, v) in c.iter().enumerate() { k[i] = v.to_bits(); }
            k[9] = center.x.to_bits();
            k[10] = center.y.to_bits();
            k
        };
        let pointer = ui
            .input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()))
            .filter(|p| !self.plugin_ui.core_gui_at(*p));
        let selector_bytes = |id: &str| -> Option<Vec<u8>> {
            if let Some(b) = rustudio_core::assets::read_local_bytes(id, None) {
                return Some(b.as_ref().clone());
            }
            let root = rustudio_core::assets::content_dir().canonicalize().ok()?;
            let p = root.parent()?.join("StudioContent").join(id.strip_prefix("rbxasset://")?);
            std::fs::read(p).ok()
        };
        // Axis.mesh is a 1.06-unit bar scaled by 0.9, centered at the
        // model-relative positions recorded in ViewSelector.rbxm.
        for (i, axis) in Vec3::AXES.iter().enumerate() {
            let mid = [Vec3::new(0.01,-0.48,-0.48), Vec3::new(-0.48,-0.03,-0.48), Vec3::new(-0.48,-0.48,0.01)][i] / 0.475;
            let half = *axis * (0.53*0.9/0.475);
            let end = project(mid+half);
            let color = [Color32::from_rgb(239,65,87),Color32::from_rgb(72,228,133),Color32::from_rgb(50,94,248)][i];
            p.line_segment([project(mid-half),end], Stroke::new(0.76, color));
            p.text(end, egui::Align2::CENTER_CENTER, ["X","Y","Z"][i], egui::FontId::proportional(9.0), color);
        }
        // Render the shipped rounded mesh once. Backface culling prevents
        // translucent rear surfaces and overlapping guessed face fills.
        static SELECTOR: std::sync::OnceLock<rustudio_core::mesh::MeshData> = std::sync::OnceLock::new();
        // An existing content download can gain the selector while this
        // editor is running. Only cache a mesh after a successful read.
        if SELECTOR.get().is_none() {
            if let Some(geometry) = selector_bytes("rbxasset://models/ViewSelector/Basic.mesh")
                .and_then(|bytes| rustudio_core::mesh::parse(&bytes).ok())
            {
                let _ = SELECTOR.set(geometry);
            }
        }
        let Some(geometry) = SELECTOR.get() else { return };
        {
            let cache = &mut self.selector_cache;
            if cache.body.as_ref().is_none_or(|b| b.0 != view_key) {
                // Only the projection and the facing test follow the view;
                // the lit colours and model positions are fixed (SelectorPrep).
                let prep = selector_prep(geometry);
                let mut mesh = egui::Mesh::default();
                mesh.vertices.reserve(prep.body.len() * 3);
                mesh.indices.reserve(prep.body.len() * 3);
                for t in &prep.body {
                    if view.transform_vector3(t.facing).z <= 0.0 { continue; }
                    let start = mesh.vertices.len() as u32;
                    for (q, c) in t.q.iter().zip(t.color) {
                        mesh.colored_vertex(project(*q), c);
                    }
                    mesh.add_triangle(start,start+1,start+2);
                }
                cache.body = Some((view_key, std::sync::Arc::new(mesh)));
            }
            if let Some((_, mesh)) = &cache.body {
                p.add(egui::Shape::Mesh(mesh.clone()));
            }
        }
        let mut faces = Vec::new();
        for (face_index, &(label, key, normal, u, v)) in SELECTOR_FACES.iter().enumerate() {
            let depth = view.transform_vector3(normal).z;
            if depth <= 0.001 { continue; }

            let points = [normal-u-v*0.65, normal-u*0.65-v, normal+u*0.65-v, normal+u-v*0.65, normal+u+v*0.65, normal+u*0.65+v, normal-u*0.65+v, normal-u+v*0.65].map(project);
            faces.push((depth, face_index, label, key, normal, u, v, points));
        }
        faces.sort_by(|a,b| a.0.total_cmp(&b.0));
        for (_depth, face_index, label, key, normal, u, v, points) in faces {
            let bounds = Rect::from_points(&points);
            self.ui_rects.insert(key, bounds);
            let response = ui.interact(bounds, egui::Id::new(key), Sense::click());
            let hit_pt = pointer.or_else(|| response.interact_pointer_pos());
            let inside = hit_pt.is_some_and(|q| {
                let mut sign = 0.0_f32;
                for i in 0..points.len() {
                    let a=points[i]; let b=points[(i+1)%points.len()];
                    let cross=(b.x-a.x)*(q.y-a.y)-(b.y-a.y)*(q.x-a.x);
                    if cross.abs()>0.01 { if sign*cross<0.0 { return false; } sign=cross; }
                }
                true
            });
            // Studio ships the face lettering as a decal, including its contour.
            // Retain that rasterization instead of re-typesetting projected text.
            let texture_key = egui::Id::new(("selector-decal", label, inside));
            let texture = ui.ctx().data_mut(|d| d.get_temp::<egui::TextureHandle>(texture_key));
            let texture = texture.or_else(|| {
                let id = format!("rbxasset://textures/ViewSelector/{}{}.png", label.to_lowercase(), if inside { "_hover" } else { "" });
                let bytes = selector_bytes(&id)?;
                let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
                let image = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize,img.height() as usize], img.as_raw());
                let t = ui.ctx().load_texture(id, image, egui::TextureOptions::LINEAR);
                ui.ctx().data_mut(|d| d.insert_temp(texture_key,t.clone()));
                Some(t)
            });
            if let Some(texture) = texture {
                let face_key = (label, texture.id());
                if let Some((_, mesh)) = self.selector_cache.faces.iter().find(|f| f.0 == (face_key, view_key)) {
                    p.add(egui::Shape::Mesh(mesh.clone()));
                } else {
                let mut mesh = egui::Mesh::with_texture(texture.id());
                {
                    // This face's triangles and lettering UVs are fixed
                    // (SelectorPrep); the view decides which face the camera.
                    let _ = (u, v);
                    let prep = selector_prep(geometry);
                    for t in &prep.faces[face_index] {
                        if view.transform_vector3(t.n).z <= 0.0 { continue; }
                        let start = mesh.vertices.len() as u32;
                        for (q, uv) in t.q.iter().zip(t.uv) {
                            mesh.vertices.push(egui::epaint::Vertex { pos: project(*q),
                                uv,
                                color: Color32::from_white_alpha(204) });
                        }
                        mesh.add_triangle(start,start+1,start+2);
                    }
                }
                let mesh = std::sync::Arc::new(mesh);
                let faces = &mut self.selector_cache.faces;
                faces.retain(|f| f.0.0.0 != label || f.0.1 != view_key);
                faces.push(((face_key, view_key), mesh.clone()));
                if faces.len() > 12 {
                    faces.remove(0);
                }
                p.add(egui::Shape::Mesh(mesh));
                }
            }
            if inside {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if response.clicked() { self.game.cam.animate_view(normal); }
            }
        }
        // Studio exposes quarter-turn arrows around the aligned face.
        if self.game.cam.forward().abs().max_element() > 0.999 {
            for (offset, direction) in [(Vec2::new(-40.0,0.0), -self.game.cam.right()),
                (Vec2::new(40.0,0.0), self.game.cam.right()),
                (Vec2::new(0.0,-40.0), self.game.cam.up()),
                (Vec2::new(0.0,40.0), -self.game.cam.up())] {
                let c=center+offset;
                let d=offset.normalized(); let t=Vec2::new(-d.y,d.x);
                let hit_sz = if rustudio_core::rustudio_settings::mobile_ui()
                    || rustudio_core::rustudio_settings::touch_device()
                {
                    24.0
                } else {
                    15.0
                };
                let r=Rect::from_center_size(c, Vec2::splat(hit_sz));
                let response=ui.interact(r, egui::Id::new(("view-turn",offset.x as i32,offset.y as i32)),Sense::click());
                p.add(egui::Shape::convex_polygon(vec![c+d*5.0,c-d*4.0+t*4.0,c-d*4.0-t*4.0],
                    if response.hovered() {Color32::from_rgb(95,162,218)} else {Color32::from_gray(190)},Stroke::NONE));
                if response.clicked() {self.game.cam.animate_view(direction);}
            }
        }

    }

}

/// The parts' new (CFrame, Size) for a handle drag of `d` studs (Move,
/// Scale) or degrees (Rotate).
/// The Attachments' world frames after the drag's amount `d`: Move slides
/// them along `dir`; Rotate turns them about the gizmo's origin and axis,
/// as `gizmo_updates` does for parts. Scale leaves them alone.
fn gizmo_attachment_updates(drag: &GizmoDrag, dir: Vec3, d: f32) -> Vec<(Ref, Xform)> {
    let h = drag.handle;
    match h.tool {
        Tool::Move => drag
            .attachments
            .iter()
            .map(|(r, xf, _)| (*r, Xform { pos: xf.pos + dir * d, rot: xf.rot }))
            .collect(),
        Tool::Rotate => {
            let rot = Xform::round_rotation_if_exact(Mat3::from_axis_angle(drag.axes.col(h.axis), d.to_radians()));
            drag.attachments
                .iter()
                .map(|(r, xf, _)| {
                    let mut world = Xform { pos: drag.origin + rot * (xf.pos - drag.origin), rot: rot * xf.rot }.orthonormalized();
                    world.rot = Xform::round_rotation_if_exact(world.rot);
                    (*r, world)
                })
                .collect()
        }
        Tool::Scale | Tool::Select | Tool::None | Tool::Transform | Tool::Lock => Vec::new(),
    }
}

fn drag_scale_extent(drag: &GizmoDrag, dir: Vec3, uniform: bool) -> Option<f32> {
    drag_scale_extent_for(drag, drag.handle.axis, dir, uniform)
}

/// Minimum handle delta (<= 0) along `dir` before hitting `MIN_PART_SIZE`.
fn min_scale_delta(
    drag: &GizmoDrag,
    axis: usize,
    dir: Vec3,
    symmetric: bool,
    uniform: bool,
) -> Option<f32> {
    let extent = drag_scale_extent_for(drag, axis, dir, uniform)?;
    let mult = if symmetric { 2.0 } else { 1.0 };
    let min_extent = if uniform || drag.parts.len() > 1 {
        let min_dim = drag
            .parts
            .iter()
            .map(|(_, _, s)| s.min_element())
            .fold(f32::INFINITY, f32::min);
        extent * (rustudio_core::mech::MIN_PART_SIZE / min_dim.max(1e-6))
    } else {
        rustudio_core::mech::MIN_PART_SIZE
    };
    Some(-((extent - min_extent).max(0.0)) / mult)
}

/// Formats a Move/Scale dragger distance readout to 3 decimal places without `-0`.
fn format_dragger_distance(amount: f32) -> String {
    let mut rounded = (amount * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        rounded = 0.0;
    }
    format!("{rounded}")
}

fn drag_scale_extent_for(drag: &GizmoDrag, axis: usize, dir: Vec3, uniform: bool) -> Option<f32> {
    if drag.parts.is_empty() {
        return None;
    }
    if uniform || drag.parts.len() > 1 {
        let ax = drag.axes.col(axis);
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for (_, xf, size) in &drag.parts {
            let c = (xf.pos - drag.origin).dot(ax);
            let e: f32 = (0..3).map(|i| xf.rot.col(i).dot(ax).abs() * size[i] * 0.5).sum();
            lo = lo.min(c - e);
            hi = hi.max(c + e);
        }
        Some((hi - lo).max(1e-6))
    } else {
        let (_, xf, size) = drag.parts[0];
        let k = (0..3)
            .max_by(|a, b| xf.rot.col(*a).dot(dir).abs().total_cmp(&xf.rot.col(*b).dot(dir).abs()))
            .unwrap_or(0);
        Some(size[k])
    }
}

/// Uniform pinch-to-scale updates for selected part(s) about `origin`.
fn pinch_scale_updates(parts: &[(Ref, Xform, Vec3)], origin: Vec3, factor: f32) -> Vec<(Ref, Xform, Vec3)> {
    let min_dim = parts
        .iter()
        .map(|(_, _, s)| s.min_element())
        .fold(f32::INFINITY, f32::min)
        .max(1e-6);
    let f = factor.max(rustudio_core::mech::MIN_PART_SIZE / min_dim);
    parts
        .iter()
        .map(|(r, xf, size)| {
            (
                *r,
                Xform {
                    pos: origin + (xf.pos - origin) * f,
                    rot: xf.rot,
                },
                (*size * f).max(Vec3::splat(rustudio_core::mech::MIN_PART_SIZE)),
            )
        })
        .collect()
}

/// Simultaneous 2-handle gizmo updates (e.g. scaling both opposite blue handles
/// at once, scaling two axes at once, moving on two axes, or rotating two rings).
fn gizmo_updates_pair(
    drag: &GizmoDrag,
    h2: Handle,
    d1: f32,
    d2: f32,
    symmetric: bool,
    uniform: bool,
) -> Vec<(Ref, Xform, Vec3)> {
    let h1 = drag.handle;
    let dir1 = drag.axes.col(h1.axis) * h1.sign;
    let dir2 = drag.axes.col(h2.axis) * h2.sign;
    match (h1.tool, h2.tool) {
        (Tool::Move, Tool::Move) => {
            let delta = dir1 * d1 + dir2 * d2;
            drag.parts
                .iter()
                .map(|(r, xf, size)| (*r, Xform { pos: xf.pos + delta, rot: xf.rot }, *size))
                .collect()
        }
        (Tool::Rotate, Tool::Rotate) => {
            let rot = Xform::round_rotation_if_exact(
                Mat3::from_axis_angle(drag.axes.col(h2.axis), d2.to_radians())
                    * Mat3::from_axis_angle(drag.axes.col(h1.axis), d1.to_radians()),
            );
            drag.parts
                .iter()
                .map(|(r, xf, size)| {
                    let mut nx = Xform {
                        pos: drag.origin + rot * (xf.pos - drag.origin),
                        rot: rot * xf.rot,
                    }
                    .orthonormalized();
                    nx.rot = Xform::round_rotation_if_exact(nx.rot);
                    (*r, nx, *size)
                })
                .collect()
        }
        (Tool::Scale, Tool::Scale) if !uniform && drag.parts.len() == 1 => {
            let (r, xf, size) = drag.parts[0];
            if h1.axis == h2.axis {
                // Two opposite Scale handles on the same axis (e.g. both blue handles):
                // each face independently tracks its own finger!
                let axis_vec = drag.axes.col(h1.axis);
                let (d_pos, d_neg) = if h1.sign >= 0.0 { (d1, d2) } else { (d2, d1) };
                let k = (0..3)
                    .max_by(|a, b| xf.rot.col(*a).dot(axis_vec).abs().total_cmp(&xf.rot.col(*b).dot(axis_vec).abs()))
                    .unwrap_or(0);
                let along = xf.rot.col(k) * xf.rot.col(k).dot(axis_vec).signum();
                let raw_new = size[k] + d_pos + d_neg;
                let (new_len, eff_pos, eff_neg) = if raw_new >= rustudio_core::mech::MIN_PART_SIZE {
                    (raw_new, d_pos, d_neg)
                } else {
                    let excess = rustudio_core::mech::MIN_PART_SIZE - raw_new;
                    (rustudio_core::mech::MIN_PART_SIZE, d_pos + excess * 0.5, d_neg + excess * 0.5)
                };
                let mut new_size = size;
                new_size[k] = new_len;
                let center_shift = along * ((eff_pos - eff_neg) * 0.5);
                vec![(r, Xform { pos: xf.pos + center_shift, rot: xf.rot }, new_size)]
            } else {
                // Two Scale handles on different axes (e.g. blue + green):
                // grow each local axis independently at the same time!
                let mut new_size = size;
                let mut pos = xf.pos;
                for (dir, d) in [(dir1, d1), (dir2, d2)] {
                    let k = (0..3)
                        .max_by(|a, b| xf.rot.col(*a).dot(dir).abs().total_cmp(&xf.rot.col(*b).dot(dir).abs()))
                        .unwrap_or(0);
                    let along = xf.rot.col(k) * xf.rot.col(k).dot(dir).signum();
                    let (s, grow) = crate::part_drag::scaled_size(new_size, k, d, symmetric, false);
                    new_size = s;
                    pos += along * grow * if symmetric { 0.0 } else { 0.5 };
                }
                vec![(r, Xform { pos, rot: xf.rot }, new_size)]
            }
        }
        (Tool::Scale, Tool::Scale) => {
            // Multi-part or uniform dual-handle scale.
            let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            for (_, xf, size) in &drag.parts {
                for a in 0..3 {
                    let ax = drag.axes.col(a);
                    let c = (xf.pos - drag.origin).dot(ax);
                    let e: f32 = (0..3).map(|i| xf.rot.col(i).dot(ax).abs() * size[i] * 0.5).sum();
                    lo[a] = lo[a].min(c - e);
                    hi[a] = hi[a].max(c + e);
                }
            }
            let min_dim = drag.parts.iter().map(|(_, _, s)| s.min_element()).fold(f32::INFINITY, f32::min);
            let min_f = rustudio_core::mech::MIN_PART_SIZE / min_dim.max(1e-6);
            let old_centre = drag.origin + drag.axes * ((lo + hi) * 0.5);
            if h1.axis == h2.axis {
                let a = h1.axis;
                let extent = (hi[a] - lo[a]).max(1e-6);
                let (d_pos, d_neg) = if h1.sign >= 0.0 { (d1, d2) } else { (d2, d1) };
                let f = ((extent + d_pos + d_neg) / extent).max(min_f);
                let actual_delta = extent * (f - 1.0);
                let raw_delta = d_pos + d_neg;
                let scale_shift = if raw_delta.abs() > 1e-5 {
                    ((d_pos - d_neg) * 0.5) * (actual_delta / raw_delta).clamp(0.0, 1.0)
                } else {
                    (d_pos - d_neg) * 0.5
                };
                let new_centre = old_centre + drag.axes.col(a) * scale_shift;
                drag.parts
                    .iter()
                    .map(|(r, xf, size)| (*r, Xform { pos: new_centre + (xf.pos - old_centre) * f, rot: xf.rot }, *size * f))
                    .collect()
            } else {
                let ext1 = (hi[h1.axis] - lo[h1.axis]).max(1e-6);
                let ext2 = (hi[h2.axis] - lo[h2.axis]).max(1e-6);
                let f1 = ((ext1 + d1) / ext1).max(min_f);
                let f2 = ((ext2 + d2) / ext2).max(min_f);
                let f = (f1 * f2).sqrt().max(min_f);
                let anchor = old_centre
                    - dir1 * (ext1 * 0.5)
                    - dir2 * (ext2 * 0.5);
                drag.parts
                    .iter()
                    .map(|(r, xf, size)| (*r, Xform { pos: anchor + (xf.pos - anchor) * f, rot: xf.rot }, *size * f))
                    .collect()
            }
        }
        _ => {
            // Mixed tools (e.g. Move + Scale or Move + Rotate in Transform mode):
            // apply handle 1, then compose handle 2 on top.
            let step1 = gizmo_updates(drag, dir1, d1, symmetric, uniform);
            let mut mid = drag.clone();
            mid.handle = h2;
            mid.parts = step1;
            if h1.tool == Tool::Move {
                mid.origin += dir1 * d1;
            }
            gizmo_updates(&mid, dir2, d2, symmetric, uniform)
        }
    }
}

fn gizmo_attachment_updates_pair(
    drag: &GizmoDrag,
    h2: Handle,
    d1: f32,
    d2: f32,
) -> Vec<(Ref, Xform)> {
    let h1 = drag.handle;
    let dir1 = drag.axes.col(h1.axis) * h1.sign;
    let dir2 = drag.axes.col(h2.axis) * h2.sign;
    let step1 = if h1.tool == Tool::Scale {
        drag.attachments.iter().map(|(r, w, _)| (*r, *w)).collect()
    } else {
        gizmo_attachment_updates(drag, dir1, d1)
    };
    if h2.tool == Tool::Scale {
        return if h1.tool == Tool::Scale { Vec::new() } else { step1 };
    }
    let mut mid = drag.clone();
    mid.handle = h2;
    if h1.tool == Tool::Move {
        mid.origin += dir1 * d1;
    }
    mid.attachments = drag
        .attachments
        .iter()
        .zip(step1.iter())
        .map(|((r, _, parent), (_, w))| (*r, *w, *parent))
        .collect();
    gizmo_attachment_updates(&mid, dir2, d2)
}

fn gizmo_updates(drag: &GizmoDrag, dir: Vec3, d: f32, symmetric: bool, uniform: bool) -> Vec<(Ref, Xform, Vec3)> {
    let h = drag.handle;
    let mut updates = Vec::new();
    match h.tool {
        Tool::Move => {
            for (r, xf, size) in &drag.parts {
                updates.push((*r, Xform { pos: xf.pos + dir * d, rot: xf.rot }, *size));
            }
        }
        // ExtrudeHandlesImplementation.axesToScale: all three axes when Alt is
        // held, or when the selection is more than one loose part. Then the
        // selection's box scales as one: sizes and offsets by the same factor,
        // about the opposite face (Ctrl: about the centre).
        Tool::Scale if uniform || drag.parts.len() > 1 => {
            let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            for (_, xf, size) in &drag.parts {
                for a in 0..3 {
                    let ax = drag.axes.col(a);
                    let c = (xf.pos - drag.origin).dot(ax);
                    let e: f32 = (0..3).map(|i| xf.rot.col(i).dot(ax).abs() * size[i] * 0.5).sum();
                    lo[a] = lo[a].min(c - e);
                    hi[a] = hi[a].max(c + e);
                }
            }
            let a = h.axis;
            let extent = (hi[a] - lo[a]).max(1e-6);
            let min_dim = drag.parts.iter().map(|(_, _, s)| s.min_element()).fold(f32::INFINITY, f32::min);
            let f = ((extent + d * if symmetric { 2.0 } else { 1.0 }) / extent)
                .max(rustudio_core::mech::MIN_PART_SIZE / min_dim.max(1e-6));
            let centre = drag.origin + drag.axes * ((lo + hi) * 0.5);
            let anchor = if symmetric { centre } else { centre - dir * (extent * 0.5) };
            for (r, xf, size) in &drag.parts {
                updates.push((*r, Xform { pos: anchor + (xf.pos - anchor) * f, rot: xf.rot }, *size * f));
            }
        }
        Tool::Scale => {
            for (r, xf, size) in &drag.parts {
                // Grow the part's own axis closest to the dragged direction, one side only.
                let k = (0..3)
                    .max_by(|a, b| xf.rot.col(*a).dot(dir).abs().total_cmp(&xf.rot.col(*b).dot(dir).abs()))
                    .unwrap_or(0);
                let along = xf.rot.col(k) * xf.rot.col(k).dot(dir).signum();
                let (s, grow) = crate::part_drag::scaled_size(*size, k, d, symmetric, uniform);
                updates.push((
                    *r,
                    Xform { pos: xf.pos + along * grow * if symmetric { 0.0 } else { 0.5 }, rot: xf.rot },
                    s,
                ));
            }
        }
        Tool::Rotate => {
            let rot = Xform::round_rotation_if_exact(Mat3::from_axis_angle(drag.axes.col(h.axis), d.to_radians()));
            for (r, xf, size) in &drag.parts {
                let mut nx = Xform { pos: drag.origin + rot * (xf.pos - drag.origin), rot: rot * xf.rot }.orthonormalized();
                nx.rot = Xform::round_rotation_if_exact(nx.rot);
                updates.push((*r, nx, *size));
            }
        }
        Tool::Select | Tool::None | Tool::Transform | Tool::Lock => {}
    }
    updates
}

/// The view selector's faces: label, hit key, outward normal and the
/// lettering's u / v axes.
const SELECTOR_FACES: [(&str, &str, Vec3, Vec3, Vec3); 6] = [
    ("Right", "view.right", Vec3::X, Vec3::NEG_Z, Vec3::Y),
    ("Left", "view.left", Vec3::NEG_X, Vec3::Z, Vec3::Y),
    ("Top", "view.top", Vec3::Y, Vec3::X, Vec3::NEG_Z),
    ("Bottom", "view.bottom", Vec3::NEG_Y, Vec3::NEG_X, Vec3::NEG_Z),
    ("Back", "view.back", Vec3::Z, Vec3::X, Vec3::Y),
    ("Front", "view.front", Vec3::NEG_Z, Vec3::NEG_X, Vec3::Y),
];

/// One body triangle of the view selector: model positions (/25), the
/// vertex colours and the normal its facing test uses.
struct SelectorBodyTri {
    facing: Vec3,
    q: [Vec3; 3],
    color: [Color32; 3],
}

/// One lettering triangle of a selector face.
struct SelectorFaceTri {
    n: Vec3,
    q: [Vec3; 3],
    uv: [Pos2; 3],
}

/// What the view selector draws that doesn't depend on the view, worked
/// out once from Basic.mesh (the camera turning used to redo the lighting,
/// face membership and UVs of every triangle each frame). Same arithmetic
/// as before, so the meshes are bit-identical.
struct SelectorPrep {
    body: Vec<SelectorBodyTri>,
    faces: [Vec<SelectorFaceTri>; 6],
}

fn selector_prep(geometry: &'static rustudio_core::mesh::MeshData) -> &'static SelectorPrep {
    static PREP: std::sync::OnceLock<SelectorPrep> = std::sync::OnceLock::new();
    PREP.get_or_init(|| {
        let mut body = Vec::new();
        let mut faces: [Vec<SelectorFaceTri>; 6] = Default::default();
        for (tri, ns) in geometry.positions.chunks_exact(3).zip(geometry.normals.chunks_exact(3)) {
            let q = [tri[0] / 25.0, tri[1] / 25.0, tri[2] / 25.0];
            // Model: color (181,187,199), transparency .5; viewport
            // ambient 200/255, directional 140/255 along (-1,-1,-1).
            let color = [0, 1, 2].map(|i| {
                let light = (200.0/255.0 + 140.0/255.0*ns[i].dot(Vec3::ONE.normalize()).max(0.0)).min(1.0);
                Color32::from_rgba_unmultiplied((181.0*light) as u8,(187.0*light) as u8,(199.0*light) as u8,128)
            });
            body.push(SelectorBodyTri { facing: (ns[0]+ns[1]+ns[2])/3.0, q, color });
            let n = (ns[0]+ns[1]+ns[2]).normalize_or_zero();
            for (i, &(_, _, normal, u, v)) in SELECTOR_FACES.iter().enumerate() {
                if n.dot(normal) < n.abs().max_element()-0.0001 { continue; }
                let uv = q.map(|q| egui::pos2((q.dot(u)+1.0)*0.5,(1.0-q.dot(v))*0.5));
                faces[i].push(SelectorFaceTri { n, q, uv });
            }
        }
        SelectorPrep { body, faces }
    })
}

/// The view selector's projected meshes (draw_viewport_hud), for one view
/// rotation and position: the body, and each face's lettering by (label,
/// texture).
#[derive(Default)]
pub struct SelectorCache {
    body: Option<([u32; 11], std::sync::Arc<egui::Mesh>)>,
    #[allow(clippy::type_complexity)]
    faces: Vec<(((&'static str, egui::TextureId), [u32; 11]), std::sync::Arc<egui::Mesh>)>,
}

/// Outlines kept from earlier frames (newest last), at most this many.
const OUTLINE_CACHE_ENTRIES: usize = 6;

/// One outlined part as the outline last saw it (bit-exact floats).
#[derive(PartialEq)]
struct PartSig {
    pos: [u32; 3],
    rot: [[u32; 3]; 3],
    size: [u32; 3],
    mesh: rustudio_render::render::MeshKind,
    /// The loaded mesh / skinning base (their allocation: a new download is a new one).
    asset: usize,
    skin: usize,
}

/// What can change an outline's OutlineKey without walking its parts: the
/// view (bits), the document journal (scene membership and properties),
/// the scene, the renderer's draws (items_generation) and the meshes,
/// outline triangles and skinning bases (assets::mesh_generation). Equal
/// to an entry's (with the same parts) means its OutlineKey would match.
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuickKey {
    doc: u64,
    rect: [u32; 4],
    vp: [u32; 16],
    journal: u64,
    scene: (u64, usize),
    items: u64,
    meshes: u64,
}

impl QuickKey {
    fn same_geometry(self, other: Self) -> bool {
        self.doc == other.doc && self.scene == other.scene && self.items == other.items && self.meshes == other.meshes
    }
}

impl Editor {
    fn outline_quick_key(&self, rect: Rect, vp: Mat4) -> QuickKey {
        QuickKey {
            doc: self.game.doc.id,
            rect: [rect.min.x, rect.min.y, rect.max.x, rect.max.y].map(f32::to_bits),
            vp: vp.to_cols_array().map(f32::to_bits),
            journal: self.game.doc.journal_end(),
            scene: (self.game.scene.doc_id, self.game.scene.parts.len()),
            // (no renderer: no draws to differ)
            items: self.game.renderer.as_ref().map_or(u64::MAX, |r| r.items_generation()),
            meshes: rustudio_core::assets::mesh_generation(),
        }
    }
}

/// Everything a union outline's edges depend on.
#[derive(PartialEq)]
struct OutlineKey {
    rect: [f32; 4],
    vp: [f32; 16],
    refs: Vec<Ref>,
    parts: Vec<Option<PartSig>>,
    journal: u64,
}

/// Outline edges kept between frames, and the mask's buffers (reused, so a
/// recompute neither allocates nor clears a whole view-sized buffer).
#[derive(Default)]
pub struct OutlineCache {
    #[allow(clippy::type_complexity)]
    entries: Vec<(OutlineKey, Vec<[Pos2; 2]>, Option<QuickKey>)>,
    scratch: MaskScratch,
    prepared: Option<PreparedOutline>,
    /// Model-space bounds and shared-corner form of each triangle list the outline has drawn, by
    /// (address, length). Primitives are static; a loaded mesh's Arc is
    /// held here, so its address can't be reused by another mesh.
    #[allow(clippy::type_complexity)]
    bounds: rustc_hash::FxHashMap<(usize, usize), (Option<(Vec3, Vec3)>, std::sync::Arc<IndexedTris>, Option<std::sync::Arc<Vec<[Vec3; 3]>>>)>,
    /// The other rasterizing threads' buffers (each all zeros between uses).
    extra: Vec<MaskScratch>,
}

/// One part's triangles (model space) and how it's drawn.
type OutlineJob = (std::sync::Arc<IndexedTris>, Xform, Vec3);

struct PreparedOutline {
    inputs: QuickKey,
    refs: Vec<Ref>,
    jobs: Vec<OutlineJob>,
    sorted_from: Option<[u32; 3]>,
    edges: Vec<[Pos2; 2]>,
}

fn sort_outline_jobs(eye: Vec3, jobs: &mut [OutlineJob]) {
    // Big, near parts first: coverage of the view lets later parts skip rows.
    jobs.sort_by_cached_key(|(_, xf, size)| {
        let reach = size.x * size.y + size.y * size.z + size.x * size.z;
        std::cmp::Reverse((reach / (xf.pos - eye).length_squared().max(1e-3)).to_bits())
    });
}

fn outline_thread_count(triangles: usize) -> usize {
    if cfg!(target_arch = "wasm32") || triangles < OUTLINE_PARALLEL_TRIANGLES {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, outline_threads())
    }
}

fn visible_outline_edges(
    rect: Rect, vp_rel: Mat4, eye_d: glam::DVec3, prepared: &mut PreparedOutline, main: &mut MaskScratch, extra: &mut Vec<MaskScratch>,
) -> Vec<[Pos2; 2]> {
    let scope = rustudio_core::bench::scope("ol_prepared_cull");
    let eye = eye_d.as_vec3();
    let eye_key = eye.to_array().map(f32::to_bits);
    if prepared.sorted_from != Some(eye_key) {
        sort_outline_jobs(eye, &mut prepared.jobs);
        prepared.sorted_from = Some(eye_key);
    }
    let jobs: Vec<_> = prepared.jobs.iter().filter(|(tris, xf, size)| {
        !tris.bounds.is_some_and(|(lo, hi)| part_outside_frustum(vp_rel, eye_d, *xf, *size, lo, hi))
    }).collect();
    let threads = outline_thread_count(jobs.iter().map(|j| j.0.corners.len()).sum());
    drop(scope);
    union_edges(rect, vp_rel, eye_d, &jobs, main, extra, threads)
}

/// A triangle list with its corners shared: each distinct point (by its
/// exact bits) once, and the triangles as indices into them. The outline
/// projects each point once instead of once per triangle using it, with the
/// same arithmetic, so the projected corners are bit-identical.
pub struct IndexedTris {
    points: Vec<Vec3>,
    corners: Vec<[u32; 3]>,
    /// The box around the points (None: empty or not finite).
    bounds: Option<(Vec3, Vec3)>,
}

impl IndexedTris {
    fn new(triangles: &[[Vec3; 3]]) -> Self {
        let mut index: std::collections::HashMap<[u32; 3], u32> = std::collections::HashMap::new();
        let mut points = Vec::new();
        let corners = triangles
            .iter()
            .map(|t| {
                t.map(|p| {
                    *index.entry([p.x.to_bits(), p.y.to_bits(), p.z.to_bits()]).or_insert_with(|| {
                        points.push(p);
                        points.len() as u32 - 1
                    })
                })
            })
            .collect();
        Self { bounds: triangle_bounds(triangles), points, corners }
    }

    /// Without looking for shared corners (a skinned pose, made each frame).
    fn unshared(triangles: &[[Vec3; 3]]) -> Self {
        Self {
            points: triangles.iter().flatten().copied().collect(),
            corners: (0..triangles.len() as u32).map(|i| [i * 3, i * 3 + 1, i * 3 + 2]).collect(),
            bounds: triangle_bounds(triangles),
        }
    }
}

/// The union outline of `jobs` seen through `vp` (SilhouetteMask). Big
/// outlines rasterize on `threads` threads, each into its own coverage
/// deltas, summed after: the union (coverage > 0), and so the edges and
/// their order, are the same as on one thread.
fn union_edges(rect: Rect, vp_rel: Mat4, eye_d: glam::DVec3, jobs: &[impl std::borrow::Borrow<OutlineJob> + Sync], main: &mut MaskScratch, extra: &mut Vec<MaskScratch>, threads: usize) -> Vec<[Pos2; 2]> {
    let _mask_scope = rustudio_core::bench::scope("ol_raster");
    // One job: its triangles, unless every row it could touch is covered
    // already (its triangles would each skip those rows: SilhouetteMask::triangle).
    let draw = |mask: &mut SilhouetteMask<'_>, clip: &mut Vec<glam::Vec4>, (tris, xf, size): &OutlineJob| {
        if let Some((lo, hi)) = tris.bounds {
            if mask.rows_covered(vp_rel, eye_d, *xf, *size, lo, hi) {
                return;
            }
        }
        let rel_origin = (xf.pos.as_dvec3() - eye_d).as_vec3();
        clip.clear();
        clip.extend(tris.points.iter().map(|p| vp_rel * (rel_origin + xf.rot * (*p * *size)).extend(1.0)));
        for c in &tris.corners {
            mask.triangle([clip[c[0] as usize], clip[c[1] as usize], clip[c[2] as usize]]);
        }
    };
    // Threads take the jobs (biggest first) one at a time from a shared
    // counter, so each fills its own rows early and skips more.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let raster = |mask: &mut SilhouetteMask<'_>| {
        let mut clip: Vec<glam::Vec4> = Vec::new();
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(job) = jobs.get(i) else { break };
            draw(mask, &mut clip, job.borrow());
        }
    };
    let shared: Vec<std::sync::atomic::AtomicBool> = if threads > 1 {
        (0..SilhouetteMask::rows_for(rect)).map(|_| std::sync::atomic::AtomicBool::new(false)).collect()
    } else {
        Vec::new()
    };
    let shared = &shared[..];
    let mask = if threads <= 1 {
        let mut mask = SilhouetteMask::new(rect, main);
        raster(&mut mask);
        mask
    } else {
        let others = threads - 1;
        if extra.len() < others {
            extra.resize_with(others, Default::default);
        }
        let (mut mask, boxes) = std::thread::scope(|sc| {
            let handles: Vec<_> = extra[..others]
                .iter_mut()
                .map(|scratch| {
                    let raster = &raster;
                    sc.spawn(move || {
                        let mut m = SilhouetteMask::new(rect, scratch);
                        m.shared = Some(shared);
                        raster(&mut m);
                        (m.x0, m.x1, m.y0, m.y1)
                    })
                })
                .collect();
            let mut m = SilhouetteMask::new(rect, main);
            m.shared = Some(shared);
            raster(&mut m);
            let boxes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap_or((usize::MAX, 0, usize::MAX, 0))).collect();
            (m, boxes)
        });
        let _merge = rustudio_core::bench::scope("ol_merge");
        let stride = mask.width + 1;
        for (scratch, &(x0, x1, y0, y1)) in extra.iter_mut().zip(&boxes) {
            if x0 > x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                let (a, b) = (y * stride + x0, y * stride + x1 + 1);
                let src = &mut scratch.delta[a..b];
                for (d, s) in mask.s.delta[a..b].iter_mut().zip(src.iter()) {
                    *d += *s;
                }
                src.fill(0);
            }
            mask.x0 = mask.x0.min(x0);
            mask.x1 = mask.x1.max(x1);
            mask.y0 = mask.y0.min(y0);
            mask.y1 = mask.y1.max(y1);
        }
        mask
    };
    drop(_mask_scope);
    let _edges_scope = rustudio_core::bench::scope("ol_edges");
    mask.edges()
}

/// The first and last index where two equally long rows differ (None:
/// equal), comparing eight cells at a time.
fn differing_span(a: &[bool], b: &[bool]) -> Option<(usize, usize)> {
    // SAFETY: bool is one byte (0 or 1); the rows are only read.
    let (a, b): (&[u8], &[u8]) = unsafe {
        (std::slice::from_raw_parts(a.as_ptr().cast(), a.len()), std::slice::from_raw_parts(b.as_ptr().cast(), b.len()))
    };
    let n = a.len().min(b.len());
    let word = |s: &[u8], i: usize| u64::from_ne_bytes(s[i..i + 8].try_into().unwrap_or_default());
    let mut i = 0;
    let first = loop {
        if i + 8 <= n {
            if word(a, i) != word(b, i) {
                break (i..i + 8).find(|&k| a[k] != b[k])?;
            }
            i += 8;
        } else {
            break (i..n).find(|&k| a[k] != b[k])?;
        }
    };
    let mut j = n;
    let last = loop {
        if j >= first + 8 {
            if word(a, j - 8) != word(b, j - 8) {
                break (j - 8..j).rev().find(|&k| a[k] != b[k]).unwrap_or(first);
            }
            j -= 8;
        } else {
            break (first..j).rev().find(|&k| a[k] != b[k]).unwrap_or(first);
        }
    };
    Some((first, last))
}

/// Outlines of at least this many triangles rasterize on several threads.
const OUTLINE_PARALLEL_TRIANGLES: usize = 20_000;
/// At most this many (a low-end laptop has four cores; the main thread is one).
const OUTLINE_THREADS: usize = 4;

/// OUTLINE_THREADS, or RUSTUDIO_OUTLINE_THREADS (1..=16, for measuring).
fn outline_threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RUSTUDIO_OUTLINE_THREADS").ok().and_then(|v| v.parse().ok()).map_or(OUTLINE_THREADS, |n: usize| n.clamp(1, 16))
    })
}

/// The box around a triangle list's corners (None: empty or not finite).
fn triangle_bounds(triangles: &[[Vec3; 3]]) -> Option<(Vec3, Vec3)> {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for t in triangles {
        for p in t {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
    }
    (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
}

/// Whether a part's triangles (inside lo..hi in model space) all lie
/// clearly outside one plane of the clip-space frustum. The plane distance
/// is affine in the model-space point, so all eight box corners outside a
/// plane put every point of the box outside it; the margin keeps rounding
/// in the per-triangle test from ever disagreeing.
fn part_outside_frustum(vp_rel: glam::Mat4, eye_d: glam::DVec3, xf: Xform, size: Vec3, lo: Vec3, hi: Vec3) -> bool {
    let rel_origin = (xf.pos.as_dvec3() - eye_d).as_vec3();
    let mut outside = 0b11_1111;
    for i in 0..8 {
        let c = Vec3::new(
            if i & 1 == 0 { lo.x } else { hi.x },
            if i & 2 == 0 { lo.y } else { hi.y },
            if i & 4 == 0 { lo.z } else { hi.z },
        );
        let p = vp_rel * (rel_origin + xf.rot * (c * size)).extend(1.0);
        if !p.is_finite() {
            return false;
        }
        outside &= clip_outcode(p, -1e-3 * (1.0 + p.w.abs()));
        if outside == 0 {
            return false;
        }
    }
    true
}

/// One bit per WGPU clip plane that the point is outside, using the
/// same plane-distance arithmetic as the polygon clipper.
fn clip_outcode(p: glam::Vec4, margin: f32) -> u32 {
    let sides = glam::Vec4::new(p.x + p.w, p.w - p.x, p.y + p.w, p.w - p.y);
    sides.cmplt(glam::Vec4::splat(margin)).bitmask()
        | (u32::from(p.z < margin) << 4)
        | (u32::from(p.w - p.z < margin) << 5)
}

/// SilhouetteMask's buffers. `delta` is all zeros between uses (each use
/// clears the box it wrote).
#[derive(Default)]
struct MaskScratch {
    delta: Vec<i32>,
    full_rows: Vec<bool>,
    covered_span: Vec<(usize, usize)>,
    spans: Vec<(f32, f32)>,
    prev: Vec<bool>,
    cur: Vec<bool>,
    vstart: Vec<usize>,
}

/// Rasterize the union of clipped triangles and emit coverage boundaries only.
/// The boundaries are found in the box the coverage spans touched.
struct SilhouetteMask<'a> {
    rect: Rect, width: usize, height: usize, remaining_rows: usize,
    s: &'a mut MaskScratch,
    /// Rows another rasterizing thread has found full (they are full in
    /// the union too, so this one needn't add to them). Only ever set.
    shared: Option<&'a [std::sync::atomic::AtomicBool]>,
    /// The covered box (empty: no edges; all of them off screen, or no
    /// triangles at all): columns x0..x1, rows y0..y1.
    x0: usize, x1: usize, y0: usize, y1: usize,
}
impl<'a> SilhouetteMask<'a> {
    fn new(rect: Rect, s: &'a mut MaskScratch) -> Self {
        // Fixed viewport budget; work is O(triangles * height + covered box).
        let scale = (1024.0 / rect.width().max(rect.height()).max(1.0)).min(2.0);
        let width = (rect.width() * scale).ceil().max(1.0) as usize;
        let height = (rect.height() * scale).ceil().max(1.0) as usize;
        let n = (width + 1) * height;
        if s.delta.len() < n {
            s.delta.resize(n, 0);
        }
        s.full_rows.clear();
        s.full_rows.resize(height, false);
        s.covered_span.clear();
        s.covered_span.resize(height, (0, 0));
        Self { rect, width, height, remaining_rows: height, s, shared: None, x0: usize::MAX, x1: 0, y0: usize::MAX, y1: 0 }
    }

    /// The mask's height in rows for `rect` (as `new` sizes it).
    fn rows_for(rect: Rect) -> usize {
        let scale = (1024.0 / rect.width().max(rect.height()).max(1.0)).min(2.0);
        (rect.height() * scale).ceil().max(1.0) as usize
    }

    fn row_full(&self, y: usize) -> bool {
        self.s.full_rows[y] || self.shared.is_some_and(|s| s[y].load(std::sync::atomic::Ordering::Relaxed))
    }
    /// Whether everything a part inside lo..hi (model space) could cover is
    /// covered already: on each row its projected box spans, the row is
    /// full or its covered interval holds the box's columns. Only for a
    /// part wholly in front of the camera: then its points project inside
    /// the hull of its box's projected corners, and a pixel of margin on
    /// every side keeps rounding on the safe side. Its triangles would add
    /// nothing to the union (coverage > 0) the edges come from.
    fn rows_covered(&self, vp_rel: Mat4, eye_d: glam::DVec3, xf: Xform, size: Vec3, lo: Vec3, hi: Vec3) -> bool {
        if self.remaining_rows == 0 {
            return true;
        }
        let rel_origin = (xf.pos.as_dvec3() - eye_d).as_vec3();
        let (mut min, mut max) = (glam::Vec2::splat(f32::INFINITY), glam::Vec2::splat(f32::NEG_INFINITY));
        for i in 0..8 {
            let c = Vec3::new(
                if i & 1 == 0 { lo.x } else { hi.x },
                if i & 2 == 0 { lo.y } else { hi.y },
                if i & 4 == 0 { lo.z } else { hi.z },
            );
            let p = vp_rel * (rel_origin + xf.rot * (c * size)).extend(1.0);
            if !p.is_finite() || p.w <= 1e-4 {
                return false;
            }
            let q = glam::Vec2::new((p.x / p.w + 1.0) * 0.5 * self.width as f32, (1.0 - p.y / p.w) * 0.5 * self.height as f32);
            min = min.min(q);
            max = max.max(q);
        }
        let from = (min.y.floor() - 1.0).max(0.0) as usize;
        let to = ((max.y.ceil() + 1.0).max(0.0) as usize).min(self.height);
        let x0 = (min.x.floor() - 1.0).max(0.0) as usize;
        let x1 = ((max.x.ceil() + 1.0).max(0.0) as usize).min(self.width);
        (from..to).all(|y| {
            let span = self.s.covered_span[y];
            self.row_full(y) || (span.0 != span.1 && span.0 <= x0 && span.1 >= x1)
        })
    }

    fn triangle(&mut self, tri: [glam::Vec4; 3]) {
        if self.remaining_rows == 0 || tri.iter().any(|p| !p.is_finite()) { return; }
        let distance = |plane: usize, p: glam::Vec4| match plane {
            0 => p.x+p.w, 1 => p.w-p.x, 2 => p.y+p.w,
            3 => p.w-p.y, 4 => p.z, _ => p.w-p.z,
        };
        let [a, b, c] = tri.map(|p| clip_outcode(p, 0.0));
        if a & b & c != 0 {
            return;
        }
        // WGPU homogeneous frustum, including the near plane, before divide
        // (a triangle clipped by 6 planes has at most 9 corners).
        let mut poly = [glam::Vec4::ZERO; 9];
        let mut len = 3;
        poly[..3].copy_from_slice(&tri);
        if a | b | c != 0 {
            for plane in 0..6 {
                if poly[..len].iter().all(|p| distance(plane, *p) >= 0.0) { continue; }
                let mut clipped = [glam::Vec4::ZERO; 9];
                let mut n = 0;
                for i in 0..len {
                    let a=poly[i]; let b=poly[(i+1)%len];
                    let da=distance(plane, a); let db=distance(plane, b);
                    if da >= 0.0 && n < 9 { clipped[n] = a; n += 1; }
                    if (da >= 0.0) != (db >= 0.0) && n < 9 { clipped[n] = a+(b-a)*(da/(da-db)); n += 1; }
                }
                poly=clipped; len=n;
                if len<3 { return; }
            }
        }
        let mut points = [egui::Pos2::ZERO; 9];
        for (q, p) in points.iter_mut().zip(&poly[..len]) {
            *q = egui::pos2((p.x/p.w+1.0)*0.5*self.width as f32, (1.0-p.y/p.w)*0.5*self.height as f32);
        }
        let points = &points[..len];
        let lo=points.iter().map(|p| p.y).fold(f32::INFINITY,f32::min).max(0.0) as usize;
        let hi=points.iter().map(|p| p.y).fold(0.0,f32::max).ceil().min(self.height as f32) as usize;
        if hi <= lo { return; }
        // Each convex polygon edge contributes a linear x intersection. Compute
        // slopes once, and step them rather than divide for every row.
        let shared = self.shared;
        let spans = &mut self.s.spans;
        spans.clear();
        spans.resize(hi-lo, (f32::INFINITY, f32::NEG_INFINITY));
        for i in 0..points.len() {
            let mut a=points[i]; let mut b=points[(i+1)%points.len()];
            if a.y > b.y { std::mem::swap(&mut a,&mut b); }
            if a.y == b.y { continue; }
            let start=(a.y-0.5).ceil().clamp(lo as f32,hi as f32) as usize;
            let end=(b.y-0.5).ceil().clamp(lo as f32,hi as f32) as usize;
            let slope=(b.x-a.x)/(b.y-a.y);
            for y in start..end {
                if self.s.full_rows[y] || shared.is_some_and(|s| s[y].load(std::sync::atomic::Ordering::Relaxed)) { continue; }
                let x=a.x+slope*(y as f32+0.5-a.y);
                spans[y-lo].0=spans[y-lo].0.min(x);
                spans[y-lo].1=spans[y-lo].1.max(x);
            }
        }
        for y in lo..hi {
            if self.row_full(y) { continue; }
            let (left,right)=self.s.spans[y-lo];
            if left <= right {
                let start=(left-0.5).ceil().clamp(0.0,self.width as f32) as usize;
                let end=(right-0.5).ceil().clamp(0.0,self.width as f32) as usize;
                self.s.delta[y*(self.width+1)+start]+=1;
                self.s.delta[y*(self.width+1)+end]-=1;
                // (the box holds every delta written, so edges() can clear it)
                self.x0=self.x0.min(start); self.x1=self.x1.max(end);
                self.y0=self.y0.min(y); self.y1=self.y1.max(y+1);
                // A conservative connected covered interval permits saturation
                // across adjacent triangles. Disconnected spans never bridge gaps.
                let span=&mut self.s.covered_span[y];
                if span.0 == span.1 { *span=(start,end); }
                else if start <= span.1 && end >= span.0 {
                    span.0=span.0.min(start); span.1=span.1.max(end);
                }
                if span.0 == 0 && span.1 == self.width {
                    self.s.full_rows[y]=true;
                    self.remaining_rows-=1;
                    if let Some(s) = self.shared {
                        s[y].store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// The coverage boundaries as line segments: horizontal ones row by row,
    /// then vertical ones column by column (one pass over the covered box).
    fn edges(self) -> Vec<[Pos2;2]> {
        let (x0, x1, y0, y1) = (self.x0, self.x1, self.y0, self.y1);
        if x0 > x1 || y0 >= y1 {
            return Vec::new();
        }
        let (w, h, rect) = (self.width, self.height, self.rect);
        let s = self.s;
        let stride = w + 1;
        let point=|x: usize,y: usize| rect.min+egui::vec2(x as f32/w as f32*rect.width(),y as f32/h as f32*rect.height());
        let bw = x1 - x0;
        s.prev.clear(); s.prev.resize(bw, false);
        s.cur.clear(); s.cur.resize(bw, false);
        s.vstart.clear(); s.vstart.resize(bw + 1, usize::MAX);
        let mut horizontal = Vec::new();
        let mut vertical: Vec<(usize, usize, [Pos2; 2])> = Vec::new();
        for y in y0..=y1 {
            // Row y's coverage (none past the box), clearing its deltas.
            if y < y1 {
                let row = &mut s.delta[y*stride + x0..=y*stride + x1];
                let mut coverage = 0;
                for (c, d) in s.cur.iter_mut().zip(row.iter()) { coverage += *d; *c = coverage > 0; }
                row.fill(0);
            } else {
                s.cur.fill(false);
            }
            // Only columns where row y differs from row y-1 can start or end
            // a boundary: elsewhere both rows, and so the horizontal (none)
            // and vertical boundaries (as last row), are the same.
            let Some((first, last)) = differing_span(&s.prev, &s.cur) else {
                std::mem::swap(&mut s.prev, &mut s.cur);
                continue;
            };
            // Horizontal boundaries on line y: row y-1 against row y.
            let mut start = None;
            for x in first..=last + 1 {
                let boundary = x < bw && s.prev[x] != s.cur[x];
                if boundary { start.get_or_insert(x); }
                else if let Some(a) = start.take() { horizontal.push([point(x0 + a, y), point(x0 + x, y)]); }
            }
            // Vertical boundaries on column x within row y: x-1 against x.
            for x in first..=last + 1 {
                let boundary = y < y1 && (x > 0 && s.cur[x-1]) != (x < bw && s.cur[x]);
                if boundary {
                    if s.vstart[x] == usize::MAX { s.vstart[x] = y; }
                } else if s.vstart[x] != usize::MAX {
                    let a = std::mem::replace(&mut s.vstart[x], usize::MAX);
                    vertical.push((x, a, [point(x0 + x, a), point(x0 + x, y)]));
                }
            }
            std::mem::swap(&mut s.prev, &mut s.cur);
        }
        vertical.sort_unstable_by_key(|v| (v.0, v.1));
        horizontal.extend(vertical.into_iter().map(|v| v.2));
        horizontal
    }
}

#[cfg(test)]
mod outline_tests {
    use super::*;

    // The silhouette mask before it reused its buffers and scanned only the
    // covered box: the new one must give the same edges in the same order.
    /// Rasterize the union of clipped triangles and emit coverage boundaries only.
    struct RefMask {
        rect: Rect, width: usize, height: usize, delta: Vec<i64>, full_rows: Vec<bool>, covered_span: Vec<(usize,usize)>, remaining_rows: usize,
        /// Whether any triangle covered a pixel: without one the mask is empty
        /// and has no edges (all of them off screen, or no triangles at all).
        covered: bool,
    }
    impl RefMask {
        fn new(rect: Rect) -> Self {
            // Fixed viewport budget; work is O(triangles * height + width * height).
            let scale = (1024.0 / rect.width().max(rect.height()).max(1.0)).min(2.0);
            let width = (rect.width() * scale).ceil().max(1.0) as usize;
            let height = (rect.height() * scale).ceil().max(1.0) as usize;
            Self { rect, width, height, delta: vec![0; (width + 1) * height], full_rows: vec![false; height], covered_span: vec![(0,0); height], remaining_rows: height, covered: false }
        }
        fn triangle(&mut self, tri: [glam::Vec4; 3]) {
            if self.remaining_rows == 0 || tri.iter().any(|p| !p.is_finite()) { return; }
            let mut poly = tri.to_vec();
            // WGPU homogeneous frustum, including the near plane, before divide.
            for plane in 0..6 {
                let distance = |p: glam::Vec4| match plane {
                    0 => p.x+p.w, 1 => p.w-p.x, 2 => p.y+p.w,
                    3 => p.w-p.y, 4 => p.z, _ => p.w-p.z,
                };
                if poly.iter().all(|p| distance(*p) >= 0.0) { continue; }
                let mut clipped = Vec::with_capacity(9);
                for i in 0..poly.len() {
                    let a=poly[i]; let b=poly[(i+1)%poly.len()];
                    let da=distance(a); let db=distance(b);
                    if da >= 0.0 { clipped.push(a); }
                    if (da >= 0.0) != (db >= 0.0) { clipped.push(a+(b-a)*(da/(da-db))); }
                }
                poly=clipped;
                if poly.len()<3 { return; }
            }
            let points: Vec<_> = poly.iter().map(|p| egui::pos2(
                (p.x/p.w+1.0)*0.5*self.width as f32,
                (1.0-p.y/p.w)*0.5*self.height as f32)).collect();
            let lo=points.iter().map(|p| p.y).fold(f32::INFINITY,f32::min).max(0.0) as usize;
            let hi=points.iter().map(|p| p.y).fold(0.0,f32::max).ceil().min(self.height as f32) as usize;
            // Each convex polygon edge contributes a linear x intersection. Compute
            // slopes once, and step them rather than divide for every row.
            let mut spans = vec![(f32::INFINITY, f32::NEG_INFINITY); hi-lo];
            for i in 0..points.len() {
                let mut a=points[i]; let mut b=points[(i+1)%points.len()];
                if a.y > b.y { std::mem::swap(&mut a,&mut b); }
                if a.y == b.y { continue; }
                let start=(a.y-0.5).ceil().clamp(lo as f32,hi as f32) as usize;
                let end=(b.y-0.5).ceil().clamp(lo as f32,hi as f32) as usize;
                let slope=(b.x-a.x)/(b.y-a.y);
                for y in start..end {
                    if self.full_rows[y] { continue; }
                    let x=a.x+slope*(y as f32+0.5-a.y);
                    spans[y-lo].0=spans[y-lo].0.min(x);
                    spans[y-lo].1=spans[y-lo].1.max(x);
                }
            }
            for y in lo..hi {
                if self.full_rows[y] { continue; }
                let (left,right)=spans[y-lo];
                if left <= right {
                    let start=(left-0.5).ceil().clamp(0.0,self.width as f32) as usize;
                    let end=(right-0.5).ceil().clamp(0.0,self.width as f32) as usize;
                    self.delta[y*(self.width+1)+start]+=1;
                    self.delta[y*(self.width+1)+end]-=1;
                    self.covered |= start < end;
                    // A conservative connected covered interval permits saturation
                    // across adjacent triangles. Disconnected spans never bridge gaps.
                    let span=&mut self.covered_span[y];
                    if span.0 == span.1 { *span=(start,end); }
                    else if start <= span.1 && end >= span.0 {
                        span.0=span.0.min(start); span.1=span.1.max(end);
                    }
                    if span.0 == 0 && span.1 == self.width {
                        self.full_rows[y]=true;
                        self.remaining_rows-=1;
                    }
                }
            }
        }

        fn edges(mut self) -> Vec<[Pos2;2]> {
            if !self.covered {
                return Vec::new();
            }
            for y in 0..self.height {
                let mut coverage=0;
                for x in 0..self.width { let i=y*(self.width+1)+x; coverage+=self.delta[i]; self.delta[i]=i64::from(coverage>0); }
            }
            let filled=|x: usize,y: usize| self.delta[y*(self.width+1)+x]>0;
            let point=|x: usize,y: usize| self.rect.min+egui::vec2(x as f32/self.width as f32*self.rect.width(),y as f32/self.height as f32*self.rect.height());
            let mut edges=Vec::new();
            // Join collinear boundary pixels so antialiased line caps do not
            // produce a dotted outline on straight edges.
            for y in 0..=self.height {
                let mut start=None;
                for x in 0..=self.width {
                    let boundary=x<self.width && ((y>0 && filled(x,y-1)) != (y<self.height && filled(x,y)));
                    if boundary { start.get_or_insert(x); }
                    else if let Some(a)=start.take() { edges.push([point(a,y),point(x,y)]); }
                }
            }
            for x in 0..=self.width {
                let mut start=None;
                for y in 0..=self.height {
                    let boundary=y<self.height && ((x>0 && filled(x-1,y)) != (x<self.width && filled(x,y)));
                    if boundary { start.get_or_insert(y); }
                    else if let Some(a)=start.take() { edges.push([point(x,a),point(x,y)]); }
                }
            }
            edges
        }
    }

    fn rng(seed: &mut u64) -> f32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 33) as f32) / (1u64 << 31) as f32
    }

    #[test]
    fn bounded_mask_matches_full_scan() {
        let mut seed = 7u64;
        let mut scratch = MaskScratch::default();
        let mut with_edges = 0;
        for case in 0..300 {
            let rect = match case % 4 {
                0 => Rect::from_min_size(egui::pos2(10.0, 50.0), egui::vec2(952.0, 569.0)),
                1 => Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1930.0, 1010.0)),
                2 => Rect::from_min_size(egui::pos2(3.0, 7.0), egui::vec2(300.0, 700.0)),
                _ => Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(64.0, 40.0)),
            };
            let mut old = RefMask::new(rect);
            let mut new = SilhouetteMask::new(rect, &mut scratch);
            // A cluster of triangles somewhere (often partly off screen, some behind the camera).
            let n = 1 + (rng(&mut seed) * 60.0) as usize;
            let (cx, cy, r) = (rng(&mut seed) * 3.0 - 1.5, rng(&mut seed) * 3.0 - 1.5, rng(&mut seed) * 1.2 + 0.01);
            for _ in 0..n {
                let tri = [0, 1, 2].map(|_| {
                    let w = rng(&mut seed) * 2.0 + 0.2;
                    let z = rng(&mut seed) * 1.4 - 0.2;
                    glam::Vec4::new((cx + (rng(&mut seed) - 0.5) * r) * w, (cy + (rng(&mut seed) - 0.5) * r) * w, z * w, w)
                });
                old.triangle(tri);
                new.triangle(tri);
            }
            let (a, b) = (old.edges(), new.edges());
            with_edges += usize::from(!a.is_empty());
            assert_eq!(a, b, "case {case}");
        }
        assert!(with_edges > 150, "most cases draw an outline ({with_edges})");
        assert!(scratch.delta.iter().all(|d| *d == 0), "the scratch buffer is left clear");
    }

    // A part the frustum test skips draws nothing on its own: skipping it
    // can't change an outline.
    #[test]
    fn skipped_parts_draw_nothing() {
        let mut seed = 5u64;
        let (mut scratch, mut extra) = (MaskScratch::default(), Vec::new());
        let cube = rustudio_render::render::outline_triangles(rustudio_render::render::MeshKind::Block);
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(952.0, 569.0));
        let (mut skipped, mut drawn) = (0, 0);
        for _ in 0..4000 {
            let eye = Vec3::new(rng(&mut seed) * 40.0 - 20.0, rng(&mut seed) * 20.0, 30.0);
            let view = Mat4::look_at_rh(eye, Vec3::new(rng(&mut seed) * 20.0 - 10.0, 0.0, 0.0), Vec3::Y);
            let vp = Mat4::perspective_rh(1.2, rect.width() / rect.height(), 0.1, 300.0) * view;
            let pos = Vec3::new(rng(&mut seed) * 400.0 - 200.0, rng(&mut seed) * 100.0 - 50.0, rng(&mut seed) * 400.0 - 200.0);
            let rot = Mat3::from_euler(glam::EulerRot::YXZ, rng(&mut seed) * 6.0, rng(&mut seed) * 6.0, rng(&mut seed) * 6.0);
            let size = Vec3::new(rng(&mut seed) * 30.0 + 0.1, rng(&mut seed) * 30.0 + 0.1, rng(&mut seed) * 30.0 + 0.1);
            let xf = Xform { pos, rot };
            let (lo, hi) = triangle_bounds(cube).unwrap();
            let edges = union_edges(rect, vp, glam::DVec3::ZERO, &[(std::sync::Arc::new(IndexedTris::new(cube)), xf, size)], &mut scratch, &mut extra, 1);
            if part_outside_frustum(vp, glam::DVec3::ZERO, xf, size, lo, hi) {
                skipped += 1;
                assert!(edges.is_empty(), "a skipped part drew {} edges", edges.len());
            } else {
                drawn += usize::from(!edges.is_empty());
            }
        }
        assert!(skipped > 500 && drawn > 200, "both kinds happen ({skipped} skipped, {drawn} drawn)");
    }

    #[test]
    fn differing_span_matches_a_plain_scan() {
        let mut seed = 9u64;
        for n in [0usize, 1, 7, 8, 9, 15, 16, 17, 63, 64, 65, 300] {
            for _ in 0..200 {
                let a: Vec<bool> = (0..n).map(|_| rng(&mut seed) < 0.5).collect();
                let mut b = a.clone();
                let flips = (rng(&mut seed) * 4.0) as usize;
                for _ in 0..flips {
                    if n > 0 {
                        let k = ((rng(&mut seed) * n as f32) as usize).min(n - 1);
                        b[k] = !b[k];
                    }
                }
                let first = a.iter().zip(&b).position(|(x, y)| x != y);
                let want = first.map(|f| (f, n - 1 - a.iter().zip(&b).rev().position(|(x, y)| x != y).unwrap()));
                assert_eq!(differing_span(&a, &b), want, "n {n}");
            }
        }
    }

    // Behind a covering ground and wall, a small part's rows are all full
    // (and it is skipped), while one reaching into the sky's rows is not.
    #[test]
    fn covered_rows_skip_parts() {
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(952.0, 569.0));
        let vp = Mat4::perspective_rh(1.2, rect.width() / rect.height(), 0.1, 1000.0)
            * Mat4::look_at_rh(Vec3::new(0.0, 5.0, 60.0), Vec3::new(0.0, -10.0, 0.0), Vec3::Y);
        let cube = rustudio_render::render::outline_triangles(rustudio_render::render::MeshKind::Block);
        let ground = IndexedTris::new(cube);
        let mut scratch = MaskScratch::default();
        let mut mask = SilhouetteMask::new(rect, &mut scratch);
        for t in &ground.corners {
            let xf = Xform { pos: Vec3::new(0.0, -12.0, 0.0), rot: Mat3::IDENTITY };
            mask.triangle(t.map(|i| vp * (xf.pos + xf.rot * (ground.points[i as usize] * Vec3::new(4000.0, 1.0, 4000.0))).extend(1.0)));
        }
        let (lo, hi) = ground.bounds.unwrap();
        let near_ground = Xform { pos: Vec3::new(3.0, -10.0, 20.0), rot: Mat3::IDENTITY };
        assert!(mask.rows_covered(vp, glam::DVec3::ZERO, near_ground, Vec3::ONE, lo, hi), "a small part low in the view");
        let tower = Xform { pos: Vec3::new(3.0, 40.0, 0.0), rot: Mat3::IDENTITY };
        assert!(!mask.rows_covered(vp, glam::DVec3::ZERO, tower, Vec3::new(1.0, 100.0, 1.0), lo, hi), "a tower into the sky");
        let behind = Xform { pos: Vec3::new(0.0, 5.0, 80.0), rot: Mat3::IDENTITY };
        assert!(!mask.rows_covered(vp, glam::DVec3::ZERO, behind, Vec3::splat(4.0), lo, hi), "a part behind the camera is never judged");
        let _ = mask.edges();
    }

    // Rasterizing a big outline on several threads gives the same edges, in
    // the same order, as one thread, and leaves every buffer clear.
    #[test]
    fn threaded_union_matches_one_thread() {
        let mut seed = 11u64;
        let (mut one, mut one_extra) = (MaskScratch::default(), Vec::new());
        let (mut many, mut many_extra) = (MaskScratch::default(), Vec::new());
        let cube = rustudio_render::render::outline_triangles(rustudio_render::render::MeshKind::Block);
        let mut with_edges = 0;
        for case in 0..40 {
            let rect = match case % 3 {
                0 => Rect::from_min_size(egui::pos2(10.0, 50.0), egui::vec2(952.0, 569.0)),
                1 => Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1930.0, 1010.0)),
                _ => Rect::from_min_size(egui::pos2(3.0, 7.0), egui::vec2(300.0, 700.0)),
            };
            let eye = Vec3::new(rng(&mut seed) * 40.0 - 20.0, rng(&mut seed) * 20.0, 60.0);
            let view = Mat4::look_at_rh(eye, Vec3::ZERO, Vec3::Y);
            let proj = Mat4::perspective_rh(1.2, rect.width() / rect.height(), 0.1, 1000.0);
            let vp = proj * view;
            let n = 1 + (rng(&mut seed) * 400.0) as usize;
            let mut jobs: Vec<OutlineJob> = (0..n)
                .map(|i| {
                    let pos = Vec3::new(rng(&mut seed) * 120.0 - 60.0, rng(&mut seed) * 30.0 - 10.0, rng(&mut seed) * 120.0 - 80.0);
                    let rot = Mat3::from_euler(glam::EulerRot::YXZ, rng(&mut seed) * 6.0, rng(&mut seed) * 6.0, rng(&mut seed) * 6.0);
                    let size = Vec3::new(rng(&mut seed) * 8.0 + 0.2, rng(&mut seed) * 8.0 + 0.2, rng(&mut seed) * 8.0 + 0.2);
                    // Some free triangles too (open shapes, overlapping).
                    let tris: Vec<[Vec3; 3]> = if i % 5 == 0 {
                        (0..8).map(|_| [0, 1, 2].map(|_| Vec3::new(rng(&mut seed) - 0.5, rng(&mut seed) - 0.5, rng(&mut seed) - 0.5))).collect()
                    } else {
                        cube.to_vec()
                    };
                    let tris = if i % 2 == 0 { IndexedTris::new(&tris) } else { IndexedTris::unshared(&tris) };
                    (std::sync::Arc::new(tris), Xform { pos, rot }, size)
                })
                .collect();
            // Often a big ground and wall first, so whole rows fill up and
            // later parts are skipped (rows_covered).
            if case % 2 == 0 {
                for (pos, size) in [(Vec3::new(0.0, -12.0, 0.0), Vec3::new(4000.0, 1.0, 4000.0)), (Vec3::new(0.0, 0.0, -150.0), Vec3::new(4000.0, 300.0, 1.0))] {
                    jobs.insert(0, (std::sync::Arc::new(IndexedTris::new(cube)), Xform { pos, rot: Mat3::IDENTITY }, size));
                }
            }
            let a = union_edges(rect, vp, glam::DVec3::ZERO, &jobs, &mut one, &mut one_extra, 1);
            // The way it was drawn before: each triangle's corners projected on their own.
            let mut plain = SilhouetteMask::new(rect, &mut many);
            for (tris, xf, size) in &jobs {
                for c in &tris.corners {
                    let t = c.map(|i| tris.points[i as usize]);
                    plain.triangle(t.map(|p| vp * (xf.pos + xf.rot * (p * *size)).extend(1.0)));
                }
            }
            assert_eq!(a, plain.edges(), "case {case}: shared corners");
            for threads in [2, 3, 4] {
                let b = union_edges(rect, vp, glam::DVec3::ZERO, &jobs, &mut many, &mut many_extra, threads);
                assert_eq!(a, b, "case {case}, {threads} threads");
            }
            with_edges += usize::from(!a.is_empty());
        }
        assert!(with_edges > 30, "most cases draw an outline ({with_edges})");
        for s in std::iter::once(&many).chain(&many_extra).chain(std::iter::once(&one)) {
            assert!(s.delta.iter().all(|d| *d == 0), "buffers are left clear");
        }
    }
}

/// Returns `(minor_deg, major_deg)` radial tick spacing for the Rotate gizmo
/// given a snap increment in degrees, capping visual density at <= 72 ticks.
fn rotate_tick_step(inc_deg: f32) -> Option<(f32, f32)> {
    if !inc_deg.is_finite() || inc_deg <= 0.0 || inc_deg >= 360.0 {
        return None;
    }
    let minor = if 360.0 / inc_deg <= 72.5 {
        inc_deg
    } else {
        let mult = [2.0f32, 5.0, 10.0, 15.0, 30.0, 45.0, 90.0]
            .into_iter()
            .find(|&m| 360.0 / (inc_deg * m) <= 72.5)
            .unwrap_or_else(|| (360.0 / (72.0 * inc_deg)).ceil());
        inc_deg * mult
    };
    let major = if minor < 90.0 && ((90.0 / minor) - (90.0 / minor).round()).abs() < 1e-3 {
        90.0
    } else {
        minor
    };
    Some((minor, major))
}

#[cfg(test)]
pub(crate) mod gizmo_tests {
    use super::*;

    fn drag(handle: Handle, origin: Vec3, axes: Mat3, attachments: Vec<(Ref, Xform, Xform)>) -> GizmoDrag {
        GizmoDrag {
            undo_parts: None,
            undo_attachments: None,
            undo_pivots: None,
            pivots: Vec::new(),
            handle,
            origin,
            axes,
            start_param: 0.0,
            last_angle: 0.0,
            turned: 0.0,
            start_ring_angle: 0.0,
            center_px: Pos2::ZERO,
            parts: Vec::new(),
            attachments,
            amount: 0.0,
            amount_base: 0.0,
            scale_mods: None,
            last_good: 0.0,
            had_scale: handle.tool == Tool::Scale,
            primary_touch: None,
            primary_last_pos: Pos2::ZERO,
            extra: None,
            ik: None,
            ik_originals: std::collections::HashMap::new(),
            prepared_joints: crate::part_drag::PreparedDragJoints::default(),
            joint_highlights: Vec::new(),
            soft_snapper: crate::part_drag::SoftSnapper::default(),
            snap_origin: 0.0,
            moved: false,
        }
    }

    /// Move slides an Attachment's world frame along the arrow; Rotate turns
    /// it about the gizmo's origin and axis; Scale leaves it alone.
    #[test]
    fn attachment_drag_moves_and_turns_world_frames() {
        let r = Ref::none();
        let parent = Xform { pos: Vec3::new(10.0, 0.0, 0.0), rot: Mat3::from_rotation_z(0.5) };
        let start = Xform { pos: Vec3::new(1.0, 2.0, 3.0), rot: Mat3::from_rotation_x(0.25) };
        let axes = Mat3::IDENTITY;

        let move_drag = drag(
            Handle { tool: Tool::Move, axis: 1, sign: 1.0 },
            Vec3::ZERO,
            axes,
            vec![(r, start, parent)],
        );
        let moved = gizmo_attachment_updates(&move_drag, axes.col(1), 2.0);
        assert_eq!(moved.len(), 1);
        assert!((moved[0].1.pos - (start.pos + Vec3::Y * 2.0)).length() < 1e-5);
        for (a, b) in [(moved[0].1.rot.x_axis, start.rot.x_axis), (moved[0].1.rot.y_axis, start.rot.y_axis)] {
            assert!((a - b).length() < 1e-5);
        }

        let rotate_drag = drag(
            Handle { tool: Tool::Rotate, axis: 2, sign: 1.0 },
            Vec3::ZERO,
            axes,
            vec![(r, start, parent)],
        );
        let turned = gizmo_attachment_updates(&rotate_drag, Vec3::Z, 90.0);
        assert_eq!(turned.len(), 1);
        let want_pos = Vec3::new(-start.pos.y, start.pos.x, start.pos.z);
        assert!((turned[0].1.pos - want_pos).length() < 1e-4);
        let want = Mat3::from_axis_angle(Vec3::Z, std::f32::consts::FRAC_PI_2) * start.rot;
        assert!((turned[0].1.rot.x_axis - want.x_axis).length() < 1e-4);
        assert!((turned[0].1.rot.y_axis - want.y_axis).length() < 1e-4);

        let scale_drag = drag(
            Handle { tool: Tool::Scale, axis: 0, sign: 1.0 },
            Vec3::ZERO,
            axes,
            vec![(r, start, parent)],
        );
        assert!(gizmo_attachment_updates(&scale_drag, Vec3::X, 1.0).is_empty());
    }

    #[test]
    fn scale_gizmo_snaps_default_part_height_to_quarter_stud_grid() {
        let r = Ref::none();
        let mut scale_drag = drag(
            Handle { tool: Tool::Scale, axis: 1, sign: 1.0 },
            Vec3::new(0.0, 0.6, 0.0),
            Mat3::IDENTITY,
            Vec::new(),
        );
        scale_drag.parts = vec![(
            r,
            Xform { pos: Vec3::new(0.0, 0.6, 0.0), rot: Mat3::IDENTITY },
            Vec3::new(4.0, 1.2, 2.0),
        )];
        let dir = Vec3::Y;
        let extent = drag_scale_extent(&scale_drag, dir, false).unwrap();
        assert_eq!(extent, 1.2);
        // Studio ExtrudeHandles snaps the delta in 0.25 steps: 1.2 - 0.75 = 0.45.
        let d_down = crate::part_drag::snap_scale_delta(extent, -0.75, 0.25, false);
        let u_down = gizmo_updates(&scale_drag, dir, d_down, false, false);
        assert!((u_down[0].2.y - 0.45).abs() < 1e-5, "got {:?}", u_down[0].2);
        assert!((u_down[0].1.pos.y - 0.225).abs() < 1e-5);

        // Dragging up by +4.25 steps by +4.25 -> 5.45.
        let d_up = crate::part_drag::snap_scale_delta(extent, 4.25, 0.25, false);
        let u_up = gizmo_updates(&scale_drag, dir, d_up, false, false);
        assert!((u_up[0].2.y - 5.45).abs() < 1e-5, "got {:?}", u_up[0].2);
        assert!((u_up[0].1.pos.y - 2.725).abs() < 1e-5);

        // Multi-part scale extent along Y steps by exact delta +1.50 -> 2.70.
        let mut multi_drag = scale_drag.clone();
        multi_drag.parts.push((
            r,
            Xform { pos: Vec3::new(5.0, 0.6, 0.0), rot: Mat3::IDENTITY },
            Vec3::new(2.0, 1.2, 2.0),
        ));
        let m_ext = drag_scale_extent(&multi_drag, dir, false).unwrap();
        assert!((m_ext - 1.2).abs() < 1e-5);
        let d_multi = crate::part_drag::snap_scale_delta(m_ext, 1.50, 0.25, false);
        let u_multi = gizmo_updates(&multi_drag, dir, d_multi, false, false);
        assert!((u_multi[0].2.y - 2.70).abs() < 1e-4, "got {:?}", u_multi[0].2);
    }

    fn scale_test_editor(size: Vec3, pos: Vec3) -> (crate::app::RustudioApp, Ref, Rect) {
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = rustudio_core::doc::Document::new_place();
        ed.game.scene = rustudio_render::scene::Scene::default();
        ed.game.cam = rustudio_render::camera::Camera::default();
        ed.game.cam.pos = Vec3::new(0.0, 4.0, 20.0);
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = 0.0;
        ed.game.snap_move = true;
        ed.game.move_inc = 0.25;
        ed.collisions = false;
        ed.tool = Tool::Scale;
        let ws = ed.game.doc.workspace().unwrap();
        let r = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("ScalePart", 1, pos, size, [160, 160, 160]),
        );
        ed.select(vec![r]);
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.doc.clear_history();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 700.0));
        (app, r, rect)
    }

    fn part_size_pos(ed: &Editor, r: Ref) -> (Vec3, Vec3) {
        let inst = ed.game.doc.dom.get_by_ref(r).unwrap();
        let Variant::Vector3(s) = inst.properties.get(&ustr("Size")).unwrap() else {
            panic!("missing Size");
        };
        let Variant::CFrame(cf) = inst.properties.get(&ustr("CFrame")).unwrap() else {
            panic!("missing CFrame");
        };
        (rustudio_core::math::v3(*s), Xform::from_cframe(cf).pos)
    }

    #[test]
    fn releasing_alt_during_scale_preserves_uniform_scale_and_single_undo() {
        let orig_size = Vec3::new(4.0, 2.0, 2.0);
        let orig_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(orig_size, orig_pos);
        let ed = &mut app.ed;

        let p0 = ed.game.cam.project(rect, orig_pos + Vec3::X * 2.0).unwrap();
        let p1 = ed.game.cam.project(rect, orig_pos + Vec3::X * 4.0).unwrap();
        let p2 = ed.game.cam.project(rect, orig_pos + Vec3::X * 5.0).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Scale, axis: 0, sign: 1.0 }, p0);
        // Scale uniformly with Alt held (+2 along +X => 4->6, 2->3, 2->3).
        ed.update_drag_with_modifiers(rect, p1, false, true, false);
        let (s_alt, pos_alt) = part_size_pos(ed, r);
        assert!((s_alt - Vec3::new(6.0, 3.0, 3.0)).length() < 1e-3, "got {s_alt:?}");

        // Release Alt while mouse stays at p1: must NOT reset Y/Z back to 2.0!
        ed.update_drag_with_modifiers(rect, p1, false, false, false);
        let (s_rel, pos_rel) = part_size_pos(ed, r);
        assert!((s_rel - s_alt).length() < 1e-4, "releasing Alt reset size: {s_rel:?} vs {s_alt:?}");
        assert!((pos_rel - pos_alt).length() < 1e-4, "releasing Alt jumped pos: {pos_rel:?} vs {pos_alt:?}");

        // Continuing to drag +1 along +X without Alt scales ONLY X (6->7) while Y/Z remain 3.
        ed.update_drag_with_modifiers(rect, p2, false, false, false);
        let (s_cont, _) = part_size_pos(ed, r);
        assert!((s_cont - Vec3::new(7.0, 3.0, 3.0)).length() < 1e-3, "got {s_cont:?}");

        // Finishing the drag records ONE undo step back to the original pre-drag state.
        ed.finish_drag();
        assert!(ed.game.doc.undo().is_some());
        let (s_undo, pos_undo) = part_size_pos(ed, r);
        assert!((s_undo - orig_size).length() < 1e-4, "undo size mismatch: {s_undo:?}");
        assert!((pos_undo - orig_pos).length() < 1e-4, "undo pos mismatch: {pos_undo:?}");
    }

    #[test]
    fn releasing_ctrl_or_pressing_alt_mid_scale_does_not_jump() {
        let orig_size = Vec3::new(4.0, 2.0, 2.0);
        let orig_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(orig_size, orig_pos);
        let ed = &mut app.ed;

        let p0 = ed.game.cam.project(rect, orig_pos + Vec3::X * 2.0).unwrap();
        let p1 = ed.game.cam.project(rect, orig_pos + Vec3::X * 3.0).unwrap();
        let p2 = ed.game.cam.project(rect, orig_pos + Vec3::X * 4.0).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Scale, axis: 0, sign: 1.0 }, p0);
        // Symmetric scale with Ctrl (+1 on handle => +2 total, stays centered at x=0).
        ed.update_drag_with_modifiers(rect, p1, true, false, false);
        let (s_ctrl, pos_ctrl) = part_size_pos(ed, r);
        assert!((s_ctrl - Vec3::new(6.0, 2.0, 2.0)).length() < 1e-3, "got {s_ctrl:?}");
        assert!((pos_ctrl - orig_pos).length() < 1e-3, "got {pos_ctrl:?}");

        // Release Ctrl at p1: must keep 6x2x2 centered at x=0 (no halving or center jump).
        ed.update_drag_with_modifiers(rect, p1, false, false, false);
        let (s_after, pos_after) = part_size_pos(ed, r);
        assert!((s_after - s_ctrl).length() < 1e-4, "releasing Ctrl jumped size: {s_after:?}");
        assert!((pos_after - pos_ctrl).length() < 1e-4, "releasing Ctrl jumped pos: {pos_after:?}");

        // Press Alt at p1: must NOT instantaneously expand Y/Z before mouse moves.
        ed.update_drag_with_modifiers(rect, p1, false, true, false);
        let (s_press_alt, _) = part_size_pos(ed, r);
        assert!((s_press_alt - s_ctrl).length() < 1e-4, "pressing Alt jumped size: {s_press_alt:?}");

        // Dragging further to p2 (+1 along +X) with Alt scales uniformly from 6x2x2 (factor 7/6).
        ed.update_drag_with_modifiers(rect, p2, false, true, false);
        let (s_u, _) = part_size_pos(ed, r);
        let expected = Vec3::new(7.0, 2.0 * (7.0 / 6.0), 2.0 * (7.0 / 6.0));
        assert!((s_u - expected).length() < 1e-3, "got {s_u:?}, expected {expected:?}");
    }

    #[test]
    fn releasing_alt_during_colliding_scale_keeps_clamped_size() {
        let orig_size = Vec3::new(4.0, 2.0, 2.0);
        let orig_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(orig_size, orig_pos);
        let ed = &mut app.ed;
        // Place a blocker wall with left face at x = 4.0 (2 studs past orig +X face at x = 2.0).
        let ws = ed.game.doc.workspace().unwrap();
        ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Wall", 1, Vec3::new(5.0, 4.0, 0.0), Vec3::new(2.0, 10.0, 10.0), [120, 120, 120]),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.collisions = true;

        let p0 = ed.game.cam.project(rect, orig_pos + Vec3::X * 2.0).unwrap();
        let p_far = ed.game.cam.project(rect, orig_pos + Vec3::X * 8.0).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Scale, axis: 0, sign: 1.0 }, p0);
        // Drag past wall with Alt held: stops right at the wall (+2 studs => 6x3x3).
        ed.update_drag_with_modifiers(rect, p_far, false, true, false);
        let (s_clamped, _) = part_size_pos(ed, r);
        assert!((s_clamped.x - 6.0).abs() < 0.05 && (s_clamped.y - 3.0).abs() < 0.05, "got {s_clamped:?}");

        // Release Alt while pointer is still past wall: must keep clamped size, not snap back to 0!
        ed.update_drag_with_modifiers(rect, p_far, false, false, false);
        let (s_rel, _) = part_size_pos(ed, r);
        assert!((s_rel - s_clamped).length() < 1e-3, "releasing Alt with collisions reset size: {s_rel:?} vs {s_clamped:?}");
    }

    #[test]
    fn move_gizmo_yields_center_clicks_to_free_drag_and_keeps_arrows_grabbable() {
        let (mut app, _r, rect) = scale_test_editor(Vec3::new(4.0, 1.2, 2.0), Vec3::new(0.0, 0.6, 0.0));
        let ed = &mut app.ed;
        // 3/4 view matching the reported angle where blue/green shafts foreshorten near center.
        ed.game.cam.pos = Vec3::new(5.0, 6.5, 8.0);
        ed.game.cam.yaw = -0.55;
        ed.game.cam.pitch = -0.58;
        ed.tool = Tool::Move;
        let handles = ed.handles(rect);
        let center = ed.game.cam.project(rect, Vec3::new(0.0, 0.6, 0.0)).unwrap();

        // Clicking dead-center on the pivot dot or anywhere inside the middle of the part
        // must NOT steal the click with a Move gizmo handle.
        assert!(ed.handle_at(rect, &handles, center).is_none(), "center click hit a handle");
        for offset in [
            egui::vec2(10.0, 0.0),
            egui::vec2(-10.0, 0.0),
            egui::vec2(0.0, 12.0),
            egui::vec2(0.0, -12.0),
            egui::vec2(12.0, -12.0),
            egui::vec2(-12.0, 12.0),
        ] {
            assert!(
                ed.handle_at(rect, &handles, center + offset).is_none(),
                "near-center click at {offset:?} hit a handle"
            );
        }

        // Clicking directly on an arrow shaft or arrowhead still grabs that handle cleanly.
        let (x_handle, x_pts) = handles
            .iter()
            .find(|(h, _)| h.tool == Tool::Move && h.axis == 0 && h.sign > 0.0)
            .unwrap();
        let mid_shaft = x_pts[0] + (x_pts[1] - x_pts[0]) * 0.5;
        let head_tip = x_pts[1] + (x_pts[1] - x_pts[0]).normalized() * 14.0;
        assert_eq!(ed.handle_at(rect, &handles, mid_shaft), Some(*x_handle));
        assert_eq!(ed.handle_at(rect, &handles, head_tip), Some(*x_handle));

        // Clicking just behind the shaft base (between center and arrow base) does not grab.
        let behind_base = x_pts[0] - (x_pts[1] - x_pts[0]).normalized() * 6.0;
        assert!(ed.handle_at(rect, &handles, behind_base).is_none());
    }

    #[test]
    fn rotate_tick_step_produces_clean_spacings_and_caps_density() {
        assert_eq!(rotate_tick_step(0.0), None);
        assert_eq!(rotate_tick_step(-15.0), None);
        assert_eq!(rotate_tick_step(360.0), None);
        assert_eq!(rotate_tick_step(90.0), Some((90.0, 90.0)));
        assert_eq!(rotate_tick_step(45.0), Some((45.0, 90.0)));
        assert_eq!(rotate_tick_step(15.0), Some((15.0, 90.0)));
        assert_eq!(rotate_tick_step(5.0), Some((5.0, 90.0)));
        // Fine increments cap to clean multiples (<= 72 ticks around 360°).
        let (minor_1, major_1) = rotate_tick_step(1.0).unwrap();
        assert_eq!(minor_1, 5.0);
        assert_eq!(major_1, 90.0);
        let (minor_2, _) = rotate_tick_step(2.0).unwrap();
        assert!((360.0 / minor_2) <= 72.5);
    }

    static LIGHT_GUIDE_SETTING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn light_guides_emit_lines_for_point_spot_and_surface_lights() {
        let _guard = LIGHT_GUIDE_SETTING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (mut app, part, _rect) = scale_test_editor(Vec3::new(4.0, 2.0, 4.0), Vec3::new(0.0, 2.0, 0.0));
        let ed = &mut app.ed;
        let pl = ed.game.doc.insert(
            part,
            rbx_dom_weak::InstanceBuilder::new("PointLight")
                .with_name("PL")
                .with_property("Range", Variant::Float32(12.0)),
        );
        let sl = ed.game.doc.insert(
            part,
            rbx_dom_weak::InstanceBuilder::new("SpotLight")
                .with_name("SL")
                .with_property("Range", Variant::Float32(16.0))
                .with_property("Angle", Variant::Float32(60.0)),
        );
        let sfl = ed.game.doc.insert(
            part,
            rbx_dom_weak::InstanceBuilder::new("SurfaceLight")
                .with_name("SFL")
                .with_property("Range", Variant::Float32(10.0))
                .with_property("Angle", Variant::Float32(90.0)),
        );
        crate::studio_settings::set("Studio", "Show Light Guides", crate::studio_settings::Val::Bool(true));

        for (label, r) in [("PointLight", pl), ("SpotLight", sl), ("SurfaceLight", sfl)] {
            ed.game.doc.selection = vec![r];
            let mut lines = Vec::new();
            ed.append_light_guide_lines(&mut lines);
            assert!(!lines.is_empty(), "{label} should emit guide lines");
            assert_eq!(lines.len() % 2, 0, "{label} line vertices should be pairs");
            for v in &lines {
                assert!(v.pos.iter().all(|c| c.is_finite()), "{label} emitted non-finite vertex");
            }
        }

        // Turning off Show Light Guides suppresses all light guide lines.
        crate::studio_settings::set("Studio", "Show Light Guides", crate::studio_settings::Val::Bool(false));
        ed.game.doc.selection = vec![pl, sl, sfl];
        let mut lines = Vec::new();
        ed.append_light_guide_lines(&mut lines);
        assert!(lines.is_empty(), "Show Light Guides = false should emit no lines");
        crate::studio_settings::set("Studio", "Show Light Guides", crate::studio_settings::Val::Bool(true));
    }

    #[test]
    fn angular_light_guides_match_radial_range_and_angle() {
        let _guard = LIGHT_GUIDE_SETTING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let part_pos = Vec3::new(0.0, 2.0, 0.0);
        let part_size = Vec3::new(4.0, 2.0, 6.0);
        let (mut app, part, _rect) = scale_test_editor(part_size, part_pos);
        let ed = &mut app.ed;
        crate::studio_settings::set("Studio", "Show Light Guides", crate::studio_settings::Val::Bool(true));

        // SurfaceLight (default Face = Front = -Z): emitting face center is (0, 2, -3),
        // half-extents hu = 2 (X), hv = 1 (Y).
        let face_center = part_pos + Vec3::new(0.0, 0.0, -part_size.z * 0.5);
        let hu = part_size.x * 0.5;
        let hv = part_size.y * 0.5;
        let range = 10.0_f32;
        for angle_deg in [0.0_f32, 60.0, 90.0, 150.0, 180.0] {
            let sfl = ed.game.doc.insert(
                part,
                rbx_dom_weak::InstanceBuilder::new("SurfaceLight")
                    .with_name("SFL")
                    .with_property("Range", Variant::Float32(range))
                    .with_property("Angle", Variant::Float32(angle_deg)),
            );
            ed.game.doc.selection = vec![sfl];
            let mut lines = Vec::new();
            ed.append_light_guide_lines(&mut lines);
            assert!(!lines.is_empty(), "SurfaceLight angle={angle_deg} should emit lines");

            let half = angle_deg.to_radians() * 0.5;
            let expected_far_dist = range * half.cos();
            let expected_spread = range * half.sin();

            let mut max_dist_from_face = 0.0_f32;
            let mut max_lateral_x = 0.0_f32;
            let mut max_lateral_y = 0.0_f32;
            let mut saw_far_plane = false;
            for v in &lines {
                let p = Vec3::from_array(v.pos);
                let rel = p - face_center;
                let closest = face_center + Vec3::new(rel.x.clamp(-hu, hu), rel.y.clamp(-hv, hv), 0.0);
                let d = p.distance(closest);
                max_dist_from_face = max_dist_from_face.max(d);
                assert!(
                    d <= range + 1e-3,
                    "SurfaceLight angle={angle_deg}: vertex {p:?} is {d} studs from emitting face (range={range})"
                );
                let axial = -rel.z;
                if (axial - expected_far_dist).abs() < 1e-3 {
                    saw_far_plane = true;
                    max_lateral_x = max_lateral_x.max(rel.x.abs());
                    max_lateral_y = max_lateral_y.max(rel.y.abs());
                }
            }
            assert!(
                (max_dist_from_face - range).abs() < 1e-3,
                "SurfaceLight angle={angle_deg}: max distance {max_dist_from_face} != range {range}"
            );
            assert!(saw_far_plane, "SurfaceLight angle={angle_deg} missing far plane at {expected_far_dist}");
            assert!(
                (max_lateral_x - (hu + expected_spread)).abs() < 1e-2,
                "SurfaceLight angle={angle_deg}: max X {max_lateral_x} != {}",
                hu + expected_spread
            );
            assert!(
                (max_lateral_y - (hv + expected_spread)).abs() < 1e-2,
                "SurfaceLight angle={angle_deg}: max Y {max_lateral_y} != {}",
                hv + expected_spread
            );
        }

        // SpotLight emits from the part center (not the face) with far_dist = R*cos(θ/2), far_r = R*sin(θ/2).
        for angle_deg in [60.0_f32, 180.0] {
            let sl = ed.game.doc.insert(
                part,
                rbx_dom_weak::InstanceBuilder::new("SpotLight")
                    .with_name("SL")
                    .with_property("Range", Variant::Float32(range))
                    .with_property("Angle", Variant::Float32(angle_deg)),
            );
            ed.game.doc.selection = vec![sl];
            let mut lines = Vec::new();
            ed.append_light_guide_lines(&mut lines);
            let half = angle_deg.to_radians() * 0.5;
            let expected_far_dist = range * half.cos();
            let expected_r = range * half.sin();
            let mut max_r_on_far = 0.0_f32;
            for v in &lines {
                let p = Vec3::from_array(v.pos);
                let d = p.distance(part_pos);
                assert!(
                    d <= range + 1e-3,
                    "SpotLight angle={angle_deg}: vertex {p:?} is {d} studs from part center (range={range})"
                );
                let rel = p - part_pos;
                if (-rel.z - expected_far_dist).abs() < 1e-3 {
                    max_r_on_far = max_r_on_far.max(Vec2::new(rel.x, rel.y).length());
                }
            }
            assert!(
                (max_r_on_far - expected_r).abs() < 1e-2,
                "SpotLight angle={angle_deg}: rim radius {max_r_on_far} != {expected_r}"
            );
        }
    }

    #[test]
    fn collect_attachment_gizmos_populates_adorn_and_picks() {
        let (mut app, part, _rect) = scale_test_editor(Vec3::new(4.0, 2.0, 4.0), Vec3::new(0.0, 2.0, 0.0));
        let ed = &mut app.ed;
        let att = ed.game.doc.insert(
            part,
            rbx_dom_weak::InstanceBuilder::new("Attachment")
                .with_name("Att0")
                .with_property("Visible", Variant::Bool(true)),
        );
        ed.game.doc.selection = vec![att];
        ed.game.extra_adorn.clear();
        ed.collect_attachment_gizmos();
        assert_eq!(ed.game.extra_adorn.len(), 5, "selected attachment emits sphere + 2 arrows");
        assert_eq!(ed.adorn_picks.len(), 1, "selected attachment emits 1 pickable sphere");
    }

    #[test]
    fn lock_tool_picks_toggles_and_restores_previous_tool() {
        let pos = Vec3::new(0.0, 2.0, 0.0);
        let (mut app, part, rect) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), pos);
        let ed = &mut app.ed;
        ed.tool = Tool::Move;
        let pt = ed.game.cam.project(rect, pos).unwrap();

        // Enter Lock Tool from Move tool.
        ed.toggle_lock_tool();
        assert_eq!(ed.tool, Tool::Lock);
        assert_eq!(ed.action_state("lock_tool"), (true, Some(true)));
        assert!(ed.handles(rect).is_empty(), "Lock tool must not display transform handles");

        // Unlocked part: normal pick and lock pick both hit it.
        assert_eq!(ed.pick(rect, pt, false), Some(part));
        assert_eq!(ed.pick_lock_target(rect, pt, false), Some(part));
        assert!(!ed.is_lock_target_locked(part));

        // Clicking locks the part: normal pick ignores it, lock pick still hits it.
        assert_eq!(ed.toggle_lock_on_target(part), Some(true));
        ed.game.scene.sync(&mut ed.game.doc);
        assert!(ed.is_lock_target_locked(part));
        assert_eq!(ed.pick(rect, pt, false), None, "locked part must not be picked by Select");
        assert_eq!(ed.pick_lock_target(rect, pt, false), Some(part), "Lock tool must still pick locked parts");

        // Clicking again unlocks the part.
        assert_eq!(ed.toggle_lock_on_target(part), Some(false));
        ed.game.scene.sync(&mut ed.game.doc);
        assert!(!ed.is_lock_target_locked(part));
        assert_eq!(ed.pick(rect, pt, false), Some(part));

        // Undo / Redo works on Lock Tool clicks.
        ed.undo();
        assert!(ed.is_lock_target_locked(part));
        ed.redo();
        assert!(!ed.is_lock_target_locked(part));

        // Toggling Lock Tool off restores previous tool (Move).
        ed.toggle_lock_tool();
        assert_eq!(ed.tool, Tool::Move);
        assert_eq!(ed.action_state("lock_tool"), (true, Some(false)));
    }

    #[test]
    fn lock_tool_targets_model_by_default_and_single_part_with_alt() {
        let pos = Vec3::new(0.0, 2.0, 0.0);
        let (mut app, _base, rect) = scale_test_editor(Vec3::new(1.0, 1.0, 1.0), Vec3::new(0.0, -20.0, 0.0));
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let model = ed.game.doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Model").with_name("House"));
        let p1 = ed.game.doc.insert(
            model,
            rustudio_core::doc::new_part("Wall1", 1, pos, Vec3::new(4.0, 4.0, 4.0), [180, 180, 180]),
        );
        let p2 = ed.game.doc.insert(
            model,
            rustudio_core::doc::new_part("Wall2", 1, Vec3::new(6.0, 2.0, 0.0), Vec3::new(4.0, 4.0, 4.0), [180, 180, 180]),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        let pt = ed.game.cam.project(rect, pos).unwrap();

        // Normal hover/click targets the enclosing Model and locks all parts inside it.
        assert_eq!(ed.pick_lock_target(rect, pt, false), Some(model));
        assert_eq!(ed.toggle_lock_on_target(model), Some(true));
        ed.game.scene.sync(&mut ed.game.doc);
        assert!(ed.is_lock_target_locked(model));
        assert!(ed.is_lock_target_locked(p1));
        assert!(ed.is_lock_target_locked(p2));

        // Alt (raw = true) targets the individual part inside the Model.
        assert_eq!(ed.pick_lock_target(rect, pt, true), Some(p1));
        assert_eq!(ed.toggle_lock_on_target(p1), Some(false));
        assert!(!ed.is_lock_target_locked(p1));
        assert!(ed.is_lock_target_locked(p2));
        assert!(!ed.is_lock_target_locked(model));

        // Clicking Model in mixed state locks all parts; clicking again unlocks all.
        assert_eq!(ed.toggle_lock_on_target(model), Some(true));
        assert!(ed.is_lock_target_locked(p1) && ed.is_lock_target_locked(p2));
        assert_eq!(ed.toggle_lock_on_target(model), Some(false));
        assert!(!ed.is_lock_target_locked(p1) && !ed.is_lock_target_locked(p2));
    }

    #[test]
    fn gizmo_handles_sorted_back_to_front_and_frontmost_hit_wins() {
        // Place a flat part at the origin and look from -X slightly downward
        // (matching the Left/Top camera angle where -X is closer than -Y and
        // +Y is closer than +X).
        let (mut app, _part, rect) = scale_test_editor(Vec3::new(4.0, 1.5, 8.0), Vec3::ZERO);
        let ed = &mut app.ed;
        ed.tool = Tool::Scale;
        ed.game.cam.pos = Vec3::new(-18.0, 9.0, 0.0);
        ed.game.cam.yaw = -std::f32::consts::FRAC_PI_2;
        ed.game.cam.pitch = -0.45;
        let handles = ed.handles(rect);
        let idx_of = |axis: usize, sign: f32| {
            handles
                .iter()
                .position(|(h, _)| h.tool == Tool::Scale && h.axis == axis && h.sign == sign)
                .expect("scale handle missing")
        };
        let pos_x = idx_of(0, 1.0);
        let neg_x = idx_of(0, -1.0);
        let pos_y = idx_of(1, 1.0);
        let neg_y = idx_of(1, -1.0);
        // Back-to-front: closer handles must appear AFTER farther handles.
        assert!(
            neg_x > neg_y,
            "closer front red (-X, idx {neg_x}) must draw over farther bottom green (-Y, idx {neg_y})"
        );
        assert!(
            pos_y > pos_x,
            "closer top green (+Y, idx {pos_y}) must draw over farther back red (+X, idx {pos_x})"
        );

        // When two overlapping scale balls share a pixel, handle_at must pick
        // the frontmost (later-drawn) handle.
        let synthetic = vec![
            (Handle { tool: Tool::Scale, axis: 1, sign: -1.0 }, vec![Pos2::new(100.0, 100.0), Pos2::new(100.0, 150.0)]),
            (Handle { tool: Tool::Scale, axis: 0, sign: -1.0 }, vec![Pos2::new(100.0, 100.0), Pos2::new(104.0, 150.0)]),
        ];
        // Tap right on the overlap (slightly closer to the back ball's center,
        // but still inside the front ball's 14px radius): front ball wins!
        let picked = ed.handle_at(rect, &synthetic, Pos2::new(101.0, 150.0));
        assert_eq!(picked, Some(Handle { tool: Tool::Scale, axis: 0, sign: -1.0 }));
    }

    #[test]
    fn dual_gizmo_scales_both_blue_handles_and_multiple_axes() {
        let r = Ref::none();
        let start_xf = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let start_size = Vec3::new(4.0, 2.0, 6.0);

        // 1) Both blue (+Z and -Z) scale handles pulled outward equally (+3 each):
        //    size.z grows by 6, center stays at 0.
        let mut d = drag(Handle { tool: Tool::Scale, axis: 2, sign: 1.0 }, Vec3::ZERO, Mat3::IDENTITY, Vec::new());
        d.parts = vec![(r, start_xf, start_size)];
        let h_neg_z = Handle { tool: Tool::Scale, axis: 2, sign: -1.0 };
        let out = gizmo_updates_pair(&d, h_neg_z, 3.0, 3.0, false, false);
        assert!((out[0].2 - Vec3::new(4.0, 2.0, 12.0)).length() < 1e-4);
        assert!(out[0].1.pos.length() < 1e-4);

        // 2) Both blue handles pulled asymmetrically (+5 on +Z, +1 on -Z):
        //    +Z face moves from +3 to +8, -Z face moves from -3 to -4 ->
        //    size.z = 12, center.z = +2.
        let out = gizmo_updates_pair(&d, h_neg_z, 5.0, 1.0, false, false);
        assert!((out[0].2 - Vec3::new(4.0, 2.0, 12.0)).length() < 1e-4);
        assert!((out[0].1.pos - Vec3::new(0.0, 0.0, 2.0)).length() < 1e-4);

        // 3) Clamping when pushing both blue handles inward past MIN_PART_SIZE.
        let out = gizmo_updates_pair(&d, h_neg_z, -10.0, -10.0, false, false);
        assert!((out[0].2.z - rustudio_core::mech::MIN_PART_SIZE).abs() < 1e-4);

        // 4) Two orthogonal scale handles (+Z blue and +Y green) simultaneously.
        let h_pos_y = Handle { tool: Tool::Scale, axis: 1, sign: 1.0 };
        let out = gizmo_updates_pair(&d, h_pos_y, 4.0, 2.0, false, false);
        assert!((out[0].2 - Vec3::new(4.0, 4.0, 10.0)).length() < 1e-4);
        assert!((out[0].1.pos - Vec3::new(0.0, 1.0, 2.0)).length() < 1e-4);

        // 5) Two Move handles (+X and +Z) simultaneously.
        let mut dm = drag(Handle { tool: Tool::Move, axis: 0, sign: 1.0 }, Vec3::ZERO, Mat3::IDENTITY, Vec::new());
        dm.parts = vec![(r, start_xf, start_size)];
        let h_move_z = Handle { tool: Tool::Move, axis: 2, sign: 1.0 };
        let out = gizmo_updates_pair(&dm, h_move_z, 3.0, -2.0, false, false);
        assert!((out[0].1.pos - Vec3::new(3.0, 0.0, -2.0)).length() < 1e-4);
    }

    #[test]
    fn pinch_scale_scales_parts_uniformly_about_origin() {
        let r1 = Ref::none();
        let r2 = Ref::none();
        let parts = vec![
            (r1, Xform { pos: Vec3::new(-2.0, 0.0, 0.0), rot: Mat3::IDENTITY }, Vec3::new(2.0, 4.0, 6.0)),
            (r2, Xform { pos: Vec3::new(2.0, 0.0, 0.0), rot: Mat3::IDENTITY }, Vec3::new(2.0, 2.0, 2.0)),
        ];
        let out = pinch_scale_updates(&parts, Vec3::ZERO, 1.5);
        assert!((out[0].1.pos - Vec3::new(-3.0, 0.0, 0.0)).length() < 1e-4);
        assert!((out[0].2 - Vec3::new(3.0, 6.0, 9.0)).length() < 1e-4);
        assert!((out[1].1.pos - Vec3::new(3.0, 0.0, 0.0)).length() < 1e-4);
        assert!((out[1].2 - Vec3::new(3.0, 3.0, 3.0)).length() < 1e-4);

        // Pinching way down respects MIN_PART_SIZE without inverting.
        let tiny = pinch_scale_updates(&parts, Vec3::ZERO, 0.0001);
        assert!(tiny[0].2.min_element() >= rustudio_core::mech::MIN_PART_SIZE - 1e-5);
        assert!(tiny[1].2.min_element() >= rustudio_core::mech::MIN_PART_SIZE - 1e-5);
    }

    #[test]
    fn pick_skips_parts_containing_camera_to_hit_inner_parts() {
        let (mut app, outer, rect) = scale_test_editor(Vec3::splat(40.0), Vec3::ZERO);
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let inner = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Inner", 1, Vec3::new(0.0, 0.0, -8.0), Vec3::splat(2.0), [200, 80, 80]),
        );
        // A second enclosing part that the camera is also inside, to test nested shells.
        let _mid = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Mid", 1, Vec3::ZERO, Vec3::splat(24.0), [80, 200, 80]),
        );
        ed.game.scene.sync(&mut ed.game.doc);

        // Place the camera inside both `outer` and `mid`, looking directly at `inner`.
        ed.game.cam.pos = Vec3::new(0.0, 0.0, 4.0);
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = 0.0;
        let inner_pt = ed.game.cam.project(rect, Vec3::new(0.0, 0.0, -8.0)).unwrap();

        assert_eq!(
            ed.pick(rect, inner_pt, false),
            Some(inner),
            "clicking while inside enclosing parts must hit the inner part"
        );
        assert_eq!(
            ed.pick_lock_target(rect, inner_pt, false),
            Some(inner),
            "Lock tool picking while inside enclosing parts must also hit the inner part"
        );

        // Looking away from `inner` into empty space inside `outer` should hit nothing.
        ed.game.cam.yaw = std::f32::consts::PI;
        assert_eq!(
            ed.pick(rect, rect.center(), false),
            None,
            "clicking empty space while inside parts must not hit the enclosing parts"
        );

        // Once the camera moves outside `outer`, clicking hits `outer` normally.
        ed.game.cam.pos = Vec3::new(0.0, 0.0, 40.0);
        ed.game.cam.yaw = 0.0;
        let outer_pt = ed.game.cam.project(rect, Vec3::ZERO).unwrap();
        assert_eq!(ed.pick(rect, outer_pt, false), Some(outer));
    }

    #[test]
    fn scale_drag_measurement_tracks_and_clamps_to_min_part_size() {
        assert_eq!(format_dragger_distance(2.5), "2.5");
        assert_eq!(format_dragger_distance(-0.0001), "0");
        assert_eq!(format_dragger_distance(-3.95), "-3.95");

        let orig_size = Vec3::new(4.0, 2.0, 2.0);
        let orig_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(orig_size, orig_pos);
        let ed = &mut app.ed;
        ed.game.snap_move = false;

        let p0 = ed.game.cam.project(rect, orig_pos + Vec3::X * 2.0).unwrap();
        let p_grow = ed.game.cam.project(rect, orig_pos + Vec3::X * 4.5).unwrap();
        let p_past_min = ed.game.cam.project(rect, orig_pos - Vec3::X * 6.0).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Scale, axis: 0, sign: 1.0 }, p0);
        ed.update_drag_with_modifiers(rect, p_grow, false, false, false);
        let grow_amount = ed.drag.as_ref().unwrap().amount;
        assert!((grow_amount - 2.5).abs() < 0.05, "expected ~2.5, got {grow_amount}");

        // Dragging well past the opposite face clamps both the part size and
        // the readout amount to -(4.0 - MIN_PART_SIZE) = -3.95.
        ed.update_drag_with_modifiers(rect, p_past_min, false, false, false);
        let clamped_amount = ed.drag.as_ref().unwrap().amount;
        let expected_min = -(orig_size.x - rustudio_core::mech::MIN_PART_SIZE);
        assert!(
            (clamped_amount - expected_min).abs() < 1e-4,
            "expected {expected_min}, got {clamped_amount}"
        );
        let (s, _) = part_size_pos(ed, r);
        assert!((s.x - rustudio_core::mech::MIN_PART_SIZE).abs() < 1e-4);
    }

    #[test]
    fn move_and_scale_part_snap_rebases_grid_increment_origin() {
        let (mut app, r, rect) = scale_test_editor(Vec3::new(2.0, 2.0, 2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let _neighbor = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Neighbor", 1, Vec3::new(3.0, 4.0, 0.0), Vec3::new(2.0, 2.0, 2.0), [120, 120, 120]),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.snap_move = true;
        ed.game.move_inc = 2.0;
        ed.part_snap = true;
        ed.collisions = false;
        ed.tool = Tool::Move;

        let origin = Vec3::new(0.0, 4.0, 0.0);
        let p0 = ed.game.cam.project(rect, origin).unwrap();
        let p_snap = ed.game.cam.project(rect, origin + Vec3::X * 0.95).unwrap();
        let p_next = ed.game.cam.project(rect, origin + Vec3::X * 2.85).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Move, axis: 0, sign: 1.0 }, p0);
        // Drag near +1.0: soft snap catches +1.0 (flush against Neighbor's left face at x=2.0)
        // and rebases the increment origin to +1.0.
        ed.update_drag_with_modifiers(rect, p_snap, false, false, false);
        let (_, pos1) = part_size_pos(ed, r);
        assert!((pos1.x - 1.0).abs() < 1e-3, "expected soft snap at x=1.0, got {pos1:?}");

        // Continue dragging to +2.85: next +2 step from rebased origin +1.0 lands on +3.0!
        ed.update_drag_with_modifiers(rect, p_next, false, false, false);
        let (_, pos2) = part_size_pos(ed, r);
        assert!((pos2.x - 3.0).abs() < 1e-3, "expected rebased step at x=3.0, got {pos2:?}");
        ed.finish_drag();
    }

    #[test]
    fn scale_16_5_at_8_studs_with_part_snap_off_steps_to_8_5_not_16() {
        let (mut app, r, rect) = scale_test_editor(Vec3::splat(16.5), Vec3::new(0.0, 8.25, 0.0));
        let ed = &mut app.ed;
        ed.game.cam.pos = Vec3::new(0.0, 8.25, 40.0);
        ed.game.snap_move = true;
        ed.game.move_inc = 8.0;
        ed.part_snap = false;
        ed.collisions = false;
        ed.tool = Tool::Scale;

        let face = Vec3::new(8.25, 8.25, 0.0);
        let p0 = ed.game.cam.project(rect, face).unwrap();
        let p_small_in = ed.game.cam.project(rect, face - Vec3::X * 1.0).unwrap();
        let p_one_step = ed.game.cam.project(rect, face - Vec3::X * 5.0).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Scale, axis: 0, sign: 1.0 }, p0);
        // Small inward drag (-1.0) must stay 16.5 (never jump to 16.0!).
        ed.update_drag_with_modifiers(rect, p_small_in, false, false, false);
        let (s0, _) = part_size_pos(ed, r);
        assert!((s0.x - 16.5).abs() < 1e-4, "must stay 16.5 on small inward drag, got {}", s0.x);

        // Past half-step (-5.0) snaps by -8.0 -> 8.5!
        ed.update_drag_with_modifiers(rect, p_one_step, false, false, false);
        let (s1, _) = part_size_pos(ed, r);
        assert!((s1.x - 8.5).abs() < 1e-4, "expected 8.5, got {}", s1.x);
        ed.finish_drag();
    }

    #[test]
    fn scale_with_part_snap_on_baseplate_does_not_poison_grid_with_min_part_size() {
        // Reproduces the classic 0.001 drift bug: a 4x2x4 part resting on top of
        // a Baseplate (top face at y = 0.0), scaled down past y = 0 with Snap to
        // Parts + Move increment 1.0, then dragged back up. Clamping to
        // MIN_PART_SIZE (0.001) must NEVER rebase `snap_origin` to `.001`.
        let (mut app, r, rect) = scale_test_editor(Vec3::new(4.0, 2.0, 4.0), Vec3::new(0.0, 1.0, 0.0));
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let _base = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Baseplate", 1, Vec3::new(0.0, -8.0, 0.0), Vec3::new(512.0, 16.0, 512.0), [99, 95, 98]),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.cam.pos = Vec3::new(0.0, 4.0, 16.0);
        ed.game.cam.focus = Vec3::new(0.0, 2.0, 0.0);
        ed.game.snap_move = true;
        ed.game.move_inc = 1.0;
        ed.part_snap = true;
        ed.collisions = false;
        ed.tool = Tool::Scale;

        let top_face = Vec3::new(0.0, 2.0, 0.0);
        let p0 = ed.game.cam.project(rect, top_face).unwrap();
        let p_base = ed.game.cam.project(rect, Vec3::new(0.0, 0.0, 0.0)).unwrap();
        let p_up = ed.game.cam.project(rect, Vec3::new(0.0, 4.0, 0.0)).unwrap();

        ed.start_drag(rect, Handle { tool: Tool::Scale, axis: 1, sign: 1.0 }, p0);
        // Drag down to the baseplate top face (would collapse part to 0 -> clamped to 0.001).
        ed.update_drag_with_modifiers(rect, p_base, false, false, false);
        // Drag back up to y = 4.0: height must be exact integer 4.0, NOT 4.001!
        ed.update_drag_with_modifiers(rect, p_up, false, false, false);
        let (s, pos) = part_size_pos(ed, r);
        assert!(
            (s.y - s.y.round()).abs() < 1e-4 && s.y >= 3.0,
            "scale size poisoned by MIN_PART_SIZE: got size={s:?} pos={pos:?}"
        );
        assert!(
            (pos.y - s.y * 0.5).abs() < 1e-4,
            "bottom face drifted off baseplate: size={s:?} pos={pos:?}"
        );
        ed.finish_drag();
    }

    #[test]
    fn move_with_collisions_stops_flush_against_wall() {
        let (mut app, r, rect) = scale_test_editor(Vec3::splat(2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let _wall = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Wall", 1, Vec3::new(10.0, 4.0, 0.0), Vec3::new(2.0, 6.0, 6.0), [140, 140, 140]),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.cam.pos = Vec3::new(5.0, 4.0, 24.0);
        ed.game.cam.focus = Vec3::new(5.0, 4.0, 0.0);
        ed.game.snap_move = true;
        ed.game.move_inc = 1.0;
        ed.part_snap = false;
        ed.collisions = true;
        ed.tool = Tool::Move;

        let p0 = ed.game.cam.project(rect, Vec3::new(0.0, 4.0, 0.0)).unwrap();
        let p_past = ed.game.cam.project(rect, Vec3::new(11.0, 4.0, 0.0)).unwrap();
        ed.start_drag(rect, Handle { tool: Tool::Move, axis: 0, sign: 1.0 }, p0);
        ed.update_drag_with_modifiers(rect, p_past, false, false, false);
        let (_, pos) = part_size_pos(ed, r);
        // Wall's left face is at x = 9.0, moving part half-width is 1.0 -> flush contact at x = 8.0.
        assert!(
            (pos.x - 8.0).abs() < 1e-4,
            "expected flush collision stop at x=8.0 (not 7.999), got pos={pos:?}"
        );
        ed.finish_drag();
    }

    #[test]
    fn rotate_90_degrees_produces_exact_axis_aligned_rotation() {
        let (mut app, r, rect) = scale_test_editor(Vec3::new(4.0, 2.0, 2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.game.cam.pos = Vec3::new(0.0, 20.0, 0.01);
        ed.game.cam.focus = Vec3::new(0.0, 4.0, 0.0);
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = -std::f32::consts::FRAC_PI_2 + 0.01;
        ed.game.snap_rotate = true;
        ed.game.rotate_inc = 90.0;
        ed.collisions = false;
        ed.tool = Tool::Rotate;

        let c = Vec3::new(0.0, 4.0, 0.0);
        let p0 = ed.game.cam.project(rect, c + Vec3::X * 4.0).unwrap();
        let p90 = ed.game.cam.project(rect, c + Vec3::Z * 4.0).unwrap();
        ed.start_drag(rect, Handle { tool: Tool::Rotate, axis: 1, sign: 1.0 }, p0);
        ed.update_drag_with_modifiers(rect, p90, false, false, false);
        ed.finish_drag();

        let Variant::CFrame(cf) = ed.game.doc.dom.get_by_ref(r).unwrap().properties.get(&ustr("CFrame")).unwrap() else {
            panic!("missing CFrame");
        };
        let xf = Xform::from_cframe(cf);
        for col in [xf.rot.x_axis, xf.rot.y_axis, xf.rot.z_axis] {
            for v in [col.x, col.y, col.z] {
                assert!(
                    v == 0.0 || v == 1.0 || v == -1.0,
                    "90° rotation left trig noise {v} in matrix {:?}",
                    xf.rot
                );
            }
        }
    }

    #[test]
    fn move_and_rotate_handles_stay_exact_at_100k_studs() {
        let base = Vec3::new(100_000.0, 10.0, -100_000.0);
        let (mut app, r, rect) = scale_test_editor(Vec3::new(4.0, 2.0, 2.0), base);
        let ed = &mut app.ed;
        ed.game.cam.pos = base + Vec3::new(0.0, 6.0, 20.0);
        ed.game.cam.focus = base;
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = -0.28;
        ed.game.snap_move = true;
        ed.game.move_inc = 1.0;
        ed.part_snap = false;
        ed.collisions = false;
        ed.tool = Tool::Move;

        let p0 = ed.game.cam.project(rect, base).unwrap();
        let p1 = ed.game.cam.project(rect, base + Vec3::X * 4.0).unwrap();
        ed.start_drag(rect, Handle { tool: Tool::Move, axis: 0, sign: 1.0 }, p0);
        ed.update_drag_with_modifiers(rect, p1, false, false, false);
        ed.finish_drag();
        let (_, pos) = part_size_pos(ed, r);
        assert!(
            (pos - (base + Vec3::X * 4.0)).length() < 1e-3,
            "move handle drifted at 100k studs: got {pos:?}, want {:?}",
            base + Vec3::X * 4.0
        );
    }

    #[test]
    fn move_handle_join_surfaces_breaks_old_weld_creates_new_weld_and_undoes_atomically() {
        let (mut app, r, rect) = scale_test_editor(Vec3::splat(2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let old_partner = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("OldPartner", 1, Vec3::new(-2.0, 4.0, 0.0), Vec3::splat(2.0), [120, 120, 120]),
        );
        let new_partner = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("NewPartner", 1, Vec3::new(4.0, 4.0, 0.0), Vec3::splat(2.0), [120, 120, 120]),
        );
        // Existing outsider Weld between `r` and `old_partner`.
        let old_weld = ed.game.doc.dom.insert(
            r,
            rbx_dom_weak::InstanceBuilder::new("Weld")
                .with_name("OldWeld")
                .with_property("Part0", Variant::Ref(r))
                .with_property("Part1", Variant::Ref(old_partner)),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.doc.clear_history();
        ed.game.snap_move = true;
        ed.game.move_inc = 1.0;
        ed.join_surfaces = true;
        ed.physical_drag = false;
        ed.part_snap = false;
        ed.collisions = false;
        ed.tool = Tool::Move;

        let p0 = ed.game.cam.project(rect, Vec3::new(0.0, 4.0, 0.0)).unwrap();
        let p1 = ed.game.cam.project(rect, Vec3::new(2.0, 4.0, 0.0)).unwrap();
        ed.start_drag(rect, Handle { tool: Tool::Move, axis: 0, sign: 1.0 }, p0);
        // Dragging breaks the outsider Weld while in Geometric mode.
        assert!(ed.game.doc.dom.get_by_ref(old_weld).is_none(), "outsider Weld should be broken on Geometric drag start");
        ed.update_drag_with_modifiers(rect, p1, false, false, false);
        // Live preview highlights the touching face against NewPartner.
        assert!(!ed.drag.as_ref().unwrap().joint_highlights.is_empty(), "live Join Surfaces face highlight expected");
        ed.finish_drag();

        // New Weld created to `new_partner`, old Weld gone.
        let welded_to_new = ed.game.doc.dom.descendants().any(|i| {
            i.class == "Weld"
                && i.properties.get(&ustr("Part0")) == Some(&Variant::Ref(r))
                && i.properties.get(&ustr("Part1")) == Some(&Variant::Ref(new_partner))
        });
        assert!(welded_to_new, "expected new Weld to NewPartner on Move handle release");
        assert!(ed.game.doc.dom.get_by_ref(old_weld).is_none());

        // ONE undo restores position, restores `old_weld`, and removes the new Weld.
        assert!(ed.game.doc.undo().is_some());
        let (_, pos_u) = part_size_pos(ed, r);
        assert!((pos_u.x - 0.0).abs() < 1e-4, "undo should restore x=0, got {pos_u:?}");
        assert!(ed.game.doc.dom.get_by_ref(old_weld).is_some(), "undo must restore broken outsider Weld");
        let still_welded_to_new = ed.game.doc.dom.descendants().any(|i| {
            i.class == "Weld"
                && i.properties.get(&ustr("Part0")) == Some(&Variant::Ref(r))
                && i.properties.get(&ustr("Part1")) == Some(&Variant::Ref(new_partner))
        });
        assert!(!still_welded_to_new, "undo must remove newly created Weld");
    }

    #[test]
    fn physical_move_handle_pushes_unanchored_part_and_respects_collisions() {
        let (mut app, r, rect) = scale_test_editor(Vec3::splat(2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.game.doc.set_prop_live(r, ustr("Anchored"), Variant::Bool(false));
        let ws = ed.game.doc.workspace().unwrap();
        let crate_r = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Crate", 1, Vec3::new(3.0, 4.0, 0.0), Vec3::splat(2.0), [180, 140, 90]),
        );
        ed.game.doc.set_prop_live(crate_r, ustr("Anchored"), Variant::Bool(false));
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.doc.clear_history();
        ed.game.snap_move = false;
        ed.physical_drag = true;
        ed.collisions = true;
        ed.part_snap = false;
        ed.join_surfaces = false;
        ed.tool = Tool::Move;

        let p0 = ed.game.cam.project(rect, Vec3::new(0.0, 4.0, 0.0)).unwrap();
        let p1 = ed.game.cam.project(rect, Vec3::new(4.0, 4.0, 0.0)).unwrap();
        ed.start_drag(rect, Handle { tool: Tool::Move, axis: 0, sign: 1.0 }, p0);
        ed.update_drag_with_modifiers(rect, p1, false, false, false);
        ed.finish_drag();

        let (_, crate_pos) = part_size_pos(ed, crate_r);
        assert!(crate_pos.x > 4.5, "Physical Move handle with Collisions ON must push unanchored Crate, got {crate_pos:?}");

        // ONE undo restores BOTH the dragged part AND the pushed Crate!
        assert!(ed.game.doc.undo().is_some());
        let (_, crate_undo) = part_size_pos(ed, crate_r);
        assert!((crate_undo.x - 3.0).abs() < 1e-3, "undo must restore pushed Crate to x=3.0, got {crate_undo:?}");
    }

    #[test]
    fn pick_uses_exact_shape_for_corner_wedge_wedge_ball_and_cylinder() {
        let (mut app, orig_r, _) = scale_test_editor(Vec3::splat(2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.game.doc.dom.destroy(orig_r);
        let ws = ed.game.doc.workspace().unwrap();
        let old: Vec<Ref> = ed.game.doc.dom.get_by_ref(ws).unwrap().children().to_vec();
        for c in old {
            if ed.game.doc.class_of(c).is_some_and(|k| rustudio_core::doc::is_a(k.as_str(), "BasePart") && k.as_str() != "Terrain") {
                ed.game.doc.dom.destroy(c);
            }
        }
        // Camera looking down -Z from (0, 2, 20) toward (0, 2, 0).
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        ed.game.cam = rustudio_render::camera::Camera::default();
        ed.game.cam.pos = Vec3::new(0.0, 2.0, 20.0);
        ed.game.cam.set_rotation(Mat3::IDENTITY);
        ed.game.cam.fov_deg = 70.0;

        // Backing wall behind all shapes at z = -6 so empty-bbox clicks fall through to it.
        let back = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("BackWall", 1, Vec3::new(0.0, 2.0, -6.0), Vec3::new(40.0, 20.0, 1.0), [120, 120, 120]),
        );

        // CornerWedgePart at (0, 2, 0), size (4, 4, 4): apex is at (+2, +4, -2),
        // so the upper-left-front corner (-1.5, 3.5, +1.5) is empty air inside its OBB,
        // while the lower-right-back region (+1.2, 1.0, 0.0) is solid.
        let cw = ed.game.doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("CornerWedgePart")
                .with_name("CornerWedge")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(4.0, 4.0, 4.0)))
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY }.to_cframe())),
        );

        // WedgePart at (-6, 2, 0), size (4, 4, 4): slope faces -Z, high back is at +Z?
        // Wait: slope faces -Z (top-back edge at +Z, bottom-front at -Z). Rotate 90° around Y so
        // slope faces -X (empty at (-7.5, 3.5, 0), solid at (-4.5, 1.0, 0)).
        let wedge = ed.game.doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("WedgePart")
                .with_name("Wedge")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(4.0, 4.0, 4.0)))
                .with_property(
                    "CFrame",
                    Variant::CFrame(
                        Xform {
                            pos: Vec3::new(-6.0, 2.0, 0.0),
                            rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2),
                        }
                        .to_cframe(),
                    ),
                ),
        );

        // Ball at (6, 2, 0), size (4, 4, 4): corner (7.8, 3.8, 0) is outside radius 2 sphere.
        let ball = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Ball", 0, Vec3::new(6.0, 2.0, 0.0), Vec3::splat(4.0), [200, 100, 100]),
        );

        // Cylinder at (12, 2, 0), size (4, 4, 4) rotated 90° around Y so axis is along Z;
        // corner (13.8, 3.8, 0) is outside radius 2 cylinder.
        let cyl = ed.game.doc.insert(
            ws,
            rustudio_core::doc::new_part("Cylinder", 2, Vec3::new(12.0, 2.0, 0.0), Vec3::splat(4.0), [100, 200, 100]),
        );
        ed.game.doc.set_prop_live(
            cyl,
            ustr("CFrame"),
            Variant::CFrame(
                Xform {
                    pos: Vec3::new(12.0, 2.0, 0.0),
                    rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2),
                }
                .to_cframe(),
            ),
        );

        ed.game.scene.sync(&mut ed.game.doc);

        let pick_at = |world: Vec3| {
            let px = ed.game.cam.project(rect, world).unwrap();
            ed.pick(rect, px, true)
        };

        // CornerWedge: empty upper-left OBB corner passes through to BackWall; solid lower-right hits CornerWedge.
        assert_eq!(pick_at(Vec3::new(-1.5, 3.5, 0.0)), Some(back), "CornerWedge empty bbox space must not block clicks");
        assert_eq!(pick_at(Vec3::new(1.2, 1.0, 0.0)), Some(cw), "CornerWedge solid body must be clickable");

        // Wedge: empty upper-left OBB corner passes through to BackWall; solid lower-right hits Wedge.
        assert_eq!(pick_at(Vec3::new(-7.5, 3.5, 0.0)), Some(back), "Wedge empty bbox space must not block clicks");
        assert_eq!(pick_at(Vec3::new(-4.5, 1.0, 0.0)), Some(wedge), "Wedge solid body must be clickable");

        // Ball: empty OBB corner passes through to BackWall; center hits Ball.
        assert_eq!(pick_at(Vec3::new(7.8, 3.8, 0.0)), Some(back), "Ball empty bbox corner must not block clicks");
        assert_eq!(pick_at(Vec3::new(6.0, 2.0, 0.0)), Some(ball), "Ball solid body must be clickable");

        // Cylinder: empty front-top-right OBB corner (inside [10..14, 0..4, -2..2] but
        // outside radius-2 cylinder) passes through to BackWall; center hits Cylinder.
        assert_eq!(pick_at(Vec3::new(13.9, 3.9, 2.0)), Some(back), "Cylinder empty bbox corner must not block clicks");
        assert_eq!(pick_at(Vec3::new(12.0, 2.0, 0.0)), Some(cyl), "Cylinder solid body must be clickable");
    }

    #[test]
    fn clicking_gizmo_then_flying_with_wasd_keeps_grab_and_moves_part() {
        let orig_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(Vec3::new(4.0, 2.0, 2.0), orig_pos);
        let ed = &mut app.ed;
        ed.tool = Tool::Move;
        ed.game.snap_move = false;
        ed.game.fixed_dt = Some(0.05);

        let handles = ed.handles(rect);
        let (x_handle, x_pts) = handles
            .iter()
            .find(|(h, _)| h.tool == Tool::Move && h.axis == 0 && h.sign > 0.0)
            .cloned()
            .expect("+X move handle");
        let grab_pt = x_pts[1];

        let ctx = egui::Context::default();
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            time += 0.05;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.05,
                events,
                ..Default::default()
            };
            ed.game.phys.ingest(&raw);
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ed.viewport_ui(ui);
                    });
            });
            out.textures_delta.clear();
        };

        // Frame 1: warm up viewport layout and hover the +X arrow handle.
        run_frame(ed, vec![egui::Event::PointerMoved(grab_pt)]);

        // Frame 2: press LMB on the +X arrow WITHOUT moving the mouse.
        run_frame(
            ed,
            vec![egui::Event::PointerButton {
                pos: grab_pt,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(
            ed.drag.as_ref().map(|d| d.handle),
            Some(x_handle),
            "clicking a gizmo handle must grab immediately before mouse-drag threshold"
        );

        // Frames 3-5: hold LMB still at `grab_pt` and fly right with D (WASD).
        run_frame(
            ed,
            vec![egui::Event::Key {
                key: egui::Key::D,
                physical_key: Some(egui::Key::D),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        run_frame(ed, vec![]);
        run_frame(ed, vec![]);

        assert_eq!(
            ed.drag.as_ref().map(|d| d.handle),
            Some(x_handle),
            "flying with WASD while holding LMB must not drop the gizmo grab"
        );
        let (_, moved_pos) = part_size_pos(ed, r);
        assert!(
            moved_pos.x > orig_pos.x + 1.0,
            "part must move along +X while flying right with WASD, got {moved_pos:?}"
        );

        // Frame 6: release D and LMB without ever having moved the mouse.
        run_frame(
            ed,
            vec![
                egui::Event::Key {
                    key: egui::Key::D,
                    physical_key: Some(egui::Key::D),
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: grab_pt,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(ed.drag.is_none(), "releasing LMB finishes the gizmo drag");
        assert_eq!(
            ed.game.doc.selection,
            vec![r],
            "releasing a stationary WASD gizmo drag must not fall through and deselect the part"
        );
        assert!(ed.game.doc.undo().is_some(), "WASD gizmo drag must record an undo step");
    }

    #[test]
    fn gizmo_hitboxes_are_20_percent_larger_without_changing_center_deadzone() {
        let (mut app, _r, rect) = scale_test_editor(Vec3::new(4.0, 2.0, 2.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;

        // Scale ball: previously 16 + 8 = 24 px, now 19.2 + 9.6 = 28.8 px.
        let scale_h = Handle { tool: Tool::Scale, axis: 0, sign: 1.0 };
        let scale_handles = vec![(scale_h, vec![Pos2::new(200.0, 200.0), Pos2::new(260.0, 200.0)])];
        assert_eq!(ed.handle_at(rect, &scale_handles, Pos2::new(287.0, 200.0)), Some(scale_h));
        assert_eq!(ed.handle_at(rect, &scale_handles, Pos2::new(290.0, 200.0)), None);

        // Move shaft: previously 8 px, now 9.6 px; Move arrowhead: previously 16 px, now 19.2 px.
        let move_h = Handle { tool: Tool::Move, axis: 0, sign: 1.0 };
        let move_handles = vec![(move_h, vec![Pos2::new(200.0, 200.0), Pos2::new(280.0, 200.0)])];
        assert_eq!(ed.handle_at(rect, &move_handles, Pos2::new(240.0, 209.0)), Some(move_h));
        assert_eq!(ed.handle_at(rect, &move_handles, Pos2::new(240.0, 211.0)), None);
        assert_eq!(ed.handle_at(rect, &move_handles, Pos2::new(292.0, 218.0)), Some(move_h));
        assert_eq!(ed.handle_at(rect, &move_handles, Pos2::new(292.0, 221.0)), None);

        // Rotate ring: previously 16 px, now 19.2 px.
        let rot_h = Handle { tool: Tool::Rotate, axis: 1, sign: 1.0 };
        let rot_handles = vec![(rot_h, vec![Pos2::new(200.0, 200.0), Pos2::new(300.0, 200.0)])];
        assert_eq!(ed.handle_at(rect, &rot_handles, Pos2::new(250.0, 218.0)), Some(rot_h));
        assert_eq!(ed.handle_at(rect, &rot_handles, Pos2::new(250.0, 221.0)), None);
    }

    std::thread_local! {
        static TEST_MOBILE_UI: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        static TEST_CLASSIC_THUMBSTICK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    pub(crate) fn test_mobile_ui_override() -> Option<bool> {
        TEST_MOBILE_UI.with(|c| c.get())
    }

    pub(crate) fn test_classic_thumbstick_override() -> Option<bool> {
        TEST_CLASSIC_THUMBSTICK.with(|c| c.get())
    }

    #[test]
    fn mobile_touch_stationary_long_press_opens_context_popover_and_camera_drag_cancels_it() {
        struct MobileUiGuard(Option<bool>);
        impl Drop for MobileUiGuard {
            fn drop(&mut self) {
                TEST_MOBILE_UI.with(|c| c.set(self.0));
            }
        }
        let _guard = MobileUiGuard(TEST_MOBILE_UI.with(|c| c.replace(Some(true))));

        let part_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), part_pos);
        let ed = &mut app.ed;
        ed.game.doc.selection.clear();
        ed.mobile_ui.layout.long_press_menu = true;

        let part_pt = ed.game.cam.project(rect, part_pos).expect("part on screen");
        let ctx = egui::Context::default();
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            time += 0.05;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.05,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ed.viewport_ui(ui);
                    });
            });
            out.textures_delta.clear();
        };

        let touch_id = egui::TouchId(1);
        let dev_id = egui::TouchDeviceId(1);

        // Warm up layout.
        run_frame(ed, vec![]);

        let yaw_before = ed.game.cam.yaw;
        let pitch_before = ed.game.cam.pitch;

        // Touch down on unselected part (simulates real Android/iOS touch: Touch + PointerButton).
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: touch_id,
                    phase: egui::TouchPhase::Start,
                    pos: part_pt,
                    force: None,
                },
                egui::Event::PointerMoved(part_pt),
                egui::Event::PointerButton {
                    pos: part_pt,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(
            matches!(ed.mobile_ui.long_press, Some((_, _, crate::mobile_ui::LongPressPhase::Pending))),
            "touch down must arm Pending long-press"
        );
        assert!(
            ed.mobile_ui.look_touch.is_some(),
            "single viewport touch on unselected part also registers look_touch"
        );

        // Next frame with slight 2dp thumb jitter: must stay Pending and NOT wobble camera.
        let jitter_pt = part_pt + egui::vec2(2.0, 1.0);
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: touch_id,
                    phase: egui::TouchPhase::Move,
                    pos: jitter_pt,
                    force: None,
                },
                egui::Event::PointerMoved(jitter_pt),
            ],
        );
        assert!(
            matches!(ed.mobile_ui.long_press, Some((_, _, crate::mobile_ui::LongPressPhase::Pending))),
            "look_touch on a stationary single finger must NOT cancel long-press"
        );
        assert!(
            (ed.game.cam.yaw - yaw_before).abs() < 1e-6 && (ed.game.cam.pitch - pitch_before).abs() < 1e-6,
            "tiny jitter while holding still must not rotate camera"
        );

        // Hold stationary past 420ms threshold: popover must open on the part.
        std::thread::sleep(std::time::Duration::from_millis(440));
        run_frame(ed, vec![]);
        let pop = ed
            .mobile_ui
            .context_popover
            .as_ref()
            .expect("stationary touch long-press must open context popover");
        assert_eq!(pop.hit_part, Some(r));
        assert_eq!(ed.game.doc.selection, vec![r]);
        assert!(ed.mobile_ui.look_touch.is_none());

        // Lift finger and close popover.
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: touch_id,
                    phase: egui::TouchPhase::End,
                    pos: jitter_pt,
                    force: None,
                },
                egui::Event::PointerButton {
                    pos: jitter_pt,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        ed.mobile_ui.context_popover = None;
        run_frame(ed, vec![]);

        // Now test camera drag (>12dp) followed by pausing still: must rotate camera and NEVER open popover.
        let touch_id2 = egui::TouchId(2);
        let start_pt = Pos2::new(100.0, 100.0);
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: touch_id2,
                    phase: egui::TouchPhase::Start,
                    pos: start_pt,
                    force: None,
                },
                egui::Event::PointerMoved(start_pt),
                egui::Event::PointerButton {
                    pos: start_pt,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let dragged_pt = start_pt + egui::vec2(30.0, 0.0);
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: touch_id2,
                    phase: egui::TouchPhase::Move,
                    pos: dragged_pt,
                    force: None,
                },
                egui::Event::PointerMoved(dragged_pt),
            ],
        );
        assert!(
            matches!(ed.mobile_ui.long_press, Some((_, _, crate::mobile_ui::LongPressPhase::Cancelled))),
            "dragging >12dp must cancel long-press"
        );
        assert!(
            (ed.game.cam.yaw - yaw_before).abs() > 1e-4,
            "dragging look_touch must rotate camera"
        );
        std::thread::sleep(std::time::Duration::from_millis(440));
        run_frame(ed, vec![]);
        assert!(
            ed.mobile_ui.context_popover.is_none(),
            "pausing after a camera drag must never open the long-press popover"
        );
    }

    #[test]
    fn mobile_touch_tap_selects_after_hud_button_and_tolerates_thumb_roll() {
        struct MobileUiGuard(Option<bool>);
        impl Drop for MobileUiGuard {
            fn drop(&mut self) {
                TEST_MOBILE_UI.with(|c| c.set(self.0));
            }
        }
        let _guard = MobileUiGuard(TEST_MOBILE_UI.with(|c| c.replace(Some(true))));

        let part_pos = Vec3::new(0.0, 4.0, 0.0);
        let (mut app, r, rect) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), part_pos);
        let ed = &mut app.ed;
        ed.game.doc.selection.clear();

        let part_pt = ed.game.cam.project(rect, part_pos).expect("part on screen");
        let hud_pt = Pos2::new(32.0, 24.0);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.input_options.max_click_dist = 24.0);
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            time += 0.02;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.02,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ed.viewport_ui(ui);
                    });
                egui::Area::new(egui::Id::new("test_hud_btn"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(Pos2::new(8.0, 8.0))
                    .show(ui.ctx(), |ui| {
                        let _ = ui.allocate_exact_size(egui::vec2(64.0, 32.0), egui::Sense::click());
                    });
            });
            out.textures_delta.clear();
        };

        let dev_id = egui::TouchDeviceId(1);
        run_frame(ed, vec![]);

        // Tap a HUD button and lift WITHOUT PointerGone (matching iOS/Android).
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::Start,
                    pos: hud_pt,
                    force: None,
                },
                egui::Event::PointerMoved(hud_pt),
                egui::Event::PointerButton {
                    pos: hud_pt,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::End,
                    pos: hud_pt,
                    force: None,
                },
                egui::Event::PointerButton {
                    pos: hud_pt,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        // Idle frame with stale hover still parked on the HUD button.
        run_frame(ed, vec![]);
        assert!(ed.game.doc.selection.is_empty());

        let yaw_before = ed.game.cam.yaw;
        let pitch_before = ed.game.cam.pitch;

        // First tap on the 3D part with 9dp thumb roll must NOT rotate camera
        // and MUST select the part on the very first tap.
        let rolled_pt = part_pt + egui::vec2(9.0, 0.0);
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::Start,
                    pos: part_pt,
                    force: None,
                },
                egui::Event::PointerMoved(part_pt),
                egui::Event::PointerButton {
                    pos: part_pt,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::Move,
                    pos: rolled_pt,
                    force: None,
                },
                egui::Event::PointerMoved(rolled_pt),
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch {
                    device_id: dev_id,
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::End,
                    pos: rolled_pt,
                    force: None,
                },
                egui::Event::PointerButton {
                    pos: rolled_pt,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        assert!(
            (ed.game.cam.yaw - yaw_before).abs() < 1e-6
                && (ed.game.cam.pitch - pitch_before).abs() < 1e-6,
            "9dp thumb roll during tap must not rotate camera"
        );
        assert_eq!(
            ed.game.doc.selection,
            vec![r],
            "first tap after HUD button press with slight thumb roll must select the part"
        );
    }

    #[test]
    fn mobile_closed_drawer_does_not_block_joystick_or_look_and_no_spurious_pinch() {
        struct SettingsGuard(Option<bool>, Option<bool>);
        impl Drop for SettingsGuard {
            fn drop(&mut self) {
                TEST_MOBILE_UI.with(|c| c.set(self.0));
                TEST_CLASSIC_THUMBSTICK.with(|c| c.set(self.1));
            }
        }
        let _guard = SettingsGuard(
            TEST_MOBILE_UI.with(|c| c.replace(Some(true))),
            TEST_CLASSIC_THUMBSTICK.with(|c| c.replace(Some(true))),
        );

        let (mut app, _r, _) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.game.doc.selection.clear();
        ed.mobile_ui.show_fly_pad = true;
        ed.start.visible = false;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(746.0, 343.0));
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        ctx.set_zoom_factor(0.76);
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            time += 0.016;
            // Match Android launch where `egui-winit` initializes `focused: false`
            // because `MainEvent::GainedFocus` fired before `egui_winit::State::new()`.
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.016,
                focused: false,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                ed.mobile_editor_ui(ui, &ctx);
            });
            out.textures_delta.clear();
        };

        // Warm up, then open and close an Order::Middle drawer (`Assets`).
        // Previously, `draw_edit_fly_pad` called `ctx.move_to_top` on all
        // `visible_layer_ids()`, resurrecting the closed drawer forever and
        // blocking the joystick, altitude pad, and single-finger look-around.
        run_frame(ed, vec![]);
        ed.mobile_ui.open_drawer = Some(crate::mobile_ui::MobileDrawer::Assets);
        run_frame(ed, vec![]);
        run_frame(ed, vec![]);
        ed.mobile_ui.open_drawer = None;
        for _ in 0..25 {
            run_frame(ed, vec![]);
        }

        let drawer_layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("mobile_drawer_sheet"));
        let drawer_still_visible = ctx.memory(|m| m.areas().visible_layer_ids().contains(&drawer_layer));
        assert!(
            !drawer_still_visible,
            "closed mobile_drawer_sheet must not stay resurrected in visible_layer_ids()"
        );

        let joy_rect = ed.mobile_ui.widget_rects.get("joystick").copied().unwrap_or(Rect::NOTHING);
        assert!(joy_rect.is_positive(), "classic joystick must be rendered");
        let dev = egui::TouchDeviceId(1);
        let joy0 = joy_rect.center();
        let look0 = Pos2::new(500.0, 170.0);

        // 1) Single finger on Classic Thumbstick drives fly_vec and stays static (no floating).
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(0), phase: egui::TouchPhase::Start, pos: joy0, force: None },
                egui::Event::PointerMoved(joy0),
                egui::Event::PointerButton { pos: joy0, button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(0), phase: egui::TouchPhase::Move, pos: joy0 + egui::vec2(0.0, -30.0), force: None },
                egui::Event::PointerMoved(joy0 + egui::vec2(0.0, -30.0)),
            ],
        );
        assert!(ed.mobile_ui.joystick_active, "classic joystick must activate after closing a drawer");
        assert!(ed.mobile_ui.fly_vec.z > 0.2, "pushing joystick up must drive forward fly_vec, got {:?}", ed.mobile_ui.fly_vec);
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(0), phase: egui::TouchPhase::End, pos: joy0 + egui::vec2(0.0, -30.0), force: None },
                egui::Event::PointerButton { pos: joy0 + egui::vec2(0.0, -30.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ],
        );

        // 2) Look finger first + joystick touch-down simultaneously must rotate camera
        //    and drive joystick without triggering two-finger pinch-zoom!
        let cam_pos_0 = ed.game.cam.pos;
        let yaw_0 = ed.game.cam.yaw;
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(1), phase: egui::TouchPhase::Start, pos: look0, force: None },
                egui::Event::PointerMoved(look0),
                egui::Event::PointerButton { pos: look0, button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(1), phase: egui::TouchPhase::Move, pos: look0 + egui::vec2(25.0, 0.0), force: None },
                egui::Event::PointerMoved(look0 + egui::vec2(25.0, 0.0)),
                egui::Event::Touch { device_id: dev, id: egui::TouchId(2), phase: egui::TouchPhase::Start, pos: joy0, force: None },
            ],
        );
        assert!(
            (ed.game.cam.pos - cam_pos_0).length() < 1e-4,
            "touching joystick while looking must not trigger pinch-zoom camera translation: {:?}",
            ed.game.cam.pos - cam_pos_0
        );
        assert!(
            (ed.game.cam.yaw - yaw_0).abs() > 1e-3,
            "look finger must rotate camera even on joystick touch-down frame"
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(1), phase: egui::TouchPhase::Move, pos: look0 + egui::vec2(60.0, 0.0), force: None },
                egui::Event::PointerMoved(look0 + egui::vec2(60.0, 0.0)),
                egui::Event::Touch { device_id: dev, id: egui::TouchId(2), phase: egui::TouchPhase::Move, pos: joy0 + egui::vec2(0.0, -30.0), force: None },
            ],
        );
        assert!(ed.mobile_ui.joystick_active && ed.mobile_ui.fly_vec.z > 0.2, "joystick must fly while looking");

        // 3) Window focus loss clears stuck touches in egui TouchState and mobile_ui.
        run_frame(ed, vec![egui::Event::WindowFocused(false)]);
        run_frame(ed, vec![egui::Event::WindowFocused(true)]);
        assert!(!ctx.input(|i| i.any_touches()), "WindowFocused(false) must clear stuck egui touch state");
        assert!(ed.mobile_ui.look_touch.is_none() && ed.mobile_ui.viewport_touches.is_empty());
    }

    #[test]
    fn mobile_terrain_drawer_close_clears_tool_and_touch_draw_paints_voxels() {
        struct SettingsGuard(Option<bool>);
        impl Drop for SettingsGuard {
            fn drop(&mut self) {
                TEST_MOBILE_UI.with(|c| c.set(self.0));
            }
        }
        let _guard = SettingsGuard(TEST_MOBILE_UI.with(|c| c.replace(Some(true))));

        let (mut app, _r, _) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.harness.no_plugins = false;
        ed.sync_native_builtins();
        assert!(
            ed.native_tool_loaded(crate::plugin_host::builtin_suite::TERRAIN_EDITOR_ID),
            "builtin Terrain Editor native plugin must be loaded for test"
        );
        ed.game.doc.selection.clear();
        ed.start.visible = false;
        ed.mobile_ui.show_fly_pad = true;
        ed.game.cam.pos = Vec3::new(0.0, 20.0, 24.0);
        ed.game.cam.pitch = -0.5;
        // Ensure a Terrain instance exists in Workspace (starts empty, `terrain_drawn` is None).
        let ws = ed.game.doc.workspace().expect("workspace");
        let terrain_ref = ed.terrain_ref().unwrap_or_else(|| {
            ed.game.doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Terrain"))
        });
        assert!(ed.game.terrain_drawn.is_none());

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(746.0, 343.0));
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            time += 0.016;
            // Match Android launch where `egui-winit` initializes `focused: false`
            // because `MainEvent::GainedFocus` fired before `egui_winit::State::new()`.
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.016,
                focused: false,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                ed.mobile_editor_ui(ui, &ctx);
            });
            out.textures_delta.clear();
        };

        // Open MobileDrawer::Terrain and activate Draw tool.
        ed.mobile_ui.open_drawer = Some(crate::mobile_ui::MobileDrawer::Terrain);
        ed.terrain_ed.tab = 1;
        ed.terrain_ed.tool = Some(crate::terrain_editor::Tool::Draw);
        run_frame(ed, vec![]);
        run_frame(ed, vec![]);

        // Touch-drag on open viewport area (left of the right-side Terrain drawer).
        let dev = egui::TouchDeviceId(1);
        let p0 = Pos2::new(260.0, 200.0);
        let p1 = Pos2::new(280.0, 205.0);
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(10), phase: egui::TouchPhase::Start, pos: p0, force: None },
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton { pos: p0, button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(10), phase: egui::TouchPhase::Move, pos: p1, force: None },
                egui::Event::PointerMoved(p1),
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(10), phase: egui::TouchPhase::End, pos: p1, force: None },
                egui::Event::PointerButton { pos: p1, button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ],
        );

        let committed_voxels = ed.terrain_voxels();
        assert!(
            committed_voxels.count() > 0,
            "touch Draw stroke must paint and commit non-empty SmoothGrid to Terrain ({terrain_ref:?}): tool={:?} hover={:?} stroke_active={} brushed={:?} drawn={:?} joy_zone={:?} alt_zone={:?} layer_at_p0={:?} vp_layer={:?}",
            ed.terrain_ed.tool,
            ed.terrain_ed.hover,
            ed.terrain_ed.stroke_active(),
            ed.game.terrain_brushed.as_ref().map(|(v, _, _)| v.count()),
            ed.game.terrain_drawn.as_ref().map(|(_, _, v)| v.count()),
            ed.mobile_ui.joystick_zone_rect,
            ed.mobile_ui.altitude_zone_rect,
            ctx.layer_id_at(p0),
            ed.hud.viewport_layer,
        );

        // Two-finger pinch while Terrain Draw is active must zoom the camera rather than getting blocked.
        let cam_before = ed.game.cam.pos;
        let a0 = Pos2::new(240.0, 140.0);
        let b0 = Pos2::new(340.0, 140.0);
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(20), phase: egui::TouchPhase::Start, pos: a0, force: None },
                egui::Event::Touch { device_id: dev, id: egui::TouchId(21), phase: egui::TouchPhase::Start, pos: b0, force: None },
                egui::Event::PointerMoved(a0),
                egui::Event::PointerButton { pos: a0, button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(20), phase: egui::TouchPhase::Move, pos: a0 + egui::vec2(-30.0, 0.0), force: None },
                egui::Event::Touch { device_id: dev, id: egui::TouchId(21), phase: egui::TouchPhase::Move, pos: b0 + egui::vec2(30.0, 0.0), force: None },
            ],
        );
        assert!(
            (ed.game.cam.pos - cam_before).length() > 1e-2,
            "2-finger pinch must still zoom camera while Terrain Draw tool is selected"
        );
        run_frame(
            ed,
            vec![
                egui::Event::Touch { device_id: dev, id: egui::TouchId(20), phase: egui::TouchPhase::End, pos: a0 + egui::vec2(-30.0, 0.0), force: None },
                egui::Event::Touch { device_id: dev, id: egui::TouchId(21), phase: egui::TouchPhase::End, pos: b0 + egui::vec2(30.0, 0.0), force: None },
                egui::Event::PointerButton { pos: a0 + egui::vec2(-30.0, 0.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ],
        );

        // Closing MobileDrawer::Terrain clears the active terrain tool immediately.
        ed.mobile_ui.open_drawer = None;
        run_frame(ed, vec![]);
        assert!(
            ed.terrain_ed.tool.is_none(),
            "closing MobileDrawer::Terrain must clear terrain_ed.tool so touch look resumes"
        );
    }

    #[test]
    fn mobile_server_view_gets_full_editor_hud_and_fly_pad() {
        struct SettingsGuard(Option<bool>);
        impl Drop for SettingsGuard {
            fn drop(&mut self) {
                TEST_MOBILE_UI.with(|c| c.set(self.0));
            }
        }
        let _guard = SettingsGuard(TEST_MOBILE_UI.with(|c| c.replace(Some(true))));

        let (mut app, _r, _) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.mobile_ui.show_fly_pad = true;
        ed.start.visible = false;

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(844.0, 390.0));
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor| {
            time += 0.016;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.016,
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                ed.mobile_editor_ui(ui, &ctx);
            });
            out.textures_delta.clear();
        };

        // Start Playtest -> joins Client and begins in Client view.
        ed.game.start_play_joined();
        assert!(ed.game.is_playing());
        assert!(ed.mobile_client_playing());
        assert!(!ed.mobile_server_editor());

        ed.mobile_ui.widget_rects.clear();
        run_frame(ed);
        assert!(
            !ed.mobile_ui.widget_rects.contains_key("tools"),
            "Client view must not render the edit tools bar"
        );
        assert_eq!(
            ed.mobile_ui.joystick_zone_rect,
            Rect::NOTHING,
            "Client view must not render the edit fly pad"
        );

        // Switch to Server view -> full mobile editor HUD + fly pad + eye toggle appear.
        ed.show_play_side(rustudio_engine::runtime::Side::Server);
        assert!(!ed.mobile_client_playing());
        assert!(ed.mobile_server_editor());

        ed.mobile_ui.widget_rects.clear();
        run_frame(ed);
        for wid in ["top_left", "tools", "play_pill", "top_right", "drawers", "view_cube"] {
            assert!(
                ed.mobile_ui.widget_rects.get(wid).is_some_and(|r| r.is_positive()),
                "Server view must render full editor HUD widget `{wid}`, got {:?}",
                ed.mobile_ui.widget_rects.get(wid)
            );
        }
        assert!(
            ed.mobile_ui.joystick_zone_rect.is_positive(),
            "Server view must render the edit fly joystick"
        );
        assert!(
            ed.mobile_ui.altitude_zone_rect.is_positive(),
            "Server view must render the edit altitude rocker"
        );
        let eye_layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("mobile_hud_eye_toggle"));
        assert!(
            ctx.memory(|m| m.areas().visible_layer_ids().contains(&eye_layer)),
            "Server view must render the bottom-right HUD eye toggle"
        );
        // Edit-only actions remain disabled while playing; live server tools stay enabled.
        assert!(!ed.is_mobile_action_enabled(rustudio_core::mobile_layout::MobileAction::CustomizeUi));
        assert!(!ed.is_mobile_action_enabled(rustudio_core::mobile_layout::MobileAction::DrawerAnim));
        assert!(ed.is_mobile_action_enabled(rustudio_core::mobile_layout::MobileAction::ToolMove));
        assert!(ed.is_mobile_action_enabled(rustudio_core::mobile_layout::MobileAction::DrawerExplorer));
        assert!(ed.is_mobile_action_enabled(rustudio_core::mobile_layout::MobileAction::DrawerTerrain));

        // Hiding HUD via eye button in Server view keeps the Stop/Switch pill reachable.
        ed.mobile_ui.hud_hidden = true;
        for _ in 0..25 {
            run_frame(ed);
        }
        let fallback_pill = egui::LayerId::new(egui::Order::Middle, egui::Id::new("mobile_play_top_pill"));
        assert!(
            ctx.memory(|m| m.areas().visible_layer_ids().contains(&fallback_pill)),
            "Server view must keep the Stop/Server-Client pill visible when HUD is hidden"
        );

        ed.stop_play();
        assert!(!ed.game.is_playing());
        assert!(!ed.mobile_server_editor());
        assert!(!ed.mobile_client_playing());
    }

    #[test]
    fn marquee_screen_grid_matches_bruteforce_across_models_attachments_and_camera_moves() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::math::rv3;

        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = rustudio_core::doc::Document::new_place();
        ed.game.scene = rustudio_render::scene::Scene::default();
        let ws = ed.game.doc.workspace().unwrap();
        // Create loose parts (including locked + behind camera), a multi-part Model,
        // and visible / hidden Attachments.
        let mut loose = Vec::new();
        for ix in -8..=8 {
            for iz in -8..=8 {
                let pos = Vec3::new(ix as f32 * 4.0, 2.0, iz as f32 * 4.0);
                let mut b = InstanceBuilder::new("Part")
                    .with_name(format!("P_{ix}_{iz}"))
                    .with_property("Size", Variant::Vector3(rv3(Vec3::splat(2.0))))
                    .with_property(
                        "CFrame",
                        Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                            rv3(pos),
                            rbx_dom_weak::types::Matrix3::identity(),
                        )),
                    );
                if ix == 0 && iz == 0 {
                    b = b.with_property("Locked", Variant::Bool(true));
                }
                loose.push(ed.game.doc.insert(ws, b));
            }
        }
        let model = ed.game.doc.insert(ws, InstanceBuilder::new("Model").with_name("RigModel"));
        for offset in [Vec3::new(-6.0, 4.0, -6.0), Vec3::new(2.0, 8.0, -2.0)] {
            ed.game.doc.insert(
                model,
                InstanceBuilder::new("Part")
                    .with_name("MP")
                    .with_property("Size", Variant::Vector3(rv3(Vec3::splat(2.0))))
                    .with_property(
                        "CFrame",
                        Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                            rv3(offset),
                            rbx_dom_weak::types::Matrix3::identity(),
                        )),
                    ),
            );
        }
        let host = loose[0];
        let vis_att = ed.game.doc.insert(
            host,
            InstanceBuilder::new("Attachment")
                .with_name("VisAtt")
                .with_property("Visible", Variant::Bool(true)),
        );
        let hid_att = ed.game.doc.insert(
            host,
            InstanceBuilder::new("Attachment")
                .with_name("HidAtt")
                .with_property("Visible", Variant::Bool(false)),
        );

        ed.game.scene.sync(&mut ed.game.doc);
        let rect = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(800.0, 600.0));
        ed.game.cam.pos = Vec3::new(0.0, 28.0, 48.0);
        ed.game.cam.focus = Vec3::ZERO;
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = -0.5;

        let brute_force = |ed: &Editor, rect: Rect, area: Rect, base: &[Ref]| -> rustc_hash::FxHashSet<Ref> {
            let vp = ed.game.cam.view_proj(rect);
            let mut out: rustc_hash::FxHashSet<Ref> = base.iter().copied().collect();
            for &(target, centre) in &ed.marquee_centres.targets {
                let clip = vp * centre.extend(1.0);
                if clip.w <= 1e-4 {
                    continue;
                }
                let ndc = clip.truncate() / clip.w;
                let pt = Pos2::new(
                    rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
                    rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
                );
                if area.contains(pt) {
                    out.insert(target);
                }
            }
            out
        };

        let boxes = [
            // Tiny box inside a single cell
            Rect::from_min_max(Pos2::new(480.0, 320.0), Pos2::new(505.0, 345.0)),
            // Medium box spanning interior + border cells
            Rect::from_min_max(Pos2::new(260.0, 140.0), Pos2::new(710.0, 490.0)),
            // Full viewport
            rect,
            // Extends outside viewport (tests offscreen overflow list)
            Rect::from_min_max(Pos2::new(20.0, 10.0), Pos2::new(1050.0, 720.0)),
        ];
        // First without base selection
        ed.marquee_base.clear();
        ed.marquee_centres.begin_drag(&ed.marquee_base);
        for area in boxes {
            let got: rustc_hash::FxHashSet<Ref> = ed.marquee_pick(rect, area).into_iter().collect();
            let want = brute_force(&ed, rect, area, &[]);
            assert_eq!(got, want, "grid pick mismatch for area {area:?}");
        }
        // Locked center part must be absent; visible Attachment present, hidden absent.
        let full_got: rustc_hash::FxHashSet<Ref> = ed.marquee_pick(rect, boxes[3]).into_iter().collect();
        assert!(full_got.contains(&model), "Model must be selectable by AABB centre");
        assert!(full_got.contains(&vis_att), "Visible Attachment must be selectable");
        assert!(!full_got.contains(&hid_att), "Hidden Attachment must be skipped when details off");

        // Camera-only journal mark must NOT rebuild world-space marquee centres.
        let gen_before = ed.marquee_centres.generation;
        if let Some(cam_ref) = ed.game.doc.dom.descendants_of(ws).find(|i| i.class == "Camera").map(|i| i.referent()) {
            ed.game.doc.set_prop_live(
                cam_ref,
                rustudio_core::doc::key("CFrame"),
                Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                    rv3(Vec3::new(2.0, 28.0, 48.0)),
                    rbx_dom_weak::types::Matrix3::identity(),
                )),
            );
        }
        let _ = ed.marquee_pick(rect, boxes[1]);
        assert_eq!(
            ed.marquee_centres.generation, gen_before,
            "camera-only journal marks must keep cached world-space marquee centres"
        );

        // Shift/Ctrl base extension preserves base items without duplicates.
        ed.marquee_base = vec![model, loose[1]];
        ed.marquee_centres.begin_drag(&ed.marquee_base);
        let picked = ed.marquee_pick(rect, boxes[1]);
        let unique: rustc_hash::FxHashSet<Ref> = picked.iter().copied().collect();
        assert_eq!(picked.len(), unique.len(), "marquee_pick must not emit duplicates");
        let want = brute_force(&ed, rect, boxes[1], &ed.marquee_base);
        assert_eq!(unique, want);

        // Live marquee update writes exact selection and skips redundant work when unchanged.
        ed.marquee_base.clear();
        ed.marquee_centres.begin_drag(&ed.marquee_base);
        ed.marquee_pick_live(rect, boxes[1]);
        let live_set: rustc_hash::FxHashSet<Ref> = ed.game.doc.selection.iter().copied().collect();
        assert_eq!(live_set, brute_force(&ed, rect, boxes[1], &[]));
    }

    #[test]
    fn mobile_unselected_fullscreen_screengui_does_not_block_look_joystick_or_altitude_hold() {
        use rbx_dom_weak::InstanceBuilder;
        struct SettingsGuard(Option<bool>);
        impl Drop for SettingsGuard {
            fn drop(&mut self) {
                TEST_MOBILE_UI.with(|c| c.set(self.0));
            }
        }
        let _guard = SettingsGuard(TEST_MOBILE_UI.with(|c| c.replace(Some(true))));

        let (mut app, _r, _) = scale_test_editor(Vec3::new(4.0, 4.0, 4.0), Vec3::new(0.0, 4.0, 0.0));
        let ed = &mut app.ed;
        ed.harness.no_plugins = false;
        ed.clean_view = false;
        ed.sync_native_builtins();
        ed.game.doc.selection.clear();
        ed.mobile_ui.show_fly_pad = true;
        ed.start.visible = false;

        // Add a full-screen painted Frame in StarterGui (common HUD overlay in places).
        let root = ed.game.doc.dom.root_ref();
        let sg = ed
            .game
            .doc
            .find_child(root, "StarterGui")
            .unwrap_or_else(|| ed.game.doc.dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui")));
        let screen_gui = ed.game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("HudGui"));
        let frame = ed.game.doc.dom.insert(
            screen_gui,
            InstanceBuilder::new("Frame")
                .with_name("FullOverlay")
                .with_property(
                    "Size",
                    Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                        rbx_dom_weak::types::UDim::new(1.0, 0),
                        rbx_dom_weak::types::UDim::new(1.0, 0),
                    )),
                )
                .with_property("BackgroundTransparency", Variant::Float32(0.5)),
        );

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(746.0, 343.0));
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            time += 0.016;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(time),
                predicted_dt: 0.016,
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                ed.mobile_editor_ui(ui, &ctx);
            });
            out.textures_delta.clear();
        };

        run_frame(ed, vec![]);
        run_frame(ed, vec![]);

        let alt_rect = ed.mobile_ui.widget_rects.get("altitude").copied().unwrap_or(Rect::NOTHING);
        let joy_rect = ed.mobile_ui.widget_rects.get("joystick").copied().unwrap_or(Rect::NOTHING);
        assert!(alt_rect.is_positive(), "altitude rocker must render");
        assert!(joy_rect.is_positive(), "joystick must render");

        let up_pos = Pos2::new(alt_rect.center().x, alt_rect.min.y + alt_rect.height() * 0.25);
        let look0 = Pos2::new(380.0, 170.0);
        assert!(
            ed.screen_gui_at(up_pos) == Some(frame),
            "test setup expects painted full-screen Frame under altitude button"
        );
        assert!(
            !ed.gui_gizmo_wants_pointer(rect, up_pos),
            "unselected ScreenGui must not claim pointer over camera/fly controls"
        );

        let dev = egui::TouchDeviceId(0);
        // 1) Web eframe sequence on Up button: pointerdown frame, then touchstart, then stationary hold frames.
        let cam_y0 = ed.game.cam.pos.y;
        run_frame(
            ed,
            vec![egui::Event::PointerButton {
                pos: up_pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: up_pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::Start,
                    pos: up_pos,
                    force: Some(1.0),
                },
            ],
        );
        for _ in 0..8 {
            run_frame(ed, vec![]);
        }
        assert!(
            ed.mobile_ui.fly_vec.y > 0.2,
            "holding Up over unselected ScreenGui must keep fly_vec.y positive, got {:?}",
            ed.mobile_ui.fly_vec
        );
        assert!(
            ed.game.cam.pos.y > cam_y0 + 0.5,
            "holding Up must continuously raise camera (before={cam_y0}, after={})",
            ed.game.cam.pos.y
        );
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: up_pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::End,
                    pos: up_pos,
                    force: None,
                },
            ],
        );
        run_frame(ed, vec![]);

        // 2) Single-finger camera look drag over the unselected full-screen Frame must rotate camera.
        let yaw0 = ed.game.cam.yaw;
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: look0,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::Start,
                    pos: look0,
                    force: Some(1.0),
                },
            ],
        );
        for step in 1..=5 {
            let p = look0 + egui::vec2(step as f32 * 16.0, 0.0);
            run_frame(
                ed,
                vec![
                    egui::Event::PointerMoved(p),
                    egui::Event::Touch {
                        device_id: dev,
                        id: egui::TouchId(2),
                        phase: egui::TouchPhase::Move,
                        pos: p,
                        force: Some(1.0),
                    },
                ],
            );
        }
        assert!(
            (ed.game.cam.yaw - yaw0).abs() > 0.05,
            "dragging over unselected ScreenGui must rotate camera (yaw0={yaw0}, yaw={})",
            ed.game.cam.yaw
        );
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: look0 + egui::vec2(80.0, 0.0),
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::End,
                    pos: look0 + egui::vec2(80.0, 0.0),
                    force: None,
                },
            ],
        );
        run_frame(ed, vec![]);

        // 3) Joystick drag over unselected full-screen Frame must drive fly_vec.z.
        let joy0 = joy_rect.center();
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: joy0,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(3),
                    phase: egui::TouchPhase::Start,
                    pos: joy0,
                    force: Some(1.0),
                },
            ],
        );
        let joy1 = joy0 + egui::vec2(0.0, -32.0);
        run_frame(
            ed,
            vec![
                egui::Event::PointerMoved(joy1),
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(3),
                    phase: egui::TouchPhase::Move,
                    pos: joy1,
                    force: Some(1.0),
                },
            ],
        );
        assert!(
            ed.mobile_ui.joystick_active && ed.mobile_ui.fly_vec.z > 0.2,
            "joystick over unselected ScreenGui must move forward, got active={} fly_vec={:?}",
            ed.mobile_ui.joystick_active,
            ed.mobile_ui.fly_vec
        );
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: joy1,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(3),
                    phase: egui::TouchPhase::End,
                    pos: joy1,
                    force: None,
                },
            ],
        );
        run_frame(ed, vec![]);

        // 4) Altitude hold still works even when the joystick widget is hidden.
        if let Some(w) = ed.mobile_ui.layout.widget_mut("joystick") {
            w.landscape.visible = false;
            w.portrait.visible = false;
        }
        run_frame(ed, vec![]);
        run_frame(
            ed,
            vec![
                egui::Event::PointerButton {
                    pos: up_pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: dev,
                    id: egui::TouchId(4),
                    phase: egui::TouchPhase::Start,
                    pos: up_pos,
                    force: Some(1.0),
                },
            ],
        );
        for _ in 0..4 {
            run_frame(ed, vec![]);
        }
        assert!(
            ed.mobile_ui.altitude_touch.is_some() && ed.mobile_ui.fly_vec.y > 0.2,
            "holding Up must still work when joystick is hidden, got alt_touch={:?} fly_vec={:?}",
            ed.mobile_ui.altitude_touch,
            ed.mobile_ui.fly_vec
        );

        // 5) Once the Frame IS selected, gui_gizmo_wants_pointer yields to GUI editing.
        ed.select(vec![frame]);
        run_frame(ed, vec![]);
        assert!(
            ed.gui_gizmo_wants_pointer(rect, look0),
            "selected ScreenGui must still claim pointer for GUI editing (ui_ed={} show_gui={} sg_shown={} layout={:?} sel={:?})",
            ed.native_tool_loaded(crate::plugin_host::builtin_suite::UI_EDITOR_ID),
            ed.ui.show_gui,
            ed.starter_gui_shown(),
            ed.game.gui.layout.get(&frame),
            ed.game.doc.selection,
        );
    }

    #[test]
    fn pick_selects_fully_transparent_thin_surface_gui_part() {
        use rbx_dom_weak::types::{CFrame, Enum, Matrix3, UDim, UDim2, Vector3};
        use rbx_dom_weak::InstanceBuilder;

        let (mut app, baseplate, _) =
            scale_test_editor(Vec3::new(512.0, 16.0, 512.0), Vec3::new(0.0, -8.0, 0.0));
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let model = ed.game.doc.insert(ws, InstanceBuilder::new("Model").with_name("Display Model"));
        let panel_cf = CFrame::new(
            Vector3::new(0.0, 1.5, 0.0),
            Matrix3::new(
                Vector3::new(-0.9978205, 0.0, 0.0659859),
                Vector3::new(0.0, 1.0, 0.0),
                Vector3::new(-0.0659859, 0.0, -0.9978206),
            ),
        );
        let part = ed.game.doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Panel")
                .with_property("Anchored", true)
                .with_property("CanCollide", false)
                .with_property("Transparency", 1.0_f32)
                .with_property("Size", Vector3::new(3.0, 3.0, 0.001))
                .with_property("CFrame", panel_cf),
        );
        for face in [2u32, 5u32] {
            let sg = ed.game.doc.insert(
                part,
                InstanceBuilder::new("SurfaceGui")
                    .with_name("SurfaceGui")
                    .with_property("Face", Enum::from_u32(face))
                    .with_property("LightInfluence", 1.0_f32),
            );
            ed.game.doc.insert(
                sg,
                InstanceBuilder::new("ImageLabel")
                    .with_name("ImageLabel")
                    .with_property("BackgroundTransparency", 1.0_f32)
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
        }

        // Camera facing the thin transparent part over the Baseplate behind it.
        ed.game.cam.pos = Vec3::new(0.0, 1.5, 6.0);
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = 0.0;
        ed.game.scene.sync(&mut ed.game.doc);

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let center = rect.center();

        // Clicking a SurfaceGui must not be intercepted as a 2D ScreenGui click.
        assert_eq!(ed.screen_gui_at(center), None);

        // Normal viewport pick selects the parent Model (Display Model), not the Baseplate behind it.
        assert_eq!(ed.pick(rect, center, false), Some(model));
        assert_ne!(ed.pick(rect, center, false), Some(baseplate));

        // Alt+Click (raw) selects the transparent thin Part itself.
        assert_eq!(ed.pick(rect, center, true), Some(part));

        // Hit-distance pick and Lock-tool pick also hit the transparent Part.
        let (hit_ref, hit_pos) = ed.pick_with_hit(rect, center, false).expect("should hit Display Model");
        assert_eq!(hit_ref, model);
        assert!(hit_pos.z.abs() < 0.05, "expected hit near z=0, got {hit_pos:?}");
        assert_eq!(ed.pick_lock_target(rect, center, true), Some(part));

        // Respecting Locked = true skips the part (Studio DraggerSchemaCore.getSelectableWithCache).
        ed.game.doc.set_prop_live(part, rbx_dom_weak::ustr("Locked"), Variant::Bool(true));
        ed.game.scene.sync(&mut ed.game.doc);
        assert_ne!(ed.pick(rect, center, false), Some(model));
        assert_eq!(ed.pick_lock_target(rect, center, true), Some(part));
    }
}
