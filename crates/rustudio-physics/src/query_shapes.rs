//! Exact overlap tests for WorldRoot:GetPartsInPart. Roblox tests the parts'
//! geometry there, not their bounding boxes (GetPartBoundsInBox is the
//! bounds query): a rotated brush's or a baked terrain chunk's box covers
//! far more than the part does. Place A's nav-grid builder relies on it for its
//! headroom probes.

use glam::{Mat3, Quat, Vec3};
use rapier3d::parry;
use rapier3d::prelude as rp;

use rustudio_core::doc::{self, Document};
use rustudio_core::math::Xform;

/// A part's shape for queries (as physics.rs builds its colliders):
/// Block, Ball (radius = smallest half size), Cylinder (along X, radius =
/// the smaller of the Y / Z half sizes), Wedge (slope faces -Z, rising to
/// the top-back edge), CornerWedge (apex at the top +X / -Z corner).
pub const BOX: u8 = 0;
pub const BALL: u8 = 1;
pub const CYLINDER: u8 = 2;
pub const WEDGE: u8 = 3;
pub const CORNER_WEDGE: u8 = 4;

/// The query shape of a BasePart (MeshParts and unions are BOX here: they
/// have their own mesh path).
pub fn kind_of(d: &Document, r: rbx_dom_weak::types::Ref, class: &str) -> u8 {
    match class {
        "WedgePart" => WEDGE,
        "CornerWedgePart" => CORNER_WEDGE,
        c if doc::is_a(c, "Part") => match rustudio_core::doc::enum_u32(d.prop(r, "Shape")) {
            Some(0) => BALL,
            Some(2) => CYLINDER,
            Some(3) => WEDGE,
            Some(4) => CORNER_WEDGE,
            _ => BOX,
        },
        _ => BOX,
    }
}

/// The faces of a convex shape in unit-cube space (corners at ±1): n·p <= d.
fn planes(kind: u8) -> &'static [([f32; 3], f32)] {
    const BOXP: [([f32; 3], f32); 6] = [
        ([1.0, 0.0, 0.0], 1.0),
        ([-1.0, 0.0, 0.0], 1.0),
        ([0.0, 1.0, 0.0], 1.0),
        ([0.0, -1.0, 0.0], 1.0),
        ([0.0, 0.0, 1.0], 1.0),
        ([0.0, 0.0, -1.0], 1.0),
    ];
    // Corners (±1, -1, ±1), (±1, 1, 1): the slope through the bottom-front
    // and top-back edges.
    const WEDGEP: [([f32; 3], f32); 5] = [
        ([1.0, 0.0, 0.0], 1.0),
        ([-1.0, 0.0, 0.0], 1.0),
        ([0.0, -1.0, 0.0], 1.0),
        ([0.0, 0.0, 1.0], 1.0),
        ([0.0, 1.0, -1.0], 0.0),
    ];
    // Corners (±1, -1, ±1), apex (1, 1, -1).
    const CORNERP: [([f32; 3], f32); 5] = [
        ([1.0, 0.0, 0.0], 1.0),
        ([0.0, -1.0, 0.0], 1.0),
        ([0.0, 0.0, -1.0], 1.0),
        ([-1.0, 1.0, 0.0], 0.0),
        ([0.0, 1.0, 1.0], 0.0),
    ];
    match kind {
        WEDGE => &WEDGEP,
        CORNER_WEDGE => &CORNERP,
        _ => &BOXP,
    }
}

/// A ray (world origin `o`, unit direction `dir`) against a part's true
/// shape, entered from outside (a ray starting inside the part misses it,
/// as for boxes): (distance, world normal).
pub fn ray_part(xf: &Xform, size: Vec3, kind: u8, o: Vec3, dir: Vec3) -> Option<(f32, Vec3)> {
    let inv = xf.rot.transpose();
    let lo = inv * (o - xf.pos);
    let ld = inv * dir;
    let h = (size * 0.5).max(Vec3::splat(1e-4));
    let (t, n) = match kind {
        BALL => {
            let r = h.min_element();
            let b = lo.dot(ld);
            let c = lo.length_squared() - r * r;
            if c <= 0.0 {
                return None;
            }
            let disc = b * b - c * ld.length_squared();
            if disc < 0.0 {
                return None;
            }
            let t = (-b - disc.sqrt()) / ld.length_squared();
            if t < 0.0 {
                return None;
            }
            (t, (lo + ld * t).normalize_or_zero())
        }
        CYLINDER => {
            let r = h.y.min(h.z);
            // Along the axis: the slab |x| <= h.x.
            let (mut sx0, mut sx1) = (f32::NEG_INFINITY, f32::INFINITY);
            if ld.x.abs() < 1e-9 {
                if lo.x.abs() > h.x {
                    return None;
                }
            } else {
                let a = (-h.x - lo.x) / ld.x;
                let b = (h.x - lo.x) / ld.x;
                (sx0, sx1) = (a.min(b), a.max(b));
            }
            // Across it: y² + z² <= r².
            let (mut sc0, mut sc1) = (f32::NEG_INFINITY, f32::INFINITY);
            let a = ld.y * ld.y + ld.z * ld.z;
            let c = lo.y * lo.y + lo.z * lo.z - r * r;
            if a < 1e-12 {
                if c > 0.0 {
                    return None;
                }
            } else {
                let b = lo.y * ld.y + lo.z * ld.z;
                let disc = b * b - a * c;
                if disc < 0.0 {
                    return None;
                }
                let s = disc.sqrt();
                (sc0, sc1) = ((-b - s) / a, (-b + s) / a);
            }
            let enter = sx0.max(sc0);
            let exit = sx1.min(sc1);
            if enter > exit || enter < 0.0 {
                return None;
            }
            let n = if sx0 >= sc0 {
                Vec3::new(-ld.x.signum(), 0.0, 0.0)
            } else {
                let p = lo + ld * enter;
                Vec3::new(0.0, p.y, p.z).normalize_or_zero()
            };
            (enter, n)
        }
        _ => {
            // Convex polyhedron in unit-cube space (the ray parameter is
            // unchanged by the scaling).
            let u = lo / h;
            let ud = ld / h;
            let (mut enter, mut exit) = (f32::NEG_INFINITY, f32::INFINITY);
            let mut en = Vec3::ZERO;
            for (n, d) in planes(kind) {
                let n = Vec3::from(*n);
                let den = n.dot(ud);
                let num = d - n.dot(u);
                if den.abs() < 1e-12 {
                    if num < 0.0 {
                        return None;
                    }
                    continue;
                }
                let t = num / den;
                if den < 0.0 {
                    if t > enter {
                        enter = t;
                        en = n;
                    }
                } else {
                    exit = exit.min(t);
                }
                if enter > exit {
                    return None;
                }
            }
            if enter < 0.0 {
                return None;
            }
            // Unit-space normal to part space: inverse-transpose of the scale.
            (enter, (en / h).normalize_or_zero())
        }
    };
    Some((t, xf.rot * n))
}

