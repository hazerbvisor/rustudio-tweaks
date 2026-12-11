//! Dragging parts in the 3D view with the Select (or Move) tool: Studio's
//! freeform drag, ported from its DraggerFramework (SelectDragger.rbxm,
//! Luau bytecode; docs/MECHANICS.md "Freeform drag parity") and checked against
//! 26 drags measured in an offline Studio (the `studio_*` tests below).
//!
//! - pressing on a part and dragging moves the selection; an unselected part
//!   is selected first;
//! - the selection's box (`DragBox`, SelectionInfo.computeInfo) is taken in
//!   the frame of one object's pivot: the only selected object, or for
//!   several the grabbed one (then re-centred on the box);
//! - with grid snap on, the grab point is rounded in the clicked face's
//!   surface frame (dispatchWorldClick.buildFreeformDragInfo);
//! - every move casts the mouse ray past the carried parts, builds the hit
//!   face's surface frame (DragHelper.getSurfaceMatrixForPrimitiveMesh,
//!   from Studio's getGeometry vertex / edge / face tables), rounds the hit
//!   on that frame's X and Z (computeDragSnapping; Shift turns snapping off
//!   while it's held), puts the grab point there and lifts the box so it
//!   rests on the surface (getDragTargetNew); the orientation is kept;
//! - over empty space the last surface's plane is extended
//!   (getSurfaceMatrixForSurfaceExtension); with no surface yet nothing moves;
//! - R turns 90° about the box axis nearest the surface normal under the
//!   mouse, T about the box axis nearest the camera's right vector
//!   (updateTiltRotateNew);
//! - Join Surfaces: on release each carried part is welded to every part it
//!   now touches face to face (JointPairs: a `Weld` parented to the moved
//!   part, C0 / C1 at the moved face's centre);
//! - one undo step per drag (joints included).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use egui::{Pos2, Rect};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use crate::app::Editor;
use rustudio_core::math::{Ray, Xform};
use rustudio_physics::ik::IkDragger;
use rustudio_render::render::MeshKind;

/// Shared handle to an active Studio IK solver session (`rustudio_physics::ik::IkDragger`),
/// allowing `PartDrag` / `GizmoDrag` to stay `Clone + Debug`.
#[derive(Clone)]
pub struct IkSession(pub Arc<Mutex<IkDragger>>);

impl std::fmt::Debug for IkSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IkSession(..)")
    }
}

impl IkSession {
    pub fn new(ik: IkDragger) -> Self {
        Self(Arc::new(Mutex::new(ik)))
    }
}

/// Visual classification of a face highlighted by Join Surfaces (`Colors.*Joint`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointVisualKind {
    /// White (`Weld` / `Snap` / `Glue`).
    Weld,
    /// Blue (`Rotate` / `RotateV` / `RotateP`).
    Rotating,
    /// Red (invalid joint: Ball/Sphere, Cylinder curved side, or Humanoid ancestor).
    Invalid,
}

/// One highlighted face polygon during a drag with Join Surfaces enabled.
#[derive(Clone, Debug)]
pub struct JointHighlight {
    pub verts: Vec<Vec3>,
    pub kind: JointVisualKind,
}

/// One pending surface joint to create on drag release.
#[derive(Clone, Debug)]
pub struct PendingJoint {
    pub class: &'static str,
    pub parent: Ref,
    pub p0: Ref,
    pub p1: Ref,
    pub c0: Xform,
    pub c1: Xform,
}

/// Result of `Editor::compute_joint_preview` (Studio `JointPairs.new`).
#[derive(Clone, Debug, Default)]
pub struct JointPreview {
    pub pending: Vec<PendingJoint>,
    pub highlights: Vec<JointHighlight>,
}

/// Saved outsider `Motor6D` state so Geometric/Scale drags preserve it and fix up C0/C1 on commit.
#[derive(Clone, Debug)]
pub struct Motor6dFixup {
    pub joint: Ref,
    /// True if `Part0` was dragged (update `C0`), false if `Part1` was dragged (update `C1`).
    pub part0_dragged: bool,
    pub dragged_part: Ref,
    pub orig_part_cf: Xform,
    pub orig_joint_c: Xform,
    pub orig_prop: Variant,
}

/// Outsider joints prepared at drag start (`PartMover._prepareJoints`).
#[derive(Clone, Debug, Default)]
pub struct PreparedDragJoints {
    /// Outsider `JointInstance`s temporarily moved to document limbo on Geometric/Scale drag start.
    pub broken: Vec<(Ref, Ref)>,
    /// Outsider `Motor6D`s kept alive and fixed up on commit.
    pub motor6ds: Vec<Motor6dFixup>,
    /// Pairs already rigidly connected (e.g. `WeldConstraint`, `Motor6D`, or Physical-mode joints)
    /// so Join Surfaces does not create duplicate welds.
    pub already_connected: HashSet<(Ref, Ref)>,
    /// Cached rigid assembly (`PartMover._rootPartSet`) for Join Surfaces previews during
    /// this drag so we don't scan the entire DOM on every drag frame.
    pub same_assembly: Option<std::rc::Rc<HashSet<Ref>>>,
}

/// One available soft-snap stop along a Move or Scale handle axis (`getSoftSnaps`).
#[derive(Clone, Copy, Debug)]
pub struct AxisSoftSnap {
    pub distance: f32,
    pub point: Vec3,
}

/// Studio `SoftSnapper` state for Move and Scale handles.
#[derive(Clone, Debug, Default)]
pub struct SoftSnapper {
    pub snaps: Vec<AxisSoftSnap>,
    pub active: Option<usize>,
}

impl SoftSnapper {
    pub fn clear(&mut self) {
        self.snaps.clear();
        self.active = None;
    }

    /// Studio `SoftSnapper.updateCurrentSnap(raw_delta, grid_snap_delta)`:
    /// returns the snapped axis distance if a soft snap is within threshold and beats grid snap.
    pub fn update_current_snap(
        &mut self,
        raw_delta: f32,
        grid_snap_delta: Option<f32>,
        grid_size: Option<f32>,
        cam_pos: Vec3,
        cam_fwd: Vec3,
        fov_deg: f32,
    ) -> Option<f32> {
        if self.snaps.is_empty() {
            self.active = None;
            return None;
        }
        let (best_idx, best_err) = self
            .snaps
            .iter()
            .enumerate()
            .map(|(i, s)| (i, (s.distance - raw_delta).abs()))
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        let snap = self.snaps[best_idx];
        let margin_factor = crate::studio_settings::studio(
            "DraggerSoftSnapMarginFactor",
            rustudio_core::mech::SOFT_SNAP_MARGIN as f64,
        ) as f32;
        if margin_factor <= 0.0 {
            self.active = None;
            return None;
        }
        let threshold = if let Some(g) = grid_size.filter(|&g| g > 0.0) {
            0.5 * g * margin_factor
        } else {
            0.4 * handle_scale_at(snap.point, cam_pos, cam_fwd, fov_deg) * margin_factor
        };
        if best_err > threshold {
            self.active = None;
            return None;
        }
        if let Some(gd) = grid_snap_delta {
            if best_err >= gd + 0.01 {
                self.active = None;
                return None;
            }
        }
        self.active = Some(best_idx);
        Some(snap.distance)
    }
}

/// Studio's `DraggerContext:getHandleScale(point)`: world units per handle scale unit at `point`.
pub(crate) fn handle_scale_at(point: Vec3, cam_pos: Vec3, cam_fwd: Vec3, fov_deg: f32) -> f32 {
    let depth = (point - cam_pos).dot(cam_fwd).max(0.1);
    0.05 * depth * fov_deg.to_radians().sin().max(0.05)
}

#[derive(Clone)]
pub struct PartDrag {
    undo_parts: Option<Vec<(Ref, Xform)>>,
    undo_pivots: Option<Vec<PivotSnapshot>>,
    pivots: Vec<PivotSnapshot>,
    /// The part under the cursor when the drag began.
    grabbed: Ref,
    free: FreeDrag,
    /// Every part carried, with where it started.
    parts: Vec<(Ref, Xform)>,
    /// Their CFrame values as they were (undo puts these exact values back).
    originals: Vec<(Ref, Variant)>,
    carried: HashSet<Ref>,
    /// The last pointer position (R / T re-run the drag from it).
    last: Option<(Rect, Pos2)>,
    /// Shift held: grid snapping is off while dragging (shouldGridSnap).
    pub shift: bool,
    /// Alt held: Align Dragged Objects is off while dragging
    /// (FreeformDragger._shouldAlignDraggedObjects).
    pub alt: bool,
    pub moved: bool,
    /// Physical mode (DraggerMovementMode.Physical): Studio IK camera-plane drag.
    physical: Option<PhysFreeDrag>,
    /// Outsider joints broken / tracked at drag start (`PartMover._prepareJoints`).
    prepared_joints: PreparedDragJoints,
    /// Live Join Surfaces face highlights during drag.
    pub joint_highlights: Vec<JointHighlight>,
    /// Live Freeform Snap-to-Parts alignment guide segments (`TargetSoftSnapView`).
    pub soft_snap_lines: Vec<(Vec3, Vec3)>,
    /// Per-chunk cached solid terrain triangles for exact surface raycasts during the drag.
    terrain_tris: HashMap<[i32; 3], Vec<[Vec3; 3]>>,
}

/// FreeformDragger._updatePhysical: the grab point and Studio IK dragger session.
#[derive(Clone, Debug)]
struct PhysFreeDrag {
    grab: Vec3,
    ik: IkSession,
    /// Cached original CFrames for any part that moves during IK (including pushed mechanisms).
    originals: HashMap<Ref, Variant>,
}

/// Half the extent of a box (rotation `xf.rot`, `size`) along unit `n`.
fn half_extent(xf: &Xform, size: Vec3, n: Vec3) -> f32 {
    (0..3)
        .map(|i| n.dot(xf.rot.col(i)).abs() * size[i] * 0.5)
        .sum()
}

/// Studio's grid rounding (`math.floor(x / grid + 0.5) * grid`, evaluated in
/// f64 to match Luau's double precision and avoid f32 tie-breaking drift).
fn round_grid(x: f32, grid: f32) -> f32 {
    let g = grid as f64;
    (((x as f64) / g + 0.5).floor() * g) as f32
}

// ------------------------------------------------------------ geometry

/// A part as the dragger sees it: its CFrame, Size and shape.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Solid {
    pub xf: Xform,
    pub size: Vec3,
    pub kind: MeshKind,
}

/// One face of [`Geometry`]: a point on it, its outward normal, its edge
/// direction (getGeometry's `direction`) and its vertices, counter-clockwise
/// about the normal. `id` is the Enum.NormalId of the surface (Right 0, Top 1,
/// Back 2, Left 3, Bottom 4, Front 5).
#[derive(Clone, Debug)]
pub(crate) struct GFace {
    pub point: Vec3,
    pub normal: Vec3,
    pub dir: Vec3,
    pub verts: Vec<Vec3>,
    pub id: u8,
}

/// DraggerFramework.Utility.getGeometry: world vertices, edges and faces.
/// Blocks, balls and cylinders use the box tables; wedges their own.
/// (Corner wedges and meshes are treated as their box here.)
#[derive(Clone, Debug)]
pub(crate) struct Geometry {
    pub verts: Vec<Vec3>,
    pub edges: Vec<(usize, usize)>,
    pub faces: Vec<GFace>,
}

impl Solid {
    pub fn geometry(&self) -> Geometry {
        let h = self.size * 0.5;
        let (r, u, b) = (self.xf.rot.col(0), self.xf.rot.col(1), self.xf.rot.col(2));
        let p = self.xf.pos;
        let v = |x: f32, y: f32, z: f32| p + r * (x * h.x) + u * (y * h.y) + b * (z * h.z);
        // Studio's tables are 1-based; these are the same lists, 0-based.
        if self.kind == MeshKind::Wedge {
            let verts = vec![
                v(1., 1., 1.), v(-1., 1., 1.), v(1., -1., 1.),
                v(1., -1., -1.), v(-1., -1., 1.), v(-1., -1., -1.),
            ];
            let edges = vec![(0, 1), (0, 3), (1, 5), (2, 3), (4, 5), (2, 4), (3, 5), (0, 2), (1, 4)];
            let slope = (b * -h.y + u * h.z).normalize_or(u);
            let f = |pt: usize, n: Vec3, d: Vec3, idx: &[usize], id: u8| GFace {
                point: verts[pt], normal: n, dir: d,
                verts: idx.iter().map(|i| verts[*i]).collect(), id,
            };
            let faces = vec![
                f(0, r, b, &[3, 0, 2], 0),
                f(1, -r, b, &[1, 5, 4], 3),
                f(2, -u, r, &[4, 5, 3, 2], 4),
                f(0, b, r, &[0, 1, 4, 2], 2),
                f(1, slope, slope.cross(r), &[1, 0, 3, 5], 5),
            ];
            return Geometry { verts, edges, faces };
        }
        if self.kind == MeshKind::CornerWedge {
            // Studio getGeometry.txt CornerWedge tables (apex at +X, +Y, -Z).
            let verts = vec![
                v(1., 1., -1.),
                v(1., -1., 1.),
                v(1., -1., -1.),
                v(-1., -1., 1.),
                v(-1., -1., -1.),
            ];
            let edges = vec![(0, 1), (0, 2), (0, 3), (0, 4), (1, 2), (1, 3), (2, 4), (3, 4)];
            let back_slope = (b * h.y + u * h.z).normalize_or(u);
            let left_slope = (-r * h.y + u * h.x).normalize_or(u);
            let f = |pt: usize, n: Vec3, d: Vec3, idx: &[usize], id: u8| GFace {
                point: verts[pt], normal: n, dir: d,
                verts: idx.iter().map(|i| verts[*i]).collect(), id,
            };
            let faces = vec![
                f(0, r, b, &[0, 1, 2], 0),
                f(0, -b, r, &[0, 2, 4], 5),
                f(2, -u, r, &[3, 4, 2, 1], 4),
                f(0, back_slope, r, &[0, 3, 1], 2),
                f(0, left_slope, b, &[0, 4, 3], 3),
            ];
            return Geometry { verts, edges, faces };
        }
        let verts = vec![
            v(1., 1., 1.), v(1., 1., -1.), v(-1., 1., 1.), v(-1., 1., -1.),
            v(1., -1., 1.), v(1., -1., -1.), v(-1., -1., 1.), v(-1., -1., -1.),
        ];
        let edges = vec![
            (0, 1), (2, 3), (0, 2), (1, 3), (4, 5), (6, 7), (4, 6), (5, 7), (0, 4), (1, 5), (2, 6), (3, 7),
        ];
        let f = |pt: usize, n: Vec3, d: Vec3, idx: &[usize], id: u8| GFace {
            point: verts[pt], normal: n, dir: d,
            verts: idx.iter().map(|i| verts[*i]).collect(), id,
        };
        let faces = vec![
            f(0, r, b, &[4, 5, 1, 0], 0),
            f(2, -r, b, &[2, 3, 7, 6], 3),
            f(0, u, r, &[0, 1, 3, 2], 1),
            f(4, -u, r, &[6, 7, 5, 4], 4),
            f(0, b, r, &[0, 2, 6, 4], 2),
            f(1, -b, r, &[5, 7, 3, 1], 5),
        ];
        Geometry { verts, edges, faces }
    }

    /// Where `ray` enters this solid: (distance, surface normal). A ray that
    /// starts inside doesn't hit (WorldRoot:Raycast).
    pub fn raycast(&self, ray: &Ray) -> Option<(f32, Vec3)> {
        match self.kind {
            MeshKind::Ball => {
                return rustudio_physics::query_shapes::ray_part(
                    &self.xf,
                    self.size,
                    rustudio_physics::query_shapes::BALL,
                    ray.origin,
                    ray.dir,
                );
            }
            MeshKind::Cylinder => {
                return rustudio_physics::query_shapes::ray_part(
                    &self.xf,
                    self.size,
                    rustudio_physics::query_shapes::CYLINDER,
                    ray.origin,
                    ray.dir,
                );
            }
            MeshKind::Wedge | MeshKind::CornerWedge => {}
            _ => {
                let t = ray.enter_obb(&self.xf, self.size)?;
                let inv = self.xf.rot.transpose();
                let local = inv * (ray.origin - self.xf.pos) + (inv * ray.dir) * t;
                let half = self.size * 0.5;
                let i = (0..3)
                    .max_by(|a, b| (local[*a].abs() / half[*a].max(1e-6)).total_cmp(&(local[*b].abs() / half[*b].max(1e-6))))
                    .unwrap_or(1);
                let n = self.xf.rot.col(i) * local[i].signum();
                return Some((t, n));
            }
        }
        // Convex: clip the ray against every face plane.
        let g = self.geometry();
        let (mut tmin, mut tmax, mut best) = (f32::NEG_INFINITY, f32::INFINITY, None);
        for f in &g.faces {
            let dn = ray.dir.dot(f.normal);
            let dist = (f.point - ray.origin).dot(f.normal);
            if dn.abs() < 1e-9 {
                if dist < 0.0 {
                    return None;
                }
                continue;
            }
            let t = dist / dn;
            if dn < 0.0 {
                if t > tmin {
                    tmin = t;
                    best = Some(f.normal);
                }
            } else {
                tmax = tmax.min(t);
            }
        }
        (tmin <= tmax && tmin > 0.0).then_some(())?;
        Some((tmin, best?))
    }
}

/// DragHelper.findClosestBasis: a frame around `n` from the world axis least
/// aligned with it (used when no edge gives one).
fn closest_basis(n: Vec3) -> (Vec3, Vec3) {
    let axes = [Vec3::X, Vec3::Y, Vec3::Z, -Vec3::X, -Vec3::Y, -Vec3::Z];
    let mut best = (Vec3::X, f32::INFINITY);
    for a in axes {
        let d = a.dot(n).abs();
        if d < best.1 {
            best = (a, d);
        }
    }
    let mut z = best.0.cross(n);
    if z.length() < 1e-5 {
        z = if n.x.abs() > 0.9 { Vec3::Y } else { Vec3::X };
    }
    let z = z.normalize();
    (n.cross(z), z)
}

/// DragHelper.getSurfaceMatrixForPrimitiveMesh: the surface frame of the
/// face hit at `hit` (raycast normal `n`). Its origin is the end of the edge
/// whose line passes nearest the hit (any edge not above the face's plane),
/// Y is the normal, Z the edge direction and X = n × edge
/// (buildSurfaceMatrix: CFrame.fromMatrix(origin, -(edge × n), n)).
pub(crate) fn surface_matrix(g: &Geometry, hit: Vec3, n: Vec3) -> Xform {
    let face = g
        .faces
        .iter()
        .fold(None::<(&GFace, f32)>, |best, f| {
            let d = (hit - f.point).dot(f.normal).abs();
            match best {
                Some((_, bd)) if !(d < bd) => best,
                _ => Some((f, d)),
            }
        })
        .map(|(f, _)| f);
    let mut best: Option<(usize, usize, f32)> = None;
    if let Some(face) = face {
        for &(a, b) in &g.edges {
            let (pa, pb) = (g.verts[a], g.verts[b]);
            if (pa - face.point).dot(n) < 0.001 && (pb - face.point).dot(n) < 0.001 {
                let dir = (pb - pa).normalize_or_zero();
                let c = pa + dir * (hit - pa).dot(dir);
                let d = (hit - c).length();
                if best.is_none_or(|(_, _, bd)| d < bd) {
                    best = Some((a, b, d));
                }
            }
        }
    }
    if let Some((a, b, _)) = best {
        let (pa, pb) = (g.verts[a], g.verts[b]);
        let origin = if (pa - hit).length() < (pb - hit).length() { pa } else { pb };
        let edge = (pb - pa).normalize_or_zero();
        let x = n.cross(edge);
        if x.length() > 1e-5 {
            let x = x.normalize();
            return Xform { pos: origin, rot: Mat3::from_cols(x, n, x.cross(n)) };
        }
    }
    let (x, z) = closest_basis(n);
    Xform { pos: n * hit.dot(n), rot: Mat3::from_cols(x, n, z) }
}

/// The selection's box (SelectionInfo.getLocalBoundingBox): a basis frame,
/// the box centre's offset in it and the box size in it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DragBox {
    pub basis: Xform,
    pub offset: Vec3,
    pub size: Vec3,
}

impl DragBox {
    /// SelectionInfo.computeInfo: the parts' boxes in `basis`; with more than
    /// one selected object (`objects != 1`) the basis moves to the box centre.
    pub fn new(basis: Xform, parts: &[(Xform, Vec3)], objects: usize) -> DragBox {
        let inv = basis.rot.transpose();
        let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for (xf, size) in parts {
            let c = inv * (xf.pos - basis.pos);
            let r = inv * xf.rot;
            let half = (r.col(0).abs() * size.x + r.col(1).abs() * size.y + r.col(2).abs() * size.z) * 0.5;
            lo = lo.min(c - half);
            hi = hi.max(c + half);
        }
        if !lo.is_finite() {
            return DragBox { basis, offset: Vec3::ZERO, size: Vec3::ZERO };
        }
        let (offset, size) = ((lo + hi) * 0.5, hi - lo);
        if objects != 1 {
            return DragBox { basis: Xform { pos: basis.apply(offset), rot: basis.rot }, offset: Vec3::ZERO, size };
        }
        DragBox { basis, offset, size }
    }
}

/// Rounds a matrix of quarter turns to exact 0 / ±1 (Utility.roundRotation).
fn round_rotation(m: Mat3) -> Mat3 {
    let r = |v: Vec3| Vec3::new(v.x.round(), v.y.round(), v.z.round());
    Mat3::from_cols(r(m.x_axis), r(m.y_axis), r(m.z_axis))
}

