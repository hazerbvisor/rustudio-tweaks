//! Studio's stored collision geometry for MeshParts and unions:
//! `PhysicalConfigData`, a shared string holding a `CSGPHS` blob. Studio's
//! spatial queries (Raycast, Spherecast, Blockcast, Shapecast) and physics
//! use these convex pieces, not the render mesh: a Hull MeshPart's ray hits
//! the hull's bevels, a Default one meets its decomposition, a Box one its
//! box. The blob also says which CollisionFidelity the part has (the place
//! file has no CollisionFidelity property for these classes).
//!
//! Layout, version 8 (Studio: encoder Studio, decoder
//! Studio, Edgebreaker compressor Studio):
//!
//! - `"CSGPHS"`, u32 version (8), u8 geometry type at byte 10 (1 Hull,
//!   2 Default decomposition, 3 PreciseConvexDecomposition; ≤ 7 accepted),
//!   one more byte, then a zstd frame. `"CSGPHS" 0 0 0 0 "BLOCK"` is a Box
//!   part: no pieces.
//! - Decompressed: u32 hull count, vertex count, triangle count, most vertices
//!   in one hull, most triangles in one hull, extra-block bytes, CLERS bit
//!   count, CLERS bytes, vertex bytes; f32×6 bounds; the extra block; the
//!   CLERS words; the vertices (f32×3, hull after hull, in the part's
//!   InitialSize space centred on its CFrame: Size / InitialSize scales them).
//! - CLERS: Rossignac's Edgebreaker codes per hull, C `0`, S `100`, R `101`,
//!   L `110`, E `111`, written most significant bit first into u32 words (the
//!   last, partial word right-aligned); the first triangle has no symbol. A
//!   hull's symbols end when its E's close every S (depth from 1 to 0); its
//!   vertex count is its C count + 3 (the code only splits the vertex list
//!   into hulls here: each piece is convex, so its faces are its hull's).
//! - Extra block (pieces Edgebreaker can't take, e.g. flat double-sided
//!   quads): u32 n, n u32 index offsets, the indices; u32 m, m u32 float
//!   offsets, the floats. Each range pairs an index list with
//!   a vertex list: an explicit triangle mesh.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use glam::{DVec3, Vec3};
use rbx_dom_weak::types::{Ref, SharedString, Variant, Vector3};
use rbx_dom_weak::ustr;

use rustudio_core::doc::Document;

/// Enum.CollisionFidelity values.
pub const FIDELITY_DEFAULT: u32 = 0;
pub const FIDELITY_HULL: u32 = 1;
pub const FIDELITY_BOX: u32 = 2;
pub const FIDELITY_PRECISE: u32 = 3;

/// One convex piece: its corners and its faces as outward planes (n·p ≤ d),
/// in the part's InitialSize space.
#[derive(Debug, Clone)]
pub struct Hull {
    pub points: Vec<Vec3>,
    pub planes: Vec<(Vec3, f32)>,
    pub lo: Vec3,
    pub hi: Vec3,
    /// No thickness (two opposite faces in one plane): Doorframe_a has
    /// such pieces. Rays crossing one hit it; a ray starting on one isn't
    /// inside it.
    pub flat: bool,
}

#[derive(Debug, Clone, Copy)]
struct BvhNode {
    lo: Vec3,
    hi: Vec3,
    /// Leaf: first index in `order`, count > 0. Inner: left child index (`first + 1` is right), count 0.
    first: u32,
    count: u32,
}

/// Compact flat BVH over a slice of `(lo, hi)` bounds in `InitialSize` space,
/// accelerating rays and overlap queries against high-piece `CSGPHS` meshes.
#[derive(Debug, Default)]
pub struct PieceBvh {
    nodes: Vec<BvhNode>,
    order: Vec<u32>,
}

impl PieceBvh {
    fn build(bounds: &[(Vec3, Vec3)]) -> Self {
        const LEAF: usize = 4;
        let n = bounds.len();
        if n == 0 {
            return Self::default();
        }
        let mut order: Vec<u32> = (0..n as u32).collect();
        let centers: Vec<Vec3> = bounds.iter().map(|(lo, hi)| (*lo + *hi) * 0.5).collect();
        let mut nodes = Vec::with_capacity(2 * n / LEAF + 1);
        nodes.push(BvhNode { lo: Vec3::ZERO, hi: Vec3::ZERO, first: 0, count: n as u32 });
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let (first, count) = (nodes[i].first as usize, nodes[i].count as usize);
            let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            let (mut clo, mut chi) = (lo, hi);
            for &k in &order[first..first + count] {
                let (blo, bhi) = bounds[k as usize];
                let c = centers[k as usize];
                lo = lo.min(blo);
                hi = hi.max(bhi);
                clo = clo.min(c);
                chi = chi.max(c);
            }
            nodes[i].lo = lo;
            nodes[i].hi = hi;
            if count <= LEAF {
                continue;
            }
            let ext = chi - clo;
            let axis = if ext.x >= ext.y && ext.x >= ext.z {
                0
            } else if ext.y >= ext.z {
                1
            } else {
                2
            };
            if ext[axis] <= 0.0 {
                continue;
            }
            let mid = count / 2;
            order[first..first + count].select_nth_unstable_by(mid, |a, b| {
                centers[*a as usize][axis].total_cmp(&centers[*b as usize][axis])
            });
            let left = nodes.len();
            nodes.push(BvhNode { lo, hi, first: first as u32, count: mid as u32 });
            nodes.push(BvhNode { lo, hi, first: (first + mid) as u32, count: (count - mid) as u32 });
            nodes[i].first = left as u32;
            nodes[i].count = 0;
            stack.push(left);
            stack.push(left + 1);
        }
        Self { nodes, order }
    }

    /// Visits every item index whose node AABB overlaps `[qlo, qhi]`.
    /// `visit` returns `true` to stop early.
    pub fn walk_aabb(&self, qlo: Vec3, qhi: Vec3, mut visit: impl FnMut(usize) -> bool) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let nd = self.nodes[stack[sp] as usize];
            if nd.hi.x < qlo.x || nd.lo.x > qhi.x
                || nd.hi.y < qlo.y || nd.lo.y > qhi.y
                || nd.hi.z < qlo.z || nd.lo.z > qhi.z
            {
                continue;
            }
            if nd.count > 0 {
                for &k in &self.order[nd.first as usize..(nd.first + nd.count) as usize] {
                    if visit(k as usize) {
                        return;
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = nd.first;
                stack[sp + 1] = nd.first + 1;
                sp += 2;
            } else {
                for &k in &self.order {
                    if visit(k as usize) {
                        return;
                    }
                }
                return;
            }
        }
    }

    /// Visits every item index whose node AABB intersects the ray `lo + t*ld`
    /// with `t in [0, *best_t]` (expanded by `pad`). `visit` may tighten `*best_t`.
    fn walk_ray(
        &self,
        lo: Vec3,
        ld: Vec3,
        pad: f32,
        best_t: &mut f32,
        mut visit: impl FnMut(usize, &mut f32),
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let inv = Vec3::new(
            if ld.x.abs() >= 1e-12 { 1.0 / ld.x } else { f32::INFINITY },
            if ld.y.abs() >= 1e-12 { 1.0 / ld.y } else { f32::INFINITY },
            if ld.z.abs() >= 1e-12 { 1.0 / ld.z } else { f32::INFINITY },
        );
        let hit_node = |nd: &BvhNode, max_t: f32| -> Option<f32> {
            let (mut a, mut b) = (0.0f32, max_t);
            for k in 0..3 {
                let nlo = nd.lo[k] - pad;
                let nhi = nd.hi[k] + pad;
                if ld[k].abs() < 1e-12 {
                    if lo[k] < nlo || lo[k] > nhi {
                        return None;
                    }
                } else {
                    let t1 = (nlo - lo[k]) * inv[k];
                    let t2 = (nhi - lo[k]) * inv[k];
                    a = a.max(t1.min(t2));
                    b = b.min(t1.max(t2));
                }
            }
            (a <= b).then_some(a)
        };
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let nd = self.nodes[stack[sp] as usize];
            if hit_node(&nd, *best_t).is_none() {
                continue;
            }
            if nd.count > 0 {
                for &k in &self.order[nd.first as usize..(nd.first + nd.count) as usize] {
                    visit(k as usize, best_t);
                }
            } else if sp + 2 <= stack.len() {
                let l = nd.first as usize;
                let r = l + 1;
                let hl = hit_node(&self.nodes[l], *best_t);
                let hr = hit_node(&self.nodes[r], *best_t);
                match (hl, hr) {
                    (Some(tl), Some(tr)) => {
                        if tl <= tr {
                            stack[sp] = r as u32;
                            stack[sp + 1] = l as u32;
                        } else {
                            stack[sp] = l as u32;
                            stack[sp + 1] = r as u32;
                        }
                        sp += 2;
                    }
                    (Some(_), None) => {
                        stack[sp] = l as u32;
                        sp += 1;
                    }
                    (None, Some(_)) => {
                        stack[sp] = r as u32;
                        sp += 1;
                    }
                    (None, None) => {}
                }
            } else {
                for &k in &self.order {
                    visit(k as usize, best_t);
                }
                return;
            }
        }
    }
}