fn rv(v: Vec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

fn gv(v: rp::Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

/// The parry shape of a part and its turn inside the part (cylinders: parry's
/// run along Y, Roblox's along X).
fn parry_shape(kind: u8, size: Vec3) -> (rp::SharedShape, Mat3) {
    let h = (size * 0.5).max(Vec3::splat(1e-4));
    let hull = |kind: u8| -> Option<rp::SharedShape> {
        let c: &[[f32; 3]] = if kind == WEDGE {
            &[
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ]
        } else {
            &[
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
                [1.0, 1.0, -1.0],
            ]
        };
        let pts: Vec<rp::Vector> = c.iter().map(|p| rv(Vec3::from(*p) * h)).collect();
        rp::SharedShape::convex_hull(&pts)
    };
    match kind {
        BALL => (rp::SharedShape::ball(h.min_element()), Mat3::IDENTITY),
        CYLINDER => (
            rp::SharedShape::cylinder(h.x, h.y.min(h.z)),
            Mat3::from_rotation_z(-std::f32::consts::FRAC_PI_2),
        ),
        WEDGE | CORNER_WEDGE => (
            hull(kind).unwrap_or_else(|| rp::SharedShape::cuboid(h.x, h.y, h.z)),
            Mat3::IDENTITY,
        ),
        _ => (rp::SharedShape::cuboid(h.x, h.y, h.z), Mat3::IDENTITY),
    }
}

fn parry_pose(xf: &Xform, off: Mat3) -> rp::Pose {
    let q = Quat::from_mat3(&(xf.rot * off)).normalize();
    rp::Pose::from_parts(rv(xf.pos), rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w))
}

/// Whether two parts' true shapes overlap (GetPartsInPart).
pub fn part_part(a: &Xform, a_size: Vec3, a_kind: u8, b: &Xform, b_size: Vec3, b_kind: u8) -> bool {
    part_part_tol(a, a_size, a_kind, b, b_size, b_kind, 0.0)
}

/// Whether two parts' true shapes are within `tol` studs (`OverlapParams.Tolerance >= 0`).
pub fn part_part_tol(
    a: &Xform,
    a_size: Vec3,
    a_kind: u8,
    b: &Xform,
    b_size: Vec3,
    b_kind: u8,
    tol: f32,
) -> bool {
    let tol = tol.max(0.0);
    if tol == 0.0 {
        if a_kind == BOX && b_kind == BOX {
            return obb_obb(a, a_size, b, b_size);
        }
        if a_kind == BALL && b_kind == BOX {
            return sphere_obb(a.pos, a_size.min_element() * 0.5, b, b_size);
        }
        if a_kind == BOX && b_kind == BALL {
            return sphere_obb(b.pos, b_size.min_element() * 0.5, a, a_size);
        }
        if a_kind == BALL && b_kind == BALL {
            let r = a_size.min_element() * 0.5 + b_size.min_element() * 0.5;
            return (a.pos - b.pos).length_squared() <= r * r;
        }
    } else if a_kind == BALL && b_kind == BOX {
        return sphere_obb(a.pos, a_size.min_element() * 0.5 + tol, b, b_size);
    } else if a_kind == BOX && b_kind == BALL {
        return sphere_obb(b.pos, b_size.min_element() * 0.5 + tol, a, a_size);
    } else if a_kind == BALL && b_kind == BALL {
        let r = a_size.min_element() * 0.5 + b_size.min_element() * 0.5 + tol;
        return (a.pos - b.pos).length_squared() <= r * r;
    }
    let (sa, oa) = parry_shape(a_kind, a_size);
    let (sb, ob) = parry_shape(b_kind, b_size);
    if tol == 0.0 {
        parry::query::intersection_test(&parry_pose(a, oa), &*sa, &parry_pose(b, ob), &*sb)
            .map(|i| i.intersecting)
            .unwrap_or_else(|_| obb_obb(a, a_size, b, b_size))
    } else {
        parry::query::contact(&parry_pose(a, oa), &*sa, &parry_pose(b, ob), &*sb, tol)
            .map(|c| c.is_some())
            .unwrap_or_else(|_| obb_obb(a, a_size + Vec3::splat(tol * 2.0), b, b_size))
    }
}

/// Whether a probe shape overlaps any collision piece of a part (GetPartsInPart).
/// Traverses the part's `hull_bvh` and `tri_bvh` in `InitialSize` space so
/// high-piece meshes only test the handful of pieces near the probe.
pub fn part_pieces(
    probe: &Xform,
    probe_size: Vec3,
    probe_kind: u8,
    part: &Xform,
    scale: Vec3,
    pieces: &crate::physics_mesh::Pieces,
    hull_shapes: &[Option<rp::SharedShape>],
) -> bool {
    part_pieces_tol(probe, probe_size, probe_kind, part, scale, pieces, hull_shapes, 0.0)
}

/// Tolerance-aware variant of [`part_pieces`] (`tol >= 0` expands contact distance).
#[allow(clippy::too_many_arguments)]
pub fn part_pieces_tol(
    probe: &Xform,
    probe_size: Vec3,
    probe_kind: u8,
    part: &Xform,
    scale: Vec3,
    pieces: &crate::physics_mesh::Pieces,
    hull_shapes: &[Option<rp::SharedShape>],
    tol: f32,
) -> bool {
    let tol = tol.max(0.0);
    let s = scale.abs().max(Vec3::splat(1e-6));
    let inv = part.rot.transpose();
    let rel_pos = inv * (probe.pos - part.pos);
    let rel_rot = inv * probe.rot;
    let h = probe_size * 0.5;
    let ex = rel_rot.x_axis.abs() * h.x
        + rel_rot.y_axis.abs() * h.y
        + rel_rot.z_axis.abs() * h.z
        + Vec3::splat(tol);
    // Probe AABB in the part's unscaled InitialSize space (the BVH's space).
    let plo = (rel_pos - ex) / s;
    let phi = (rel_pos + ex) / s;

    let mut sp_pose: Option<(rp::SharedShape, rp::Pose)> = None;
    let make_probe = || {
        let (sp, op) = parry_shape(probe_kind, probe_size);
        let rel_xf = Xform { pos: rel_pos, rot: rel_rot };
        (sp, parry_pose(&rel_xf, op))
    };

    let shapes_hit = |pose: &rp::Pose, sp: &dyn parry::shape::Shape, other: &dyn parry::shape::Shape| -> bool {
        if tol == 0.0 {
            matches!(parry::query::intersection_test(pose, sp, &rp::Pose::IDENTITY, other), Ok(i) if i.intersecting)
        } else {
            matches!(parry::query::contact(pose, sp, &rp::Pose::IDENTITY, other, tol), Ok(Some(_)))
        }
    };

    // 1. Convex hulls (BVH-culled).
    let mut hit = false;
    pieces.hull_bvh.walk_aabb(plo, phi, |idx| {
        let hull = &pieces.hulls[idx];
        if hull.hi.x < plo.x || hull.lo.x > phi.x
            || hull.hi.y < plo.y || hull.lo.y > phi.y
            || hull.hi.z < plo.z || hull.lo.z > phi.z
        {
            return false;
        }
        let (sp, pose) = sp_pose.get_or_insert_with(make_probe);
        if let Some(sh) = hull_shapes.get(idx).and_then(|o| o.as_ref()) {
            if shapes_hit(pose, &**sp, &**sh) {
                hit = true;
                return true;
            }
        } else if hull.points.len() >= 3 {
            let p0 = rv(hull.points[0] * s);
            for w in hull.points[1..].windows(2) {
                let tri = parry::shape::Triangle::new(p0, rv(w[0] * s), rv(w[1] * s));
                if shapes_hit(pose, &**sp, &tri) {
                    hit = true;
                    return true;
                }
            }
        }
        false
    });
    if hit {
        return true;
    }

    // 2. Explicit / thin triangles (BVH-culled, zero allocations when tol == 0 & BOX).
    if probe_kind == BOX && tol == 0.0 {
        let to_probe_rot = probe.rot.transpose() * part.rot;
        let to_probe_pos = probe.rot.transpose() * (part.pos - probe.pos);
        pieces.tri_bvh.walk_aabb(plo, phi, |idx| {
            let t = &pieces.tris[idx];
            let tlo = t[0].min(t[1]).min(t[2]);
            let thi = t[0].max(t[1]).max(t[2]);
            if thi.x < plo.x || tlo.x > phi.x
                || thi.y < plo.y || tlo.y > phi.y
                || thi.z < plo.z || tlo.z > phi.z
            {
                return false;
            }
            let tri = [
                to_probe_pos + to_probe_rot * (t[0] * s),
                to_probe_pos + to_probe_rot * (t[1] * s),
                to_probe_pos + to_probe_rot * (t[2] * s),
            ];
            if aabb_triangle(h, tri) {
                hit = true;
                true
            } else {
                false
            }
        });
    } else {
        pieces.tri_bvh.walk_aabb(plo, phi, |idx| {
            let t = &pieces.tris[idx];
            let tlo = t[0].min(t[1]).min(t[2]);
            let thi = t[0].max(t[1]).max(t[2]);
            if thi.x < plo.x || tlo.x > phi.x
                || thi.y < plo.y || tlo.y > phi.y
                || thi.z < plo.z || tlo.z > phi.z
            {
                return false;
            }
            let (sp, pose) = sp_pose.get_or_insert_with(make_probe);
            let tri = parry::shape::Triangle::new(rv(t[0] * s), rv(t[1] * s), rv(t[2] * s));
            if shapes_hit(pose, &**sp, &tri) {
                hit = true;
                true
            } else {
                false
            }
        });
    }
    hit
}

/// Whether two parts' collision pieces overlap (GetPartsInPart when both parts
/// carry PhysicalConfigData pieces).
#[allow(clippy::too_many_arguments)]
pub fn pieces_pieces(
    a: &Xform,
    a_scale: Vec3,
    a_pieces: &crate::physics_mesh::Pieces,
    a_hulls: &[Option<rp::SharedShape>],
    b: &Xform,
    b_scale: Vec3,
    b_pieces: &crate::physics_mesh::Pieces,
    b_hulls: &[Option<rp::SharedShape>],
) -> bool {
    pieces_pieces_tol(a, a_scale, a_pieces, a_hulls, b, b_scale, b_pieces, b_hulls, 0.0)
}

/// Tolerance-aware variant of [`pieces_pieces`] (`tol >= 0` expands contact distance).
#[allow(clippy::too_many_arguments)]
pub fn pieces_pieces_tol(
    a: &Xform,
    a_scale: Vec3,
    a_pieces: &crate::physics_mesh::Pieces,
    a_hulls: &[Option<rp::SharedShape>],
    b: &Xform,
    b_scale: Vec3,
    b_pieces: &crate::physics_mesh::Pieces,
    b_hulls: &[Option<rp::SharedShape>],
    tol: f32,
) -> bool {
    let tol = tol.max(0.0);
    let sa = a_scale.abs().max(Vec3::splat(1e-6));
    let sb = b_scale.abs().max(Vec3::splat(1e-6));
    let inv_b = b.rot.transpose();
    let rel_rot = inv_b * a.rot;
    let rel_pos = inv_b * (a.pos - b.pos);
    let a_in_b = parry_pose(&Xform { pos: rel_pos, rot: rel_rot }, Mat3::IDENTITY);

    let shapes_hit = |ash: &dyn parry::shape::Shape, bsh: &dyn parry::shape::Shape| -> bool {
        if tol == 0.0 {
            matches!(parry::query::intersection_test(&a_in_b, ash, &rp::Pose::IDENTITY, bsh), Ok(i) if i.intersecting)
        } else {
            matches!(parry::query::contact(&a_in_b, ash, &rp::Pose::IDENTITY, bsh, tol), Ok(Some(_)))
        }
    };

    let test_shape_vs_b = |alo_s: Vec3, ahi_s: Vec3, ash: &dyn parry::shape::Shape| -> bool {
        let ac = (alo_s + ahi_s) * 0.5;
        let ah = (ahi_s - alo_s) * 0.5;
        let ac_b = rel_pos + rel_rot * ac;
        let ex = rel_rot.x_axis.abs() * ah.x
            + rel_rot.y_axis.abs() * ah.y
            + rel_rot.z_axis.abs() * ah.z
            + Vec3::splat(tol);
        let plo = (ac_b - ex) / sb;
        let phi = (ac_b + ex) / sb;
        let mut hit = false;
        b_pieces.hull_bvh.walk_aabb(plo, phi, |bi| {
            if let Some(bsh) = b_hulls.get(bi).and_then(|o| o.as_ref()) {
                if shapes_hit(ash, &**bsh) {
                    hit = true;
                    return true;
                }
            }
            false
        });
        if hit {
            return true;
        }
        b_pieces.tri_bvh.walk_aabb(plo, phi, |bi| {
            let t = &b_pieces.tris[bi];
            let tri = parry::shape::Triangle::new(rv(t[0] * sb), rv(t[1] * sb), rv(t[2] * sb));
            if shapes_hit(ash, &tri) {
                hit = true;
                return true;
            }
            false
        });
        hit
    };

    for (ai, hull) in a_pieces.hulls.iter().enumerate() {
        if let Some(ash) = a_hulls.get(ai).and_then(|o| o.as_ref()) {
            if test_shape_vs_b(hull.lo * sa, hull.hi * sa, &**ash) {
                return true;
            }
        }
    }
    for t in &a_pieces.tris {
        let a0 = t[0] * sa;
        let a1 = t[1] * sa;
        let a2 = t[2] * sa;
        let tri = parry::shape::Triangle::new(rv(a0), rv(a1), rv(a2));
        if test_shape_vs_b(a0.min(a1).min(a2), a0.max(a1).max(a2), &tri) {
            return true;
        }
    }
    false
}

/// A shape (`probe_kind` / `probe_size`, turned by `probe.rot`, starting at
/// `probe.pos`) swept along unit `dir` for `len` studs against a part's true
/// shape: (distance, the touching point on the part, the part's normal there).
/// A probe that starts overlapping the part doesn't hit it, as in Roblox.
#[allow(clippy::too_many_arguments)]
pub fn sweep_part(
    probe: &Xform,
    probe_size: Vec3,
    probe_kind: u8,
    dir: Vec3,
    len: f32,
    part: &Xform,
    size: Vec3,
    kind: u8,
) -> Option<(f32, Vec3, Vec3)> {
    // Boxes exactly: parry's GJK cast drifts on big parts (a 0.4 sphere met
    // Laser Tag's 121×5×381 FLOOR up to 0.29 studs early at a grazing angle,
    // where Studio is exact).
    if kind == BOX && probe_kind == BALL {
        return sphere_box(probe.pos, probe_size.min_element() * 0.5, dir, len, part, size);
    }
    let toi = if kind == BOX && probe_kind == BOX {
        Some(box_box_toi(probe, probe_size, dir, len, part, size)?)
    } else {
        None
    };
    let (st, ot) = parry_shape(kind, size);
    let (sp, op) = parry_shape(probe_kind, probe_size);
    // With the exact time known, parry only finds the touching point, cast
    // from just short of it.
    let back = toi.map_or(0.0, |(t, _)| (t - 0.05).max(0.0));
    let start = Xform { pos: probe.pos + dir * back, rot: probe.rot };
    let opts = parry::query::ShapeCastOptions {
        max_time_of_impact: if toi.is_some() { (len - back).min(1.0) } else { len },
        target_distance: 0.0,
        stop_at_penetration: true,
        compute_impact_geometry_on_penetration: false,
    };
    let hit = parry::query::cast_shapes(
        &parry_pose(part, ot),
        rp::Vector::ZERO,
        &*st,
        &parry_pose(&start, op),
        rv(dir),
        &*sp,
        opts,
    )
    .ok()
    .flatten();
    let rot = part.rot * ot;
    match (toi, hit) {
        (Some((t, n)), Some(hit)) => Some((t, part.pos + rot * gv(hit.witness1), n)),
        (Some((t, n)), None) => Some((t, probe.pos + dir * t, n)),
        (None, Some(hit)) if hit.time_of_impact > 1e-5 => {
            let point = part.pos + rot * gv(hit.witness1);
            let n = (rot * gv(hit.normal1)).normalize_or_zero();
            Some((hit.time_of_impact, point, n))
        }
        _ => None,
    }
}

/// A sphere (centre `c`, radius `r`) swept along unit `dir` for `len`
/// against a box: (distance, the touching point on the box, its normal).
/// The distance from the centre to the box is convex along the path, so the
/// first contact is a root left of its minimum. None when the sphere starts
/// touching the box (Roblox skips parts a cast starts in).
fn sphere_box(c: Vec3, r: f32, dir: Vec3, len: f32, part: &Xform, size: Vec3) -> Option<(f32, Vec3, Vec3)> {
    use glam::DVec3;
    let inv = part.rot.transpose();
    let o = (inv * (c - part.pos)).as_dvec3();
    let d = (inv * dir).as_dvec3();
    let h = (size * 0.5).as_dvec3();
    let r = r as f64;
    let gap = |t: f64| {
        let p = o + d * t;
        (p - p.clamp(-h, h)).length() - r
    };
    if gap(0.0) <= 0.0 {
        return None;
    }
    // Where the path crosses the box grown by r (the rounded box lies inside).
    let (mut a, mut b) = (0.0f64, len as f64);
    for k in 0..3 {
        let g = h[k] + r;
        if d[k].abs() < 1e-12 {
            if o[k].abs() > g {
                return None;
            }
        } else {
            let (t1, t2) = ((-g - o[k]) / d[k], (g - o[k]) / d[k]);
            a = a.max(t1.min(t2));
            b = b.min(t1.max(t2));
        }
    }
    if a > b {
        return None;
    }
    // The nearest approach in [a, b] (golden section), then the first root.
    let (mut lo, mut hi) = (a, b);
    let k = 0.5 * (5f64.sqrt() - 1.0);
    for _ in 0..90 {
        let (m1, m2) = (hi - k * (hi - lo), lo + k * (hi - lo));
        if gap(m1) < gap(m2) {
            hi = m2;
        } else {
            lo = m1;
        }
    }
    let tm = 0.5 * (lo + hi);
    if gap(tm) > 1e-9 {
        return None;
    }
    let (mut lo, mut hi) = (a, tm);
    for _ in 0..80 {
        let m = 0.5 * (lo + hi);
        if gap(m) > 0.0 {
            lo = m;
        } else {
            hi = m;
        }
    }
    let t = hi;
    let p = o + d * t;
    let q = p.clamp(-h, h);
    let mut n = p - q;
    if n.length() < 1e-9 {
        let a = (p / h).abs();
        n = if a.x >= a.y && a.x >= a.z {
            DVec3::X * p.x.signum()
        } else if a.y >= a.z {
            DVec3::Y * p.y.signum()
        } else {
            DVec3::Z * p.z.signum()
        };
    }
    let n = (part.rot * n.normalize().as_vec3()).normalize_or_zero();
    Some((t as f32, part.pos + part.rot * q.as_vec3(), n))
}

/// A box (`probe`, `probe_size`) moving along unit `dir` for `len` against
/// a box: the time of first contact and the part's face normal there, by the
/// moving separating-axis test (the 15 axes of two boxes). None when it
/// misses or starts overlapping.
fn box_box_toi(probe: &Xform, probe_size: Vec3, dir: Vec3, len: f32, part: &Xform, size: Vec3) -> Option<(f32, Vec3)> {
    use glam::DVec3;
    let ax: [DVec3; 3] = [probe.rot.x_axis, probe.rot.y_axis, probe.rot.z_axis].map(|v| v.as_dvec3());
    let bx: [DVec3; 3] = [part.rot.x_axis, part.rot.y_axis, part.rot.z_axis].map(|v| v.as_dvec3());
    let (ha, hb) = ((probe_size * 0.5).as_dvec3(), (size * 0.5).as_dvec3());
    let c0 = (part.pos - probe.pos).as_dvec3();
    let v = dir.as_dvec3();
    let mut axes: Vec<DVec3> = ax.iter().chain(bx.iter()).copied().collect();
    for a in &ax {
        for b in &bx {
            let c = a.cross(*b);
            if c.length() > 1e-6 {
                axes.push(c.normalize());
            }
        }
    }
    let (mut enter, mut exit) = (f64::NEG_INFINITY, f64::INFINITY);
    let mut normal = DVec3::ZERO;
    for l in axes {
        let ra: f64 = (0..3).map(|i| ha[i] * ax[i].dot(l).abs()).sum();
        let rb: f64 = (0..3).map(|i| hb[i] * bx[i].dot(l).abs()).sum();
        let rr = ra + rb;
        let (cl, vl) = (c0.dot(l), v.dot(l));
        if vl.abs() < 1e-12 {
            if cl.abs() > rr {
                return None;
            }
            continue;
        }
        let (t1, t2) = ((cl - rr) / vl, (cl + rr) / vl);
        let (t1, t2) = (t1.min(t2), t1.max(t2));
        if t1 > enter {
            enter = t1;
            // From the part towards the probe at contact.
            normal = if (c0 - v * t1).dot(l) > 0.0 { -l } else { l };
        }
        exit = exit.min(t2);
    }
    if enter > exit || enter <= 0.0 || enter > len as f64 {
        return None;
    }
    Some((enter as f32, normal.as_vec3().normalize_or_zero()))
}

/// A probe (as for `sweep_part`) swept against a part's collision pieces
/// (parry shapes in the part's space, posed by `part`): the first piece it
/// meets as (distance, touching point, the piece's normal there). A piece
/// the probe starts overlapping isn't hit; the others still are.
#[allow(clippy::too_many_arguments)]
pub fn sweep_pieces(
    probe: &Xform,
    probe_size: Vec3,
    probe_kind: u8,
    dir: Vec3,
    len: f32,
    part: &Xform,
    pieces: &[rp::SharedShape],
) -> Option<(f32, Vec3, Vec3)> {
    let (sp, op) = parry_shape(probe_kind, probe_size);
    let pose = parry_pose(probe, op);
    let ppose = parry_pose(part, Mat3::IDENTITY);
    let mut best: Option<(f32, Vec3, Vec3)> = None;
    for s in pieces {
        let opts = parry::query::ShapeCastOptions {
            max_time_of_impact: best.map_or(len, |b| b.0),
            target_distance: 0.0,
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: false,
        };
        let Ok(Some(hit)) = parry::query::cast_shapes(&ppose, rp::Vector::ZERO, &**s, &pose, rv(dir), &*sp, opts) else {
            continue;
        };
        if hit.time_of_impact <= 1e-5 || best.is_some_and(|b| hit.time_of_impact >= b.0) {
            continue;
        }
        let point = part.pos + part.rot * gv(hit.witness1);
        let n = (part.rot * gv(hit.normal1)).normalize_or_zero();
        best = Some((hit.time_of_impact, point, n));
    }
    best
}

/// A shape (as for `sweep_part`) swept against terrain triangles (world,
/// counter-clockwise seen from outside). Only front faces count: a shape
/// inside terrain doesn't hit it on the way out. Returns the first contact
/// as (index into `tris`, distance, touching point, contact normal), or
/// `Err(())` when the shape starts touching a front face (Studio then
/// reports no terrain hit at all).
pub fn sweep_triangles(
    probe: &Xform,
    probe_size: Vec3,
    probe_kind: u8,
    dir: Vec3,
    len: f32,
    tris: &[(usize, [Vec3; 3])],
) -> Result<Option<(usize, f32, Vec3, Vec3)>, ()> {
    let (sp, op) = parry_shape(probe_kind, probe_size);
    let pose = parry_pose(probe, op);
    let opts = parry::query::ShapeCastOptions {
        max_time_of_impact: len,
        target_distance: 0.0,
        stop_at_penetration: true,
        compute_impact_geometry_on_penetration: false,
    };
    let mut best: Option<(usize, f32, Vec3, Vec3)> = None;
    for (i, t) in tris {
        let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
        if n == Vec3::ZERO || n.dot(dir) > 1e-6 {
            continue;
        }
        let tri = parry::shape::Triangle::new(rv(t[0]), rv(t[1]), rv(t[2]));
        let Ok(Some(hit)) = parry::query::cast_shapes(
            &rp::Pose::IDENTITY,
            rp::Vector::ZERO,
            &tri,
            &pose,
            rv(dir),
            &*sp,
            opts,
        ) else {
            continue;
        };
        if hit.time_of_impact <= 1e-5 {
            return Err(());
        }
        if best.is_none_or(|(_, bt, ..)| hit.time_of_impact < bt) {
            // The contact normal (a sphere on a corner: from the corner to
            // its centre), as Studio reports it.
            let cn = gv(hit.normal1).normalize_or_zero();
            best = Some((*i, hit.time_of_impact, gv(hit.witness1), if cn == Vec3::ZERO { n } else { cn }));
        }
    }
    Ok(best)
}

/// Zero-allocation Gottschalk 15-axis separating-axis test between two oriented boxes.
#[inline]
pub fn obb_obb(a: &Xform, a_size: Vec3, b: &Xform, b_size: Vec3) -> bool {
    let ha = (a_size * 0.5).max(Vec3::ZERO);
    let hb = (b_size * 0.5).max(Vec3::ZERO);
    // Express B in A's local orthonormal frame: r = A^T * B, t = A^T * (b.pos - a.pos).
    let r = a.rot.transpose() * b.rot;
    let t = a.rot.transpose() * (b.pos - a.pos);
    let ar = Mat3::from_cols(
        r.x_axis.abs() + Vec3::splat(1e-6),
        r.y_axis.abs() + Vec3::splat(1e-6),
        r.z_axis.abs() + Vec3::splat(1e-6),
    );
    // Columns of r are B's axes in A's frame; rows are A's axes in B's frame.
    let (r00, r01, r02) = (r.x_axis.x, r.y_axis.x, r.z_axis.x);
    let (r10, r11, r12) = (r.x_axis.y, r.y_axis.y, r.z_axis.y);
    let (r20, r21, r22) = (r.x_axis.z, r.y_axis.z, r.z_axis.z);
    let (a00, a01, a02) = (ar.x_axis.x, ar.y_axis.x, ar.z_axis.x);
    let (a10, a11, a12) = (ar.x_axis.y, ar.y_axis.y, ar.z_axis.y);
    let (a20, a21, a22) = (ar.x_axis.z, ar.y_axis.z, ar.z_axis.z);

    // 3 axes of A.
    if t.x.abs() > ha.x + hb.x * a00 + hb.y * a01 + hb.z * a02 { return false; }
    if t.y.abs() > ha.y + hb.x * a10 + hb.y * a11 + hb.z * a12 { return false; }
    if t.z.abs() > ha.z + hb.x * a20 + hb.y * a21 + hb.z * a22 { return false; }
    // 3 axes of B.
    if (t.x * r00 + t.y * r10 + t.z * r20).abs() > ha.x * a00 + ha.y * a10 + ha.z * a20 + hb.x { return false; }
    if (t.x * r01 + t.y * r11 + t.z * r21).abs() > ha.x * a01 + ha.y * a11 + ha.z * a21 + hb.y { return false; }
    if (t.x * r02 + t.y * r12 + t.z * r22).abs() > ha.x * a02 + ha.y * a12 + ha.z * a22 + hb.z { return false; }
    // 9 cross-product axes A_i × B_j.
    if (t.z * r10 - t.y * r20).abs() > ha.y * a20 + ha.z * a10 + hb.y * a02 + hb.z * a01 { return false; }
    if (t.z * r11 - t.y * r21).abs() > ha.y * a21 + ha.z * a11 + hb.x * a02 + hb.z * a00 { return false; }
    if (t.z * r12 - t.y * r22).abs() > ha.y * a22 + ha.z * a12 + hb.x * a01 + hb.y * a00 { return false; }
    if (t.x * r20 - t.z * r00).abs() > ha.x * a20 + ha.z * a00 + hb.y * a12 + hb.z * a11 { return false; }
    if (t.x * r21 - t.z * r01).abs() > ha.x * a21 + ha.z * a01 + hb.x * a12 + hb.z * a10 { return false; }
    if (t.x * r22 - t.z * r02).abs() > ha.x * a22 + ha.z * a02 + hb.x * a11 + hb.y * a10 { return false; }
    if (t.y * r00 - t.x * r10).abs() > ha.x * a10 + ha.y * a00 + hb.y * a22 + hb.z * a21 { return false; }
    if (t.y * r01 - t.x * r11).abs() > ha.x * a11 + ha.y * a01 + hb.x * a22 + hb.z * a20 { return false; }
    if (t.y * r02 - t.x * r12).abs() > ha.x * a12 + ha.y * a02 + hb.x * a21 + hb.y * a20 { return false; }
    true
}

/// Whether a sphere `(center, radius)` overlaps an oriented box `(b, b_size)`.
#[inline]
pub fn sphere_obb(center: Vec3, radius: f32, b: &Xform, b_size: Vec3) -> bool {
    let r = radius.max(0.0);
    let h = (b_size * 0.5).max(Vec3::ZERO);
    let local = b.rot.transpose() * (center - b.pos);
    let closest = local.clamp(-h, h);
    (local - closest).length_squared() <= r * r
}

/// Whether an oriented box `(a, a_size)` overlaps an axis-aligned box `[lo, hi]`.
#[inline]
pub fn obb_aabb(a: &Xform, a_size: Vec3, lo: Vec3, hi: Vec3) -> bool {
    let b = Xform { pos: (lo + hi) * 0.5, rot: Mat3::IDENTITY };
    obb_obb(a, a_size, &b, (hi - lo).max(Vec3::ZERO))
}

/// Closest-point squared-distance test between a sphere `(center, radius)` and a triangle.
#[inline]
pub fn sphere_triangle(center: Vec3, radius: f32, t: [Vec3; 3]) -> bool {
    let r = radius.max(0.0);
    let (a, b, c) = (t[0], t[1], t[2]);
    let ab = b - a;
    let ac = c - a;
    let ap = center - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    let closest = if d1 <= 0.0 && d2 <= 0.0 {
        a
    } else {
        let bp = center - b;
        let d3 = ab.dot(bp);
        let d4 = ac.dot(bp);
        if d3 >= 0.0 && d4 <= d3 {
            b
        } else {
            let vc = d1 * d4 - d3 * d2;
            if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
                a + ab * (d1 / (d1 - d3))
            } else {
                let cp = center - c;
                let d5 = ab.dot(cp);
                let d6 = ac.dot(cp);
                if d6 >= 0.0 && d5 <= d6 {
                    c
                } else {
                    let vb = d5 * d2 - d1 * d6;
                    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
                        a + ac * (d2 / (d2 - d6))
                    } else {
                        let va = d3 * d6 - d5 * d4;
                        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
                            b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)))
                        } else {
                            let denom = 1.0 / (va + vb + vc);
                            let v = vb * denom;
                            let w = vc * denom;
                            a + ab * v + ac * w
                        }
                    }
                }
            }
        }
    };
    (center - closest).length_squared() <= r * r
}