/// DragHelper.getSurfaceSnapForPartTreatedAsBox (Use Bounding Boxes): the
/// surface frame of `s` as its box (ExtentsCFrame / ExtentsSize). The face
/// is the box axis most aligned with the hit normal; the hit is projected
/// onto it; the origin is the face corner in the hit's quadrant and Z runs
/// along the nearer of the two edges there. Returns (projected hit, frame).
pub(crate) fn surface_matrix_box(s: &Solid, hit: Vec3, n: Vec3) -> (Vec3, Xform) {
    let axes = [s.xf.rot.col(0), s.xf.rot.col(1), s.xf.rot.col(2)];
    let half = s.size * 0.5;
    let (mut i, mut sign, mut best) = (0usize, 1.0f32, f32::NEG_INFINITY);
    for (k, a) in axes.iter().enumerate() {
        let d = a.dot(n);
        if d.abs() > best {
            best = d.abs();
            i = k;
            sign = if d >= 0.0 { 1.0 } else { -1.0 };
        }
    }
    let normal = axes[i] * sign;
    let centre = s.xf.pos + normal * half[i];
    let (j, k) = ((i + 1) % 3, (i + 2) % 3);
    let (u, v, hu, hv) = (axes[j], axes[k], half[j], half[k]);
    let d = hit - centre;
    let (a, b) = (d.dot(u), d.dot(v));
    let projected = centre + u * a + v * b;
    let (ca, cb) = (a.clamp(-hu, hu), b.clamp(-hv, hv));
    let corner = centre + u * if ca >= 0.0 { hu } else { -hu } + v * if cb >= 0.0 { hv } else { -hv };
    let edge = if hu - ca.abs() <= hv - cb.abs() { v } else { u };
    let x = normal.cross(edge).normalize_or_zero();
    (projected, Xform { pos: corner, rot: Mat3::from_cols(x, normal, x.cross(normal)) })
}

/// DragHelper.getSizeInSurface: the target part's extent along the surface
/// frame's X and Z (the box's projected size; Y is 0).
pub(crate) fn size_in_surface(s: &Solid, m: &Xform) -> glam::Vec2 {
    let r = m.rot.transpose() * s.xf.rot;
    let row = |i: usize| (0..3).map(|c| (s.size[c] * r.col(c)[i]).abs()).sum::<f32>();
    glam::Vec2::new(row(0), row(2))
}

/// Utility.snapRotationToPrimaryDirection (Align Dragged Objects): turns a
/// rotation to the nearest one whose axes lie on ±X / ±Y / ±Z. The axis
/// with the largest component snaps first, then the next; the third
/// follows from their cross product.
pub(crate) fn snap_rotation_to_primary(m: Mat3) -> Mat3 {
    fn largest(v: Vec3) -> f32 {
        v.x.abs().max(v.y.abs()).max(v.z.abs())
    }
    fn snap(v: Vec3) -> Vec3 {
        let mut best = (v, f32::NEG_INFINITY);
        for a in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
            let d = v.dot(a);
            if best.1 < d {
                best = (a, d);
            }
        }
        best.0
    }
    fn safe_cross(a: Vec3, b: Vec3) -> Vec3 {
        let mut c = a.cross(b);
        if c.length() < 1e-6 {
            c = a.cross(if a.x.abs() < 0.99 { Vec3::X } else { Vec3::Y });
        }
        c.normalize()
    }
    let (mut r, mut u, b) = (m.col(0), m.col(1), m.col(2));
    let (lr, lu, lb) = (largest(r), largest(u), largest(b));
    if lu < lr && lb < lr {
        r = snap(r);
        if lb < lu {
            u = snap(u);
        } else {
            u = safe_cross(snap(b), r);
        }
    } else if lb < lu {
        u = snap(u);
        if lb < lr {
            r = snap(r);
        } else {
            r = safe_cross(u, snap(b));
        }
    } else {
        let bb = snap(b);
        if lu < lr {
            r = snap(r);
            u = safe_cross(bb, r);
        } else {
            u = snap(u);
            r = safe_cross(u, bb);
        }
    }
    Mat3::from_cols(r, u, r.cross(u))
}

/// The surface a drag rests on: the hit (projected onto the box face with
/// Use Bounding Boxes), its frame, and the target part's size in that frame
/// (None over empty space: getSurfaceMatrixForSurfaceExtension).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Surf {
    pub hit: Vec3,
    pub m: Xform,
    pub tsize: Option<glam::Vec2>,
}

/// The settings a free drag's target depends on (DraggerContext:
/// shouldGridSnap / shouldAlignDraggedObjects / shouldPartSnap).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DragOpts {
    pub grid: Option<f32>,
    /// Align Dragged Objects (and Alt not held).
    pub align: bool,
    /// Snap to Parts: the camera (position, forward, vertical FOV in degrees)
    /// that sets the soft-snap distance.
    pub soft: Option<(Vec3, Vec3, f32)>,
}

/// DragHelper.softSnapIntervals: of the selection's two edges and centre
/// (`c` ± `hs`) and the target's (`t` ± `ht`), the closest pair: (offset, line).
fn soft_snap_interval(c: f32, hs: f32, t: f32, ht: f32) -> (f32, f32) {
    let mut best = (f32::INFINITY, 0.0);
    for i in [-1.0f32, 0.0, 1.0] {
        let a = c + i * hs;
        for j in [-1.0f32, 0.0, 1.0] {
            let b = t + j * ht;
            let d = a - b;
            if d.abs() < best.0.abs() {
                best = (d, b);
            }
        }
    }
    best
}

/// DragHelper.chooseBetterSnap: apply whichever of grid snap or soft snap
/// moves less (grid on a tie within 0.01), returning `(snapped_val, used_soft)`.
fn apply_snap_used(v: f32, grid: Option<f32>, soft: Option<f32>) -> (f32, bool) {
    match (grid, soft) {
        (Some(g), Some(s)) => {
            let r = round_grid(v, g);
            let gd = r - v;
            if (gd.abs() - s.abs()).abs() < 0.01 || gd.abs() < s.abs() {
                (r, false)
            } else {
                (v + s, true)
            }
        }
        (Some(g), None) => (round_grid(v, g), false),
        (None, Some(s)) => (v + s, true),
        (None, None) => (v, false),
    }
}

/// The state of one freeform drag (FreeformDragger + DragHelper), free of
/// the editor so tests can run it on Studio's numbers.
#[derive(Clone, Debug)]
pub(crate) struct FreeDrag {
    pub bbox: DragBox,
    /// The grab point in the box's basis (`draggedPoint`).
    pub dragged: Vec3,
    /// R / T quarter turns, in the basis (`tiltRotate`).
    pub tilt: Mat3,
    /// The last surface frame (`lastTargetMat`).
    pub last_target: Option<Xform>,
    /// Use Bounding Boxes: target parts are treated as their boxes.
    pub use_bbox: bool,
}

/// What a free-drag raycast hit: either a BasePart `Solid` or a generic surface
/// (such as Workspace `Terrain`) with world point and unit normal.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DragHit {
    Solid(Vec3, Vec3, Solid),
    Surface(Vec3, Vec3),
}

impl FreeDrag {
    /// `click` is where the press hit the clicked part, `clicked` that part's
    /// surface frame there (rounded on it when grid snap is on). With Use
    /// Bounding Boxes the grab point is the click put on the box face
    /// (dispatchWorldClick.buildFreeformDragInfo).
    pub fn begin(bbox: DragBox, click: Vec3, clicked: Option<Xform>, grid: Option<f32>, use_bbox: bool) -> FreeDrag {
        let mut grab = click;
        if let Some(m) = clicked {
            let l = m.rot.transpose() * (click - m.pos);
            let (mut x, mut z) = (l.x, l.z);
            if let Some(g) = grid {
                x = round_grid(x, g);
                z = round_grid(z, g);
            }
            if use_bbox {
                grab = m.apply(Vec3::new(x, 0.0, z));
            } else if grid.is_some() {
                grab = m.apply(Vec3::new(x, l.y, z));
            }
        }
        let dragged = bbox.basis.rot.transpose() * (grab - bbox.basis.pos);
        FreeDrag { bbox, dragged, tilt: Mat3::IDENTITY, last_target: None, use_bbox }
    }

    /// The surface under `ray`: the nearest hit (point, normal, solid), else
    /// the last surface's plane extended. None: nothing to drag onto.
    pub fn surface(&self, ray: &Ray, hit: Option<(Vec3, Vec3, Solid)>) -> Option<Surf> {
        self.surface_hit(ray, hit.map(|(p, n, s)| DragHit::Solid(p, n, s)))
    }

    /// Generalized surface under `ray`: either a BasePart `Solid` or a generic
    /// surface (Terrain), falling back to the last surface's plane extended.
    pub fn surface_hit(&self, ray: &Ray, hit: Option<DragHit>) -> Option<Surf> {
        match hit {
            Some(DragHit::Solid(p, n, s)) => {
                let (hit, m) = if self.use_bbox { surface_matrix_box(&s, p, n) } else { (p, surface_matrix(&s.geometry(), p, n)) };
                // Studio DragHelper only soft-snaps against Polygon faces (not Ball or
                // curved Cylinder sides when Use Bounding Boxes is off).
                let is_polygon_target = self.use_bbox
                    || match s.kind {
                        MeshKind::Ball => false,
                        MeshKind::Cylinder => s.xf.rot.col(0).dot(n).abs() > 0.99,
                        _ => true,
                    };
                let tsize = is_polygon_target.then(|| size_in_surface(&s, &m));
                return Some(Surf { hit, m, tsize });
            }
            Some(DragHit::Surface(p, n)) => {
                let n = n.normalize_or_zero();
                let n = if n.length_squared() > 1e-6 { n } else { Vec3::Y };
                let (x, z) = closest_basis(n);
                // Project the world origin onto the hit plane so `hit - m.pos`
                // measures world coordinates along the surface axes and snaps
                // cleanly to the grid (instead of `m.pos == p` giving 0).
                let m = Xform { pos: n * p.dot(n), rot: Mat3::from_cols(x, n, z) };
                return Some(Surf { hit: p, m, tsize: None });
            }
            None => {}
        }
        let m = self.last_target?;
        let up = m.rot.col(1);
        let dn = ray.dir.dot(up);
        if dn.abs() < 1e-9 {
            return None;
        }
        let t = (m.pos - ray.origin).dot(up) / dn;
        (t.is_finite() && t > 0.0).then(|| Surf { hit: ray.at(t), m, tsize: None })
    }

    /// The selection's rotation relative to surface `m` (getDragTargetNew's
    /// R7): Align Dragged Objects snaps it to the surface's axes.
    fn relative_rotation(&self, m: &Xform, align: bool) -> Mat3 {
        let r = m.rot.transpose() * self.bbox.basis.rot;
        if align { snap_rotation_to_primary(r) } else { r }
    }

    /// DragHelper.getDragTargetNew: the transform that carries the selection
    /// from where it started to rest on the surface under the mouse
    /// (`mainCFrame * basis⁻¹`).
    pub fn target(&mut self, surface: Surf, opts: DragOpts) -> Xform {
        self.target_with_snaps(surface, opts).0
    }

    /// Same as [`Self::target`], also returning any active Freeform soft-snap
    /// alignment segments in world space (`TargetSoftSnapView`).
    pub fn target_with_snaps(&mut self, surface: Surf, opts: DragOpts) -> (Xform, Vec<(Vec3, Vec3)>) {
        let (pivot_old, pivot_new, trot, snap_lines) = self.target_with_snaps_rel(surface, opts);
        (Xform { pos: pivot_new - trot * pivot_old, rot: trot }, snap_lines)
    }

    /// Pivot-relative form of [`Self::target_with_snaps`]: returns
    /// `(pivot_old, pivot_new, rot, snap_lines)` so callers can transform parts
    /// via `xf.apply_about(pivot_old, pivot_new, rot)` without world-origin
    /// cancellation at large coordinates.
    pub fn target_with_snaps_rel(&mut self, surface: Surf, opts: DragOpts) -> (Vec3, Vec3, Mat3, Vec<(Vec3, Vec3)>) {
        let Surf { hit, m, tsize } = surface;
        self.last_target = Some(m);
        let b = self.bbox.basis;
        let r7 = self.relative_rotation(&m, opts.align);
        let rt = r7 * self.tilt;
        let size = rt.col(0).abs() * self.bbox.size.x
            + rt.col(1).abs() * self.bbox.size.y
            + rt.col(2).abs() * self.bbox.size.z;
        let l = m.rot.transpose() * (hit - m.pos);
        // computeDragSnapping: grid and soft snap offsets on X / Z.
        let (mut sx, mut sz) = (None, None);
        let (mut line_x, mut line_z) = (0.0f32, 0.0f32);
        let (mut target_cx, mut target_cz) = (0.0f32, 0.0f32);
        let mut target_hs = glam::Vec2::ZERO;
        if let (Some((cpos, cfwd, fov)), Some(ts)) = (opts.soft, tsize) {
            let centre = l + rt * (self.bbox.offset - self.dragged);
            let thr = 0.02 * fov.to_radians().sin() * (hit - cpos).dot(cfwd) * crate::studio_settings::studio("DraggerSoftSnapMarginFactor", rustudio_core::mech::SOFT_SNAP_MARGIN as f64) as f32;
            let sgn = |v: f32| if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 };
            target_cx = sgn(l.x) * 0.5 * ts.x;
            target_cz = sgn(l.z) * 0.5 * ts.y;
            target_hs = ts * 0.5;
            let (dx, lx) = soft_snap_interval(centre.x, size.x * 0.5, target_cx, target_hs.x);
            if dx.abs() < thr {
                sx = Some(-dx);
                line_x = lx;
            }
            let (dz, lz) = soft_snap_interval(centre.z, size.z * 0.5, target_cz, target_hs.y);
            if dz.abs() < thr {
                sz = Some(-dz);
                line_z = lz;
            }
        }
        let (x, used_sx) = apply_snap_used(l.x, opts.grid, sx);
        let (z, used_sz) = apply_snap_used(l.z, opts.grid, sz);
        let mut snap_lines = Vec::new();
        if used_sx || used_sz {
            let final_centre = Vec3::new(x, 0.0, z) + rt * (self.bbox.offset - self.dragged);
            let ax = m.rot.col(0);
            let az = m.rot.col(2);
            if used_sx {
                let z0 = (target_cz - target_hs.y).min(final_centre.z - size.z * 0.5);
                let z1 = (target_cz + target_hs.y).max(final_centre.z + size.z * 0.5);
                snap_lines.push((m.pos + ax * line_x + az * z0, m.pos + ax * line_x + az * z1));
            }
            if used_sz {
                let x0 = (target_cx - target_hs.x).min(final_centre.x - size.x * 0.5);
                let x1 = (target_cx + target_hs.x).max(final_centre.x + size.x * 0.5);
                snap_lines.push((m.pos + ax * x0 + az * line_z, m.pos + ax * x1 + az * line_z));
            }
        }
        let base = m.pos + m.rot.col(0) * x + m.rot.col(2) * z;
        let lift = 0.5 * size.y - (rt * (self.bbox.offset - self.dragged)).y;
        let rot = round_rotation_if_exact(m.rot * rt);
        let pos = base + m.rot.col(1) * lift - rot * self.dragged;
        let trot = round_rotation_if_exact(rot * b.rot.transpose());
        (b.pos, pos, trot, snap_lines)
    }

    /// DragHelper.updateTiltRotateNew: a quarter turn about the axis of the
    /// selection's frame on surface `m` (aligned with Align Dragged Objects)
    /// nearest `axis` (R: the surface normal; T: the camera's right).
    pub fn turn(&mut self, axis: Vec3, m: Option<Xform>, align: bool) {
        let rot = match m {
            Some(m) => m.rot * self.relative_rotation(&m, align),
            None => self.bbox.basis.rot,
        };
        let mut best = (Vec3::Y, f32::NEG_INFINITY);
        for a in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
            let d = (rot * a).dot(axis);
            if d > best.1 {
                best = (a, d);
            }
        }
        self.tilt = round_rotation(Mat3::from_axis_angle(best.0, std::f32::consts::FRAC_PI_2) * self.tilt);
    }
}

/// `b.rot * tilt` keeps f32 noise; an exactly axis-aligned result is
/// rounded like Studio's (its CFrames come out exact).
fn round_rotation_if_exact(m: Mat3) -> Mat3 {
    let close = |v: Vec3| (v - Vec3::new(v.x.round(), v.y.round(), v.z.round())).abs().max_element() < 1e-6;
    if close(m.x_axis) && close(m.y_axis) && close(m.z_axis) {
        round_rotation(m)
    } else {
        m
    }
}

// ------------------------------------------------------------- joints

/// JointPairs.isVertexInFace: strictly inside (0.01) every edge of `face`.
fn vertex_in_face(v: Vec3, face: &[Vec3], n: Vec3) -> bool {
    (0..face.len()).all(|i| {
        let a = face[(i + face.len() - 1) % face.len()];
        let b = face[i];
        (b - a).cross(v - a).dot(n) >= 0.01
    })
}

/// Math.intersectRayRay: the parameter along `d0` of the closest approach.
fn ray_ray(p0: Vec3, d0: Vec3, p1: Vec3, d1: Vec3) -> Option<f32> {
    let num = (p1 - p0).dot(d0) * d1.dot(d1) + (p0 - p1).dot(d1) * d0.dot(d1);
    let den = d0.dot(d0) * d1.dot(d1) - d0.dot(d1) * d0.dot(d1);
    (den != 0.0).then(|| num / den)
}

/// JointPairs.edgeIntersectsEdge.
fn edge_intersects_edge(a0: Vec3, a1: Vec3, b0: Vec3, b1: Vec3) -> bool {
    let (da, db) = (a1 - a0, b1 - b0);
    let (la, lb) = (da.length(), db.length());
    let cos = da.dot(db) / la / lb;
    let (ea, eb) = (0.01 / la, 0.01 / lb);
    if (cos.abs() - 1.0).abs() < 0.0001 {
        if cos > 0.0 {
            return false;
        }
        let t0 = (a0 - b0).dot(db) / lb / lb;
        if (a0 - (b0 + db * t0)).length() > 0.001 {
            return false;
        }
        let t1 = (a1 - b0).dot(db) / lb / lb;
        return t0.clamp(0.0, 1.0) - t1.clamp(0.0, 1.0) > 0.001;
    }
    let Some(t) = ray_ray(a0, da, b0, db) else { return false };
    if t < ea || t > 1.0 - ea {
        return false;
    }
    let Some(s) = ray_ray(b0, db, a0, da) else { return false };
    ea.max(eb) > 0.0 && eb <= s && s <= 1.0 - eb
}

fn edges_intersect(a: &[Vec3], b: &[Vec3]) -> bool {
    (0..a.len()).any(|i| {
        let (a0, a1) = (a[(i + a.len() - 1) % a.len()], a[i]);
        (0..b.len()).any(|j| edge_intersects_edge(a0, a1, b[(j + b.len() - 1) % b.len()], b[j]))
    })
}

/// Touch result between two solids: either valid joint frames `(c0, c1, fa_id, fb_id)`
/// plus the moved face polygon, or invalid (Ball/Sphere, Cylinder curved side) with
/// the moved face polygon for red highlight rendering (`Colors.InvalidJoint`).
enum FaceTouch {
    Valid { c0: Xform, c1: Xform, fa_id: u8, fb_id: u8, verts: Vec<Vec3> },
    Invalid { verts: Vec<Vec3> },
}

/// JointPairs.tryToCreateJointPair: the first pair of faces that touch
/// (opposite normals within 0.999, planes within 0.05, overlapping); the
/// joint frame is the moved face's centre, X along its edge direction and Z
/// along its normal. Returns (C0, C1) for a Weld from `moved` to `other`;
/// None when no face pair touches or the shapes can't be joined (balls
/// never join; cylinders only on their flat ends).
pub(crate) fn joint_between(moved: &Solid, other: &Solid) -> Option<(Xform, Xform)> {
    match touch_between_faces(moved, other) {
        Some(FaceTouch::Valid { c0, c1, .. }) => Some((c0, c1)),
        _ => None,
    }
}

fn touch_between_faces(moved: &Solid, other: &Solid) -> Option<FaceTouch> {
    let (ga, gb) = (moved.geometry(), other.geometry());
    for fa in &ga.faces {
        for fb in &gb.faces {
            if fa.normal.dot(fb.normal) >= -0.999 || (fa.point - fb.point).dot(fb.normal).abs() >= 0.05 {
                continue;
            }
            let touching = fa.verts.iter().any(|v| vertex_in_face(*v, &fb.verts, fb.normal))
                || fb.verts.iter().any(|v| vertex_in_face(*v, &fa.verts, -fb.normal))
                || edges_intersect(&fa.verts, &fb.verts);
            if !touching {
                continue;
            }
            // Studio JointPairs: Spheres/Balls cannot form surface joints; Cylinders
            // can only join on their flat Right (0) and Left (3) cap faces.
            let can_join = |s: &Solid, f: &GFace| match s.kind {
                MeshKind::Ball => false,
                MeshKind::Cylinder => f.id == 0 || f.id == 3,
                _ => true,
            };
            if !can_join(moved, fa) || !can_join(other, fb) {
                return Some(FaceTouch::Invalid { verts: fa.verts.clone() });
            }
            let c = fa.verts.iter().copied().sum::<Vec3>() / fa.verts.len() as f32;
            let frame = Xform { pos: c, rot: Mat3::from_cols(fa.dir, fa.normal.cross(fa.dir), fa.normal) };
            let c0 = moved.xf.inverse().mul(&frame);
            let c1 = other.xf.inverse().mul(&frame);
            return Some(FaceTouch::Valid { c0, c1, fa_id: fa.id, fb_id: fb.id, verts: fa.verts.clone() });
        }
    }
    None
}

trait XformMul {
    fn mul(&self, o: &Xform) -> Xform;
}
impl XformMul for Xform {
    fn mul(&self, o: &Xform) -> Xform {
        Xform { pos: self.apply(o.pos), rot: self.rot * o.rot }
    }
}

// ------------------------------------------------------------- editor