/// A part's decoded collision geometry.
#[derive(Debug)]
pub struct Pieces {
    /// Enum.CollisionFidelity the blob was made for.
    pub fidelity: u32,
    pub hulls: Vec<Hull>,
    /// Explicit triangles (the extra block + 3-vertex/coplanar hulls).
    pub tris: Vec<[Vec3; 3]>,
    pub hull_bvh: PieceBvh,
    pub tri_bvh: PieceBvh,
}

impl Pieces {
    /// Tight `(lo, hi)` bounds of all convex hulls and explicit triangles in `InitialSize` space.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut any = false;
        if let Some(root) = self.hull_bvh.nodes.first() {
            lo = lo.min(root.lo);
            hi = hi.max(root.hi);
            any = true;
        } else {
            for h in &self.hulls {
                lo = lo.min(h.lo);
                hi = hi.max(h.hi);
                any = true;
            }
        }
        if let Some(root) = self.tri_bvh.nodes.first() {
            lo = lo.min(root.lo);
            hi = hi.max(root.hi);
            any = true;
        } else {
            for t in &self.tris {
                for &v in t {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
                any = true;
            }
        }
        (any && lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }
}

/// What a PhysicalConfigData blob says.
#[derive(Debug, Clone)]
pub enum Geometry {
    /// Box fidelity: the part's box.
    Block,
    Pieces(Arc<Pieces>),
}

impl Geometry {
    pub fn fidelity(&self) -> u32 {
        match self {
            Geometry::Block => FIDELITY_BOX,
            Geometry::Pieces(p) => p.fidelity,
        }
    }
}

fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated".to_string())
}

fn f32_at(b: &[u8], o: usize) -> Result<f32, String> {
    u32_at(b, o).map(f32::from_bits)
}

/// Per-hull vertex counts from the CLERS stream.
fn hull_sizes(words: &[u8], nbits: usize, hulls: usize) -> Result<Vec<usize>, String> {
    let nwords = nbits.div_ceil(32);
    let bit = |i: usize| -> Result<u8, String> {
        let w = i / 32;
        let word = u32_at(words, w * 4)?;
        let k = if w + 1 < nwords || nbits % 32 == 0 { 32 } else { nbits % 32 };
        Ok(((word >> (k - 1 - i % 32)) & 1) as u8)
    };
    let mut i = 0usize;
    let mut out = Vec::with_capacity(hulls);
    while out.len() < hulls {
        let mut depth = 1i32;
        let mut c = 0usize;
        while depth > 0 {
            if i >= nbits {
                return Err("CLERS stream ends inside a hull".into());
            }
            if bit(i)? == 0 {
                c += 1;
                i += 1;
                continue;
            }
            if i + 3 > nbits {
                return Err("CLERS stream ends inside a symbol".into());
            }
            match (bit(i + 1)?, bit(i + 2)?) {
                (0, 0) => depth += 1, // S
                (1, 1) => depth -= 1, // E
                _ => {}               // R, L
            }
            i += 3;
        }
        out.push(c + 3);
    }
    if i != nbits {
        return Err(format!("CLERS stream has {} bits left over", nbits - i));
    }
    Ok(out)
}

/// The outward face planes of a convex point set (parry's hull).
fn hull_of(points: Vec<Vec3>) -> Option<Hull> {
    if points.len() < 4 {
        return None;
    }
    let pts: Vec<_> = points.iter().map(|p| rapier3d::prelude::Vector::new(p.x, p.y, p.z)).collect();
    let (verts, faces) = rapier3d::parry::transformation::convex_hull(&pts);
    if faces.is_empty() {
        return None;
    }
    let v: Vec<Vec3> = verts.iter().map(|p| Vec3::new(p.x, p.y, p.z)).collect();
    let centre = v.iter().copied().sum::<Vec3>() / v.len() as f32;
    let mut planes: Vec<(Vec3, f32)> = Vec::with_capacity(faces.len());
    for f in &faces {
        let [a, b, c] = f.map(|i| v[i as usize]);
        let mut n = (b - a).cross(c - a);
        if n.length_squared() < 1e-14 {
            continue;
        }
        n = n.normalize();
        if n.dot(centre - a) > 0.0 {
            n = -n;
        }
        let d = n.dot(a);
        // Coplanar triangles give the same plane once.
        if !planes.iter().any(|(m, e)| m.dot(n) > 1.0 - 1e-5 && (e - d).abs() < 1e-5) {
            planes.push((n, d));
        }
    }
    let lo = points.iter().copied().fold(Vec3::splat(f32::MAX), Vec3::min);
    let hi = points.iter().copied().fold(Vec3::splat(f32::MIN), Vec3::max);
    let flat = planes
        .iter()
        .any(|(n, d)| planes.iter().any(|(m, e)| n.dot(*m) < -1.0 + 1e-5 && (d + e).abs() < 1e-4));
    Some(Hull { points, planes, lo, hi, flat })
}

/// Projects a coplanar 4+ vertex hull onto its plane, orders its vertices
/// around their centroid, and appends fan triangles to `out`.
fn push_coplanar_fan(pts: &[Vec3], out: &mut Vec<[Vec3; 3]>) {
    if pts.len() < 3 {
        return;
    }
    let c = pts.iter().copied().sum::<Vec3>() / pts.len() as f32;
    let mut normal = Vec3::ZERO;
    for i in 1..pts.len() - 1 {
        let n = (pts[i] - pts[0]).cross(pts[i + 1] - pts[0]);
        if n.length_squared() > normal.length_squared() {
            normal = n;
        }
    }
    let Some(n) = normal.try_normalize() else {
        return;
    };
    let ref_axis = if n.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = n.cross(ref_axis).normalize();
    let v = n.cross(u);
    let mut ordered: Vec<(f32, Vec3)> = pts
        .iter()
        .map(|&p| {
            let d = p - c;
            (d.dot(v).atan2(d.dot(u)), p)
        })
        .collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let p0 = ordered[0].1;
    for w in ordered[1..].windows(2) {
        out.push([p0, w[0].1, w[1].1]);
    }
}

/// Decodes a PhysicalConfigData blob (None: not a CSGPHS v8 blob this reads).
pub fn decode(blob: &[u8]) -> Result<Geometry, String> {
    if blob.len() < 6 || &blob[..6] != b"CSGPHS" {
        return Err("not a CSGPHS blob".into());
    }
    if blob.get(10..15) == Some(b"BLOCK") {
        return Ok(Geometry::Block);
    }
    let version = u32_at(blob, 6)?;
    if version != 8 || blob.len() < 12 {
        return Err(format!("CSGPHS version {version} not read"));
    }
    let fidelity = match blob[10] {
        1 => FIDELITY_HULL,
        2 => FIDELITY_DEFAULT,
        3 => FIDELITY_PRECISE,
        t => return Err(format!("geometry type {t}")),
    };
    let raw = zstd::stream::decode_all(&blob[12..]).map_err(|e| e.to_string())?;
    let h: Vec<usize> = (0..9).map(|i| u32_at(&raw, i * 4).map(|v| v as usize)).collect::<Result<_, _>>()?;
    let (nhull, nvert, ntri, extra, nbits, clers_bytes, vert_bytes) = (h[0], h[1], h[2], h[5], h[6], h[7], h[8]);
    let extra_at = 36 + 24;
    let clers_at = extra_at + extra;
    let vert_at = clers_at + clers_bytes;
    if vert_at + vert_bytes != raw.len() || vert_bytes != nvert * 12 {
        return Err("CSGPHS sections don't add up".into());
    }
    let sizes = hull_sizes(&raw[clers_at..vert_at], nbits, nhull)?;
    if sizes.iter().sum::<usize>() != nvert || sizes.iter().map(|v| 2 * v - 4).sum::<usize>() != ntri {
        return Err("CSGPHS hull sizes don't match the header".into());
    }
    let vert = |i: usize| -> Result<Vec3, String> {
        let o = vert_at + i * 12;
        Ok(Vec3::new(f32_at(&raw, o)?, f32_at(&raw, o + 4)?, f32_at(&raw, o + 8)?))
    };
    let mut hulls = Vec::with_capacity(nhull);
    let mut tris = if extra > 0 { extra_tris(&raw[extra_at..clers_at])? } else { Vec::new() };
    let mut at = 0usize;
    for n in sizes {
        let pts: Vec<Vec3> = (at..at + n).map(vert).collect::<Result<_, _>>()?;
        at += n;
        if pts.len() == 3 {
            // Studio encodes thin single-triangle pieces (e.g. terrain sheets in
            // PreciseConvexDecomposition) as 3-vertex Edgebreaker hulls (0 C's,
            // 2 double-sided faces). Keep them in `tris` so rays, sweeps,
            // overlaps, and anchored physics colliders all see them.
            tris.push([pts[0], pts[1], pts[2]]);
        } else if let Some(hull) = hull_of(pts.clone()) {
            hulls.push(hull);
        } else if pts.len() >= 4 {
            // Coplanar 4+ vertex hull that 3D convex_hull couldn't triangulate.
            push_coplanar_fan(&pts, &mut tris);
        }
    }
    let hull_bounds: Vec<(Vec3, Vec3)> = hulls.iter().map(|h| (h.lo, h.hi)).collect();
    let tri_bounds: Vec<(Vec3, Vec3)> = tris
        .iter()
        .map(|t| (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2])))
        .collect();
    let hull_bvh = PieceBvh::build(&hull_bounds);
    let tri_bvh = PieceBvh::build(&tri_bounds);
    Ok(Geometry::Pieces(Arc::new(Pieces { fidelity, hulls, tris, hull_bvh, tri_bvh })))
}