/// Whether a part (`xf`, `size`, `kind`) is within `tol >= 0` of a world-space triangle.
pub fn part_overlaps_triangle(xf: &Xform, size: Vec3, kind: u8, tri: [Vec3; 3], tol: f32) -> bool {
    let tol = tol.max(0.0);
    if kind == BOX && tol == 0.0 {
        let inv = xf.rot.transpose();
        let h = (size * 0.5).max(Vec3::ZERO);
        return aabb_triangle(
            h,
            [inv * (tri[0] - xf.pos), inv * (tri[1] - xf.pos), inv * (tri[2] - xf.pos)],
        );
    }
    if kind == BALL {
        return sphere_triangle(xf.pos, size.min_element().max(0.0) * 0.5 + tol, tri);
    }
    let (sp, off) = parry_shape(kind, size);
    let t = parry::shape::Triangle::new(rv(tri[0]), rv(tri[1]), rv(tri[2]));
    if tol == 0.0 {
        matches!(parry::query::intersection_test(&parry_pose(xf, off), &*sp, &rp::Pose::IDENTITY, &t), Ok(i) if i.intersecting)
    } else {
        matches!(parry::query::contact(&parry_pose(xf, off), &*sp, &rp::Pose::IDENTITY, &t, tol), Ok(Some(_)))
    }
}