/// Smooth trilinear solid-terrain density at world point `p`, matching the
/// `0.5 + 0.5 * o` solid field that `rustudio_core::terrain` meshes at ISO = 0.5.
fn terrain_solid_density(v: &rustudio_core::terrain::Voxels, p: Vec3) -> f32 {
    let f = p / rustudio_core::terrain::VOXEL - Vec3::splat(0.5);
    let base = f.floor();
    let t = f - base;
    let (ix, iy, iz) = (base.x as i32, base.y as i32, base.z as i32);
    let mut sum = 0.0f32;
    for dz in 0..=1 {
        let wz = if dz == 0 { 1.0 - t.z } else { t.z };
        for dy in 0..=1 {
            let wy = if dy == 0 { 1.0 - t.y } else { t.y };
            for dx in 0..=1 {
                let wx = if dx == 0 { 1.0 - t.x } else { t.x };
                let (m, o) = v.get(ix + dx, iy + dy, iz + dz);
                let d = if m != 0 && m != rustudio_core::terrain::WATER {
                    0.5 + 0.5 * o
                } else {
                    0.0
                };
                sum += wx * wy * wz * d;
            }
        }
    }
    sum
}

/// Front-facing ray-triangle intersection (CCW outward winding from `terrain::chunk_triangles`).
fn ray_terrain_tri(o: Vec3, d: Vec3, t: &[Vec3; 3]) -> Option<(f32, Vec3)> {
    let e1 = t[1] - t[0];
    let e2 = t[2] - t[0];
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det < 1e-8 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - t[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let w = d.dot(q) * inv;
    if w < 0.0 || u + w > 1.0 {
        return None;
    }
    let dist = e2.dot(q) * inv;
    if dist < 0.0 {
        return None;
    }
    let n = e1.cross(e2).normalize_or_zero();
    (n.length_squared() > 1e-6).then_some((dist, n))
}

/// Chunk keys whose terrain mesh can overlap world AABB `[lo, hi]`.
fn terrain_chunk_keys_for_aabb(lo: Vec3, hi: Vec3) -> impl Iterator<Item = [i32; 3]> {
    let chunk = rustudio_core::terrain::VOXEL * 32.0;
    let pad = rustudio_core::terrain::VOXEL * 2.0;
    let c0 = ((lo - Vec3::splat(pad)) / chunk).floor().as_ivec3();
    let c1 = ((hi + Vec3::splat(pad)) / chunk).floor().as_ivec3();
    (c0.z..=c1.z).flat_map(move |z| {
        (c0.y..=c1.y).flat_map(move |y| (c0.x..=c1.x).map(move |x| [x, y, z]))
    })
}

/// Exact raycast against the rendered solid terrain triangles (skipping water),
/// meshing each touched chunk at most once into `cache`.
fn ray_terrain_tris(
    v: &rustudio_core::terrain::Voxels,
    cache: &mut HashMap<[i32; 3], Vec<[Vec3; 3]>>,
    ray: &Ray,
    max_t: f32,
) -> Option<(f32, Vec3, Vec3)> {
    let dir = ray.dir.normalize_or_zero();
    if dir.length_squared() < 1e-6 || max_t <= 0.0 {
        return None;
    }
    let (vlo, vhi) = v.bounds()?;
    let vox = rustudio_core::terrain::VOXEL;
    let pad = vox * 2.0;
    let lo = Vec3::new(vlo[0] as f32, vlo[1] as f32, vlo[2] as f32) * vox - Vec3::splat(pad);
    let hi = Vec3::new((vhi[0] + 1) as f32, (vhi[1] + 1) as f32, (vhi[2] + 1) as f32) * vox + Vec3::splat(pad);

    let (mut t0, mut t1) = (0.0f32, max_t);
    for k in 0..3 {
        if dir[k].abs() < 1e-9 {
            if ray.origin[k] < lo[k] || ray.origin[k] > hi[k] {
                return None;
            }
            continue;
        }
        let (a, b) = ((lo[k] - ray.origin[k]) / dir[k], (hi[k] - ray.origin[k]) / dir[k]);
        t0 = t0.max(a.min(b));
        t1 = t1.min(a.max(b));
    }
    if t0 > t1 {
        return None;
    }

    let mut best: Option<(f32, Vec3)> = None;
    let step = vox * 16.0;
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    let mut t = t0;
    loop {
        let seg_end = (t + step).min(t1);
        let a = ray.origin + dir * t;
        let b = ray.origin + dir * seg_end;
        for key in terrain_chunk_keys_for_aabb(a.min(b), a.max(b)) {
            if !seen.insert(key) || !v.chunk_near(key) {
                continue;
            }
            let tris = cache.entry(key).or_insert_with(|| {
                let verts = rustudio_core::terrain::chunk_triangles(v, key, &|_| false);
                verts
                    .chunks_exact(3)
                    .map(|tri| [Vec3::from(tri[0].pos), Vec3::from(tri[1].pos), Vec3::from(tri[2].pos)])
                    .collect()
            });
            for tri in tris.iter() {
                if let Some((d, n)) = ray_terrain_tri(ray.origin, dir, tri) {
                    if d >= t0 && d <= t1 && best.is_none_or(|(bt, _)| d < bt) {
                        best = Some((d, n));
                    }
                }
            }
        }
        if best.is_some_and(|(bt, _)| bt <= seg_end) || seg_end >= t1 {
            break;
        }
        t = seg_end;
    }
    best.map(|(d, n)| (d, ray.origin + dir * d, n))
}

/// Raycast solid (non-water) terrain triangles up to `max_t`.
pub(crate) fn ray_terrain_surface(
    v: &rustudio_core::terrain::Voxels,
    ray: &Ray,
    max_t: f32,
) -> Option<(f32, Vec3, Vec3)> {
    let mut cache = HashMap::new();
    ray_terrain_tris(v, &mut cache, ray, max_t)
}

/// Additional lift along outward terrain normal `n` so no bottom corner or edge
/// midpoint of the dragged selection OBB sinks below curved/sloped terrain.
fn terrain_surface_lift(
    v: &rustudio_core::terrain::Voxels,
    cache: &mut HashMap<[i32; 3], Vec<[Vec3; 3]>>,
    moved_basis: &Xform,
    offset: Vec3,
    size: Vec3,
    n: Vec3,
) -> f32 {
    let n = n.normalize_or_zero();
    if n.length_squared() < 1e-6 {
        return 0.0;
    }
    let center = moved_basis.apply(offset);
    let half = size * 0.5;
    let r = moved_basis.rot;
    // Projected height of the selection OBB along `n`.
    let proj_half = (r.col(0).dot(n)).abs() * half.x
        + (r.col(1).dot(n)).abs() * half.y
        + (r.col(2).dot(n)).abs() * half.z;
    let probe_span = (proj_half * 2.0 + 0.5).max(1.0);
    // Find the lowest local face along `-n` and probe its 4 corners, 4 edge midpoints, and center.
    let (x_ax, z_ax) = closest_basis(n);
    let rx = (r.col(0).dot(x_ax)).abs() * half.x
        + (r.col(1).dot(x_ax)).abs() * half.y
        + (r.col(2).dot(x_ax)).abs() * half.z;
    let rz = (r.col(0).dot(z_ax)).abs() * half.x
        + (r.col(1).dot(z_ax)).abs() * half.y
        + (r.col(2).dot(z_ax)).abs() * half.z;

    let mut max_lift = 0.0f32;
    for sx in [-1.0f32, 0.0, 1.0] {
        for sz in [-1.0f32, 0.0, 1.0] {
            // Lowest point of the OBB at this footprint offset.
            let bot = center - n * proj_half + x_ax * (sx * rx) + z_ax * (sz * rz);
            let probe_ray = Ray { origin: bot + n * probe_span, dir: -n };
            if let Some((d, _, _)) = ray_terrain_tris(v, cache, &probe_ray, probe_span) {
                let pen = probe_span - d;
                if pen > max_lift {
                    max_lift = pen;
                }
            }
        }
    }
    max_lift
}

/// Whether an OBB (`xf`, `size`) penetrates solid terrain (solid field >= 0.5)
/// by more than `tol`.
fn obb_overlaps_terrain(v: &rustudio_core::terrain::Voxels, xf: &Xform, size: Vec3, tol: f32) -> bool {
    let half = (size * 0.5 - Vec3::splat(tol)).max(Vec3::ZERO);
    let r = xf.rot;
    let world_half = r.col(0).abs() * half.x + r.col(1).abs() * half.y + r.col(2).abs() * half.z;
    let lo = ((xf.pos - world_half) / rustudio_core::terrain::VOXEL).floor() - Vec3::ONE;
    let hi = ((xf.pos + world_half) / rustudio_core::terrain::VOXEL).ceil() + Vec3::ONE;
    // Cap scan volume for huge parts to keep interactive dragging fast.
    let span = hi - lo;
    if span.x * span.y * span.z > 8_000.0 {
        for sx in [-1.0f32, 0.0, 1.0] {
            for sy in [-1.0f32, 0.0, 1.0] {
                for sz in [-1.0f32, 0.0, 1.0] {
                    let p = xf.apply(Vec3::new(sx * half.x, sy * half.y, sz * half.z));
                    if terrain_solid_density(v, p) > 0.52 {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    let inv = r.transpose();
    for iz in lo.z as i32..=hi.z as i32 {
        for iy in lo.y as i32..=hi.y as i32 {
            for ix in lo.x as i32..=hi.x as i32 {
                let (m, o) = v.get(ix, iy, iz);
                if m == 0 || m == rustudio_core::terrain::WATER || o <= 0.0 {
                    continue;
                }
                let wp = Vec3::new(ix as f32 + 0.5, iy as f32 + 0.5, iz as f32 + 0.5) * rustudio_core::terrain::VOXEL;
                let local = inv * (wp - xf.pos);
                let closest = local.clamp(-half, half);
                let world_pt = xf.apply(closest);
                if terrain_solid_density(v, world_pt) > 0.52 {
                    return true;
                }
            }
        }
    }
    false
}

impl Editor {
    pub(crate) fn solid_of(&self, sp: &rustudio_render::scene::ScenePart) -> Solid {
        Solid { xf: sp.xf, size: sp.size, kind: sp.draw.mesh }
    }

    /// The nearest part or terrain surface under `ray` that the drag doesn't
    /// carry (transparent parts count, CanQuery off doesn't).
    fn drag_hit(
        &self,
        ray: &Ray,
        carried: &HashSet<Ref>,
        terrain_cache: &mut HashMap<[i32; 3], Vec<[Vec3; 3]>>,
    ) -> Option<DragHit> {
        let mut best: Option<(f32, DragHit)> = None;
        self.game.scene.raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_idx, sp, max_t| {
            if carried.contains(&sp.r) {
                return max_t;
            }
            let Some((t, n)) = self.ray_part(ray, sp) else { return max_t };
            if t >= max_t {
                return max_t;
            }
            if matches!(self.game.doc.prop(sp.r, "CanQuery"), Some(Variant::Bool(false))) {
                return max_t;
            }
            let solid = self.solid_of(sp);
            best = Some((t, DragHit::Solid(ray.at(t), n, solid)));
            t
        });
        if let Some((_, tr, vox)) = self.game.terrain_drawn.as_ref() {
            if !matches!(self.game.doc.prop(*tr, "CanQuery"), Some(Variant::Bool(false))) {
                let max_t = best.as_ref().map_or(2000.0, |(bt, _)| *bt);
                if let Some((t, hit, n)) = ray_terrain_tris(vox, terrain_cache, ray, max_t) {
                    best = Some((t, DragHit::Surface(hit, n)));
                }
            }
        }
        best.map(|(_, h)| h)
    }

    fn drag_grid(&self) -> Option<f32> {
        (self.game.snap_move && self.game.move_inc > 0.0).then_some(self.game.move_inc)
    }

    /// The free drag's settings this frame: Shift turns grid and part
    /// snapping off, Alt Align Dragged Objects.
    fn drag_opts(&self, shift: bool, alt: bool) -> DragOpts {
        DragOpts {
            grid: if shift { None } else { self.drag_grid() },
            align: self.align_dragged && !alt,
            soft: (self.part_snap && !shift).then(|| (self.game.cam.pos, self.game.cam.forward(), self.game.cam.fov_deg)),
        }
    }

    /// The pivot a selectable object turns about (Model:GetPivot / the
    /// part's CFrame * PivotOffset).
    pub(crate) fn object_pivot(&self, r: Ref) -> Option<Xform> {
        if let Some(p) = editor_model_pivot(&self.game.doc, r) {
            return Some(p);
        }
        let sp = self.game.scene.get(r)?;
        Some(match self.game.doc.prop(r, "PivotOffset") {
            Some(Variant::CFrame(cf)) => sp.xf.mul(&Xform::from_cframe(&cf)),
            _ => sp.xf,
        })
    }

    /// Returns true when `p` hits an unlocked part belonging to the current
    /// selection (directly selected or inside a selected Model). Used by touch
    /// mode so dragging a selected part free-drags it while locking camera
    /// orbit, whereas dragging empty space or unselected parts orbits normally.
    pub fn is_selected_draggable_at(&self, rect: Rect, p: Pos2) -> bool {
        if !self.has_selected_parts() {
            return false;
        }
        let Some(raw) = self.pick(rect, p, true) else {
            return false;
        };
        if matches!(self.game.doc.prop(raw, "Locked"), Some(Variant::Bool(true))) {
            return false;
        }
        let target = self.pick(rect, p, false).unwrap_or(raw);
        self.game.doc.selection.contains(&raw)
            || self.game.doc.selection.contains(&target)
            || self.selected_parts().contains(&raw)
    }

    /// Starts dragging the part under `p`; false when there is none (the
    /// caller starts a selection box instead).
    pub fn start_part_drag(&mut self, rect: Rect, p: Pos2, add: bool) -> bool {
        let Some(raw) = self.pick(rect, p, true) else {
            return false;
        };
        let target = self.pick(rect, p, false).unwrap_or(raw);
        if !self.game.doc.selection.contains(&target) {
            if add {
                let mut sel = self.game.doc.selection.clone();
                sel.push(target);
                self.select(sel);
            } else {
                self.select(vec![target]);
            }
        }
        let Some(gp) = self.game.scene.get(raw) else {
            return false;
        };
        let clicked = self.solid_of(gp);
        let ray = self.game.cam.ray(rect, p);
        let (t, n) = self
            .ray_part(&ray, gp)
            .or_else(|| clicked.raycast(&ray))
            .or_else(|| ray.hit_obb(&clicked.xf, clicked.size).map(|t| (t, Vec3::Y)))
            .unwrap_or((0.0, Vec3::Y));
        let click = ray.at(t);
        let parts: Vec<(Ref, Xform)> = self
            .selected_parts()
            .into_iter()
            .filter(|r| !matches!(self.game.doc.prop(*r, "Locked"), Some(Variant::Bool(true))))
            .filter_map(|r| self.game.scene.get(r).map(|sp| (r, sp.xf)))
            .collect();
        if parts.is_empty() {
            return false;
        }
        // The box's basis: the only selected object's pivot, or with several
        // the grabbed one's (SelectionInfo.computeInfo, measured in Studio).
        let objects: Vec<Ref> = self.game
            .doc
            .top_level(&self.game.doc.selection.clone())
            .into_iter()
            .filter(|r| self.game.scene.get(*r).is_some() || self.game.doc.class_of(*r).is_some_and(|c| c == "Model"))
            .collect();
        let basis_object = if objects.len() == 1 { objects[0] } else { target };
        let basis = self.object_pivot(basis_object).unwrap_or(clicked.xf);
        let boxes: Vec<(Xform, Vec3)> = parts
            .iter()
            .filter_map(|(r, xf)| self.game.scene.get(*r).map(|sp| (*xf, sp.size)))
            .collect();
        let bbox = DragBox::new(basis, &boxes, objects.len());
        let face = if self.use_bounding_boxes {
            surface_matrix_box(&clicked, click, n).1
        } else {
            surface_matrix(&clicked.geometry(), click, n)
        };
        let free = FreeDrag::begin(bbox, click, Some(face), self.drag_grid(), self.use_bounding_boxes);
        let part_refs: Vec<Ref> = parts.iter().map(|(r, _)| *r).collect();
        let prepared_joints = self.prepare_drag_joints(&part_refs, !self.physical_drag);
        let bbox_center = free.bbox.basis.apply(free.bbox.offset);
        let physical = self.physical_drag.then(|| {
            self.phys_drag_begin(&parts, free.bbox.basis.apply(free.dragged), bbox_center)
        });
        let originals = parts.iter().filter_map(|(r, _)| Some((*r, self.game.doc.prop(*r, "CFrame")?))).collect();
        let carried = parts.iter().map(|(r, _)| *r).collect();
        self.part_drag = Some(PartDrag {
            undo_parts: None,
            undo_pivots: None,
            pivots: selected_model_pivots(&self.game.doc),
            grabbed: raw,
            free,
            parts,
            originals,
            carried,
            last: None,
            shift: false,
            alt: false,
            moved: false,
            physical,
            prepared_joints,
            joint_highlights: Vec::new(),
            soft_snap_lines: Vec::new(),
            terrain_tris: HashMap::new(),
        });
        true
    }

    /// Moves the carried parts so the selection rests on the surface under `p`.
    pub fn update_part_drag(&mut self, rect: Rect, p: Pos2) {
        let Some(d) = self.part_drag.as_ref() else {
            return;
        };
        let ray = self.game.cam.ray(rect, p);
        if d.physical.is_some() {
            self.update_phys_drag(&ray);
            if let Some(d) = self.part_drag.as_mut() {
                d.last = Some((rect, p));
            }
            return;
        }
        let carried = d.carried.clone();
        let mut free = d.free.clone();
        let mut terrain_cache = self
            .part_drag
            .as_mut()
            .map(|d| std::mem::take(&mut d.terrain_tris))
            .unwrap_or_default();
        let hit = self.drag_hit(&ray, &carried, &mut terrain_cache);
        let opts = self.drag_opts(
            self.part_drag.as_ref().is_some_and(|d| d.shift),
            self.part_drag.as_ref().is_some_and(|d| d.alt),
        );
        let Some(surface) = free.surface_hit(&ray, hit) else {
            if let Some(d) = self.part_drag.as_mut() {
                d.terrain_tris = terrain_cache;
                d.soft_snap_lines.clear();
                d.last = Some((rect, p));
            }
            return;
        };
        let surf_n = surface.m.rot.col(1);
        let (pivot_old, mut pivot_new, trot, soft_snap_lines) = free.target_with_snaps_rel(surface, opts);
        if matches!(hit, Some(DragHit::Surface(_, _))) {
            if let Some((_, _, vox)) = self.game.terrain_drawn.as_ref() {
                let moved_basis = free.bbox.basis.apply_about(pivot_old, pivot_new, trot);
                let lift = terrain_surface_lift(
                    vox,
                    &mut terrain_cache,
                    &moved_basis,
                    free.bbox.offset,
                    free.bbox.size,
                    surf_n,
                );
                if lift > 1e-4 {
                    pivot_new += surf_n * lift;
                }
            }
        }
        let Some(d) = self.part_drag.as_ref() else {
            return;
        };
        let moves: Vec<(Ref, Xform)> = d
            .parts
            .iter()
            .map(|(r, xf)| (*r, xf.apply_about(pivot_old, pivot_new, trot)))
            .collect();
        let moved = moves
            .iter()
            .zip(&d.parts)
            .any(|((_, a), (_, b))| (a.pos - b.pos).length() > 1e-4 || !a.rot.abs_diff_eq(b.rot, 1e-6));
        let pivots = d.pivots.clone();
        let already = d.prepared_joints.already_connected.clone();
        let cached_asm = d.prepared_joints.same_assembly.clone();
        let part_refs: Vec<Ref> = d.parts.iter().map(|(r, _)| *r).collect();
        apply_model_pivots_about(&mut self.game.doc, &pivots, pivot_old, pivot_new, trot);
        for (r, xf) in moves {
            self.game.doc
                .set_prop_live(r, ustr("CFrame"), Variant::CFrame(xf.to_cframe()));
        }
        let (joint_highlights, computed_asm) = if self.join_surfaces {
            let asm = cached_asm.unwrap_or_else(|| {
                std::rc::Rc::new(rigid_assembly(&self.game.doc, &part_refs).into_iter().collect())
            });
            let hl = self.compute_joint_preview(&part_refs, &already, Some(&asm)).highlights;
            (hl, Some(asm))
        } else {
            (Vec::new(), None)
        };
        if let Some(d) = self.part_drag.as_mut() {
            d.free = free;
            d.terrain_tris = terrain_cache;
            d.soft_snap_lines = soft_snap_lines;
            d.joint_highlights = joint_highlights;
            if let Some(asm) = computed_asm {
                d.prepared_joints.same_assembly = Some(asm);
            }
            d.last = Some((rect, p));
            d.moved |= moved;
        }
    }

    /// R (turn) / T (tilt) while dragging: a quarter turn, then the drag is
    /// re-run from the last pointer position.
    pub fn rotate_part_drag(&mut self, tilt: bool) {
        let Some(d) = self.part_drag.as_ref() else { return };
        // Physical drags don't turn (FreeformDragger.rotate returns when
        // constraints are solved).
        if d.physical.is_some() {
            return;
        }
        let Some((rect, p)) = d.last else { return };
        let (shift, alt) = (d.shift, d.alt);
        let carried = d.carried.clone();
        let mut terrain_cache = self
            .part_drag
            .as_mut()
            .map(|d| std::mem::take(&mut d.terrain_tris))
            .unwrap_or_default();
        let ray = self.game.cam.ray(rect, p);
        let hit = self.drag_hit(&ray, &carried, &mut terrain_cache);
        let m = self
            .part_drag
            .as_ref()
            .and_then(|d| d.free.surface_hit(&ray, hit))
            .map(|s| s.m);
        if let Some(d) = self.part_drag.as_mut() {
            d.terrain_tris = terrain_cache;
        }
        let axis = if tilt { Some(self.game.cam.right()) } else { m.map(|m| m.rot.col(1)) };
        let Some(axis) = axis else { return };
        let align = self.drag_opts(shift, alt).align;
        if let Some(d) = self.part_drag.as_mut() {
            d.free.turn(axis, m, align);
            d.moved = true;
        }
        self.update_part_drag(rect, p);
    }

    /// Ctrl+R (RotateSelectionAction) / Ctrl+T (TiltSelectionAction):
    /// a quarter turn of every selected part about the centre of their
    /// bounding box, measured in the last part's frame. One undo step,
    /// "SelectionRotate" / "SelectionTilt" (docs/MECHANICS.md "Ctrl+R / Ctrl+T").
    pub fn rotate_selection(&mut self, tilt: bool) {
        let parts = self.selected_parts();
        let m = if tilt { tilt_matrix(self.game.cam.forward()) } else { ROTATE_MATRIX };
        quarter_turn_selection(&mut self.game.doc, &parts, m, tilt);
    }

    pub(crate) fn duplicate_part_drag(&mut self, map: &std::collections::HashMap<Ref, Ref>) {
        let Some(d) = self.part_drag.as_mut() else { return };
        d.parts.retain_mut(|(r, _)| {
            if let Some(copy) = map.get(r) { *r = *copy; true } else { false }
        });
        d.pivots.retain_mut(|p| { if let Some(copy) = map.get(&p.r) { p.r = *copy; true } else { false } });
        d.undo_pivots = Some(pivot_undo_baseline(&self.game.doc, &d.pivots));
        d.grabbed = map.get(&d.grabbed).copied().unwrap_or(d.grabbed);
        d.carried = d.parts.iter().map(|(r, _)| *r).collect();
        d.undo_parts = Some(d.parts.iter().filter_map(|(r, _)| {
            let Variant::CFrame(cf) = self.game.doc.dom.get_by_ref(*r)?.properties.get(&ustr("CFrame"))? else { return None };
            Some((*r, Xform::from_cframe(cf)))
        }).collect());
        d.prepared_joints = PreparedDragJoints::default();
        d.joint_highlights.clear();
        d.soft_snap_lines.clear();
        d.moved = false;
        let phys_rebuild = d.physical.as_ref().map(|ph| {
            // Rebase grab/center onto the copies' current live positions so the
            // newly created IkDragger starts at zero displacement instead of
            // double-applying the offset already dragged before Ctrl+D.
            let moved_offset = d
                .undo_parts
                .as_ref()
                .and_then(|u| u.first())
                .zip(d.parts.first())
                .map(|((_, live), (_, orig))| live.pos - orig.pos)
                .unwrap_or(Vec3::ZERO);
            let new_grab = ph.grab + moved_offset;
            let new_center = d.free.bbox.basis.apply(d.free.bbox.offset) + moved_offset;
            (d.parts.clone(), new_grab, new_center)
        });
        if let Some((parts, grab, custom_center)) = phys_rebuild {
            let new_phys = self.phys_drag_begin(&parts, grab, custom_center);
            if let Some(d) = self.part_drag.as_mut() {
                d.physical = Some(new_phys);
            }
        }
    }

    /// Ends the drag: one undo step for everything it moved, and with Join
    /// Surfaces on the welds to whatever the parts now touch.
    pub fn finish_part_drag(&mut self) {
        let Some(d) = self.part_drag.take() else {
            return;
        };
        if !d.moved {
            self.restore_drag_joints(d.prepared_joints);
            return;
        }
        let mut seen_cf: HashSet<Ref> = HashSet::new();
        let mut changes: Vec<_> = d
            .undo_parts.as_ref().unwrap_or(&d.parts)
            .iter()
            .filter_map(|(r, xf)| {
                let new = self.game
                    .doc
                    .dom
                    .get_by_ref(*r)?
                    .properties
                    .get(&ustr("CFrame"))
                    .cloned()?;
                let old = match &d.undo_parts {
                    None => d.originals.iter().find(|(o, _)| o == r).map(|(_, v)| v.clone()),
                    Some(_) => None,
                }
                .unwrap_or_else(|| Variant::CFrame(xf.to_cframe()));
                seen_cf.insert(*r);
                Some((*r, ustr("CFrame"), Some(old), new))
            })
            .collect();
        changes.extend(pivot_changes(&self.game.doc, d.undo_pivots.as_ref().unwrap_or(&d.pivots)));
        // A physical drag also moved rigidly joined assemblies and pushed contacted mechanisms;
        // record every moved part in the same undo step (no surface joints in Freeform Physical).
        if let Some(ph) = &d.physical {
            for (r, old) in &ph.originals {
                if !seen_cf.insert(*r) {
                    continue;
                }
                if let Some(new) = self.game.doc.dom.get_by_ref(*r).and_then(|i| i.properties.get(&ustr("CFrame")).cloned()) {
                    changes.push((*r, ustr("CFrame"), Some(old.clone()), new));
                }
            }
        }
        changes.extend(self.apply_motor6d_fixups(&d.prepared_joints));
        let carried: Vec<Ref> = d.parts.iter().map(|(r, _)| *r).collect();
        let joints = if self.join_surfaces && d.physical.is_none() {
            let preview = self.compute_joint_preview(
                &carried,
                &d.prepared_joints.already_connected,
                d.prepared_joints.same_assembly.as_deref(),
            );
            self.create_preview_joints(&preview)
        } else {
            Vec::new()
        };
        self.game.doc.record_drag_with_removed("Drag", changes, joints, d.prepared_joints.broken);
    }

    /// Studio `PartMover._prepareJoints`: breaks outsider `JointInstance`s (except `Motor6D`)
    /// into document limbo when `break_outsiders` is true (Geometric & Scale drags), keeps
    /// outsider `Motor6D`s for C0/C1 fixup on commit, and records already-connected pairs
    /// (`WeldConstraint`, `Motor6D`, or Physical-mode joints) so Join Surfaces won't duplicate them.
    pub(crate) fn prepare_drag_joints(&mut self, dragged: &[Ref], break_outsiders: bool) -> PreparedDragJoints {
        let mut out = PreparedDragJoints::default();
        if dragged.is_empty() {
            return out;
        }
        let dragged_set: HashSet<Ref> = dragged.iter().copied().collect();
        let mut to_break: Vec<Ref> = Vec::new();
        let Some(ws) = self.game.doc.workspace() else { return out };
        let mut stack = vec![ws];
        while let Some(r) = stack.pop() {
            let Some(inst) = self.game.doc.dom.get_by_ref(r) else { continue };
            let class = inst.class.as_str();
            let is_weld_constraint = class == "WeldConstraint";
            let is_joint_inst = rustudio_core::doc::is_a(class, "JointInstance");
            if (is_weld_constraint || is_joint_inst) && rustudio_core::body::joint_enabled(&self.game.doc, r) {
                if let Some((p0, p1)) = rustudio_core::body::joint_parts(&self.game.doc, r) {
                    let in0 = dragged_set.contains(&p0);
                    let in1 = dragged_set.contains(&p1);
                    if in0 != in1 {
                        if is_weld_constraint || !break_outsiders {
                            out.already_connected.insert((p0, p1));
                            out.already_connected.insert((p1, p0));
                        } else if class == "Motor6D" {
                            out.already_connected.insert((p0, p1));
                            out.already_connected.insert((p1, p0));
                            let dragged_part = if in0 { p0 } else { p1 };
                            let prop_name = if in0 { "C0" } else { "C1" };
                            let orig_part_cf = match self.game.doc.prop(dragged_part, "CFrame") {
                                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                                _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                            };
                            let orig_prop = self
                                .game
                                .doc
                                .prop(r, prop_name)
                                .unwrap_or_else(|| Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe()));
                            let orig_joint_c = match &orig_prop {
                                Variant::CFrame(cf) => Xform::from_cframe(cf),
                                _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                            };
                            out.motor6ds.push(Motor6dFixup {
                                joint: r,
                                part0_dragged: in0,
                                dragged_part,
                                orig_part_cf,
                                orig_joint_c,
                                orig_prop,
                            });
                        } else {
                            to_break.push(r);
                        }
                    }
                }
            }
            stack.extend_from_slice(inst.children());
        }
        for jr in to_break {
            if let Some(removed) = self.game.doc.remove_to_limbo(jr) {
                out.broken.push(removed);
            }
        }
        out
    }

    /// Restores outsider joints moved to limbo when a drag ends without moving.
    pub(crate) fn restore_drag_joints(&mut self, prepared: PreparedDragJoints) {
        for (r, parent) in prepared.broken.into_iter().rev() {
            self.game.doc.restore_from_limbo(r, parent);
        }
    }

    /// Updates `C0` / `C1` on outsider `Motor6D`s after a Geometric/Scale drag
    /// (`PartMover.commit`: `C0 = Part0.CFrame:Inverse() * origCFrame * C0`) and returns
    /// their undo change entries.
    pub(crate) fn apply_motor6d_fixups(
        &mut self,
        prepared: &PreparedDragJoints,
    ) -> Vec<(Ref, rbx_dom_weak::Ustr, Option<Variant>, Variant)> {
        let mut changes = Vec::new();
        for m in &prepared.motor6ds {
            let Some(Variant::CFrame(cf)) = self.game.doc.prop(m.dragged_part, "CFrame") else {
                continue;
            };
            let new_cf = Xform::from_cframe(&cf);
            if (new_cf.pos - m.orig_part_cf.pos).length() < 1e-5 && new_cf.rot.abs_diff_eq(m.orig_part_cf.rot, 1e-6) {
                continue;
            }
            let new_c = new_cf.to_local(&m.orig_part_cf).mul(&m.orig_joint_c);
            let new_val = Variant::CFrame(new_c.to_cframe());
            let key = ustr(if m.part0_dragged { "C0" } else { "C1" });
            self.game.doc.set_prop_live(m.joint, key, new_val.clone());
            changes.push((m.joint, key, Some(m.orig_prop.clone()), new_val));
        }
        changes
    }

    /// Studio `JointPairs.new`: computes both pending surface joints (including Terrain welds)
    /// and live face highlights (`Weld` white, `Rotating` blue, `Invalid` red) for `moved`.
    pub(crate) fn compute_joint_preview(
        &mut self,
        moved: &[Ref],
        already_connected: &HashSet<(Ref, Ref)>,
        cached_same_assembly: Option<&HashSet<Ref>>,
    ) -> JointPreview {
        const FACE_PROPS: [&str; 6] = [
            "RightSurface",
            "TopSurface",
            "BackSurface",
            "LeftSurface",
            "BottomSurface",
            "FrontSurface",
        ];
        let surface_of = |doc: &rustudio_core::doc::Document, part: Ref, face_id: u8| -> u32 {
            FACE_PROPS
                .get(face_id as usize)
                .and_then(|prop| rustudio_core::doc::enum_u32(doc.prop(part, prop)))
                .unwrap_or(0)
        };
        let rotating_class = |s: u32| -> Option<&'static str> {
            match s {
                6 => Some("Rotate"),  // Hinge
                7 => Some("RotateV"), // Motor
                8 => Some("RotateP"), // SteppingMotor
                _ => None,
            }
        };

        let mut preview = JointPreview::default();
        if moved.is_empty() {
            return preview;
        }
        let carried: HashSet<Ref> = moved.iter().copied().collect();
        // Same-assembly filter (`PartMover._rootPartSet`): don't weld to parts already
        // rigidly assembled with the dragged parts.
        let owned_assembly;
        let same_assembly: &HashSet<Ref> = match cached_same_assembly {
            Some(cached) => cached,
            None => {
                owned_assembly = rigid_assembly(&self.game.doc, moved).into_iter().collect();
                &owned_assembly
            }
        };
        self.game.scene.sync(&mut self.game.doc);

        for &a in moved {
            let Some(sa) = self.game.scene.get(a).map(|sp| self.solid_of(sp)) else { continue };
            let ra = sa.size.length() / 2.0;
            let a_humanoid = in_humanoid_model(&self.game.doc, a);
            let h = sa.size.abs() * 0.5;
            let ext = sa.xf.rot.x_axis.abs() * h.x
                + sa.xf.rot.y_axis.abs() * h.y
                + sa.xf.rot.z_axis.abs() * h.z
                + Vec3::splat(0.06);
            let mut others: Vec<(Ref, Solid)> = Vec::new();
            self.game.scene.query_aabb(sa.xf.pos - ext, sa.xf.pos + ext, |_idx, sp| {
                if !carried.contains(&sp.r)
                    && !same_assembly.contains(&sp.r)
                    && (sp.xf.pos - sa.xf.pos).length() <= ra + sp.size.length() / 2.0 + 0.05
                {
                    others.push((sp.r, self.solid_of(sp)));
                }
                true
            });
            for (b, sb) in others {
                if already_connected.contains(&(a, b)) || joined(&self.game.doc, a, b) {
                    continue;
                }
                let Some(touch) = touch_between_faces(&sa, &sb) else { continue };
                match touch {
                    FaceTouch::Invalid { verts } => {
                        preview.highlights.push(JointHighlight { verts, kind: JointVisualKind::Invalid });
                    }
                    FaceTouch::Valid { c0, c1, fa_id, fb_id, verts } => {
                        if a_humanoid || in_humanoid_model(&self.game.doc, b) {
                            preview.highlights.push(JointHighlight { verts, kind: JointVisualKind::Invalid });
                            continue;
                        }
                        let s_a = surface_of(&self.game.doc, a, fa_id);
                        let s_b = surface_of(&self.game.doc, b, fb_id);
                        let (class, parent, p0, p1, j_c0, j_c1, vis) = if let Some(cls) = rotating_class(s_a) {
                            (cls, a, a, b, c0, c1, JointVisualKind::Rotating)
                        } else if let Some(cls) = rotating_class(s_b) {
                            (cls, b, b, a, c1, c0, JointVisualKind::Rotating)
                        } else if s_a == 1 || s_b == 1 {
                            ("Glue", a, a, b, c0, c1, JointVisualKind::Weld)
                        } else if matches!(
                            (s_a, s_b),
                            (3, 4) | (4, 3) | (3, 5) | (5, 3) | (4, 5) | (5, 4) | (5, 5)
                        ) {
                            ("Snap", a, a, b, c0, c1, JointVisualKind::Weld)
                        } else {
                            ("Weld", a, a, b, c0, c1, JointVisualKind::Weld)
                        };
                        preview.highlights.push(JointHighlight { verts, kind: vis });
                        preview.pending.push(PendingJoint { class, parent, p0, p1, c0: j_c0, c1: j_c1 });
                    }
                }
            }

            // Studio JointPairs Terrain welding: if the moved part touches solid Terrain,
            // create a `Weld` with Part0 = part, Part1 = Terrain, C0 = Identity, C1 = part.CFrame.
            if !a_humanoid && sa.kind != MeshKind::Ball {
                if let Some((_, terrain_ref, vox)) = self.game.terrain_drawn.as_ref() {
                    let tr = *terrain_ref;
                    if self.game.doc.dom.get_by_ref(tr).is_some()
                        && !already_connected.contains(&(a, tr))
                        && !joined(&self.game.doc, a, tr)
                        && obb_overlaps_terrain(vox, &sa.xf, sa.size, -0.05)
                    {
                        preview.pending.push(PendingJoint {
                            class: "Weld",
                            parent: a,
                            p0: a,
                            p1: tr,
                            c0: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                            c1: sa.xf,
                        });
                        // Highlight bottom face of part touching Terrain.
                        if let Some(bottom) = sa.geometry().faces.into_iter().find(|f| f.id == 4) {
                            preview.highlights.push(JointHighlight {
                                verts: bottom.verts,
                                kind: JointVisualKind::Weld,
                            });
                        }
                    }
                }
            }
        }
        preview
    }

    /// Studio `JointPairs.createJoints`: inserts every pending joint from `preview` into the DOM.
    pub(crate) fn create_preview_joints(&mut self, preview: &JointPreview) -> Vec<(Ref, Ref)> {
        let mut made = Vec::with_capacity(preview.pending.len());
        for j in &preview.pending {
            let w = self.game.doc.dom.insert(
                j.parent,
                rbx_dom_weak::InstanceBuilder::new(j.class)
                    .with_name(j.class)
                    .with_property("Part0", Variant::Ref(j.p0))
                    .with_property("Part1", Variant::Ref(j.p1))
                    .with_property("C0", Variant::CFrame(j.c0.to_cframe()))
                    .with_property("C1", Variant::CFrame(j.c1.to_cframe())),
            );
            made.push((w, j.parent));
        }
        made
    }

    /// JointPairs.new + createJoints: creates the matching surface joint from
    /// each moved part to every part it touches face to face (including Terrain).
    #[allow(dead_code)]
    pub(crate) fn surface_joints(&mut self, moved: &[Ref]) -> Vec<(Ref, Ref)> {
        let preview = self.compute_joint_preview(moved, &HashSet::new(), None);
        self.create_preview_joints(&preview)
    }

    /// Studio `getSoftSnaps` for Move and Scale handles: sweeps a thin slab perpendicular to
    /// `axis_dir` in both `+axis_dir` and `-axis_dir` (up to 1023 studs) and collects
    /// alignment distances + world snap indicator points along the drag line.
    /// Returns empty when Collisions are enabled (Studio `TransformHandlesImplementation.getSoftSnaps`).
    pub(crate) fn compute_axis_soft_snaps(
        &self,
        box_center: Vec3,
        box_axes: Mat3,
        box_size: Vec3,
        axis_dir: Vec3,
        carried: &HashSet<Ref>,
        is_scale: bool,
    ) -> Vec<AxisSoftSnap> {
        if self.collisions {
            return Vec::new();
        }
        let max_snaps = crate::studio_settings::studio(
            "DraggerMaxSoftSnaps",
            rustudio_core::mech::MAX_SOFT_SNAPS as f64,
        )
        .max(0.0) as usize;
        if max_snaps == 0 {
            return Vec::new();
        }
        let dir = axis_dir.normalize_or_zero();
        if dir == Vec3::ZERO {
            return Vec::new();
        }

        // Compute selection half-extent along `dir` and build a perpendicular slab OBB
        // padded by +0.2 studs perpendicular to `dir` (Studio `getSoftSnaps`).
        let sel_half_along = half_extent(&Xform { pos: box_center, rot: box_axes }, box_size, dir);
        let (perp1, perp2) = dir.any_orthonormal_pair();
        let p1_half = half_extent(&Xform { pos: box_center, rot: box_axes }, box_size, perp1) + 0.1;
        let p2_half = half_extent(&Xform { pos: box_center, rot: box_axes }, box_size, perp2) + 0.1;

        // Reference offsets on the selection along `dir`:
        // - Move: back face (-h), center (0), front face (+h)
        // - Scale: only the dragged face (+h)
        let sel_offsets: &[f32] = if is_scale {
            &[sel_half_along]
        } else {
            &[-sel_half_along, 0.0, sel_half_along]
        };
        // For Scale, ignore degenerate soft snaps that would collapse the part
        // to <= MIN_PART_SIZE (e.g. snapping the +Y face down onto a flush
        // Baseplate at the -Y face), which would otherwise poison snap_origin
        // with MIN_PART_SIZE (0.001).
        let min_valid_scale_dist = -(2.0 * sel_half_along - rustudio_core::mech::MIN_PART_SIZE) + 1e-4;

        let mut raw_snaps: Vec<AxisSoftSnap> = Vec::new();
        let mut seen_dists: Vec<f32> = Vec::new();

        let abs_perp1 = perp1.abs();
        let abs_perp2 = perp2.abs();
        let abs_dir = dir.abs();
        let slab_hits = |lo: Vec3, hi: Vec3| -> bool {
            let nc = (lo + hi) * 0.5;
            let nh = (hi - lo) * 0.5;
            let rel = nc - box_center;
            rel.dot(perp1).abs() <= p1_half + nh.dot(abs_perp1)
                && rel.dot(perp2).abs() <= p2_half + nh.dot(abs_perp2)
                && rel.dot(dir).abs() <= 1023.0 + nh.dot(abs_dir)
        };

        self.game.scene.query_aabb_pred(slab_hits, |_idx, sp| {
            if carried.contains(&sp.r) {
                return true;
            }
            if matches!(self.game.doc.prop(sp.r, "CanQuery"), Some(Variant::Bool(false))) {
                return true;
            }
            // Reject parts whose OBB doesn't overlap our swept slab perpendicular to `dir`.
            let rel = sp.xf.pos - box_center;
            let b_p1 = half_extent(&sp.xf, sp.size, perp1);
            if rel.dot(perp1).abs() > p1_half + b_p1 {
                return true;
            }
            let b_p2 = half_extent(&sp.xf, sp.size, perp2);
            if rel.dot(perp2).abs() > p2_half + b_p2 {
                return true;
            }
            let rel_coord = rel.dot(dir);
            let part_half = half_extent(&sp.xf, sp.size, dir);
            if rel_coord.abs() - part_half > 1023.0 {
                return true;
            }
            // Reject glancing-only parts (e.g. spheres/rotated faces with no face normal
            // within `|n · dir| >= 0.3`, matching Studio `getSoftSnaps.thresholdCast`).
            let solid = self.solid_of(sp);
            let has_aligned_face = solid
                .geometry()
                .faces
                .iter()
                .any(|f| f.normal.dot(dir).abs() >= 0.3);
            if !has_aligned_face {
                return true;
            }

            // Collect target snap planes along `dir` relative to `box_center`:
            // both front and back faces, plus center for Move.
            let target_planes: [f32; 3] = [rel_coord - part_half, rel_coord, rel_coord + part_half];
            let plane_count = if is_scale { 2 } else { 3 };
            let planes: &[f32] = if is_scale {
                &[target_planes[0], target_planes[2]]
            } else {
                &target_planes[..plane_count]
            };

            for &tp in planes {
                for &so in sel_offsets {
                    let dist = tp - so;
                    if dist.abs() > 1023.0 {
                        continue;
                    }
                    if is_scale && dist <= min_valid_scale_dist {
                        continue;
                    }
                    if seen_dists.iter().any(|d| (d - dist).abs() < 0.001) {
                        continue;
                    }
                    seen_dists.push(dist);
                    // World point for the snap indicator dot sits at the dragged anchor
                    // shifted by `dist` along `dir` (so the dot is right on the gizmo axis!).
                    let dot_base = if is_scale { box_center + dir * sel_half_along } else { box_center };
                    let point = dot_base + dir * dist;
                    raw_snaps.push(AxisSoftSnap { distance: dist, point });
                }
            }
            true
        });

        // Keep the `max_snaps` closest snaps to the starting position.
        raw_snaps.sort_by(|a, b| a.distance.abs().total_cmp(&b.distance.abs()));
        raw_snaps.truncate(max_snaps);
        raw_snaps
    }

    /// Draws live Join Surfaces face outlines and Snap-to-Parts guides/dots during drags.
    pub(crate) fn draw_drag_overlays(&self, painter: &egui::Painter, rect: Rect) {
        if let Some(pd) = &self.part_drag {
            self.draw_joint_highlights(painter, rect, &pd.joint_highlights);
            self.draw_freeform_soft_snaps(painter, rect, &pd.soft_snap_lines);
        }
        if let Some(gd) = &self.drag {
            self.draw_joint_highlights(painter, rect, &gd.joint_highlights);
            self.draw_axis_soft_snaps(painter, rect, &gd.soft_snapper);
        }
    }

    /// Studio `JointPairs.renderJoints`: renders highlighted face polygons in
    /// white (`Weld`), blue (`Rotating`), or red (`Invalid`).
    fn draw_joint_highlights(&self, painter: &egui::Painter, rect: Rect, highlights: &[JointHighlight]) {
        for h in highlights {
            if h.verts.len() < 2 {
                continue;
            }
            let color = match h.kind {
                JointVisualKind::Weld => egui::Color32::WHITE,
                JointVisualKind::Rotating => egui::Color32::from_rgb(0, 120, 255),
                JointVisualKind::Invalid => egui::Color32::from_rgb(255, 50, 50),
            };
            let stroke = egui::Stroke::new(2.5, color);
            for i in 0..h.verts.len() {
                let a = h.verts[i];
                let b = h.verts[(i + 1) % h.verts.len()];
                if let (Some(pa), Some(pb)) = (self.game.cam.project(rect, a), self.game.cam.project(rect, b)) {
                    painter.line_segment([pa, pb], stroke);
                }
            }
        }
    }

    /// Studio `TargetSoftSnapView`: renders active Freeform soft-snap alignment lines
    /// extended by `1.5 * handle_scale(mid)` at each end in Studio yellow.
    fn draw_freeform_soft_snaps(&self, painter: &egui::Painter, rect: Rect, lines: &[(Vec3, Vec3)]) {
        if lines.is_empty() {
            return;
        }
        let color = egui::Color32::from_rgb(255, 255, 0);
        let stroke = egui::Stroke::new(2.0, color);
        for &(a, b) in lines {
            let dir = (b - a).normalize_or_zero();
            let mid = (a + b) * 0.5;
            let ext = 1.5 * handle_scale_at(mid, self.game.cam.pos, self.game.cam.forward(), self.game.cam.fov_deg);
            let p0 = a - dir * ext;
            let p1 = b + dir * ext;
            if let (Some(s0), Some(s1)) = (self.game.cam.project(rect, p0), self.game.cam.project(rect, p1)) {
                painter.line_segment([s0, s1], stroke);
            }
        }
    }

    /// Studio `SoftSnapper.render`: renders passive snap dots (white) and the active
    /// soft snap dot (Studio yellow) along the Move/Scale handle axis.
    fn draw_axis_soft_snaps(&self, painter: &egui::Painter, rect: Rect, snapper: &SoftSnapper) {
        if snapper.snaps.is_empty() {
            return;
        }
        for (i, snap) in snapper.snaps.iter().enumerate() {
            let Some(pos) = self.game.cam.project(rect, snap.point) else { continue };
            if !rect.contains(pos) {
                continue;
            }
            let active = snapper.active == Some(i);
            let radius = if active { 5.0 } else { 3.5 };
            let fill = if active {
                egui::Color32::from_rgb(255, 255, 0)
            } else {
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 210)
            };
            painter.circle_filled(pos, radius, fill);
            painter.circle_stroke(pos, radius, egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(20, 22, 28, 220)));
        }
    }
}

// ------------------------------------------------------------ physical

/// Undirected adjacency map of all enabled rigid joints in `doc`.
pub(crate) fn build_rigid_links(
    doc: &rustudio_core::doc::Document,
) -> rustc_hash::FxHashMap<Ref, Vec<Ref>> {
    let mut links: rustc_hash::FxHashMap<Ref, Vec<Ref>> = rustc_hash::FxHashMap::default();
    for i in doc.dom.descendants() {
        let r = i.referent();
        if !rustudio_core::body::is_rigid_joint(&i.class) {
            continue;
        }
        if i.class == "AnimationConstraint"
            && matches!(doc.prop(r, "IsKinematic"), Some(Variant::Bool(false)))
        {
            continue;
        }
        if !rustudio_core::body::joint_enabled(doc, r) {
            continue;
        }
        if let Some((a, b)) = rustudio_core::body::joint_parts(doc, r) {
            if a != b {
                links.entry(a).or_default().push(b);
                links.entry(b).or_default().push(a);
            }
        }
    }
    links
}

/// BFS over a prebuilt rigid-joint adjacency map (`build_rigid_links`).
pub(crate) fn rigid_assembly_with_links(
    links: &rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    start: &[Ref],
) -> Vec<Ref> {
    if start.len() == 1 && !links.contains_key(&start[0]) {
        return vec![start[0]];
    }
    let mut seen: Vec<Ref> = start.to_vec();
    let mut visited: rustc_hash::FxHashSet<Ref> = seen.iter().copied().collect();
    let mut i = 0;
    while i < seen.len() {
        if let Some(neighbors) = links.get(&seen[i]) {
            for &n in neighbors {
                if visited.insert(n) {
                    seen.push(n);
                }
            }
        }
        i += 1;
    }
    seen
}

/// Parts joined rigidly (`Weld`, `ManualWeld`, `Snap`, `Glue`, `ManualGlue`,
/// `Motor`, `Motor6D`, `WeldConstraint`, `RigidConstraint`, and kinematic
/// `AnimationConstraint`) to any of `start`: the assembly Studio's IK dragger
/// carries along and Properties uses for Edit-mode assembly facts.
pub(crate) fn rigid_assembly(doc: &rustudio_core::doc::Document, start: &[Ref]) -> Vec<Ref> {
    let links = build_rigid_links(doc);
    rigid_assembly_with_links(&links, start)
}

impl Editor {
    /// Physical mode's drag start: initializes Studio's real IK solver (`IkDragger`)
    /// with the dragged selection, rigid assemblies, non-rigid constraints, and terrain.
    /// `custom_center` matches Studio `FreeformDragger._initMovers` (`selectionInfo:getBoundingBox().Position`),
    /// while `grab` is the clicked surface point used for the camera-plane drag target.
    fn phys_drag_begin(&self, parts: &[(Ref, Xform)], grab: Vec3, custom_center: Vec3) -> PhysFreeDrag {
        let start: Vec<Ref> = parts.iter().map(|(r, _)| *r).collect();
        let ik = IkDragger::new(&self.game.doc, &start, custom_center);
        PhysFreeDrag { grab, ik: IkSession::new(ik), originals: HashMap::new() }
    }

    /// FreeformDragger._updatePhysical: DragHelper.getCameraPlaneDragTarget
    /// (the mouse ray on the plane through the grab point facing the camera) gives
    /// a translation passed to Studio's `IKMoveTo` (`0.85` translate, `0.4` rotate).
    fn update_phys_drag(&mut self, ray: &Ray) {
        let Some((grab, ik_session)) = self
            .part_drag
            .as_ref()
            .and_then(|d| d.physical.as_ref().map(|ph| (ph.grab, ph.ik.clone())))
        else {
            return;
        };
        let n = -self.game.cam.forward();
        let dn = ray.dir.dot(n);
        if dn.abs() < 1e-9 {
            return;
        }
        let t = (grab - ray.origin).dot(n) / dn;
        if !(t >= 0.0) {
            return;
        }
        let want = (ray.origin - grab) + ray.dir * t;
        let target_delta = Xform { pos: want, rot: Mat3::IDENTITY };
        let (achieved_delta, moved_parts, orig_cframes) = {
            let Ok(mut ik) = ik_session.0.lock() else { return };
            if ik.is_anchored() {
                return;
            }
            let (delta, moved) = ik.move_to(
                target_delta,
                rustudio_core::mech::IK_MOVE_TRANSLATE_STIFFNESS,
                rustudio_core::mech::IK_MOVE_ROTATE_STIFFNESS,
                self.collisions,
            );
            let origs: Vec<(Ref, Xform)> = moved
                .iter()
                .filter_map(|(r, _)| ik.original_cframes().get(r).map(|cf| (*r, *cf)))
                .collect();
            (delta, moved, origs)
        };
        for (r, cf) in &moved_parts {
            self.game
                .doc
                .set_prop_live(*r, ustr("CFrame"), Variant::CFrame(cf.to_cframe()));
        }
        let pivots = self.part_drag.as_ref().map(|d| d.pivots.clone()).unwrap_or_default();
        apply_model_pivots(&mut self.game.doc, &pivots, achieved_delta);
        if let Some(d) = self.part_drag.as_mut() {
            if let Some(ph) = d.physical.as_mut() {
                for (r, orig_cf) in orig_cframes {
                    ph.originals
                        .entry(r)
                        .or_insert_with(|| Variant::CFrame(orig_cf.to_cframe()));
                }
            }
            let delta_moved = achieved_delta.pos.length() > 1e-4
                || !achieved_delta.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5)
                || !moved_parts.is_empty();
            d.moved |= delta_moved;
        }
    }
}