/// The extra block's explicit triangle meshes.
fn extra_tris(b: &[u8]) -> Result<Vec<[Vec3; 3]>, String> {
    let mut o = 0usize;
    let ranges = |o: &mut usize| -> Result<Vec<usize>, String> {
        let n = u32_at(b, *o)? as usize;
        *o += 4;
        let offs: Vec<usize> = (0..n).map(|i| u32_at(b, *o + i * 4).map(|v| v as usize)).collect::<Result<_, _>>()?;
        *o += n * 4;
        Ok(offs)
    };
    let idx_offs = ranges(&mut o)?;
    let idx_at = o;
    o += idx_offs.last().copied().unwrap_or(0) * 4;
    let flt_offs = ranges(&mut o)?;
    let flt_at = o;
    let mut out = Vec::new();
    for k in 0..idx_offs.len().saturating_sub(1) {
        let (i0, i1) = (idx_offs[k], idx_offs[k + 1]);
        let f0 = *flt_offs.get(k).ok_or("extra block ranges differ")?;
        let v = |i: usize| -> Result<Vec3, String> {
            let p = flt_at + (f0 + i * 3) * 4;
            Ok(Vec3::new(f32_at(b, p)?, f32_at(b, p + 4)?, f32_at(b, p + 8)?))
        };
        for t in (i0..i1).step_by(3) {
            let ix = [t, t + 1, t + 2].map(|j| u32_at(b, idx_at + j * 4).map(|v| v as usize));
            let [a, bb, c] = ix;
            out.push([v(a?)?, v(bb?)?, v(c?)?]);
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Registry {
    /// Blob hash → its geometry and registry id (0 for Box / unreadable).
    by_blob: HashMap<Vec<u8>, (Option<Geometry>, u32)>,
    /// Id − 1 → pieces.
    pieces: Vec<Arc<Pieces>>,
    /// (id, Size / InitialSize bits, Size bits) → the sweep shapes.
    shapes: HashMap<(u32, [u32; 3], [u32; 3]), Arc<Vec<rapier3d::prelude::SharedShape>>>,
    /// (id, Size / InitialSize bits) → unshrunk per-hull SharedShapes (1:1 with `Pieces.hulls`) for GetPartsInPart overlaps.
    overlap_hulls: HashMap<(u32, [u32; 3]), Arc<Vec<Option<rapier3d::prelude::SharedShape>>>>,
}

fn registry() -> &'static Mutex<Registry> {
    static C: OnceLock<Mutex<Registry>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// A part's collision geometry from its PhysicalConfigData (decoded once per
/// distinct blob) and its registry id for `pieces` / `shapes` (0: none), or
/// None when it has no blob this reads.
pub fn of_part_id(d: &Document, r: Ref) -> Option<(Geometry, u32)> {
    let Some(Variant::SharedString(s)) = d.prop(r, "PhysicalConfigData") else {
        return None;
    };
    let key = s.hash().as_bytes().to_vec();
    let mut reg = registry().lock().ok()?;
    if let Some((g, id)) = reg.by_blob.get(&key) {
        return g.clone().map(|g| (g, *id));
    }
    let g = decode(s.data()).ok();
    let id = match &g {
        Some(Geometry::Pieces(p)) => {
            reg.pieces.push(p.clone());
            reg.pieces.len() as u32
        }
        _ => 0,
    };
    reg.by_blob.insert(key, (g.clone(), id));
    g.map(|g| (g, id))
}

pub fn of_part(d: &Document, r: Ref) -> Option<Geometry> {
    of_part_id(d, r).map(|(g, _)| g)
}

/// The pieces registered under `id` (from `of_part_id`).
pub fn pieces(id: u32) -> Option<Arc<Pieces>> {
    let reg = registry().lock().ok()?;
    reg.pieces.get((id as usize).checked_sub(1)?).cloned()
}

/// The pieces of `id` stretched by `scale` (to a part of `size`) and pulled
/// in by SWEEP_SHRINK, as parry shapes (convex hulls, then the explicit
/// triangles) in the part's space, for sweeps; cached.
pub fn shapes(id: u32, scale: Vec3, size: Vec3) -> Option<Arc<Vec<rapier3d::prelude::SharedShape>>> {
    use rapier3d::prelude::{SharedShape, Vector};
    let key = (id, scale.to_array().map(f32::to_bits), size.to_array().map(f32::to_bits));
    if let Some(s) = registry().lock().ok()?.shapes.get(&key) {
        return Some(s.clone());
    }
    let p = pieces(id)?;
    let half = size * 0.5;
    let pull = Vec3::select(half.cmpgt(Vec3::splat(SWEEP_SHRINK)), (half - SWEEP_SHRINK) / half, Vec3::ZERO);
    let k = scale * pull;
    let v = |q: Vec3| Vector::new(q.x * k.x, q.y * k.y, q.z * k.z);
    let mut out: Vec<SharedShape> = p
        .hulls
        .iter()
        .filter_map(|h| SharedShape::convex_hull(&h.points.iter().map(|q| v(*q)).collect::<Vec<_>>()))
        .collect();
    out.extend(p.tris.iter().map(|t| SharedShape::triangle(v(t[0]), v(t[1]), v(t[2]))));
    let out = Arc::new(out);
    let mut reg = registry().lock().ok()?;
    let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
    if reg.shapes.len() > cap {
        reg.shapes.clear();
    }
    reg.shapes.insert(key, out.clone());
    Some(out)
}

type ColliderShapeKey = (u32, [u32; 3], bool, bool);
static COLLIDER_SHAPES: OnceLock<Mutex<HashMap<ColliderShapeKey, Option<rapier3d::prelude::SharedShape>>>> =
    OnceLock::new();

/// Drops cached Rapier collider & sweep shapes derived from `PhysicalConfigData`
/// under mobile/iOS memory pressure (rebuilt on demand).
pub fn clear_shape_caches() {
    if let Some(cache) = COLLIDER_SHAPES.get() {
        if let Ok(mut c) = cache.lock() {
            c.clear();
        }
    }
    if let Ok(mut reg) = registry().lock() {
        reg.shapes.clear();
        reg.overlap_hulls.clear();
    }
}

/// Drops all `PhysicalConfigData` caches including decoded convex pieces.
/// Safe to call only when no live `Physics` world references registry ids (e.g. after Play stops).
pub fn clear_all_caches() {
    if let Some(cache) = COLLIDER_SHAPES.get() {
        if let Ok(mut c) = cache.lock() {
            c.clear();
        }
    }
    if let Ok(mut reg) = registry().lock() {
        reg.shapes.clear();
        reg.overlap_hulls.clear();
        reg.by_blob.clear();
        reg.pieces.clear();
    }
}

/// Cached unshrunk parry convex-hull shapes stretched by `scale`, indexed 1:1
/// with `Pieces.hulls`, for BVH-accelerated overlap queries (`GetPartsInPart`).
pub fn overlap_hull_shapes(
    id: u32,
    scale: Vec3,
) -> Option<Arc<Vec<Option<rapier3d::prelude::SharedShape>>>> {
    use rapier3d::prelude::{SharedShape, Vector};
    let s = scale.abs().max(Vec3::splat(1e-6));
    let key = (id, s.to_array().map(f32::to_bits));
    if let Some(cached) = registry().lock().ok()?.overlap_hulls.get(&key) {
        return Some(cached.clone());
    }
    let p = pieces(id)?;
    let v = |q: Vec3| Vector::new(q.x * s.x, q.y * s.y, q.z * s.z);
    let out: Vec<Option<SharedShape>> = p
        .hulls
        .iter()
        .map(|h| {
            let pts: Vec<Vector> = h.points.iter().map(|q| v(*q)).collect();
            SharedShape::convex_hull(&pts)
        })
        .collect();
    let out = Arc::new(out);
    let mut reg = registry().lock().ok()?;
    let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
    if reg.overlap_hulls.len() > cap {
        reg.overlap_hulls.clear();
    }
    reg.overlap_hulls.insert(key, out.clone());
    Some(out)
}

/// Studio's Spherecast / Blockcast / Shapecast meet a part's pieces pulled
/// in towards the part's centre: each axis scaled by (half − 0.05) / half,
/// half being the part's half size on that axis (a Hull TrimWall 2 studs
/// wide: a sphere stops at x = 0.95 where the ray meets x = 1, at its 20-stud
/// end at 9.95; its 45° bevel moves only 0.0045, and the contact on the
/// bevel's corner is the scaled corner (0.869, 1.0) of (0.915, 1.05)).
/// Rays meet the pieces as stored.
pub const SWEEP_SHRINK: f32 = 0.05;

/// A ray (world origin, unit direction, length) against a part's pieces
/// (part pose `xf`, stretched by `scale`): the nearest piece it enters, as
/// (distance, world normal). A ray that starts inside any piece misses the
/// whole part, as it misses a box it starts in (Studio: from inside one of
/// Doorframe_a's pieces a ray passes the pieces beside it).
pub fn ray(p: &Pieces, xf: &rustudio_core::math::Xform, scale: Vec3, o: Vec3, dir: Vec3, len: f32) -> Option<(f32, Vec3)> {
    let inv = xf.rot.transpose();
    let s = scale.max(Vec3::splat(1e-6));
    let lo = (inv * (o - xf.pos)) / s;
    let ld = (inv * dir) / s;
    // On a piece's surface counts as inside (Studio: from a point on a
    // PlanterCenter piece's face the ray passes the whole union).
    let mut started_inside = false;
    p.hull_bvh.walk_aabb(lo - Vec3::splat(1e-4), lo + Vec3::splat(1e-4), |idx| {
        let h = &p.hulls[idx];
        if !h.flat
            && lo.cmpge(h.lo - 1e-4).all()
            && lo.cmple(h.hi + 1e-4).all()
            && h.planes.iter().all(|(n, d)| n.dot(lo) <= *d + 1e-5)
        {
            started_inside = true;
            true
        } else {
            false
        }
    });
    if started_inside {
        return None;
    }
    let mut best: Option<(f32, Vec3)> = None;
    let mut best_t = len;
    let ld_world_len = (ld * s).length();
    p.hull_bvh.walk_ray(lo, ld, 1e-4, &mut best_t, |idx, bt| {
        let h = &p.hulls[idx];
        let mut enter = f32::NEG_INFINITY;
        let mut exit = f32::INFINITY;
        for (n, d) in &h.planes {
            let denom = n.dot(ld);
            let dist = d - n.dot(lo);
            if denom.abs() < 1e-12 {
                if dist < 0.0 {
                    enter = f32::INFINITY;
                    break;
                }
                continue;
            }
            let t = dist / denom;
            if denom < 0.0 {
                enter = enter.max(t);
            } else if t < exit {
                exit = t;
            }
        }
        // Only touching an edge or corner (no length inside) is a miss;
        // crossing a flat piece is a hit.
        let chord = (exit - enter) * ld_world_len;
        if enter.is_finite() && enter >= 0.0 && (h.flat || chord > 1e-4) && enter <= *bt && best.is_none_or(|b| enter < b.0) {
            // The faces entered there: through an edge or corner, their
            // normals summed (as Studio does for a box's).
            let at = lo + ld * enter;
            let n: Vec3 = h
                .planes
                .iter()
                .filter(|(n, d)| n.dot(ld) < -1e-12 && (n.dot(at) - d).abs() <= 1e-4)
                .map(|(n, _)| *n / s)
                .map(|n| n.normalize_or_zero())
                .sum();
            best = Some((enter, (xf.rot * n).normalize_or_zero()));
            *bt = enter;
        }
    });
    p.tri_bvh.walk_ray(lo, ld, 1e-4, &mut best_t, |idx, bt| {
        let t = &p.tris[idx];
        let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
        let q = ld.cross(e2);
        let det = e1.dot(q);
        if det.abs() < 1e-12 {
            return;
        }
        let inv_det = 1.0 / det;
        let sv = lo - t[0];
        let u = sv.dot(q) * inv_det;
        if !(0.0..=1.0).contains(&u) {
            return;
        }
        let r = sv.cross(e1);
        let w = ld.dot(r) * inv_det;
        if w < 0.0 || u + w > 1.0 {
            return;
        }
        let dist = e2.dot(r) * inv_det;
        if dist >= 0.0 && dist <= *bt && best.is_none_or(|b| dist < b.0) {
            let mut n = e1.cross(e2);
            if n.dot(ld) > 0.0 {
                n = -n;
            }
            best = Some((dist, (xf.rot * (n / s)).normalize_or_zero()));
            *bt = dist;
        }
    });
    best
}

/// Physics' collider from the pieces registered under `id`, stretched by
/// `scale` (Size / InitialSize): Studio's own convex pieces (its physics
/// collides with these, not with a decomposition of the render mesh), as a
/// compound; flat pieces and the explicit triangles are left out of a
/// moving part (they hold no volume), an anchored one (`fixed`) keeps the
/// triangles (a union's thin skins are stored that way: a test place's graveyard island
/// ground has some). With `touch_only`, one hull around every piece (a
/// moving CanCollide=false part only reports touches). Cached.
pub fn collider_shape(id: u32, scale: Vec3, touch_only: bool, fixed: bool) -> Option<rapier3d::prelude::SharedShape> {
    use rapier3d::prelude::{Pose, SharedShape, Vector};
    let key: ColliderShapeKey = (id, scale.to_array().map(f32::to_bits), touch_only, fixed);
    let cache = COLLIDER_SHAPES.get_or_init(Default::default);
    if let Some(s) = cache.lock().ok()?.get(&key) {
        return s.clone();
    }
    let p = pieces(id)?;
    let v = |q: &Vec3| Vector::new(q.x * scale.x, q.y * scale.y, q.z * scale.z);
    let solid: Vec<&Hull> = p.hulls.iter().filter(|h| !h.flat && h.points.len() >= 4).collect();
    let shape = if touch_only {
        let all: Vec<Vector> = solid.iter().flat_map(|h| h.points.iter().map(v)).collect();
        SharedShape::convex_hull(&all)
    } else {
        let mut parts: Vec<(Pose, SharedShape)> = solid
            .iter()
            .filter_map(|h| SharedShape::convex_hull(&h.points.iter().map(v).collect::<Vec<_>>()))
            .map(|s| (Pose::IDENTITY, s))
            .collect();
        if fixed && !p.tris.is_empty() {
            // Parry forbids nesting a composite shape (TriMesh) inside a Compound:
            // use a TriMesh only when there are no solid hulls alongside it, and
            // primitive Triangles when combined with convex hulls in one Compound.
            if parts.is_empty() && p.tris.len() > 1 {
                let mut verts = Vec::with_capacity(p.tris.len() * 3);
                let mut indices = Vec::with_capacity(p.tris.len());
                for t in &p.tris {
                    let base = verts.len() as u32;
                    verts.push(v(&t[0]));
                    verts.push(v(&t[1]));
                    verts.push(v(&t[2]));
                    indices.push([base, base + 1, base + 2]);
                }
                if let Ok(tm) = SharedShape::trimesh(verts, indices) {
                    parts.push((Pose::IDENTITY, tm));
                } else {
                    parts.extend(p.tris.iter().map(|t| {
                        (Pose::IDENTITY, SharedShape::triangle(v(&t[0]), v(&t[1]), v(&t[2])))
                    }));
                }
            } else {
                parts.extend(p.tris.iter().map(|t| {
                    (Pose::IDENTITY, SharedShape::triangle(v(&t[0]), v(&t[1]), v(&t[2])))
                }));
            }
        }
        match parts.len() {
            0 => None,
            1 => parts.pop().map(|(_, s)| s),
            _ => Some(SharedShape::compound(parts)),
        }
    };
    if let Ok(mut c) = cache.lock() {
        let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
        if c.len() > cap {
            c.clear();
        }
        c.insert(key, shape.clone());
    }
    shape
}

/// Enum.CollisionFidelity of a MeshPart / union: the property when set,
/// else what its PhysicalConfigData was made for (Studio derives it from
/// the blob: the file doesn't store the property).
pub fn fidelity(d: &Document, r: Ref) -> Option<u32> {
    if let Some(Variant::Enum(e)) = d.dom.get_by_ref(r).and_then(|i| i.properties.get(&rbx_dom_weak::ustr("CollisionFidelity"))) {
        return Some(e.to_u32());
    }
    of_part(d, r).map(|g| g.fidelity())
}

/// InitialSize → Size scale for the pieces (a flat axis keeps 1).
pub fn scale(initial: Vec3, size: Vec3) -> Vec3 {
    let s = |i: f32, z: f32| if i.abs() > 1e-5 { z / i } else { 1.0 };
    Vec3::new(s(initial.x, size.x), s(initial.y, size.y), s(initial.z, size.z))
}

/// A one-hull blob: a 2×2×2 cube encoded as Studio does (8 vertices,
/// 12 triangles, 23 CLERS bits from Laser Tag's Trim_Kit_A blob).
///
/// Precomputed Roblox `TriangleMeshPart` physical data (`PhysicalConfigData`
/// `CSGPHS` v8 blob plus the four `Unscaled*` mass/inertia properties in
/// `InitialSize` space).
#[derive(Debug, Clone)]
pub struct PhysicalConfig {
    pub data: Vec<u8>,
    pub unscaled_volume: f32,
    pub unscaled_cofm: Vec3,
    pub unscaled_vol_inertia_diags: Vec3,
    pub unscaled_vol_inertia_off_diags: Vec3,
}

impl PhysicalConfig {
    /// Returns the 5 DOM property pairs (`PhysicalConfigData` + `Unscaled*`).
    pub fn dom_properties(&self) -> [(rbx_dom_weak::Ustr, Variant); 5] {
        [
            (ustr("PhysicalConfigData"), Variant::SharedString(SharedString::new(self.data.clone()))),
            (ustr("UnscaledVolume"), Variant::Float32(self.unscaled_volume)),
            (
                ustr("UnscaledCofm"),
                Variant::Vector3(Vector3::new(self.unscaled_cofm.x, self.unscaled_cofm.y, self.unscaled_cofm.z)),
            ),
            (
                ustr("UnscaledVolInertiaDiags"),
                Variant::Vector3(Vector3::new(
                    self.unscaled_vol_inertia_diags.x,
                    self.unscaled_vol_inertia_diags.y,
                    self.unscaled_vol_inertia_diags.z,
                )),
            ),
            (
                ustr("UnscaledVolInertiaOffDiags"),
                Variant::Vector3(Vector3::new(
                    self.unscaled_vol_inertia_off_diags.x,
                    self.unscaled_vol_inertia_off_diags.y,
                    self.unscaled_vol_inertia_off_diags.z,
                )),
            ),
        ]
    }
}

/// Encodes a Box-fidelity `PhysicalConfigData` (`CSGPHS\0\0\0\0BLOCK`).
pub fn encode_block() -> Vec<u8> {
    b"CSGPHS\0\0\0\0BLOCK".to_vec()
}

/// Builds a `PhysicalConfig` for `CollisionFidelity.Box` at `initial_size`.
pub fn build_box_physical_config(initial_size: Vec3) -> PhysicalConfig {
    let s = initial_size.max(Vec3::splat(0.05));
    let vol = s.x * s.y * s.z;
    let diags = Vec3::new(s.y * s.y + s.z * s.z, s.x * s.x + s.z * s.z, s.x * s.x + s.y * s.y) * (vol / 12.0);
    PhysicalConfig {
        data: encode_block(),
        unscaled_volume: vol,
        unscaled_cofm: Vec3::ZERO,
        unscaled_vol_inertia_diags: diags,
        unscaled_vol_inertia_off_diags: Vec3::ZERO,
    }
}

struct CanonicalHull {
    verts: Vec<Vec3>,
    faces: Vec<[usize; 3]>,
}

fn canonicalize_hull(points: &[Vec3]) -> Option<CanonicalHull> {
    if points.len() < 4 {
        return None;
    }
    let pts: Vec<_> = points
        .iter()
        .filter(|p| p.is_finite())
        .map(|p| rapier3d::prelude::Vector::new(p.x, p.y, p.z))
        .collect();
    if pts.len() < 4 {
        return None;
    }
    let Ok(Ok((raw_verts, raw_faces))) =
        rustudio_core::crash::recoverable(|| rapier3d::parry::transformation::try_convex_hull(&pts))
    else {
        return None;
    };
    if raw_faces.len() < 4 {
        return None;
    }
    // Compact only vertices referenced by non-degenerate faces.
    let mut remap = vec![usize::MAX; raw_verts.len()];
    let mut verts: Vec<Vec3> = Vec::new();
    let mut faces: Vec<[usize; 3]> = Vec::with_capacity(raw_faces.len());
    for f in &raw_faces {
        let [a, b, c] = f.map(|i| {
            let p = raw_verts[i as usize];
            Vec3::new(p.x, p.y, p.z)
        });
        if (b - a).cross(c - a).length_squared() < 1e-14 {
            continue;
        }
        let mut idx = [0usize; 3];
        for k in 0..3 {
            let old = f[k] as usize;
            if remap[old] == usize::MAX {
                let p = raw_verts[old];
                remap[old] = verts.len();
                verts.push(Vec3::new(p.x, p.y, p.z));
            }
            idx[k] = remap[old];
        }
        if idx[0] != idx[1] && idx[1] != idx[2] && idx[0] != idx[2] {
            faces.push(idx);
        }
    }
    if verts.len() < 4 || faces.len() < 4 {
        return None;
    }
    // Ensure consistent outward CCW winding relative to the centroid.
    let centre = verts.iter().copied().sum::<Vec3>() / verts.len() as f32;
    for f in &mut faces {
        let [a, b, c] = [verts[f[0]], verts[f[1]], verts[f[2]]];
        if (b - a).cross(c - a).dot(a - centre) < 0.0 {
            f.swap(1, 2);
        }
    }
    Some(CanonicalHull { verts, faces })
}

/// Rossignac Edgebreaker CLERS encoder for a closed genus-0 triangulated hull.
/// Returns `(ordered_vertices, clers_bits)` where `ordered_vertices.len() == hull.verts.len()`.
fn edgebreaker_encode(hull: &CanonicalHull) -> (Vec<Vec3>, Vec<u8>) {
    let n_tri = hull.faces.len();
    let n_vert = hull.verts.len();
    let n_corners = n_tri * 3;
    let mut cv = vec![0usize; n_corners];
    let mut half_edges: HashMap<(usize, usize), usize> = HashMap::with_capacity(n_corners);
    let mut manifold = true;
    for (ti, f) in hull.faces.iter().enumerate() {
        for k in 0..3 {
            let c = ti * 3 + k;
            cv[c] = f[k];
            let edge = (f[(k + 1) % 3], f[(k + 2) % 3]);
            if half_edges.insert(edge, c).is_some() {
                manifold = false;
            }
        }
    }
    let mut opp = vec![usize::MAX; n_corners];
    if manifold {
        for (ti, f) in hull.faces.iter().enumerate() {
            for k in 0..3 {
                let c = ti * 3 + k;
                let twin = (f[(k + 2) % 3], f[(k + 1) % 3]);
                if let Some(&oc) = half_edges.get(&twin) {
                    opp[c] = oc;
                } else {
                    manifold = false;
                }
            }
        }
    }
    let next = |c: usize| (c / 3) * 3 + (c + 1) % 3;
    let prev = |c: usize| (c / 3) * 3 + (c + 2) % 3;

    if manifold && n_corners >= 12 {
        let mut tri_vis = vec![false; n_tri];
        let mut vert_vis = vec![false; n_vert];
        let mut ordered = Vec::with_capacity(n_vert);
        let mut bits = Vec::with_capacity(n_tri * 2);

        // Initial triangle 0 (emits 3 vertices, no CLERS symbol).
        tri_vis[0] = true;
        for c in 0..3 {
            let v = cv[c];
            vert_vis[v] = true;
            ordered.push(hull.verts[v]);
        }

        let mut stack: Vec<usize> = vec![opp[0]];
        while let Some(mut c) = stack.pop() {
            loop {
                let t = c / 3;
                if tri_vis[t] {
                    break;
                }
                tri_vis[t] = true;
                let v = cv[c];
                let r = opp[prev(c)];
                let l = opp[next(c)];
                if !vert_vis[v] {
                    // C = 0
                    vert_vis[v] = true;
                    ordered.push(hull.verts[v]);
                    bits.push(0);
                    c = r;
                } else {
                    let r_vis = tri_vis[r / 3];
                    let l_vis = tri_vis[l / 3];
                    match (r_vis, l_vis) {
                        (true, true) => {
                            // E = 111
                            bits.extend_from_slice(&[1, 1, 1]);
                            break;
                        }
                        (true, false) => {
                            // R = 101
                            bits.extend_from_slice(&[1, 0, 1]);
                            c = l;
                        }
                        (false, true) => {
                            // L = 110
                            bits.extend_from_slice(&[1, 1, 0]);
                            c = r;
                        }
                        (false, false) => {
                            // S = 100
                            bits.extend_from_slice(&[1, 0, 0]);
                            stack.push(l);
                            c = r;
                        }
                    }
                }
            }
        }
        if ordered.len() == n_vert && tri_vis.iter().all(|&x| x) {
            return (ordered, bits);
        }
    }

    // Fallback for non-manifold hull triangulations: emits exact vertex count
    // (`n_vert - 3` C symbols followed by closing E).
    let mut bits = vec![0u8; n_vert.saturating_sub(3)];
    bits.extend_from_slice(&[1, 1, 1]);
    (hull.verts.clone(), bits)
}

fn pack_clers_words(bits: &[u8]) -> Vec<u8> {
    let nbits = bits.len();
    let nwords = nbits.div_ceil(32);
    let mut words = vec![0u32; nwords];
    for (i, &b) in bits.iter().enumerate() {
        if b != 0 {
            let w = i / 32;
            let k = if w + 1 < nwords || nbits % 32 == 0 { 32 } else { nbits % 32 };
            words[w] |= 1u32 << (k - 1 - i % 32);
        }
    }
    let mut out = Vec::with_capacity(nwords * 4);
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Encodes convex hulls (in `InitialSize` space) into a `CSGPHS` v8 blob.
pub fn encode_hulls(fidelity: u32, hulls: &[Vec<Vec3>]) -> Result<Vec<u8>, String> {
    if fidelity == FIDELITY_BOX {
        return Ok(encode_block());
    }
    let geom_type: u8 = match fidelity {
        FIDELITY_HULL => 1,
        FIDELITY_PRECISE => 3,
        _ => 2, // FIDELITY_DEFAULT
    };
    let canonical: Vec<CanonicalHull> = hulls.iter().filter_map(|pts| canonicalize_hull(pts)).collect();
    if canonical.is_empty() {
        return Err("no valid convex hulls to encode".into());
    }
    let nhull = canonical.len() as u32;
    let mut all_verts: Vec<Vec3> = Vec::new();
    let mut all_bits: Vec<u8> = Vec::new();
    let mut ntri = 0u32;
    let mut max_verts = 0u32;
    let mut max_tris = 0u32;
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for h in &canonical {
        let (ordered, bits) = edgebreaker_encode(h);
        let nv = ordered.len() as u32;
        let nt = h.faces.len() as u32;
        max_verts = max_verts.max(nv);
        max_tris = max_tris.max(nt);
        ntri += nt;
        for &p in &ordered {
            lo = lo.min(p);
            hi = hi.max(p);
        }
        all_verts.extend(ordered);
        all_bits.extend(bits);
    }
    let nvert = all_verts.len() as u32;
    let nbits = all_bits.len() as u32;
    let clers_words = pack_clers_words(&all_bits);
    let clers_bytes = clers_words.len() as u32;
    let vert_bytes = nvert * 12;

    let mut raw = Vec::with_capacity(36 + 24 + clers_words.len() + vert_bytes as usize);
    for v in [nhull, nvert, ntri, max_verts, max_tris, 0u32, nbits, clers_bytes, vert_bytes] {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    for v in [lo.x, lo.y, lo.z, hi.x, hi.y, hi.z] {
        raw.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    raw.extend_from_slice(&clers_words);
    for p in &all_verts {
        raw.extend_from_slice(&p.x.to_bits().to_le_bytes());
        raw.extend_from_slice(&p.y.to_bits().to_le_bytes());
        raw.extend_from_slice(&p.z.to_bits().to_le_bytes());
    }

    let compressed = zstd::stream::encode_all(&raw[..], 3)
        .map_err(|e| format!("CSGPHS zstd encode failed: {e}"))?;
    let mut blob = Vec::with_capacity(12 + compressed.len());
    blob.extend_from_slice(b"CSGPHS");
    blob.extend_from_slice(&8u32.to_le_bytes());
    blob.extend_from_slice(&[geom_type, 0]);
    blob.extend_from_slice(&compressed);
    Ok(blob)
}

/// Exact f64 tetrahedral volume, center of mass, and volume-inertia tensor
/// about the combined center of mass (Roblox convention: `I_ij = -∫(x_i-c_i)(x_j-c_j) dV`).
fn integrate_hulls_mass_props(hulls: &[CanonicalHull], fallback_size: Vec3) -> (f32, Vec3, Vec3, Vec3) {
    let mut total_vol = 0.0f64;
    let mut weighted_c = DVec3::ZERO;
    // Second-moment covariance about origin: C_ij = ∫ x_i x_j dV
    let mut c_xx = 0.0f64;
    let mut c_yy = 0.0f64;
    let mut c_zz = 0.0f64;
    let mut c_xy = 0.0f64;
    let mut c_xz = 0.0f64;
    let mut c_yz = 0.0f64;

    for h in hulls {
        for f in &h.faces {
            let v0 = h.verts[f[0]].as_dvec3();
            let v1 = h.verts[f[1]].as_dvec3();
            let v2 = h.verts[f[2]].as_dvec3();
            let dv = v0.dot(v1.cross(v2)) / 6.0;
            if dv.abs() < 1e-18 {
                continue;
            }
            total_vol += dv;
            let s = v0 + v1 + v2;
            weighted_c += s * (dv * 0.25);
            let k = dv / 20.0;
            c_xx += k * (s.x * s.x + v0.x * v0.x + v1.x * v1.x + v2.x * v2.x);
            c_yy += k * (s.y * s.y + v0.y * v0.y + v1.y * v1.y + v2.y * v2.y);
            c_zz += k * (s.z * s.z + v0.z * v0.z + v1.z * v1.z + v2.z * v2.z);
            c_xy += k * (s.x * s.y + v0.x * v0.y + v1.x * v1.y + v2.x * v2.y);
            c_xz += k * (s.x * s.z + v0.x * v0.z + v1.x * v1.z + v2.x * v2.z);
            c_yz += k * (s.y * s.z + v0.y * v0.z + v1.y * v1.z + v2.y * v2.z);
        }
    }

    if total_vol <= 1e-9 || !total_vol.is_finite() {
        let b = build_box_physical_config(fallback_size);
        return (b.unscaled_volume, b.unscaled_cofm, b.unscaled_vol_inertia_diags, b.unscaled_vol_inertia_off_diags);
    }

    let c = weighted_c / total_vol;
    // Shift covariance to center of mass: C'_ij = C_ij - V * c_i * c_j
    let xx = (c_xx - total_vol * c.x * c.x).max(0.0);
    let yy = (c_yy - total_vol * c.y * c.y).max(0.0);
    let zz = (c_zz - total_vol * c.z * c.z).max(0.0);
    let xy = c_xy - total_vol * c.x * c.y;
    let xz = c_xz - total_vol * c.x * c.z;
    let yz = c_yz - total_vol * c.y * c.z;

    let diags = Vec3::new((yy + zz) as f32, (xx + zz) as f32, (xx + yy) as f32);
    let off_diags = Vec3::new((-xy) as f32, (-xz) as f32, (-yz) as f32);
    (total_vol as f32, c.as_vec3(), diags, off_diags)
}

/// Encodes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties from already-decomposed unit-box convex hulls (`[-0.5, 0.5]`).
pub fn build_physical_config_from_hulls(
    unit_hulls: &[Vec<Vec3>],
    initial_size: Vec3,
    fidelity: u32,
) -> PhysicalConfig {
    let size = initial_size.max(Vec3::splat(0.05));
    if fidelity == FIDELITY_BOX || unit_hulls.is_empty() {
        return build_box_physical_config(size);
    }
    let scaled_hulls: Vec<Vec<Vec3>> = unit_hulls
        .iter()
        .map(|pts| pts.iter().map(|&u| u * size).collect())
        .collect();
    let canonical: Vec<CanonicalHull> = scaled_hulls.iter().filter_map(|pts| canonicalize_hull(pts)).collect();
    let Ok(data) = encode_hulls(fidelity, &scaled_hulls) else {
        return build_box_physical_config(size);
    };
    let (unscaled_volume, unscaled_cofm, unscaled_vol_inertia_diags, unscaled_vol_inertia_off_diags) =
        integrate_hulls_mass_props(&canonical, size);
    PhysicalConfig {
        data,
        unscaled_volume,
        unscaled_cofm,
        unscaled_vol_inertia_diags,
        unscaled_vol_inertia_off_diags,
    }
}

/// Computes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties for a mesh's triangle-list vertex positions at `initial_size` and
/// `fidelity` (`Enum.CollisionFidelity`).
pub fn build_physical_config(positions: &[Vec3], initial_size: Vec3, fidelity: u32) -> PhysicalConfig {
    let size = initial_size.max(Vec3::splat(0.05));
    if fidelity == FIDELITY_BOX {
        return build_box_physical_config(size);
    }
    let Some(unit_hulls) = crate::collision::compute_from_positions(positions, fidelity) else {
        return build_box_physical_config(size);
    };
    build_physical_config_from_hulls(&unit_hulls, size, fidelity)
}

/// Exact f64 tetrahedral volume, center of mass, and volume-inertia tensor for
/// a closed triangle mesh (either indexed via `indices` or flat triangle soup
/// when `indices` is empty). Returns `None` if the mesh is degenerate or has
/// non-positive signed volume.
pub fn integrate_closed_mesh_mass_props(
    positions: &[Vec3],
    indices: &[u32],
) -> Option<(f32, Vec3, Vec3, Vec3)> {
    let tri_count = if indices.is_empty() {
        positions.len() / 3
    } else {
        indices.len() / 3
    };
    if tri_count == 0 {
        return None;
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &p in positions {
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    // Shift origin to bounds center before tetrahedral integration to avoid
    // catastrophic cancellation on off-center CSG meshes.
    let ref_p = ((lo + hi) * 0.5).as_dvec3();
    let mut total_vol = 0.0f64;
    let mut weighted_c = DVec3::ZERO;
    let mut c_xx = 0.0f64;
    let mut c_yy = 0.0f64;
    let mut c_zz = 0.0f64;
    let mut c_xy = 0.0f64;
    let mut c_xz = 0.0f64;
    let mut c_yz = 0.0f64;

    for t in 0..tri_count {
        let (v0, v1, v2) = if indices.is_empty() {
            (
                positions[t * 3].as_dvec3() - ref_p,
                positions[t * 3 + 1].as_dvec3() - ref_p,
                positions[t * 3 + 2].as_dvec3() - ref_p,
            )
        } else {
            let (i0, i1, i2) = (
                indices[t * 3] as usize,
                indices[t * 3 + 1] as usize,
                indices[t * 3 + 2] as usize,
            );
            if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
                continue;
            }
            (
                positions[i0].as_dvec3() - ref_p,
                positions[i1].as_dvec3() - ref_p,
                positions[i2].as_dvec3() - ref_p,
            )
        };
        let dv = v0.dot(v1.cross(v2)) / 6.0;
        if dv.abs() < 1e-18 || !dv.is_finite() {
            continue;
        }
        total_vol += dv;
        let s = v0 + v1 + v2;
        weighted_c += s * (dv * 0.25);
        let k = dv / 20.0;
        c_xx += k * (s.x * s.x + v0.x * v0.x + v1.x * v1.x + v2.x * v2.x);
        c_yy += k * (s.y * s.y + v0.y * v0.y + v1.y * v1.y + v2.y * v2.y);
        c_zz += k * (s.z * s.z + v0.z * v0.z + v1.z * v1.z + v2.z * v2.z);
        c_xy += k * (s.x * s.y + v0.x * v0.y + v1.x * v1.y + v2.x * v2.y);
        c_xz += k * (s.x * s.z + v0.x * v0.z + v1.x * v1.z + v2.x * v2.z);
        c_yz += k * (s.y * s.z + v0.y * v0.z + v1.y * v1.z + v2.y * v2.z);
    }

    if total_vol <= 1e-9 || !total_vol.is_finite() {
        return None;
    }
    let c_rel = weighted_c / total_vol;
    let xx = (c_xx - total_vol * c_rel.x * c_rel.x).max(0.0);
    let yy = (c_yy - total_vol * c_rel.y * c_rel.y).max(0.0);
    let zz = (c_zz - total_vol * c_rel.z * c_rel.z).max(0.0);
    let xy = c_xy - total_vol * c_rel.x * c_rel.y;
    let xz = c_xz - total_vol * c_rel.x * c_rel.z;
    let yz = c_yz - total_vol * c_rel.y * c_rel.z;

    let diags = Vec3::new((yy + zz) as f32, (xx + zz) as f32, (xx + yy) as f32);
    let off_diags = Vec3::new((-xy) as f32, (-xz) as f32, (-yz) as f32);
    if !diags.is_finite() || !off_diags.is_finite() || diags.min_element() <= 0.0 {
        return None;
    }
    let c_abs = (c_rel + ref_p).as_vec3();
    Some((total_vol as f32, c_abs, diags, off_diags))
}

/// Computes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties directly in part-local `InitialSize` space (preserving off-center
/// bounds centers for `GeometryService:*Async` parts and using exact closed-mesh
/// tetrahedral integration for concave `Default`/`Precise` CSG geometry).
pub fn build_physical_config_in_part_space(
    positions: &[Vec3],
    indices: &[u32],
    initial_size: Vec3,
    fidelity: u32,
) -> PhysicalConfig {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &p in positions {
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    let (ext, centre) = if lo.is_finite() && hi.is_finite() {
        ((hi - lo).max(Vec3::splat(1e-4)), (lo + hi) * 0.5)
    } else {
        (initial_size.max(Vec3::splat(0.05)), Vec3::ZERO)
    };
    let box_cfg = |c: Vec3| {
        let mut b = build_box_physical_config(initial_size.max(Vec3::splat(0.05)));
        b.unscaled_cofm = c;
        b
    };
    if fidelity == FIDELITY_BOX || positions.len() < 3 {
        return box_cfg(centre);
    }

    // Build flat triangle positions when indexed so `collision::compute_from_positions`
    // sees the exact triangle list.
    let flat_owned;
    let tri_pos: &[Vec3] = if indices.is_empty() {
        positions
    } else {
        flat_owned = indices
            .iter()
            .filter_map(|&i| positions.get(i as usize).copied())
            .collect::<Vec<_>>();
        &flat_owned
    };

    let Some(unit_hulls) = crate::collision::compute_from_positions(tri_pos, fidelity) else {
        return box_cfg(centre);
    };
    if unit_hulls.is_empty() {
        return box_cfg(centre);
    }
    let part_hulls: Vec<Vec<Vec3>> = unit_hulls
        .iter()
        .map(|pts| pts.iter().map(|&u| u * ext + centre).collect())
        .collect();
    let Ok(data) = encode_hulls(fidelity, &part_hulls) else {
        return box_cfg(centre);
    };

    let (unscaled_volume, unscaled_cofm, unscaled_vol_inertia_diags, unscaled_vol_inertia_off_diags) =
        if fidelity == FIDELITY_HULL {
            let canonical: Vec<CanonicalHull> =
                part_hulls.iter().filter_map(|pts| canonicalize_hull(pts)).collect();
            integrate_hulls_mass_props(&canonical, initial_size.max(Vec3::splat(0.05)))
        } else if let Some(props) = integrate_closed_mesh_mass_props(positions, indices) {
            props
        } else {
            let canonical: Vec<CanonicalHull> =
                part_hulls.iter().filter_map(|pts| canonicalize_hull(pts)).collect();
            integrate_hulls_mass_props(&canonical, initial_size.max(Vec3::splat(0.05)))
        };

    PhysicalConfig {
        data,
        unscaled_volume,
        unscaled_cofm,
        unscaled_vol_inertia_diags,
        unscaled_vol_inertia_off_diags,
    }
}

/// (runtime_ext's raycast test in the root crate builds this hull, so it is
/// not test-only code in this crate; its own tests use it too.)
#[cfg(any(test, feature = "test-support"))]
pub fn cube_blob() -> Vec<u8> {
    let verts: [[f32; 3]; 8] = [
        [-1.0, 1.0, -1.0],
        [1.0, 1.0, 1.0],
        [1.0, 1.0, -1.0],
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, -1.0, 1.0],
        [-1.0, -1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let mut raw = Vec::new();
    for v in [1u32, 8, 12, 8, 12, 0, 23, 4, 96] {
        raw.extend(v.to_le_bytes());
    }
    for v in [-1.0f32, -1.0, -1.0, 1.0, 1.0, 1.0] {
        raw.extend(v.to_bits().to_le_bytes());
    }
    // The CLERS word of Laser Tag's blob 26 (one partial word).
    raw.extend(0x0014_5bb7u32.to_le_bytes());
    for v in verts.iter().flatten() {
        raw.extend(v.to_bits().to_le_bytes());
    }
    let mut blob = b"CSGPHS".to_vec();
    blob.extend(8u32.to_le_bytes());
    blob.extend([2u8, 0]);
    blob.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());
    blob
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn decodes_a_one_hull_blob() {
        let Geometry::Pieces(p) = decode(&cube_blob()).unwrap() else { panic!("block") };
        assert_eq!(p.fidelity, FIDELITY_DEFAULT);
        assert_eq!(p.hulls.len(), 1);
        assert_eq!(p.hulls[0].points.len(), 8);
        assert_eq!(p.hulls[0].planes.len(), 6);
        assert_eq!(p.hulls[0].lo, Vec3::splat(-1.0));
    }

    /// Studio's PreciseConvexDecomposition encodes single-triangle terrain sheets
    /// as 3-vertex Edgebreaker hulls (CLERS symbol `E` = 0b111, 0 C's -> 3 verts,
    /// 2 double-sided faces). `decode` must keep them in `tris` so rays and
    /// overlaps hit them instead of dropping half of a terrain mesh.
    #[test]
    fn decodes_three_vertex_triangle_hulls_into_tris() {
        let tri = [
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        // Header: 1 hull, 3 verts, 2 tris, max_v=3, max_t=2, extra=0, nbits=3, clers=4, verts=36
        let mut raw = Vec::new();
        for v in [1u32, 3, 2, 3, 2, 0, 3, 4, 36] {
            raw.extend(v.to_le_bytes());
        }
        for v in [-1.0f32, 0.0, -1.0, 1.0, 0.0, 1.0] {
            raw.extend(v.to_bits().to_le_bytes());
        }
        // Single CLERS symbol `E` (111), right-aligned in the partial word -> 0b111 = 7.
        raw.extend(7u32.to_le_bytes());
        for p in tri {
            for c in p.to_array() {
                raw.extend(c.to_bits().to_le_bytes());
            }
        }
        let mut blob = b"CSGPHS".to_vec();
        blob.extend(8u32.to_le_bytes());
        blob.extend([3u8, 0]);
        blob.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());

        let Geometry::Pieces(p) = decode(&blob).expect("decode 3-vertex hull") else {
            panic!("expected Pieces");
        };
        assert_eq!(p.fidelity, FIDELITY_PRECISE);
        assert_eq!(p.tris.len(), 1);
        let xf = rustudio_core::math::Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        let hit = ray(&p, &xf, Vec3::ONE, Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, 10.0);
        let (dist, n) = hit.expect("ray must hit 3-vertex hull triangle");
        assert!((dist - 5.0).abs() < 1e-4, "dist={dist}");
        assert!(n.y > 0.99, "normal={n:?}");
    }

    #[test]
    fn block_blob_is_box_fidelity() {
        let g = decode(b"CSGPHS\0\0\0\0BLOCK").unwrap();
        assert_eq!(g.fidelity(), FIDELITY_BOX);
    }

    #[test]
    fn clers_splits_hulls() {
        // Two cubes back to back: "C C E C C C E E R R S" is 23 bits each…
        // here two copies of the 23-bit cube stream in one 46-bit stream.
        let one: u32 = 0x0014_5bb7;
        let bits: Vec<u8> = (0..23).rev().map(|i| ((one >> i) & 1) as u8).collect();
        let all: Vec<u8> = bits.iter().chain(bits.iter()).copied().collect();
        let mut words = vec![0u32; 2];
        for (i, b) in all.iter().enumerate() {
            let w = i / 32;
            let k = if w == 0 { 32 } else { 46 - 32 };
            words[w] |= (*b as u32) << (k - 1 - i % 32);
        }
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(hull_sizes(&bytes, 46, 2).unwrap(), vec![8, 8]);
    }

    fn cube_positions(size: Vec3) -> Vec<Vec3> {
        let h = size * 0.5;
        let c = [
            Vec3::new(-h.x, -h.y, -h.z),
            Vec3::new(h.x, -h.y, -h.z),
            Vec3::new(h.x, h.y, -h.z),
            Vec3::new(-h.x, h.y, -h.z),
            Vec3::new(-h.x, -h.y, h.z),
            Vec3::new(h.x, -h.y, h.z),
            Vec3::new(h.x, h.y, h.z),
            Vec3::new(-h.x, h.y, h.z),
        ];
        let tris = [
            [0, 2, 1], [0, 3, 2],
            [4, 5, 6], [4, 6, 7],
            [0, 1, 5], [0, 5, 4],
            [2, 3, 7], [2, 7, 6],
            [0, 4, 7], [0, 7, 3],
            [1, 2, 6], [1, 6, 5],
        ];
        tris.into_iter().flat_map(|t| t.map(|i| c[i])).collect()
    }

    #[test]
    fn encode_decode_roundtrip_all_fidelities_and_mass_props() {
        let size = Vec3::new(2.0, 4.0, 6.0);
        let cube = cube_positions(size);
        let expected_vol = 2.0 * 4.0 * 6.0;
        let expected_diag = Vec3::new(
            (4.0 * 4.0 + 6.0 * 6.0) * expected_vol / 12.0,
            (2.0 * 2.0 + 6.0 * 6.0) * expected_vol / 12.0,
            (2.0 * 2.0 + 4.0 * 4.0) * expected_vol / 12.0,
        );

        for fidelity in [FIDELITY_BOX, FIDELITY_HULL, FIDELITY_DEFAULT, FIDELITY_PRECISE] {
            let cfg = build_physical_config(&cube, size, fidelity);
            let decoded = decode(&cfg.data).expect("CSGPHS v8 round-trip decode");
            assert_eq!(decoded.fidelity(), fidelity);
            assert!((cfg.unscaled_volume - expected_vol).abs() < 1e-3, "fid={fidelity} vol={}", cfg.unscaled_volume);
            assert!(cfg.unscaled_cofm.length() < 1e-4, "fid={fidelity} cofm={:?}", cfg.unscaled_cofm);
            assert!(
                (cfg.unscaled_vol_inertia_diags - expected_diag).length() < 1e-2,
                "fid={fidelity} diags={:?} expected={expected_diag:?}",
                cfg.unscaled_vol_inertia_diags
            );
            assert!(
                cfg.unscaled_vol_inertia_off_diags.length() < 1e-3,
                "fid={fidelity} off={:?}",
                cfg.unscaled_vol_inertia_off_diags
            );
            if fidelity != FIDELITY_BOX {
                let Geometry::Pieces(pieces) = decoded else { panic!("expected Pieces for fid={fidelity}") };
                assert_eq!(pieces.hulls.len(), 1);
                assert_eq!(pieces.hulls[0].points.len(), 8);
                assert!((pieces.hulls[0].lo - (-size * 0.5)).length() < 1e-4);
                assert!((pieces.hulls[0].hi - (size * 0.5)).length() < 1e-4);
            }
        }
    }

    #[test]
    fn encode_decode_concave_l_prism_splits_hulls_for_default_and_precise() {
        let obj = crate::collision::l_prism_obj();
        let mesh = rustudio_core::mesh::parse(obj.as_bytes()).expect("parse L prism");
        let positions = &mesh.positions;
        let size = (mesh.max - mesh.min).max(Vec3::splat(0.05));

        let hull_cfg = build_physical_config(positions, size, FIDELITY_HULL);
        let Geometry::Pieces(hull_p) = decode(&hull_cfg.data).unwrap() else { panic!("pieces") };
        assert_eq!(hull_p.fidelity, FIDELITY_HULL);
        assert_eq!(hull_p.hulls.len(), 1);

        let def_cfg = build_physical_config(positions, size, FIDELITY_DEFAULT);
        let Geometry::Pieces(def_p) = decode(&def_cfg.data).unwrap() else { panic!("pieces") };
        assert_eq!(def_p.fidelity, FIDELITY_DEFAULT);
        assert!(def_p.hulls.len() >= 2, "concave L prism should decompose into >= 2 hulls, got {}", def_p.hulls.len());
    }

    #[test]
    fn build_physical_config_in_part_space_off_center_and_hollow() {
        // 1. Off-center 2x2x2 cube shifted by (+5, -3, +2) in part-local space.
        let shift = Vec3::new(5.0, -3.0, 2.0);
        let shifted: Vec<Vec3> = cube_positions(Vec3::splat(2.0)).into_iter().map(|p| p + shift).collect();
        let cfg = build_physical_config_in_part_space(&shifted, &[], Vec3::splat(2.0), FIDELITY_DEFAULT);
        assert!((cfg.unscaled_volume - 8.0).abs() < 1e-3, "vol={}", cfg.unscaled_volume);
        assert!((cfg.unscaled_cofm - shift).length() < 1e-3, "cofm={:?} want={shift:?}", cfg.unscaled_cofm);
        let Geometry::Pieces(pieces) = decode(&cfg.data).expect("decode off-center") else {
            panic!("expected Pieces");
        };
        assert_eq!(pieces.hulls.len(), 1);
        assert!((pieces.hulls[0].lo - (shift - Vec3::ONE)).length() < 1e-3);
        assert!((pieces.hulls[0].hi - (shift + Vec3::ONE)).length() < 1e-3);

        // 2. Hollow cube: 4x4x4 outer (vol 64) minus inverted 2x2x2 inner cavity (vol 8) => exact vol 56.
        let mut hollow = cube_positions(Vec3::splat(4.0));
        let inner = cube_positions(Vec3::splat(2.0));
        for tri in inner.chunks_exact(3) {
            // Flip winding for interior cavity.
            hollow.extend_from_slice(&[tri[0], tri[2], tri[1]]);
        }
        let h_def = build_physical_config_in_part_space(&hollow, &[], Vec3::splat(4.0), FIDELITY_DEFAULT);
        assert!(
            (h_def.unscaled_volume - 56.0).abs() < 0.25,
            "hollow Default volume should match exact closed mesh (56), got {}",
            h_def.unscaled_volume
        );
        let h_hull = build_physical_config_in_part_space(&hollow, &[], Vec3::splat(4.0), FIDELITY_HULL);
        assert!(
            (h_hull.unscaled_volume - 64.0).abs() < 0.25,
            "Hull fidelity volume should match outer convex hull (64), got {}",
            h_hull.unscaled_volume
        );
    }
}