/// Whether a `PhysicalConfigData` pieces set overlaps a world-space triangle within `tol >= 0`.
pub fn pieces_overlaps_triangle(
    part: &Xform,
    scale: Vec3,
    pieces: &crate::physics_mesh::Pieces,
    hulls: &[Option<rp::SharedShape>],
    tri: [Vec3; 3],
    tol: f32,
) -> bool {
    let tol = tol.max(0.0);
    let inv = part.rot.transpose();
    let s = scale.abs().max(Vec3::splat(1e-6));
    let lt = [
        inv * (tri[0] - part.pos),
        inv * (tri[1] - part.pos),
        inv * (tri[2] - part.pos),
    ];
    let tlo = (lt[0].min(lt[1]).min(lt[2]) - Vec3::splat(tol)) / s;
    let thi = (lt[0].max(lt[1]).max(lt[2]) + Vec3::splat(tol)) / s;
    let rtri = parry::shape::Triangle::new(rv(lt[0]), rv(lt[1]), rv(lt[2]));
    let mut hit = false;
    pieces.hull_bvh.walk_aabb(tlo, thi, |idx| {
        if let Some(sh) = hulls.get(idx).and_then(|o| o.as_ref()) {
            let ok = if tol == 0.0 {
                matches!(
                    parry::query::intersection_test(&rp::Pose::IDENTITY, &**sh, &rp::Pose::IDENTITY, &rtri),
                    Ok(i) if i.intersecting
                )
            } else {
                matches!(
                    parry::query::contact(&rp::Pose::IDENTITY, &**sh, &rp::Pose::IDENTITY, &rtri, tol),
                    Ok(Some(_))
                )
            };
            if ok {
                hit = true;
                return true;
            }
        }
        false
    });
    if hit {
        return true;
    }
    pieces.tri_bvh.walk_aabb(tlo, thi, |idx| {
        let pt = &pieces.tris[idx];
        let ptri = parry::shape::Triangle::new(rv(pt[0] * s), rv(pt[1] * s), rv(pt[2] * s));
        let ok = if tol == 0.0 {
            matches!(
                parry::query::intersection_test(&rp::Pose::IDENTITY, &ptri, &rp::Pose::IDENTITY, &rtri),
                Ok(i) if i.intersecting
            )
        } else {
            matches!(
                parry::query::contact(&rp::Pose::IDENTITY, &ptri, &rp::Pose::IDENTITY, &rtri, tol),
                Ok(Some(_))
            )
        };
        if ok {
            hit = true;
            return true;
        }
        false
    });
    hit
}