// ---------------------------------------------------------- collisions

/// Whether two solids overlap by more than `tol` (BasePart.ArePartsTouchingOthers
/// with `overlapIgnored`): separating-axis test over both shapes' face
/// normals and edge-direction cross products.
pub(crate) fn solids_overlap(a: &Solid, b: &Solid, tol: f32) -> bool {
    let (ga, gb) = (a.geometry(), b.geometry());
    let dirs = |g: &Geometry| -> Vec<Vec3> {
        let mut out: Vec<Vec3> = Vec::new();
        for &(i, j) in &g.edges {
            let d = (g.verts[j] - g.verts[i]).normalize_or_zero();
            if d != Vec3::ZERO && !out.iter().any(|o| o.cross(d).length() < 1e-4) {
                out.push(d);
            }
        }
        out
    };
    let mut axes: Vec<Vec3> = ga.faces.iter().chain(&gb.faces).map(|f| f.normal).collect();
    for ea in dirs(&ga) {
        for eb in dirs(&gb) {
            let c = ea.cross(eb);
            if c.length() > 1e-4 {
                axes.push(c.normalize());
            }
        }
    }
    let span = |g: &Geometry, ax: Vec3| {
        g.verts.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| {
            let d = v.dot(ax);
            (lo.min(d), hi.max(d))
        })
    };
    axes.iter().all(|ax| {
        let (a0, a1) = span(&ga, *ax);
        let (b0, b1) = span(&gb, *ax);
        a1.min(b1) - a0.max(b0) > tol
    })
}

/// TransformHandlesImplementation._safelyTransformParts on one handle
/// amount: the wanted amount if it doesn't overlap, else bisect from the
/// last good amount toward it (32 steps, stopping within `eps`), snapping
/// back to the last good one when the result is within 0.001 of it.
pub(crate) fn safe_amount(last_good: f32, wanted: f32, eps: f32, overlaps: impl Fn(f32) -> bool) -> f32 {
    if !overlaps(wanted) {
        return wanted;
    }
    let start = if overlaps(last_good) && !overlaps(0.0) { 0.0 } else { last_good };
    let (mut a, mut b) = (start, wanted);
    for _ in 0..rustudio_core::mech::COLLISION_STEPS {
        if (a - b).abs() < eps {
            break;
        }
        let m = (a + b) * 0.5;
        if overlaps(m) {
            b = m;
        } else {
            a = m;
        }
    }
    if (a - start).abs() < 0.001 {
        start
    } else {
        a
    }
}

impl Editor {
    /// Collisions: whether parts at these (CFrame, Size) would overlap any
    /// part that isn't among them by more than COLLISION_OVERLAP.
    pub(crate) fn overlaps_others(&self, moved: &[(Ref, Xform, Vec3)]) -> bool {
        self.overlaps_others_tol(moved, rustudio_core::mech::COLLISION_OVERLAP)
    }

    pub(crate) fn overlaps_others_tol(&self, moved: &[(Ref, Xform, Vec3)], tol: f32) -> bool {
        let skip: HashSet<Ref> = moved.iter().map(|(r, _, _)| *r).collect();
        let terrain = self.game.terrain_drawn.as_ref().filter(|(_, tr, _)| {
            !matches!(self.game.doc.prop(*tr, "CanCollide"), Some(Variant::Bool(false)))
        });
        let aabb_pad = Vec3::splat((-tol).max(0.0) + 1e-3);
        moved.iter().any(|(r, xf, size)| {
            if terrain.is_some_and(|(_, _, vox)| {
                obb_overlaps_terrain(vox, xf, *size, tol)
            }) {
                return true;
            }
            let kind = self.game.scene.get(*r).map(|sp| sp.draw.mesh).unwrap_or(MeshKind::Block);
            let a = Solid { xf: *xf, size: *size, kind };
            let ra = size.length() * 0.5;
            let h = size.abs() * 0.5;
            let ext = xf.rot.x_axis.abs() * h.x
                + xf.rot.y_axis.abs() * h.y
                + xf.rot.z_axis.abs() * h.z
                + aabb_pad;
            let mut hit = false;
            self.game.scene.query_aabb(xf.pos - ext, xf.pos + ext, |idx, sp| {
                if !skip.contains(&sp.r) {
                    let bd = self.game.scene.bounds[idx];
                    if (bd.truncate() - xf.pos).length() <= ra + bd.w
                        && solids_overlap(&a, &self.solid_of(sp), tol)
                    {
                        hit = true;
                        return false;
                    }
                }
                true
            });
            hit
        })
    }
}

/// H while dragging hides / shows the hotkey help (Studio keeps it as the
/// plugin setting HotkeyUsageHidden).
pub(crate) static HOTKEY_HELP_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Editor {
    /// DraggingParts._getHotkeyList / HotkeyUsageInfo: the key list Studio
    /// shows in the 3D view's bottom-right corner during a free drag
    /// (measured: a 202x161 panel 9 px from the corner, 27 px rows, rgb
    /// 32,34,39 behind, key chips rgb 106,111,129).
    pub(crate) fn draw_drag_hotkeys(&self, painter: &egui::Painter, rect: Rect) {
        if cfg!(target_os = "android")
            || rustudio_core::rustudio_settings::mobile_ui()
            || HOTKEY_HELP_HIDDEN.load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let free: &[(&str, &str)] = &[
            ("T", "Tilt towards camera"),
            ("R", "Rotate around normal"),
            ("\u{2B07}Alt", "Use initial orientation"),
            ("\u{2B07}Shift", "Disable snapping"),
            ("Shift+X/C", "Toggle Snapping"),
            ("H", "Toggle hotkey help"),
        ];
        // DraggingHandle (measured on a Move arrow drag).
        let handle: &[(&str, &str)] = &[
            ("\u{2B07}Shift", "Disable snapping"),
            ("Shift+X/C", "Toggle Snapping"),
            ("\u{2B07}Tab", "Summon Handles"),
            ("H", "Toggle hotkey help"),
        ];
        let rows = if self.part_drag.is_some() {
            free
        } else if self.drag.as_ref().is_some_and(|d| d.handle.tool == crate::app::Tool::Move) {
            handle
        } else {
            return;
        };
        let height = 26.8 * rows.len() as f32 - 0.0;
        let panel = Rect::from_min_size(rect.right_bottom() - egui::vec2(211.0, height + 9.0), egui::vec2(202.0, height));
        painter.rect_filled(panel, 4.0, egui::Color32::from_rgb(32, 34, 39));
        let font = egui::FontId::proportional(11.5);
        for (i, (key, what)) in rows.iter().enumerate() {
            let cy = panel.top() + 13.0 + 26.8 * i as f32;
            let galley = painter.layout_no_wrap(key.to_string(), font.clone(), egui::Color32::from_rgb(235, 236, 240));
            let chip = Rect::from_min_size(Pos2::new(panel.left() + 4.0, cy - 9.0), egui::vec2(galley.size().x + 8.0, 18.0));
            painter.rect_filled(chip, 3.0, egui::Color32::from_rgb(106, 111, 129));
            painter.galley(Pos2::new(chip.left() + 4.0, cy - galley.size().y / 2.0), galley, egui::Color32::WHITE);
            painter.text(
                Pos2::new(chip.right() + 6.0, cy),
                egui::Align2::LEFT_CENTER,
                *what,
                font.clone(),
                egui::Color32::from_rgb(214, 216, 222),
            );
        }
    }
}

/// Whether an enabled joint or rigid constraint already connects `a` and `b`.
fn joined(doc: &rustudio_core::doc::Document, a: Ref, b: Ref) -> bool {
    let matches_pair = |r: Ref, class: &str| {
        (rustudio_core::doc::is_a(class, "JointInstance") || rustudio_core::body::is_rigid_joint(class))
            && rustudio_core::body::joint_enabled(doc, r)
            && rustudio_core::body::joint_parts(doc, r)
                .is_some_and(|(p0, p1)| (p0 == a && p1 == b) || (p0 == b && p1 == a))
    };
    [a, b].iter().any(|&p| {
        doc.dom.get_by_ref(p).is_some()
            && doc
                .dom
                .descendants_of(p)
                .any(|i| matches_pair(i.referent(), &i.class))
    })
}

/// JointPairs' `hasHumanoidAncestor`: recursively checks every ancestor for a
/// child of class `Humanoid` (no surface joints inside a character or its accessories).
fn in_humanoid_model(doc: &rustudio_core::doc::Document, r: Ref) -> bool {
    let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
    while let Some(anc) = cur.filter(|p| p.is_some()) {
        if let Some(inst) = doc.dom.get_by_ref(anc) {
            if inst.class == "Workspace" || inst.class == "DataModel" {
                break;
            }
            if inst.children().iter().any(|c| doc.class_of(*c).is_some_and(|k| k == "Humanoid")) {
                return true;
            }
            cur = Some(inst.parent());
        } else {
            break;
        }
    }
    false
}

/// Studio `ExtrudeHandles.clampWithStep(val, min, max, step)`: clamps `val` into
/// `[min, max]` while keeping it aligned to the `step` grid from `val` (shifting by
/// integer multiples of `step` so shrinking past `MIN_PART_SIZE` stops at the last
/// valid step instead of collapsing to `0.001`).
pub(crate) fn clamp_with_step(val: f64, min: f64, max: f64, step: f64) -> f64 {
    if val < min {
        if step > 0.01 {
            let rem = (min - val) % step;
            if rem.abs() < 1e-9 || (step - rem).abs() < 1e-9 {
                min
            } else {
                min + (step - rem)
            }
        } else {
            min
        }
    } else if val > max {
        if step > 0.01 {
            let rem = (val - max) % step;
            if rem.abs() < 1e-9 || (step - rem).abs() < 1e-9 {
                max
            } else {
                max - (step - rem)
            }
        } else {
            max
        }
    } else {
        val
    }
}

/// Studio `ExtrudeHandles.mouseDrag` scale snapping relative to increment `origin`:
/// snaps the drag **delta** (`origin + round((raw_delta - origin) / grid) * grid`)
/// rather than rounding `extent + raw_delta` to multiples of `grid`, then clamps
/// with `clamp_with_step`. So scaling a `16.5` part inward with `grid = 8` steps
/// `16.5 -> 8.5 -> 0.5` instead of snapping to `16.0`.
pub(crate) fn snap_scale_delta_from(
    extent: f32,
    raw_delta: f32,
    grid: f32,
    symmetric: bool,
    origin: f32,
) -> f32 {
    let e = extent as f64;
    let min_size = rustudio_core::mech::MIN_PART_SIZE as f64;
    let mult = if symmetric { 2.0 } else { 1.0 };
    let g = grid as f64;
    let o = origin as f64;
    let d_snapped = if g > 0.0 {
        o + (((raw_delta as f64 - o) / g + 0.5).floor() * g)
    } else {
        raw_delta as f64
    };
    let delta_size = d_snapped * mult;
    let min_delta = min_size - e;
    let step = if g > 0.0 { g * mult } else { 0.0 };
    let clamped = clamp_with_step(delta_size, min_delta, f64::INFINITY, step);
    (clamped / mult) as f32
}

/// Studio scale-handle delta snapping from `origin = 0.0`.
pub(crate) fn snap_scale_delta(extent: f32, raw_delta: f32, grid: f32, symmetric: bool) -> f32 {
    snap_scale_delta_from(extent, raw_delta, grid, symmetric, 0.0)
}