/// Separating-axis test between an axis-aligned box (half extents `h`, at
/// the origin) and a triangle.
pub fn aabb_triangle(h: Vec3, t: [Vec3; 3]) -> bool {
    let e = [t[1] - t[0], t[2] - t[1], t[0] - t[2]];
    let sep = |ax: Vec3| -> bool {
        if ax.length_squared() < 1e-12 {
            return false;
        }
        let p = [t[0].dot(ax), t[1].dot(ax), t[2].dot(ax)];
        let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
        let r = h.x * ax.x.abs() + h.y * ax.y.abs() + h.z * ax.z.abs();
        lo > r || hi < -r
    };
    for ax in [Vec3::X, Vec3::Y, Vec3::Z] {
        if sep(ax) {
            return false;
        }
    }
    if sep(e[0].cross(e[1])) {
        return false;
    }
    for a in [Vec3::X, Vec3::Y, Vec3::Z] {
        for ed in e {
            if sep(a.cross(ed)) {
                return false;
            }
        }
    }
    true
}

/// Whether point `p` (in the mesh's unit space) is inside the closed mesh:
/// an odd number of crossings along +X.
fn inside_mesh(p: Vec3, tris: &[[Vec3; 3]]) -> bool {
    let dir = Vec3::new(1.0, 1e-4, 2e-4).normalize();
    let mut n = 0;
    for t in tris {
        let e1 = t[1] - t[0];
        let e2 = t[2] - t[0];
        let q = dir.cross(e2);
        let det = e1.dot(q);
        if det.abs() < 1e-12 {
            continue;
        }
        let inv = 1.0 / det;
        let s = p - t[0];
        let u = s.dot(q) * inv;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        let r = s.cross(e1);
        let v = dir.dot(r) * inv;
        if v < 0.0 || u + v > 1.0 {
            continue;
        }
        if e2.dot(r) * inv > 0.0 {
            n += 1;
        }
    }
    n % 2 == 1
}