/// Scale modifiers from ExtrudeHandlesImplementation: Ctrl centers, Alt scales all axes.
pub(crate) fn scaled_size(
    size: Vec3,
    axis: usize,
    delta: f32,
    symmetric: bool,
    uniform: bool,
) -> (Vec3, f32) {
    let mult = if symmetric { 2.0 } else { 1.0 };
    let extent = ((size[axis] as f64 + delta as f64 * mult) as f32)
        .max(rustudio_core::mech::MIN_PART_SIZE);
    let mut result = size;
    if uniform {
        let factor = (extent / size[axis]).max(rustudio_core::mech::MIN_PART_SIZE / size.min_element());
        result *= factor;
    } else {
        result[axis] = extent;
    }
    (result, (result[axis] as f64 - size[axis] as f64) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn studio_grid_rounds_negative_ties_up() {
        assert_eq!(round_grid(-1.5, 1.0), -1.0);
        assert_eq!(round_grid(1.5, 1.0), 2.0);
    }
    #[test]
    fn surface_snap_preserves_normal_coordinate() {
        let face = Xform { pos: Vec3::new(0.5, 3.0, 0.5), rot: Mat3::IDENTITY };
        let bbox = DragBox { basis: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }, offset: Vec3::ZERO, size: Vec3::ONE };
        let d = FreeDrag::begin(bbox, Vec3::new(1.2, 3.0, 2.3), Some(face), Some(1.0), false);
        assert_eq!(d.dragged, Vec3::new(1.5, 3.0, 2.5));
    }
    #[test]
    fn rotated_box_support_extent() {
        let xf = Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::from_rotation_z(std::f32::consts::FRAC_PI_4),
        };
        assert!((half_extent(&xf, Vec3::splat(4.0), Vec3::Y) - 8.0_f32.sqrt()).abs() < 1e-5);
    }
    #[test]
    fn studio_scale_modifiers() {
        let size = Vec3::new(4.0, 2.0, 6.0);
        assert_eq!(
            scaled_size(size, 0, 1.0, false, false).0,
            Vec3::new(5.0, 2.0, 6.0)
        );
        assert_eq!(
            scaled_size(size, 0, 1.0, true, false).0,
            Vec3::new(6.0, 2.0, 6.0)
        );
        assert_eq!(
            scaled_size(size, 0, 2.0, false, true).0,
            Vec3::new(6.0, 3.0, 9.0)
        );
    }
    #[test]
    fn quarter_turn_preserves_group_spacing() {
        let r = glam::Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let a = Vec3::new(2.0, 0.0, 0.0);
        let b = Vec3::new(6.0, 0.0, 0.0);
        assert!((r * a - Vec3::new(0.0, 0.0, -2.0)).length() < 1e-5);
        assert!(((r * b - r * a).length() - 4.0).abs() < 1e-5);
        let tilt = glam::Mat3::from_rotation_x(std::f32::consts::FRAC_PI_2);
        assert!((tilt * Vec3::Y - Vec3::Z).length() < 1e-5);
    }
    #[test]
    fn all_tools_toggle_off_and_switch() {
        use crate::app::Tool;
        for tool in [
            Tool::Select,
            Tool::Move,
            Tool::Scale,
            Tool::Rotate,
            Tool::Transform,
        ] {
            assert_eq!(tool.toggle(tool), Tool::None);
            assert_eq!(Tool::None.toggle(tool), tool);
        }
        assert_eq!(Tool::Move.toggle(Tool::Scale), Tool::Scale);
    }

    #[test]
    fn scale_snap_uses_studio_delta_snapping_and_clamp_with_step() {
        // User repro: scaling a 16.5 part inward with 8-stud increment and Snap to Parts OFF
        // must NOT snap to 16.0; it snaps the delta in 8-stud steps: 16.5 -> 8.5 -> 0.5.
        let big = Vec3::splat(16.5);
        assert_eq!(snap_scale_delta(big.x, -1.0, 8.0, false), 0.0);
        assert_eq!(scaled_size(big, 0, snap_scale_delta(big.x, -1.0, 8.0, false), false, false).0.x, 16.5);
        let d1 = snap_scale_delta(big.x, -5.0, 8.0, false);
        assert_eq!(d1, -8.0);
        assert_eq!(scaled_size(big, 0, d1, false, false).0.x, 8.5);
        let d2 = snap_scale_delta(big.x, -13.0, 8.0, false);
        assert_eq!(d2, -16.0);
        assert_eq!(scaled_size(big, 0, d2, false, false).0.x, 0.5);
        // Dragging further past zero clamps with clampWithStep back to -16.0 (0.5, not 0.001).
        let d3 = snap_scale_delta(big.x, -21.0, 8.0, false);
        assert_eq!(d3, -16.0);
        assert_eq!(scaled_size(big, 0, d3, false, false).0.x, 0.5);

        // Soft-snap increment rebasing on Scale: after hitting a soft snap at +1.0 with
        // increment 2.0, subsequent grid steps advance to +3.0, +5.0, etc.
        assert_eq!(snap_scale_delta_from(4.0, 2.5, 2.0, false, 1.0), 3.0);
        assert_eq!(snap_scale_delta_from(4.0, 4.6, 2.0, false, 1.0), 5.0);

        // Default 1.2-tall part with 0.25 snapping steps in exact 0.25 delta increments.
        let base = Vec3::new(4.0, 1.2, 2.0);
        for (raw_delta, want_y) in [
            (-0.75f32, 0.45f32),
            (-1.00, 0.20),
            (-1.50, 0.20),
            (1.50, 2.70),
            (4.25, 5.45),
            (0.05, 1.20),
        ] {
            let d = snap_scale_delta(base.y, raw_delta, 0.25, false);
            let (s, grow) = scaled_size(base, 1, d, false, false);
            assert!((s.y - want_y).abs() < 1e-5, "raw_delta={raw_delta} got={} want={want_y}", s.y);
            // Bottom face resting on y = 0 (initial pos.y = 0.6) stays anchored at y = 0.
            let new_pos_y = 0.6 + grow * 0.5;
            assert!((new_pos_y - want_y * 0.5).abs() < 1e-5, "raw_delta={raw_delta} pos.y={new_pos_y}");
        }
        // Zero motion or tiny drag stays at 0.0.
        assert_eq!(snap_scale_delta(1.2, 0.0, 0.25, false), 0.0);
        assert_eq!(snap_scale_delta(1.2, -0.05, 0.25, false), 0.0);
        // Symmetric (Ctrl) resize steps by 2*grid per handle step.
        let d_up = snap_scale_delta(1.2, 0.25, 0.25, true);
        assert!((scaled_size(base, 1, d_up, true, false).0.y - 1.70).abs() < 1e-5);
        let d_dn = snap_scale_delta(1.2, -0.25, 0.25, true);
        assert!((scaled_size(base, 1, d_dn, true, false).0.y - 0.70).abs() < 1e-5);
        assert_eq!(snap_scale_delta(1.2, -0.10, 0.25, true), 0.0);
    }

    #[test]
    fn scale_snap_min_size_clamp_and_grow_back_stays_on_grid() {
        // Shrinking an on-grid part past zero stops cleanly at the grid step (0.25),
        // not MIN_PART_SIZE = 0.001, so growing back never accumulates .001 residue.
        let mut size = Vec3::new(4.0, 1.0, 2.0);
        let d_min = snap_scale_delta(size.y, -2.5, 0.25, false);
        size = scaled_size(size, 1, d_min, false, false).0;
        assert_eq!(size.y, 0.25);
        for expected in [0.50f32, 0.75, 1.00, 1.25] {
            let d = snap_scale_delta(size.y, 0.25, 0.25, false);
            size = scaled_size(size, 1, d, false, false).0;
            assert_eq!(size.y, expected);
        }

        // An existing 0.05-thick part shrinks no further at 0.25 snap (stays 0.05),
        // and grows by exact 0.25 delta increments (0.30, 0.55).
        let thin = Vec3::new(1.0, 0.05, 1.0);
        assert_eq!(snap_scale_delta(thin.y, -0.25, 0.25, false), 0.0);
        let d1 = snap_scale_delta(thin.y, 0.25, 0.25, false);
        assert!((scaled_size(thin, 1, d1, false, false).0.y - 0.30).abs() < 1e-5);
        let d2 = snap_scale_delta(thin.y, 0.40, 0.25, false);
        assert!((scaled_size(thin, 1, d2, false, false).0.y - 0.55).abs() < 1e-5);
    }

    #[test]
    fn free_drag_quarter_stud_snaps_flat_floor_and_terrain_cleanly() {
        let baseplate = Solid {
            xf: Xform { pos: Vec3::new(0.0, -10.0, 0.0), rot: Mat3::IDENTITY },
            size: Vec3::new(512.0, 20.0, 512.0),
            kind: MeshKind::Block,
        };
        // Start from an off-grid part like the bug report (-47.058, 0.25, 17.702),
        // size (1.25, 0.5, 6.75), and free-drag onto the flat baseplate with 0.25 snap.
        let start_xf = Xform { pos: Vec3::new(-47.058, 0.25, 17.702), rot: Mat3::IDENTITY };
        let part_size = Vec3::new(1.25, 0.5, 6.75);
        let part = Solid { xf: start_xf, size: part_size, kind: MeshKind::Block };
        let click = Vec3::new(-46.91, 0.5, 18.13);
        let clicked_face = surface_matrix(&part.geometry(), click, Vec3::Y);
        let bbox = DragBox::new(start_xf, &[(start_xf, part_size)], 1);
        let mut d = FreeDrag::begin(bbox, click, Some(clicked_face), Some(0.25), false);

        let hit = Vec3::new(-47.058, 0.0, 17.702);
        let ray = Ray { origin: hit + Vec3::Y * 20.0, dir: -Vec3::Y };
        let surf = d.surface(&ray, Some((hit, Vec3::Y, baseplate))).unwrap();
        let moved = d.target(surf, DragOpts { grid: Some(0.25), align: true, soft: None }).mul(&start_xf);
        assert!((moved.pos.y - 0.25).abs() < 1e-5, "part sits flush on y=0: {:?}", moved.pos);
        // All four side faces align to exact multiples of 0.25 (no .058 / .702 residue).
        let min_x = moved.pos.x - part_size.x * 0.5;
        let min_z = moved.pos.z - part_size.z * 0.5;
        assert!((min_x / 0.25 - (min_x / 0.25).round()).abs() < 1e-4, "min_x={min_x} pos={:?}", moved.pos);
        assert!((min_z / 0.25 - (min_z / 0.25).round()).abs() < 1e-4, "min_z={min_z} pos={:?}", moved.pos);

        // Flat terrain surface (DragHit::Surface) must ALSO snap to the 0.25 world grid,
        // and extending over empty space afterwards must keep the snapped grid.
        let mut d_terrain = FreeDrag::begin(bbox, click, Some(clicked_face), Some(0.25), false);
        let terrain_hit = Vec3::new(-47.058, 0.0, 17.702);
        let terrain_surf = d_terrain
            .surface_hit(&ray, Some(DragHit::Surface(terrain_hit, Vec3::Y)))
            .unwrap();
        let on_terrain = d_terrain
            .target(terrain_surf, DragOpts { grid: Some(0.25), align: true, soft: None })
            .mul(&start_xf);
        let t_min_x = on_terrain.pos.x - part_size.x * 0.5;
        let t_min_z = on_terrain.pos.z - part_size.z * 0.5;
        assert!((on_terrain.pos.y - 0.25).abs() < 1e-5, "terrain pos.y={:?}", on_terrain.pos);
        assert!((t_min_x / 0.25 - (t_min_x / 0.25).round()).abs() < 1e-4, "t_min_x={t_min_x} pos={:?}", on_terrain.pos);
        assert!((t_min_z / 0.25 - (t_min_z / 0.25).round()).abs() < 1e-4, "t_min_z={t_min_z} pos={:?}", on_terrain.pos);

        // Extending the terrain plane over empty space still snaps cleanly to 0.25.
        let ext_hit = Vec3::new(-12.314, 0.0, 8.887);
        let ext_ray = Ray { origin: ext_hit + Vec3::Y * 20.0, dir: -Vec3::Y };
        let ext_surf = d_terrain.surface_hit(&ext_ray, None).unwrap();
        let on_ext = d_terrain
            .target(ext_surf, DragOpts { grid: Some(0.25), align: true, soft: None })
            .mul(&start_xf);
        let e_min_x = on_ext.pos.x - part_size.x * 0.5;
        let e_min_z = on_ext.pos.z - part_size.z * 0.5;
        assert!((e_min_x / 0.25 - (e_min_x / 0.25).round()).abs() < 1e-4, "e_min_x={e_min_x} pos={:?}", on_ext.pos);
        assert!((e_min_z / 0.25 - (e_min_z / 0.25).round()).abs() < 1e-4, "e_min_z={e_min_z} pos={:?}", on_ext.pos);
    }

    #[test]
    fn repeated_move_and_resize_steps_have_no_drift() {
        let mut size = Vec3::new(4.0, 1.2, 2.0);
        let mut pos_y = 0.6f32;
        // First resize steps 1.2 -> 1.45 cleanly; 20 more steps of +0.25 reach exact 6.45.
        let d0 = snap_scale_delta(size.y, 0.30, 0.25, false);
        let (s0, g0) = scaled_size(size, 1, d0, false, false);
        size = s0;
        pos_y += g0 * 0.5;
        assert!((size.y - 1.45).abs() < 1e-6);
        assert!((pos_y - 0.725).abs() < 1e-6);
        for step in 1..=20 {
            let d = snap_scale_delta(size.y, 0.25, 0.25, false);
            let (s, g) = scaled_size(size, 1, d, false, false);
            size = s;
            pos_y += g * 0.5;
            let want = 1.45 + 0.25 * step as f32;
            assert!((size.y - want).abs() < 1e-5);
            assert!((pos_y - want * 0.5).abs() < 1e-5);
        }
        // Repeated snapped Move steps of 0.1 and 0.25 stay exact.
        let mut x = 0.0f32;
        for i in 1..=40 {
            x += rustudio_core::math::snap(0.249, 0.25);
            assert_eq!(x, 0.25 * i as f32);
        }
        assert_eq!(rustudio_core::math::snap(0.375, 0.25), 0.5);
        assert_eq!(rustudio_core::math::snap(0.36, 0.1), 0.4);
    }
}

/// Editor pivot lookup mirrors Model:GetPivot: PrimaryPart (including its
/// PivotOffset), authored WorldPivotData, then the world bounds of descendants.
pub(crate) fn editor_model_pivot(doc: &rustudio_core::doc::Document, r: Ref) -> Option<Xform> {
    if doc.class_of(r)? != "Model" { return None; }
    if let Some(Variant::Ref(pp)) = doc.prop(r, "PrimaryPart") {
        if let Some(Variant::CFrame(cf)) = doc.prop(pp, "CFrame") {
            let base = Xform::from_cframe(&cf);
            let offset = match doc.prop(pp, "PivotOffset") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                _ => Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
            };
            return Some(Xform { pos: base.apply(offset.pos), rot: base.rot * offset.rot });
        }
    }
    if let Some(Variant::OptionalCFrame(Some(cf))) = doc.prop(r, "WorldPivotData") {
        return Some(Xform::from_cframe(&cf));
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for part in doc.dom.descendants_of(r) {
        if !rustudio_core::doc::is_a(&part.class, "BasePart") { continue; }
        let Some(Variant::CFrame(cf)) = doc.prop(part.referent(), "CFrame") else { continue };
        let xf = Xform::from_cframe(&cf);
        let size = match doc.prop(part.referent(), "Size") {
            Some(Variant::Vector3(v)) => rustudio_core::math::v3(v), _ => Vec3::ONE,
        };
        let half = Vec3::new(half_extent(&xf,size,Vec3::X),half_extent(&xf,size,Vec3::Y),half_extent(&xf,size,Vec3::Z));
        lo = lo.min(xf.pos-half); hi = hi.max(xf.pos+half);
    }
    Some(Xform { pos: if lo.is_finite() { (lo+hi)*0.5 } else { Vec3::ZERO }, rot: glam::Mat3::IDENTITY })
}

#[derive(Clone, Debug)]
pub(crate) struct PivotSnapshot { pub r: Ref, old: Option<Variant>, xf: Xform }

pub(crate) fn selected_model_pivots(doc: &rustudio_core::doc::Document) -> Vec<PivotSnapshot> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for root in &doc.selection {
        for r in std::iter::once(*root).chain(doc.dom.descendants_of(*root).map(|i| i.referent())) {
            if !seen.insert(r) || !doc.class_of(r).is_some_and(|c| c == "Model") { continue; }
            if matches!(doc.prop(r,"PrimaryPart"),Some(Variant::Ref(pp)) if doc.dom.get_by_ref(pp).is_some()) { continue; }
            if let Some(xf) = editor_model_pivot(doc,r) {
                result.push(PivotSnapshot { r, old: doc.prop(r,"WorldPivotData"), xf });
            }
        }
    }
    result
}
pub(crate) fn apply_model_pivots(doc: &mut rustudio_core::doc::Document, pivots: &[PivotSnapshot], delta: Xform) {
    for p in pivots {
        let xf = Xform { pos: delta.apply(p.xf.pos), rot: delta.rot * p.xf.rot };
        doc.set_prop_live(p.r,ustr("WorldPivotData"),Variant::OptionalCFrame(Some(xf.to_cframe())));
    }
}

/// Pivot-relative model pivot update (avoids `new.pos - rot * old.pos`
/// cancellation far from the world origin).
pub(crate) fn apply_model_pivots_about(
    doc: &mut rustudio_core::doc::Document,
    pivots: &[PivotSnapshot],
    pivot_old: Vec3,
    pivot_new: Vec3,
    rot: Mat3,
) {
    for p in pivots {
        let xf = p.xf.apply_about(pivot_old, pivot_new, rot);
        doc.set_prop_live(p.r, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(xf.to_cframe())));
    }
}
/// RotateSelectionAction's matrix (Studio): 90° about world +Y.
pub(crate) const ROTATE_MATRIX: Mat3 = Mat3::from_cols(Vec3::NEG_Z, Vec3::Y, Vec3::X);

/// TiltSelectionAction's matrix (Studio): the camera's
/// heading `atan2(back.x, back.z)` in quarters, `floor((θ + 2.25π)·4/2π) & 3`
/// (quarter 0 is θ ∈ [−45°, 45°)), picks 90° about +X,
/// −Z, −X or +Z: the world axis nearest the camera's right, turned forwards.
pub(crate) fn tilt_matrix(cam_forward: Vec3) -> Mat3 {
    let theta = (-cam_forward.x).atan2(-cam_forward.z);
    let q = ((theta + 2.25 * std::f32::consts::PI) * 4.0 / std::f32::consts::TAU).floor() as i32 & 3;
    match q {
        0 => Mat3::from_cols(Vec3::X, Vec3::Z, Vec3::NEG_Y),
        1 => Mat3::from_cols(Vec3::NEG_Y, Vec3::X, Vec3::Z),
        2 => Mat3::from_cols(Vec3::X, Vec3::NEG_Z, Vec3::Y),
        _ => Mat3::from_cols(Vec3::Y, Vec3::NEG_X, Vec3::Z),
    }
}

/// The centre a quarter turn goes about (Studio): the box around every
/// part's corners in `basis`'s frame, back in world space.
pub(crate) fn quarter_turn_centre(parts: &[(Xform, Vec3)], basis: &Xform) -> Vec3 {
    let rt = basis.rot.transpose();
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for (xf, size) in parts {
        let rel_center = xf.pos - basis.pos;
        for i in 0..8 {
            let s = Vec3::new(
                if i & 1 == 0 { -0.5 } else { 0.5 },
                if i & 2 == 0 { -0.5 } else { 0.5 },
                if i & 4 == 0 { -0.5 } else { 0.5 },
            );
            let p = rt * (rel_center + xf.rot * (*size * s));
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    basis.apply((lo + hi) * 0.5)
}

/// Studio's clean-up of a turned CFrame (Studio then Studio):
/// every component to the nearest 1e-6 (|v| < 1e-5 → 0), then the rotation
/// columns re-orthonormalised (Gram-Schmidt, X first).
pub(crate) fn round_turned(xf: Xform) -> Xform {
    fn r(v: f32) -> f32 {
        if v.abs() < 1e-5 {
            0.0
        } else {
            let d = v as f64;
            let rounded = if d > 0.0 {
                (d * 1e6 - 0.5).ceil() / 1e6
            } else {
                (d * 1e6 + 0.5).floor() / 1e6
            };
            rounded as f32
        }
    }
    let pos = Vec3::new(r(xf.pos.x), r(xf.pos.y), r(xf.pos.z));
    let c = |v: Vec3| Vec3::new(r(v.x), r(v.y), r(v.z));
    let x = c(xf.rot.x_axis).normalize();
    let y = c(xf.rot.y_axis);
    let y = (y - x * x.dot(y)).normalize();
    let z = c(xf.rot.z_axis);
    let z = (z - y * y.dot(z) - x * x.dot(z)).normalize();
    Xform { pos, rot: Mat3::from_cols(x, y, z) }
}

/// Turns `parts` (in selection order) by `m` about [`quarter_turn_centre`]
/// and moves the selected Models' WorldPivots with them, as one undo step.
/// Studio takes the box's frame from the last part of its list, which is
/// sorted by heap address (a std::set in Studio), so effectively any
/// part; rustudio uses the last selected part. Locked parts turn too, the
/// grid is ignored, nothing is pushed out of overlaps.
pub(crate) fn quarter_turn_selection(doc: &mut rustudio_core::doc::Document, parts: &[Ref], m: Mat3, tilt: bool) {
    let boxes: Vec<(Ref, Xform, Vec3)> = parts
        .iter()
        .filter_map(|&r| {
            let Some(Variant::CFrame(cf)) = doc.prop(r, "CFrame") else { return None };
            let size = match doc.prop(r, "Size") {
                Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
                _ => Vec3::ONE,
            };
            Some((r, Xform::from_cframe(&cf), size))
        })
        .collect();
    let Some(&(_, basis, _)) = boxes.last() else { return };
    let shapes: Vec<(Xform, Vec3)> = boxes.iter().map(|&(_, xf, size)| (xf, size)).collect();
    let centre = quarter_turn_centre(&shapes, &basis);
    let pivots = selected_model_pivots(doc);
    let mut changes = Vec::new();
    for (r, xf, _) in boxes {
        let old = doc.prop(r, "CFrame");
        let new = Variant::CFrame(round_turned(xf.apply_about(centre, centre, m)).to_cframe());
        doc.set_prop_live(r, ustr("CFrame"), new.clone());
        changes.push((r, ustr("CFrame"), old, new));
    }
    apply_model_pivots_about(doc, &pivots, centre, centre, m);
    changes.extend(pivot_changes(doc, &pivots));
    doc.record_props(if tilt { "SelectionTilt" } else { "SelectionRotate" }, changes);
}

pub(crate) fn pivot_changes(doc: &rustudio_core::doc::Document, pivots: &[PivotSnapshot]) -> Vec<(Ref,rbx_dom_weak::Ustr,Option<Variant>,Variant)> {
    pivots.iter().filter_map(|p| Some((p.r,ustr("WorldPivotData"),p.old.clone(),doc.prop(p.r,"WorldPivotData")?))).collect()
}

#[cfg(test)]
mod quarter_turn_tests {
    use super::*;
    use super::quarter_turn_cases::*;
    use rbx_dom_weak::InstanceBuilder;

    fn xf(c: &[f32; 12]) -> Xform {
        Xform {
            pos: Vec3::new(c[0], c[1], c[2]),
            rot: Mat3::from_cols(Vec3::new(c[3], c[6], c[9]), Vec3::new(c[4], c[7], c[10]), Vec3::new(c[5], c[8], c[11])),
        }
    }
    fn close(name: &str, what: &str, got: Xform, want: &[f32; 12]) {
        let w = xf(want);
        assert!(
            got.pos.abs_diff_eq(w.pos, 2e-4) && got.rot.abs_diff_eq(w.rot, 2e-4),
            "{name} {what}: got {:?} {:?}, Studio {want:?}",
            got.pos,
            got.rot
        );
    }

    /// Every measured case, run through the same code as the editor action:
    /// the parts in Studio's list order (its frame part last), the matrix
    /// from the camera, then the CFrames, pivots and the undo step.
    #[test]
    fn studio_quarter_turns() {
        for &(name, sel, model, cam_pos, tilt, want) in CASES {
            let mut doc = rustudio_core::doc::Document::empty();
            let root = doc.dom.root_ref();
            let parent = if model {
                doc.dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("WorldPivotData", Variant::OptionalCFrame(Some(pivot().to_cframe()))))
            } else {
                root
            };
            let mut refs = Vec::new();
            for &p in sel {
                let (c, size) = part(p);
                let parent = if model && p != "C" { parent } else { root };
                let mut b = InstanceBuilder::new("Part").with_name(p).with_property("CFrame", c.to_cframe()).with_property("Size", rbx_dom_weak::types::Vector3::new(size[0], size[1], size[2]));
                if name == "locked_ab" && p == "B" {
                    b = b.with_property("Locked", true);
                }
                refs.push((p, doc.dom.insert(parent, b)));
            }
            doc.selection = if model { vec![parent] } else { refs.iter().map(|r| r.1).collect() };
            if model && sel.contains(&"C") {
                doc.selection.push(refs.iter().find(|r| r.0 == "C").unwrap().1);
            }
            let fwd = (Vec3::new(0.0, 2.0, 0.0) - Vec3::from(cam_pos)).normalize();
            let m = if tilt { tilt_matrix(fwd) } else { ROTATE_MATRIX };
            let parts: Vec<Ref> = refs.iter().map(|r| r.1).collect();
            quarter_turn_selection(&mut doc, &parts, m, tilt);
            for (n, c) in want.iter() {
                let got = if *n == "M" {
                    super::editor_model_pivot(&doc, parent).unwrap()
                } else {
                    let r = refs.iter().find(|r| r.0 == *n).unwrap().1;
                    let Some(Variant::CFrame(cf)) = doc.prop(r, "CFrame") else { panic!() };
                    Xform::from_cframe(&cf)
                };
                close(name, n, got, c);
            }
            doc.undo();
            for (p, r) in &refs {
                let Some(Variant::CFrame(cf)) = doc.prop(*r, "CFrame") else { panic!() };
                let got = Xform::from_cframe(&cf);
                let want = part(p).0;
                assert!(got.pos.abs_diff_eq(want.pos, 1e-5) && got.rot.abs_diff_eq(want.rot, 1e-5), "{name} {p} after undo");
            }
        }
    }

    #[test]
    fn tilt_quarters_follow_the_camera_heading() {
        // Back vector straight along an axis, and both sides of the 45° seams.
        let at = |deg: f32| {
            let t = deg.to_radians();
            tilt_matrix(-Vec3::new(t.sin(), -0.6, t.cos()).normalize())
        };
        let x = Mat3::from_cols(Vec3::X, Vec3::Z, Vec3::NEG_Y);
        assert_eq!(at(0.0), x);
        assert_eq!(at(44.0), x);
        assert_eq!(at(-45.0), x);
        assert_eq!(at(46.0), Mat3::from_cols(Vec3::NEG_Y, Vec3::X, Vec3::Z));
        assert_eq!(at(180.0), Mat3::from_cols(Vec3::X, Vec3::NEG_Z, Vec3::Y));
        assert_eq!(at(-90.0), Mat3::from_cols(Vec3::Y, Vec3::NEG_X, Vec3::Z));
        // The matrices are exact quarter turns about the camera-right axis.
        for deg in [0.0f32, 90.0, 180.0, 270.0] {
            let t = deg.to_radians();
            let back = Vec3::new(t.sin(), 0.0, t.cos());
            let right = Vec3::Y.cross(back);
            let want = Mat3::from_axis_angle(right, std::f32::consts::FRAC_PI_2);
            assert!(at(deg).abs_diff_eq(want, 1e-6), "{deg}");
        }
        assert!(ROTATE_MATRIX.abs_diff_eq(Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2), 1e-7));
    }

    #[test]
    fn turned_cframes_are_rounded_like_studio() {
        let t = round_turned(Xform { pos: Vec3::new(1.000_000_4, -2.000_000_6, 0.000_004), rot: Mat3::from_rotation_y(0.3) });
        assert_eq!(t.pos, Vec3::new(1.0, -2.000001, 0.0));
        assert!((t.rot.x_axis.length() - 1.0).abs() < 1e-6);
    }
}

/// Ctrl+R / Ctrl+T measured in an offline Studio (docs/MECHANICS.md "Ctrl+R /
/// Ctrl+T"): three anchored parts, the parts in Studio's internal list order
/// (the last one gives the box frame, see `quarter_turn_selection`), an
/// optional Model (WorldPivot `pivot()`, no PrimaryPart) holding A and B, the camera at `cam_pos`
/// looking at (0,2,0), Rotate or Tilt, and Studio's CFrame:GetComponents()
/// afterwards ("M" = the Model's GetPivot()).
#[cfg(test)]
pub(crate) mod quarter_turn_cases {
    use rustudio_core::math::Xform;
    use glam::{Mat3, Vec3};

    pub type Cf = [f32; 12];
    /// `CFrame.new(p) * CFrame.Angles(x, y, z)`.
    pub fn angles(p: [f32; 3], x: f32, y: f32, z: f32) -> Xform {
        Xform { pos: Vec3::from(p), rot: Mat3::from_rotation_x(x) * Mat3::from_rotation_y(y) * Mat3::from_rotation_z(z) }
    }
    /// The parts' starting CFrames and sizes.
    pub fn part(name: &str) -> (Xform, [f32; 3]) {
        match name {
            "A" => (angles([1.3, 2.7, -0.4], 0.3, 0.5, 0.1), [2.0, 4.0, 6.0]),
            "B" => (angles([6.0, 1.0, 3.0], 0.0, 0.4, 0.0), [1.0, 2.0, 3.0]),
            _ => (angles([-3.0, 5.0, 2.0], 0.2, 0.0, 0.7), [3.0, 1.0, 1.0]),
        }
    }
    /// The Model's WorldPivot.
    pub fn pivot() -> Xform {
        angles([5.0, 7.0, 1.0], 0.0, 0.5, 0.2)
    }
    const FRONT: [f32; 3] = [0.0, 20.0, 20.0];
    #[allow(clippy::type_complexity)]
    pub const CASES: &[(&str, &[&str], bool, [f32; 3], bool, &[(&str, Cf)])] = &[
        ("single_r", &["A"], false, FRONT, false, &[("A", [1.30000, 2.70000, -0.40000, -0.42622, 0.33977, 0.83839, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943])]),
        ("multi_r_frame_c", &["A", "B", "C"], false, FRONT, false, &[
            ("A", [0.65142, 2.70000, 1.18967, -0.42622, 0.33977, 0.83839, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943]),
            ("B", [4.05142, 1.00000, -3.51033, -0.38942, 0.00000, 0.92106, 0.00000, 1.00000, 0.00000, -0.92106, 0.00000, -0.38942]),
            ("C", [3.05142, 5.00000, 5.48967, 0.12799, 0.15195, 0.98007, 0.63138, 0.74960, -0.19867, -0.76484, 0.64422, 0.00000])]),
        ("multi_r_frame_a", &["C", "B", "A"], false, FRONT, false, &[
            ("A", [-1.78487, 2.70000, 2.10988, -0.42622, 0.33977, 0.83839, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943]),
            ("B", [1.61513, 1.00000, -2.59012, -0.38942, 0.00000, 0.92106, 0.00000, 1.00000, 0.00000, -0.92106, 0.00000, -0.38942]),
            ("C", [0.61513, 5.00000, 6.40988, 0.12799, 0.15195, 0.98007, 0.63138, 0.74960, -0.19867, -0.76484, 0.64422, 0.00000])]),
        ("model_pivot_r", &["A", "B"], true, FRONT, false, &[
            ("A", [1.66464, 2.70000, 2.01807, -0.42622, 0.33977, 0.83839, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943]),
            ("B", [5.06465, 1.00000, -2.68193, -0.38942, 0.00000, 0.92106, 0.00000, 1.00000, 0.00000, -0.92106, 0.00000, -0.38942]),
            ("M", [3.06465, 7.00000, -1.68193, -0.46987, 0.09525, 0.87758, 0.19867, 0.98007, 0.00000, -0.86009, 0.17435, -0.47943])]),
        ("model_and_part_r", &["A", "B", "C"], true, FRONT, false, &[
            ("A", [0.65142, 2.70000, 1.18967, -0.42622, 0.33977, 0.83839, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943]),
            ("C", [3.05142, 5.00000, 5.48967, 0.12799, 0.15195, 0.98007, 0.63138, 0.74960, -0.19867, -0.76484, 0.64422, 0.00000]),
            ("M", [2.05142, 7.00000, -2.51033, -0.46987, 0.09525, 0.87758, 0.19867, 0.98007, 0.00000, -0.86009, 0.17435, -0.47943])]),
        ("locked_ab", &["B", "A"], false, FRONT, false, &[
            ("A", [1.92850, 2.70000, 2.85312, -0.42622, 0.33977, 0.83839, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943]),
            ("B", [5.32850, 1.00000, -1.84688, -0.38942, 0.00000, 0.92106, 0.00000, 1.00000, 0.00000, -0.92106, 0.00000, -0.38942])]),
        ("tilt_front", &["A"], false, FRONT, true, &[("A", [1.30000, 2.70000, -0.40000, 0.87320, -0.08761, 0.47943, 0.42622, -0.33977, -0.83839, 0.23635, 0.93642, -0.25934])]),
        ("tilt_from_plus_x", &["A"], false, [20.0, 10.0, 5.0], true, &[("A", [1.30000, 2.70000, -0.40000, 0.23635, 0.93642, -0.25934, -0.87320, 0.08761, -0.47943, -0.42622, 0.33977, 0.83839])]),
        ("tilt_from_back", &["A"], false, [-6.0, 10.0, -20.0], true, &[("A", [1.30000, 2.70000, -0.40000, 0.87320, -0.08761, 0.47943, -0.42622, 0.33977, 0.83839, -0.23635, -0.93642, 0.25934])]),
        ("tilt_multi_from_minus_x", &["A", "B", "C"], false, [-20.0, 5.0, 3.0], true, &[
            ("A", [2.16897, 2.62788, -0.40000, -0.23635, -0.93642, 0.25934, 0.87320, -0.08761, 0.47943, -0.42622, 0.33977, 0.83839]),
            ("B", [3.86897, 7.32788, 3.00000, 0.00000, -1.00000, 0.00000, 0.92106, 0.00000, 0.38942, -0.38942, 0.00000, 0.92106]),
            ("C", [-0.13103, -1.67212, 2.00000, -0.63138, -0.74960, 0.19867, 0.76484, -0.64422, 0.00000, 0.12799, 0.15195, 0.98007])]),
    ];
}

#[cfg(test)]
mod model_pivot_tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    #[test]
    fn studio_world_pivot_translation_and_undo() {
        let mut doc = rustudio_core::doc::Document::empty();
        let model = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("Model")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(Xform { pos: Vec3::new(23.,5.,1.), rot: glam::Mat3::IDENTITY }.to_cframe()))));
        let part = doc.dom.insert(model, InstanceBuilder::new("Part")
            .with_property("CFrame", Xform { pos: Vec3::new(20.,2.,0.), rot: glam::Mat3::IDENTITY }.to_cframe()));
        doc.selection = vec![model];
        let pivots = selected_model_pivots(&doc);
        apply_model_pivots(&mut doc,&pivots,Xform { pos: Vec3::new(2.,0.,0.),rot: glam::Mat3::IDENTITY });
        assert_eq!(editor_model_pivot(&doc,model).unwrap().pos,Vec3::new(25.,5.,1.));
        doc.record_props("Drag",pivot_changes(&doc,&pivots));
        doc.undo();
        assert_eq!(editor_model_pivot(&doc,model).unwrap().pos,Vec3::new(23.,5.,1.));
        doc.set_prop_live(model,ustr("PrimaryPart"),Variant::Ref(part));
        doc.set_prop_live(part,ustr("CFrame"),Variant::CFrame(Xform {pos:Vec3::new(22.,2.,0.),rot:glam::Mat3::IDENTITY}.to_cframe()));
        doc.set_prop_live(part,ustr("PivotOffset"),Variant::CFrame(Xform {pos:Vec3::new(1.,2.,3.),rot:glam::Mat3::IDENTITY}.to_cframe()));
        assert_eq!(editor_model_pivot(&doc,model).unwrap().pos,Vec3::new(23.,4.,3.));
        assert!(selected_model_pivots(&doc).is_empty());
    }
}

/// Snapshot the copies at the duplication point without changing drag geometry.
pub(crate) fn pivot_undo_baseline(doc: &rustudio_core::doc::Document, pivots: &[PivotSnapshot]) -> Vec<PivotSnapshot> {
    pivots.iter().cloned().map(|mut p| { p.old = doc.prop(p.r, "WorldPivotData"); p }).collect()
}


/// The drags measured in an offline Studio (docs/MECHANICS.md "Freeform drag
/// parity"), shared by the unit tests and the editor self-test
/// (selftest/drag_parity.rs): the scenes and Studio's resulting CFrames.
pub(crate) mod studio_cases {
    use super::*;

    pub fn ang(x: f32, y: f32, z: f32) -> Mat3 {
        Mat3::from_rotation_x(x.to_radians()) * Mat3::from_rotation_y(y.to_radians()) * Mat3::from_rotation_z(z.to_radians())
    }
    pub fn solid(pos: [f32; 3], size: [f32; 3], rot: Mat3, kind: MeshKind) -> Solid {
        Solid { xf: Xform { pos: Vec3::from(pos), rot }, size: Vec3::from(size), kind }
    }
    pub fn block(pos: [f32; 3], size: [f32; 3]) -> Solid {
        solid(pos, size, Mat3::IDENTITY, MeshKind::Block)
    }