/// An oriented box against a MeshPart's triangles (unit-mesh space, scaled
/// by `mesh_size` and placed at `mesh`): touching any triangle, or wholly
/// inside the mesh.
pub fn obb_mesh(b: &Xform, b_size: Vec3, mesh: &Xform, mesh_size: Vec3, tris: &[[Vec3; 3]]) -> bool {
    // Work in the box's frame: each triangle to world, then into the box's axes.
    let inv: Mat3 = b.rot.transpose();
    let h = b_size * 0.5;
    let to_box = |v: Vec3| inv * (mesh.pos + mesh.rot * (v * mesh_size) - b.pos);
    for t in tris {
        if aabb_triangle(h, [to_box(t[0]), to_box(t[1]), to_box(t[2])]) {
            return true;
        }
    }
    // No surface crossing: the box is entirely inside the mesh, or outside it.
    let centre = mesh.rot.transpose() * (b.pos - mesh.pos) / mesh_size.max(Vec3::splat(1e-4));
    inside_mesh(centre, tris)
}

/// `obb_mesh` through the mesh's BVH: only triangles near the box are tested.
pub fn obb_mesh_bvh(b: &Xform, b_size: Vec3, mesh: &Xform, mesh_size: Vec3, bvh: &rustudio_core::mesh_bvh::MeshBvh) -> bool {
    let inv: Mat3 = b.rot.transpose();
    let h = b_size * 0.5;
    let to_box = |v: Vec3| inv * (mesh.pos + mesh.rot * (v * mesh_size) - b.pos);
    // The box's bounds in unit-mesh space.
    let ms = mesh_size.max(Vec3::splat(1e-4));
    let to_mesh = mesh.rot.transpose();
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for i in 0..8 {
        let c = Vec3::new(
            if i & 1 == 0 { -h.x } else { h.x },
            if i & 2 == 0 { -h.y } else { h.y },
            if i & 4 == 0 { -h.z } else { h.z },
        );
        let w = b.pos + b.rot * c;
        let m = to_mesh * (w - mesh.pos) / ms;
        lo = lo.min(m);
        hi = hi.max(m);
    }
    let eps = Vec3::splat(1e-5);
    if bvh.any_in_box(lo - eps, hi + eps, |t| aabb_triangle(h, [to_box(t[0]), to_box(t[1]), to_box(t[2])])) {
        return true;
    }
    let centre = to_mesh * (b.pos - mesh.pos) / ms;
    bvh.crossings(centre, Vec3::new(1.0, 1e-4, 2e-4).normalize()) % 2 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(p: Vec3) -> Xform {
        Xform { pos: p, rot: Mat3::IDENTITY }
    }

    #[test]
    fn boxes_overlap_exactly() {
        assert!(obb_obb(&at(Vec3::ZERO), Vec3::ONE, &at(Vec3::new(0.9, 0.0, 0.0)), Vec3::ONE));
        assert!(!obb_obb(&at(Vec3::ZERO), Vec3::ONE, &at(Vec3::new(1.1, 0.0, 0.0)), Vec3::ONE));
        // A long bar turned 45°: its bounding box covers a point it misses.
        let bar = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4),
        };
        // (+45° about Y turns its length along (1, 0, -1).)
        let probe = at(Vec3::new(4.0, 0.0, 4.0));
        assert!(!obb_obb(&bar, Vec3::new(20.0, 1.0, 1.0), &probe, Vec3::splat(0.5)));
        assert!(obb_obb(&bar, Vec3::new(20.0, 1.0, 1.0), &at(Vec3::new(4.0, 0.0, -4.0)), Vec3::splat(0.5)));
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 2e-3
    }

    /// The Place A nav repros (Studio observations), Studio's numbers.
    #[test]
    fn rays_hit_true_shapes() {
        let down = Vec3::new(0.0, -1.0, 0.0);
        let (t, n) = ray_part(&at(Vec3::new(0.0, 110.0, 0.0)), Vec3::splat(4.0), BALL, Vec3::new(1.0, 120.0, 0.0), down).unwrap();
        assert!((t - 8.268).abs() < 2e-3 && close(n, Vec3::new(0.5, 0.866, 0.0)), "{t} {n}");
        let (t, n) = ray_part(&at(Vec3::new(10.0, 110.0, 0.0)), Vec3::splat(4.0), CYLINDER, Vec3::new(10.0, 120.0, 1.0), down).unwrap();
        assert!((t - 8.268).abs() < 2e-3 && close(n, Vec3::new(0.0, 0.866, 0.5)), "{t} {n}");
        let (t, n) = ray_part(&at(Vec3::new(20.0, 102.0, 0.0)), Vec3::splat(4.0), WEDGE, Vec3::new(20.0, 120.0, 0.0), down).unwrap();
        assert!((t - 18.0).abs() < 2e-3 && close(n, Vec3::new(0.0, 0.7071, -0.7071)), "{t} {n}");
        // Cylinder end cap, wedge back face, misses past the ball's edge.
        let (t, n) = ray_part(&at(Vec3::ZERO), Vec3::splat(4.0), CYLINDER, Vec3::new(10.0, 0.0, 0.0), -Vec3::X).unwrap();
        assert!((t - 8.0).abs() < 1e-3 && close(n, Vec3::X));
        let (t, n) = ray_part(&at(Vec3::ZERO), Vec3::splat(4.0), WEDGE, Vec3::new(0.0, 1.0, 10.0), -Vec3::Z).unwrap();
        assert!((t - 8.0).abs() < 1e-3 && close(n, Vec3::Z));
        assert!(ray_part(&at(Vec3::ZERO), Vec3::splat(4.0), BALL, Vec3::new(1.9, 10.0, 1.9), down).is_none());
        assert!(ray_part(&at(Vec3::ZERO), Vec3::splat(4.0), WEDGE, Vec3::new(0.0, 10.0, -1.5), down).map(|h| (h.0 - 11.5).abs() < 1e-3).unwrap());
        // Starting inside: no hit.
        assert!(ray_part(&at(Vec3::ZERO), Vec3::splat(4.0), BALL, Vec3::ZERO, down).is_none());
    }

    #[test]
    fn parts_overlap_by_shape() {
        let ball = at(Vec3::new(0.0, 110.0, 0.0));
        let corner = at(Vec3::new(1.8, 111.8, 0.0));
        assert!(!part_part(&ball, Vec3::splat(4.0), BALL, &corner, Vec3::splat(0.5), BOX));
        assert!(part_part(&ball, Vec3::splat(4.0), BALL, &at(Vec3::new(1.0, 111.0, 0.0)), Vec3::splat(0.5), BOX));
        // Above the wedge's low front, inside its box.
        let w = at(Vec3::ZERO);
        assert!(!part_part(&w, Vec3::splat(4.0), WEDGE, &at(Vec3::new(0.0, 1.5, -1.5)), Vec3::splat(0.5), BOX));
        assert!(part_part(&w, Vec3::splat(4.0), WEDGE, &at(Vec3::new(0.0, 1.5, 1.5)), Vec3::splat(0.5), BOX));
    }

    #[test]
    fn sweeps_hit_true_shapes() {
        // A 1-stud ball dropped onto a ball: touches its top at y = 112.
        let (t, p, n) = sweep_part(&at(Vec3::new(0.0, 120.0, 0.0)), Vec3::splat(1.0), BALL, -Vec3::Y, 20.0,
            &at(Vec3::new(0.0, 110.0, 0.0)), Vec3::splat(4.0), BALL).unwrap();
        assert!((t - 7.5).abs() < 1e-2 && close(p, Vec3::new(0.0, 112.0, 0.0)) && close(n, Vec3::Y), "{t} {p} {n}");
        // Past a box's corner diagonally: the grown box would hit, the sphere doesn't.
        assert!(sweep_part(&at(Vec3::new(2.4, 10.0, 2.4)), Vec3::splat(1.0), BALL, -Vec3::Y, 20.0,
            &at(Vec3::ZERO), Vec3::splat(4.0), BOX).is_none());
    }

    /// Laser Tag's FLOOR (121×5×381.5) and its sky-high containment slab,
    /// Studio's Spherecast / Blockcast numbers (checks/laser-tag-parity/
    /// raycast): exact at grazing angles, where parry's GJK came up short.
    #[test]
    fn sweeps_meet_big_boxes_exactly() {
        let floor = at(Vec3::new(-83.5, 2.5, 160.75));
        let fsize = Vec3::new(121.0, 5.0, 381.5);
        let o = at(Vec3::new(-83.0, 9.0, 160.0));
        for (d, r, want) in [
            (Vec3::new(10.0, -1.0, 0.0), 0.4, 36.1796),
            (Vec3::new(10.0, -1.0, 0.0), 0.1, 39.1945),
            (Vec3::new(10.0, -1.0, 0.0), 2.0, 20.0980),
            (Vec3::new(3.0, -1.0, 0.0), 0.4, 11.3842),
            (Vec3::new(0.0, -1.0, 0.0), 0.4, 3.5999),
        ] {
            let (t, p, n) = sweep_part(&o, Vec3::splat(r * 2.0), BALL, d.normalize(), 100.0, &floor, fsize, BOX).unwrap();
            assert!((t - want).abs() < 2e-3 && (p.y - 5.0).abs() < 1e-3 && close(n, Vec3::Y), "{d} {r}: {t} {p} {n}");
        }
        let (t, _, n) = sweep_part(&o, Vec3::ONE, BOX, Vec3::new(10.0, -1.0, 0.0).normalize(), 100.0, &floor, fsize, BOX).unwrap();
        assert!((t - 35.1746).abs() < 2e-3 && close(n, Vec3::Y), "{t} {n}");
        let slab = Xform {
            pos: Vec3::new(40.6045532, 42.3855896, 153.331039),
            rot: Mat3::from_cols(-Vec3::X, Vec3::Y, -Vec3::Z),
        };
        let ssize = Vec3::new(378.88, 31.752857, 389.20905);
        let o = at(Vec3::new(40.0, 12.0, 153.0));
        let up = Vec3::new(3.0, 1.0, 0.0).normalize();
        let (t, _, n) = sweep_part(&o, Vec3::splat(0.8), BALL, up, 100.0, &slab, ssize, BOX).unwrap();
        assert!((t - 44.6161).abs() < 2e-3 && close(n, -Vec3::Y), "{t} {n}");
        let (t, _, _) = sweep_part(&o, Vec3::ONE, BOX, up, 100.0, &slab, ssize, BOX).unwrap();
        assert!((t - 44.3009).abs() < 2e-3, "{t}");
        // Starting inside / touching: skipped.
        assert!(sweep_part(&at(Vec3::new(-83.0, 5.3, 160.0)), Vec3::splat(0.8), BALL, -Vec3::Y, 10.0, &floor, fsize, BOX).is_none());
    }

    /// A slab mesh (unit cube triangles) only overlaps where it really is.
    #[test]
    fn box_against_mesh() {
        let c = [
            Vec3::new(-0.5, -0.5, -0.5),
            Vec3::new(0.5, -0.5, -0.5),
            Vec3::new(0.5, 0.5, -0.5),
            Vec3::new(-0.5, 0.5, -0.5),
            Vec3::new(-0.5, -0.5, 0.5),
            Vec3::new(0.5, -0.5, 0.5),
            Vec3::new(0.5, 0.5, 0.5),
            Vec3::new(-0.5, 0.5, 0.5),
        ];
        let q = |a: usize, b: usize, cc: usize, d: usize| [[c[a], c[b], c[cc]], [c[a], c[cc], c[d]]];
        let mut tris = Vec::new();
        for f in [q(0, 1, 2, 3), q(4, 5, 6, 7), q(0, 1, 5, 4), q(3, 2, 6, 7), q(0, 3, 7, 4), q(1, 2, 6, 5)] {
            tris.extend(f);
        }
        let slab = at(Vec3::ZERO);
        let size = Vec3::new(10.0, 1.0, 10.0);
        // Above the slab: clear; crossing its top: hit; buried inside: hit.
        assert!(!obb_mesh(&at(Vec3::new(0.0, 2.0, 0.0)), Vec3::splat(1.0), &slab, size, &tris));
        assert!(obb_mesh(&at(Vec3::new(0.0, 0.8, 0.0)), Vec3::splat(1.0), &slab, size, &tris));
        assert!(obb_mesh(&at(Vec3::ZERO), Vec3::splat(0.2), &slab, size, &tris));
    }

    // (from mesh_bvh's tests: the BVH must answer like the brute-force test)
    fn soup(n: usize) -> Vec<[Vec3; 3]> {
        // A pseudo-random triangle soup in [-0.5, 0.5]^3.
        let mut s = 12345u32;
        let mut r = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        (0..n)
            .map(|_| {
                let c = Vec3::new(r(), r(), r());
                [c, c + Vec3::new(r(), r(), r()) * 0.2, c + Vec3::new(r(), r(), r()) * 0.2]
            })
            .collect()
    }

    #[test]
    fn boxes_match_brute_force() {
        use rustudio_core::math::Xform;
        let tris = std::sync::Arc::new(soup(1500));
        let bvh = rustudio_core::mesh_bvh::MeshBvh::build(tris.clone());
        let mesh = Xform { pos: Vec3::new(3.0, -1.0, 2.0), rot: glam::Mat3::from_rotation_y(0.7) };
        let size = Vec3::new(40.0, 10.0, 25.0);
        let mut s = 99u32;
        let mut r = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut hits = 0;
        for _ in 0..800 {
            let b = Xform {
                pos: mesh.pos + Vec3::new(r() * 50.0, r() * 14.0, r() * 30.0),
                rot: glam::Mat3::from_rotation_x(r()) * glam::Mat3::from_rotation_z(r()),
            };
            let bs = Vec3::new(r().abs() * 3.0 + 0.1, r().abs() * 6.0 + 0.1, r().abs() * 3.0 + 0.1);
            let a = obb_mesh(&b, bs, &mesh, size, &tris);
            let c = obb_mesh_bvh(&b, bs, &mesh, size, &bvh);
            assert_eq!(a, c);
            hits += a as u32;
        }
        assert!(hits > 20);
    }

}