    /// The scene of a case: named solids, the dragged names, the box basis
    /// (pivot) and how many objects were selected.
    pub fn scene(name: &str) -> (Vec<(&'static str, Solid)>, Vec<&'static str>, Xform, usize) {
        let mut s = vec![("Baseplate", block([0.0, -2.0, 0.0], [512.0, 4.0, 512.0]))];
        let id = Mat3::IDENTITY;
        if name.starts_with("model") {
            let mut b = block([3.0, 1.0, 0.0], [2.0, 2.0, 2.0]);
            let pivot = if name.starts_with("model_tiltpp") {
                b.xf.rot = ang(25.0, 0.0, 0.0);
                b.xf
            } else if name.starts_with("model_tilt") {
                Xform { pos: Vec3::new(5.0, 7.0, 1.0), rot: ang(30.0, 0.0, 15.0) }
            } else if name == "model_primary" {
                b.xf.rot = ang(0.0, 30.0, 0.0);
                b.xf
            } else if name.starts_with("model_pivot") {
                Xform { pos: Vec3::new(5.0, 7.0, 1.0), rot: ang(0.0, 30.0, 0.0) }
            } else {
                Xform { pos: Vec3::new(1.0, 2.0, 0.0), rot: id }
            };
            s.push(("A", block([0.0, 2.0, 0.0], [4.0; 3])));
            s.push(("B", b));
            return (s, vec!["A", "B"], pivot, 1);
        }
        if name.starts_with("group") {
            let p2 = if name.starts_with("group_tilt") {
                solid([-4.0, 1.5, 3.0], [2.0; 3], ang(30.0, 0.0, 20.0), MeshKind::Block)
            } else {
                solid([-4.0, 1.0, 3.0], [2.0; 3], ang(0.0, 30.0, 0.0), MeshKind::Block)
            };
            s.push(("Probe", block([0.0, 2.0, 0.0], [4.0; 3])));
            s.push(("Probe2", p2));
            let grabbed = if name.ends_with("grab_p2") { p2.xf } else { s[1].1.xf };
            return (s, vec!["Probe", "Probe2"], grabbed, 2);
        }
        let rot = if name.starts_with("rotated") { ang(0.0, 30.0, 0.0) } else { id };
        let probe = solid([0.0, 2.0, 0.0], [2.0, 4.0, 6.0], rot, MeshKind::Block);
        s.push(("Probe", probe));
        if name.starts_with("wedge") {
            s.push(("Wedge", solid([8.0, 2.0, -4.0], [6.0, 4.0, 6.9282], ang(0.0, 180.0, 0.0), MeshKind::Wedge)));
        }
        if name.starts_with("part_top") {
            s.push(("Target", block([9.0, 2.0, -8.0], [12.0, 4.0, 12.0])));
        }
        if name.starts_with("part_side") {
            s.push(("Wall", block([8.0, 4.0, -8.0], [8.0, 8.0, 4.0])));
        }
        (s, vec!["Probe"], probe.xf, 1)
    }

    pub const CASES: &[(&str, (f32, f32), (f32, f32), Option<f32>, &str, &[(&str, [f32; 12])])] = &[
        ("flat_snap1", (441.0, 319.0), (538.0, 298.0), Some(1.0), "", &[("Probe", [6.00000, 2.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("flat_snap05", (441.0, 319.0), (538.0, 298.0), Some(0.5), "", &[("Probe", [7.00000, 2.00000, -7.50000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("flat_snapoff", (441.0, 319.0), (538.0, 298.0), None, "", &[("Probe", [6.78342, 2.00000, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("flat_rot_r", (441.0, 319.0), (538.0, 298.0), Some(1.0), "r", &[("Probe", [6.00000, 2.00000, -5.00000, 0.00000, 0.00000, 1.00000, 0.00000, 1.00000, 0.00000, -1.00000, 0.00000, 0.00000])]),
        ("flat_tilt_t", (441.0, 319.0), (538.0, 298.0), Some(1.0), "t", &[("Probe", [6.00000, 3.00000, -8.00000, 1.00000, 0.00000, 0.00000, 0.00000, 0.00000, -1.00000, 0.00000, 1.00000, 0.00000])]),
        ("flat_r_t", (441.0, 319.0), (538.0, 298.0), None, "rt", &[("Probe", [6.51291, 1.00000, -8.25159, 0.00000, 0.00000, 1.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000])]),
        ("wedge30", (441.0, 319.0), (552.0, 300.0), Some(1.0), "", &[("Probe", [6.00000, 4.73205, -2.26795, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("wedge30_off", (441.0, 319.0), (552.0, 300.0), None, "", &[("Probe", [6.95338, 4.45120, -1.78150, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("part_top", (441.0, 319.0), (583.0, 221.0), Some(1.0), "", &[("Probe", [9.00000, 6.00000, -11.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("part_top_off", (441.0, 319.0), (583.0, 221.0), None, "", &[("Probe", [9.79344, 6.00000, -10.38101, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("part_side", (441.0, 319.0), (584.0, 232.0), Some(1.0), "", &[("Probe", [8.00000, 3.00000, -3.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("part_side_off", (441.0, 319.0), (584.0, 232.0), None, "", &[("Probe", [8.75779, 3.20530, -3.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("group", (441.0, 319.0), (538.0, 298.0), Some(1.0), "", &[("Probe", [6.00000, 2.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("Probe2", [2.00000, 1.00000, -4.00000, 0.86603, 0.00000, 0.50000, 0.00000, 1.00000, 0.00000, -0.50000, 0.00000, 0.86603])]),
        ("group_off", (441.0, 319.0), (538.0, 298.0), None, "", &[("Probe", [6.78342, 2.00000, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("Probe2", [2.78342, 1.00000, -4.04042, 0.86603, 0.00000, 0.50000, 0.00000, 1.00000, 0.00000, -0.50000, 0.00000, 0.86603])]),
        ("model_nopp", (441.0, 319.0), (538.0, 298.0), Some(1.0), "", &[("M", [7.00000, 2.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("A", [6.00000, 2.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("B", [9.00000, 1.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("model_pivot", (441.0, 319.0), (538.0, 298.0), Some(1.0), "", &[("M", [11.00000, 7.00000, -6.00000, 0.86603, 0.00000, 0.50000, 0.00000, 1.00000, 0.00000, -0.50000, 0.00000, 0.86603]), ("A", [6.00000, 2.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("B", [9.00000, 1.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("model_primary", (441.0, 319.0), (538.0, 298.0), Some(1.0), "", &[("M", [9.00000, 1.00000, -7.00000, 0.86603, 0.00000, 0.50000, 0.00000, 1.00000, 0.00000, -0.50000, 0.00000, 0.86603]), ("A", [6.00000, 2.00000, -7.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("B", [9.00000, 1.00000, -7.00000, 0.86603, 0.00000, 0.50000, 0.00000, 1.00000, 0.00000, -0.50000, 0.00000, 0.86603])]),
        ("model_pivot_off", (441.0, 319.0), (538.0, 298.0), None, "", &[("M", [11.78342, 7.00000, -6.04042, 0.86603, 0.00000, 0.50000, 0.00000, 1.00000, 0.00000, -0.50000, 0.00000, 0.86603]), ("A", [6.78342, 2.00000, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("B", [9.78342, 1.00000, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("group_tilt_off", (441.0, 319.0), (538.0, 298.0), None, "", &[("Probe", [6.78342, 2.11000, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("Probe2", [2.78342, 1.61000, -4.04042, 0.93969, -0.34202, 0.00000, 0.29620, 0.81380, -0.50000, 0.17101, 0.46985, 0.86603])]),
        ("model_tilt_off", (441.0, 319.0), (538.0, 298.0), None, "", &[("M", [11.78342, 9.62708, -6.04042, 0.96593, -0.25882, 0.00000, 0.22414, 0.83652, -0.50000, 0.12941, 0.48296, 0.86603]), ("A", [6.78342, 4.62708, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("B", [9.78342, 3.62708, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000])]),
        ("model_tiltpp_off", (441.0, 319.0), (538.0, 298.0), None, "", &[("M", [9.78342, 2.53209, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 0.90631, -0.42262, 0.00000, 0.42262, 0.90631]), ("A", [6.78342, 3.53209, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("B", [9.78342, 2.53209, -7.04042, 1.00000, 0.00000, 0.00000, 0.00000, 0.90631, -0.42262, 0.00000, 0.42262, 0.90631])]),
        ("rotated_r", (437.0, 313.0), (538.0, 298.0), None, "r", &[("Probe", [7.00563, 2.00000, -5.93604, -0.50000, 0.00000, 0.86603, 0.00000, 1.00000, 0.00000, -0.86603, 0.00000, -0.50000])]),
        ("rotated_t", (437.0, 313.0), (538.0, 298.0), None, "t", &[("Probe", [6.19330, 3.00000, -7.92103, 0.86603, 0.50000, 0.00000, 0.00000, 0.00000, -1.00000, -0.50000, 0.86603, 0.00000])]),
        ("wedge_r", (441.0, 319.0), (552.0, 300.0), None, "r", &[("Probe", [6.68287, 3.01916, -1.30114, 0.00000, 0.00000, 1.00000, 0.00000, 1.00000, 0.00000, -1.00000, 0.00000, 0.00000])]),
        ("group_tilt_r", (441.0, 319.0), (538.0, 298.0), None, "rt", &[("Probe", [6.51291, 5.28171, -8.25159, 0.00000, 0.00000, 1.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000]), ("Probe2", [9.51291, 1.28171, -8.75159, 0.17101, 0.46985, 0.86603, 0.93969, -0.34202, 0.00000, 0.29620, 0.81380, -0.50000])]),
        ("model_tilt_r", (441.0, 319.0), (538.0, 298.0), None, "t", &[("M", [11.81823, 5.49907, -3.70759, 0.96593, 0.00000, 0.25882, 0.22414, -0.50000, -0.83652, 0.12941, 0.86603, -0.48296]), ("A", [6.36854, 4.45521, -8.20327, 0.93301, 0.08710, 0.34914, 0.34592, 0.05024, -0.93692, -0.09914, 0.99493, 0.01675]), ("B", [9.08048, 5.44272, -9.49564, 0.93301, 0.08710, 0.34914, 0.34592, 0.05024, -0.93692, -0.09914, 0.99493, 0.01675])]),
        ("group_tilt_grab_p2", (354.0, 383.0), (538.0, 298.0), None, "", &[("Probe", [11.11370, 5.87141, -10.02208, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000, 0.00000, 0.00000, 0.00000, 1.00000]), ("Probe2", [7.11370, 5.37141, -7.02208, 0.93969, -0.34202, 0.00000, 0.29620, 0.81380, -0.50000, 0.17101, 0.46985, 0.86603])]),
    ];
}

/// The drags measured in an offline Studio (docs/MECHANICS.md "Freeform drag
/// parity"): 862x675 viewport, Camera.CFrame = lookAt((0,20,20), (0,2,0)),
/// FieldOfView 70, a 512x4x512 baseplate at (0,-2,0); press / release pixels
/// and DraggerService.LinearSnapIncrement as used there; R / T pressed
/// mid-drag. Expected values are Studio's CFrame:GetComponents() after the
/// drag (models: their parts; rows are x y z then the rotation row-major).
#[cfg(test)]
mod studio_parity_tests {
    use super::*;
    use super::studio_cases::*;
    use rustudio_render::camera::Camera;
    use egui::Vec2;

    const W: f32 = 862.0;
    const H: f32 = 675.0;

    fn cam() -> Camera {
        let mut c = Camera::default();
        c.pos = Vec3::new(0.0, 20.0, 20.0);
        let f = (Vec3::new(0.0, 2.0, 0.0) - c.pos).normalize();
        let r = f.cross(Vec3::Y).normalize();
        let u = r.cross(f);
        c.set_rotation(Mat3::from_cols(r, u, -f));
        c.fov_deg = 70.0;
        c
    }
    fn ray(px: f32, py: f32) -> Ray {
        cam().ray(Rect::from_min_size(Pos2::ZERO, Vec2::new(W, H)), Pos2::new(px, py))
    }
    fn nearest(s: &[(&str, Solid)], ray: &Ray, skip: &[&str]) -> Option<(Vec3, Vec3, Solid)> {
        s.iter()
            .filter(|(n, _)| !skip.contains(n))
            .filter_map(|(_, so)| so.raycast(ray).map(|(t, n)| (t, n, *so)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(t, n, so)| (ray.at(t), n, so))
    }

    /// The editor's drag (start_part_drag / rotate / update_part_drag) on a
    /// plain list of solids.
    fn simulate(name: &str, press: (f32, f32), release: (f32, f32), grid: Option<f32>, keys: &str) -> Vec<(&'static str, Xform)> {
        let (s, sel, basis, objects) = scene(name);
        let pr = ray(press.0, press.1);
        let (click, n, clicked) = nearest(&s, &pr, &[]).expect("press hits a part");
        let carried: Vec<(&'static str, Solid)> = s.iter().filter(|(n, _)| sel.contains(n)).copied().collect();
        let boxes: Vec<(Xform, Vec3)> = carried.iter().map(|(_, so)| (so.xf, so.size)).collect();
        let bbox = DragBox::new(basis, &boxes, objects);
        let face = surface_matrix(&clicked.geometry(), click, n);
        let mut d = FreeDrag::begin(bbox, click, Some(face), grid, false);
        let rr = ray(release.0, release.1);
        for k in keys.chars() {
            let axis = if k == 't' {
                cam().right()
            } else {
                d.surface(&rr, nearest(&s, &rr, &sel)).unwrap().m.rot.col(1)
            };
            let m = d.surface(&rr, nearest(&s, &rr, &sel)).map(|s| s.m);
            d.turn(axis, m, false);
        }
        let surface = d.surface(&rr, nearest(&s, &rr, &sel)).expect("release over a surface");
        // (Measured with Align Dragged Objects and Snap to Parts off.)
        let t = d.target(surface, DragOpts { grid, align: false, soft: None });
        let mut out: Vec<(&'static str, Xform)> = carried.iter().map(|(n, so)| (*n, t.mul(&so.xf))).collect();
        if name.starts_with("model") {
            // The Model's pivot moves with it (WorldPivot / PrimaryPart).
            out.push(("M", t.mul(&basis)));
        }
        out
    }


    #[test]
    fn studio_freeform_drags() {
        let mut bad = Vec::new();
        for (name, press, release, grid, keys, expect) in CASES {
            let got = simulate(name, *press, *release, *grid, keys);
            for (part, want) in expect.iter() {
                let Some((_, xf)) = got.iter().find(|(n, _)| n == part) else {
                    bad.push(format!("{name}/{part}: not dragged"));
                    continue;
                };
                let pos_err = (xf.pos - Vec3::new(want[0], want[1], want[2])).abs().max_element();
                let mut rot_err = 0.0f32;
                for i in 0..3 {
                    for j in 0..3 {
                        rot_err = rot_err.max((xf.rot.col(j)[i] - want[3 + i * 3 + j]).abs());
                    }
                }
                // Studio prints 5 decimals: position within 0.001, rotation
                // to the printed precision.
                if pos_err > 0.001 || rot_err > 2e-5 {
                    bad.push(format!("{name}/{part}: pos {:?} rot err {rot_err} pos err {pos_err}", xf.pos));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// Join Surfaces after the Studio drags (studio_joins): one Weld per
    /// touching pair, parented to the moved part, C0 / C1 as Studio made them.
    #[test]
    fn studio_join_surfaces() {
        let base = block([0.0, -2.0, 0.0], [512.0, 4.0, 512.0]);
        let probe = |p: [f32; 3]| block(p, [2.0, 4.0, 6.0]);
        let check = |moved: Solid, other: Solid, c0: [f32; 12], c1: [f32; 12]| {
            let (a, b) = joint_between(&moved, &other).expect("touching faces weld");
            for (xf, w) in [(a, c0), (b, c1)] {
                assert!((xf.pos - Vec3::new(w[0], w[1], w[2])).abs().max_element() < 1e-3, "{xf:?} vs {w:?}");
                for i in 0..3 {
                    for j in 0..3 {
                        assert!((xf.rot.col(j)[i] - w[3 + i * 3 + j]).abs() < 1e-4, "{xf:?} vs {w:?}");
                    }
                }
            }
        };
        let down = [1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0];
        let cat = |p: [f32; 3], r: [f32; 9]| {
            let mut o = [0.0; 12];
            o[..3].copy_from_slice(&p);
            o[3..].copy_from_slice(&r);
            o
        };
        // Probe dropped on the baseplate (snap 1) and snapped off.
        check(probe([6.0, 2.0, -7.0]), base, cat([0.0, -2.0, 0.0], down), cat([6.0, 2.0, -7.0], down));
        check(probe([6.78342, 2.0, -7.04042]), base, cat([0.0, -2.0, 0.0], down), cat([6.7834, 2.0, -7.0404], down));
        // On top of Target (12x4x12 at (9,2,-8)).
        check(probe([9.0, 6.0, -11.0]), block([9.0, 2.0, -8.0], [12.0, 4.0, 12.0]), cat([0.0, -2.0, 0.0], down), cat([0.0, 2.0, -3.0], down));
        // Against Wall's +Z face (8x8x4 at (8,4,-8)).
        let front = [1.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, -1.0];
        check(probe([8.0, 3.0, -3.0]), block([8.0, 4.0, -8.0], [8.0, 8.0, 4.0]), cat([0.0, 0.0, -3.0], front), cat([0.0, -1.0, 2.0], front));
        // The group's rotated cube.
        let p2 = solid([2.0, 1.0, -4.0], [2.0; 3], ang(0.0, 30.0, 0.0), MeshKind::Block);
        check(p2, base, cat([0.0, -1.0, 0.0], down), cat([2.0, 2.0, -4.0], [0.866, 0.5, 0.0, 0.0, 0.0, -1.0, -0.5, 0.866, 0.0]));
        // Not touching: lifted 0.1 off the baseplate, or a wall face beside it.
        assert!(joint_between(&probe([6.0, 2.1, -7.0]), &base).is_none());
        assert!(joint_between(&probe([6.0, 2.0, -7.0]), &block([20.0, 2.0, -7.0], [4.0; 3])).is_none());
    }

    /// Collisions on a Move handle (Studio: a 4-stud cube at the origin
    /// dragged along +X into a 2x8x8 wall at (8,4,0) stopped at x = 5.00074,
    /// overlapping by less than 0.001; Collisions off it went to 7.98286).
    #[test]
    fn studio_move_handle_collision() {
        let wall = block([8.0, 4.0, 0.0], [2.0, 8.0, 8.0]);
        let at = |x: f32| block([x, 2.0, 0.0], [4.0; 3]);
        let hits = |x: f32| solids_overlap(&at(x), &wall, rustudio_core::mech::COLLISION_OVERLAP);
        // The mouse passes through intermediate points as Studio's did.
        let mut good = 0.0;
        for i in 1..=16 {
            good = safe_amount(good, 7.98286 * i as f32 / 16.0, rustudio_core::mech::COLLISION_EPS, hits);
        }
        assert!((good - 5.00074).abs() < 0.001, "{good}");
        assert!(good <= 5.001);
        // Flush faces only touch; a jump past the wall is allowed.
        assert!(!hits(5.0) && hits(5.01));
        assert_eq!(safe_amount(5.0, 12.0022, rustudio_core::mech::COLLISION_EPS, hits), 12.0022);
        // The baseplate under the cube is touching, not overlapping.
        assert!(!solids_overlap(&at(0.0), &block([0.0, -2.0, 0.0], [512.0, 4.0, 512.0]), rustudio_core::mech::COLLISION_OVERLAP));
    }

    /// The camera ray is Studio's ViewportPointToRay: the centre pixel looks
    /// straight ahead (measured: (431, 337.5) gave the LookVector).
    #[test]
    fn viewport_ray_matches_studio() {
        let r = ray(431.0, 337.5);
        let f = (Vec3::new(0.0, 2.0, 0.0) - Vec3::new(0.0, 20.0, 20.0)).normalize();
        // (f32 unprojection through the inverse view-projection)
        assert!((r.dir - f).length() < 1e-4, "{:?}", r.dir - f);
    }
}

/// Dragger settings measured in a Studio (checks/dragger-modes/
/// findings.md): 1506x842 viewport, Camera.CFrame = lookAt((0,20,20),
/// (0,0,−5)) (Studio re-aimed the set camera at its Focus), FieldOfView 70, the 512x4x512 baseplate at (0,−2,0), the
/// 2x4x6 Probe at (0,2,0); drags with a scripted mouse `drag` (press, release pixels
/// as Camera:ViewportPointToRay takes them). Expected: Probe's
/// CFrame:GetComponents().
pub(crate) mod mode_cases {
    use super::*;
    use super::studio_cases::{ang, block, solid};

    pub const W: f32 = 1506.0;
    pub const H: f32 = 842.0;

    /// The scene: named solids (Probe first after the baseplate).
    pub fn scene(name: &str) -> Vec<(&'static str, Solid)> {
        let mut s = vec![("Baseplate", block([0.0, -2.0, 0.0], [512.0, 4.0, 512.0]))];
        let yaw = if name.starts_with("rot30") { ang(0.0, 30.0, 0.0) } else { Mat3::IDENTITY };
        s.push(("Probe", solid([0.0, 2.0, 0.0], [2.0, 4.0, 6.0], yaw, MeshKind::Block)));
        if name.starts_with("wedge") {
            s.push(("Wedge", solid([8.0, 2.0, -4.0], [6.0, 4.0, 6.9282], ang(0.0, 180.0, 0.0), MeshKind::Wedge)));
        }
        if name.starts_with("target") {
            s.push(("Target", block([9.0, 2.0, -8.0], [12.0, 4.0, 12.0])));
        }
        if name.starts_with("wall") {
            s.push(("Wall", block([5.0, 4.0, 0.0], [2.0, 8.0, 8.0])));
        }
        s
    }

    /// (name, press, release, grid, align, use bounding boxes, snap to parts, expected Probe CFrame)
    #[allow(clippy::type_complexity)]
    pub const CASES: &[(&str, (f32, f32), (f32, f32), Option<f32>, bool, bool, bool, [f32; 12])] = &[
        ("wedge_align", (753.0, 500.0), (914.0, 420.0), Some(1.0), true, false, false,
            [8.0, 4.73205, -4.73205, 1.0, 0.0, 0.0, 0.0, 0.86603, -0.5, 0.0, 0.5, 0.86603]),
        ("wedge_noalign", (753.0, 500.0), (914.0, 420.0), Some(1.0), false, false, false,
            [8.0, 5.59808, -3.76795, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        ("wedge_bbox", (753.0, 500.0), (914.0, 420.0), Some(1.0), true, true, false,
            [8.0, 6.0, -6.5359, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        ("target_partsnap_off", (753.0, 500.0), (1043.0, 357.0), None, true, false, false,
            [14.24963, 6.0, -8.03405, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        ("target_partsnap_on", (753.0, 500.0), (1043.0, 357.0), None, true, false, true,
            [14.0, 6.0, -8.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        // Collisions ticked: Studio's geometric free drag still overlaps the
        // Target (FreeformDragger._updateGeometric never checks).
        ("target_overlap", (753.0, 500.0), (810.0, 520.0), None, true, false, false,
            [2.51709, 2.0, -1.00173, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        ("rot30_align", (753.0, 500.0), (951.0, 500.0), Some(1.0), true, false, false,
            [10.0, 2.0, -1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
    ];

    /// Camera:ViewportPointToRay(px).Direction in that Studio for the pixels
    /// used (the measured drags are reproduced from these rays; rustudio's
    /// own Camera::ray at 1506x842 differs, so the self-test turns them
    /// back into its view pixels with Camera::project).
    pub fn studio_ray(px: f32, py: f32) -> Option<Vec3> {
        let t: &[((f32, f32), [f32; 3])] = &[
            ((753.0, 500.0), [0.000000, -0.721098, -0.692833]),
            ((914.0, 420.0), [0.258662, -0.602180, -0.755297]),
            ((1043.0, 357.0), [0.432452, -0.485572, -0.759740]),
            ((810.0, 520.0), [0.093136, -0.740032, -0.666092]),
            ((951.0, 500.0), [0.310382, -0.685484, -0.658616]),
            ((700.0, 380.0), [-0.087607, -0.567931, -0.818401]),
        ];
        t.iter().find(|(p, _)| *p == (px, py)).map(|(_, d)| Vec3::from(*d))
    }

    pub fn camera() -> rustudio_render::camera::Camera {
        let mut c = rustudio_render::camera::Camera::default();
        c.pos = Vec3::new(0.0, 20.0, 20.0);
        let f = (Vec3::new(0.0, 0.0, -5.0) - c.pos).normalize();
        let r = f.cross(Vec3::Y).normalize();
        c.set_rotation(Mat3::from_cols(r, r.cross(f), -f));
        c.fov_deg = 70.0;
        c
    }
}

#[cfg(test)]
mod mode_tests {
    use super::*;
    use super::mode_cases::*;

    /// Studio's own mouse ray for the pixel (the rays are what the drags
    /// depend on; see `studio_ray`).
    fn ray(px: f32, py: f32) -> Ray {
        let d = studio_ray(px, py).expect("a measured pixel");
        Ray { origin: camera().pos, dir: d.normalize() }
    }
    fn nearest(s: &[(&str, Solid)], ray: &Ray, skip: &str) -> Option<(Vec3, Vec3, Solid)> {
        s.iter()
            .filter(|(n, _)| *n != skip)
            .filter_map(|(_, so)| so.raycast(ray).map(|(t, n)| (t, n, *so)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(t, n, so)| (ray.at(t), n, so))
    }

    #[test]
    fn studio_dragger_settings() {
        let cam = camera();
        let mut bad = Vec::new();
        for (name, press, release, grid, align, bbox, snap, want) in CASES {
            let s = scene(name);
            let probe = s[1].1;
            let pr = ray(press.0, press.1);
            let (click, n, clicked) = nearest(&s, &pr, "").unwrap();
            let face = if *bbox { surface_matrix_box(&clicked, click, n).1 } else { surface_matrix(&clicked.geometry(), click, n) };
            let mut d = FreeDrag::begin(DragBox::new(probe.xf, &[(probe.xf, probe.size)], 1), click, Some(face), *grid, *bbox);
            let rr = ray(release.0, release.1);
            let surf = d.surface(&rr, nearest(&s, &rr, "Probe")).unwrap();
            let opts = DragOpts { grid: *grid, align: *align, soft: snap.then(|| (cam.pos, cam.forward(), cam.fov_deg)) };
            let xf = d.target(surf, opts).mul(&probe.xf);
            let pos_err = (xf.pos - Vec3::new(want[0], want[1], want[2])).abs().max_element();
            let mut rot_err = 0.0f32;
            for i in 0..3 {
                for j in 0..3 {
                    rot_err = rot_err.max((xf.rot.col(j)[i] - want[3 + i * 3 + j]).abs());
                }
            }
            if pos_err > 0.002 || rot_err > 2e-5 {
                bad.push(format!("{name}: got {:?} rot {:?} (pos err {pos_err}, rot err {rot_err})", xf.pos, xf.rot));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn snap_rotation_picks_nearest_axes() {
        let m = snap_rotation_to_primary(studio_cases::ang(10.0, 30.0, -20.0));
        assert!(m.abs_diff_eq(Mat3::IDENTITY, 1e-6), "{m:?}");
        let m = snap_rotation_to_primary(studio_cases::ang(0.0, 80.0, 0.0));
        assert!(m.abs_diff_eq(Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2), 1e-6), "{m:?}");
    }

    #[test]
    fn terrain_surface_drag_places_part_on_voxels() {
        let mut vox = rustudio_core::terrain::Voxels::empty();
        for x in -4..=4 {
            for z in -4..=4 {
                vox.set([x, 0, z], 2, 1.0); // Full grass slab at y=0 -> rendered top surface at y ≈ 6.0
                vox.set([x, 1, z], rustudio_core::terrain::WATER, 1.0); // Water above is ignored
            }
        }
        let ray = Ray { origin: Vec3::new(0.0, 20.0, 0.0), dir: -Vec3::Y };
        let (t, hit, n) = ray_terrain_surface(&vox, &ray, 100.0).expect("ray hits solid terrain through water");
        assert!(t > 12.0 && t < 16.0, "expected hit on rendered top mesh near y=6, got t={t} hit={hit:?}");
        assert!(hit.y >= 5.5 && hit.y <= 6.5, "hit should sit on actual rendered top (~6.0), got {hit:?}");
        assert!(n.y > 0.9, "expected upward normal, got {n:?}");

        let part_xf = Xform { pos: Vec3::new(0.0, 10.0, 0.0), rot: Mat3::IDENTITY };
        let part_size = Vec3::new(4.0, 2.0, 4.0);
        let mut d = FreeDrag::begin(
            DragBox::new(part_xf, &[(part_xf, part_size)], 1),
            part_xf.pos,
            None,
            None,
            false,
        );
        let surf = d.surface_hit(&ray, Some(DragHit::Surface(hit, n))).expect("surface on terrain");
        let moved = d.target(surf, DragOpts { grid: None, align: true, soft: None }).mul(&part_xf);
        // Bottom of the 2-stud-tall part rests directly on the rendered terrain mesh (never sunk under it).
        assert!((moved.pos.y - (hit.y + 1.0)).abs() < 0.05, "part should sit flush on terrain: {moved:?} vs hit {hit:?}");
        assert!(obb_overlaps_terrain(&vox, &Xform { pos: Vec3::new(0.0, 4.0, 0.0), rot: Mat3::IDENTITY }, part_size, 0.02));
        assert!(!obb_overlaps_terrain(&vox, &Xform { pos: Vec3::new(0.0, 10.0, 0.0), rot: Mat3::IDENTITY }, part_size, 0.02));
    }
}
