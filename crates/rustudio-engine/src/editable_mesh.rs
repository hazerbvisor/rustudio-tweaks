//! EditableMesh's data and methods, measured against Studio (offline Studio, slot
//! of my own; notes in checks/parity/geometry.md):
//!
//! - ids are int64: `((generation - 1) * 8 + kind) << 32 | slot`, slots
//!   1-based; kinds Vertex 1, Normal 2, Color 3, UV 4, Face 5, Bone 6. A
//!   removed slot is reused with the next generation (`IdDebugString`
//!   shows `f1,2`). The Get* lists come in creation order.
//! - AddTriangle / AddFace (3 or 4 vertices) give each corner its vertex's
//!   default normal / UV / colour, made on the vertex's first face: an
//!   automatic (smooth) normal, UV (0,0), white alpha 1. An automatic
//!   normal is the sum of the unit normals of the faces that use it, each
//!   weighted by sin² of the face's angle at that corner (Studio 0.747,
//!   GetNormal on fans of 2-3 triangles: 10 values within 1e-5; area or
//!   angle weighting miss by up to 0.2), recomputed when positions move.
//! - bones (Name, CFrame, Virtual, optional ParentId), per-vertex bone ids
//!   and weights (stored as bytes: 0.5 reads back 128/255), FACS poses and
//!   correctives (virtual bones only).
//! - MergeVertices(tolerance) greedily maps later vertices within tolerance
//!   onto the first, rewrites faces and keeps the vertices (as Studio).

use std::collections::{BTreeMap, HashMap, HashSet};

use glam::{Vec2, Vec3};
use mlua::{Lua, MultiValue, Table, Value};

use crate::ltypes::*;
use rustudio_core::math::Xform;

pub const K_VERTEX: u64 = 1;
pub const K_NORMAL: u64 = 2;
pub const K_COLOR: u64 = 3;
pub const K_UV: u64 = 4;
pub const K_FACE: u64 = 5;
pub const K_BONE: u64 = 6;

fn kind_name(k: u64) -> &'static str {
    match k {
        K_VERTEX => "Vertex",
        K_NORMAL => "Normal",
        K_COLOR => "Color",
        K_UV => "UV",
        K_FACE => "Face",
        K_BONE => "Bone",
        _ => "Unknown",
    }
}

fn kind_letter(k: u64) -> &'static str {
    match k {
        K_VERTEX => "v",
        K_NORMAL => "n",
        K_COLOR => "c",
        K_UV => "u",
        K_FACE => "f",
        K_BONE => "b",
        _ => "?",
    }
}

pub fn mk(kind: u64, slot: usize, gen: u32) -> u64 {
    (((gen as u64 - 1) * 8 + kind) << 32) | (slot as u64 + 1)
}

/// (kind, slot, generation) of an id, or None when it isn't one.
pub fn parse(id: f64) -> Option<(u64, usize, u32)> {
    if !(id >= 1.0) || id.fract() != 0.0 || id >= 9.007e15 {
        return None;
    }
    let id = id as u64;
    let low = id & 0xffff_ffff;
    let high = id >> 32;
    let kind = high % 8;
    if low == 0 || !(1..=6).contains(&kind) {
        return None;
    }
    Some((kind, low as usize - 1, (high / 8) as u32 + 1))
}

#[derive(Clone, Debug)]
pub struct Slab<T> {
    items: Vec<Option<T>>,
    gens: Vec<u32>,
    order: Vec<u32>,
    free: Vec<u32>,
    kind: u64,
}

impl<T> Slab<T> {
    fn new(kind: u64) -> Self {
        Slab { items: Vec::new(), gens: Vec::new(), order: Vec::new(), free: Vec::new(), kind }
    }
    fn add(&mut self, v: T) -> u64 {
        let slot = match self.free.pop() {
            Some(s) => s as usize,
            None => {
                self.items.push(None);
                self.gens.push(0);
                self.items.len() - 1
            }
        };
        self.gens[slot] += 1;
        self.items[slot] = Some(v);
        self.order.push(slot as u32);
        mk(self.kind, slot, self.gens[slot])
    }
    fn slot(&self, id: u64) -> Option<usize> {
        let (k, s, g) = parse(id as f64)?;
        (k == self.kind && self.gens.get(s) == Some(&g) && self.items[s].is_some()).then_some(s)
    }
    pub fn get(&self, id: u64) -> Option<&T> {
        self.slot(id).and_then(|s| self.items[s].as_ref())
    }
    fn get_mut(&mut self, id: u64) -> Option<&mut T> {
        let s = self.slot(id)?;
        self.items[s].as_mut()
    }
    fn remove(&mut self, id: u64) -> Option<T> {
        let s = self.slot(id)?;
        self.order.retain(|x| *x as usize != s);
        self.free.push(s as u32);
        self.items[s].take()
    }
    pub fn ids(&self) -> Vec<u64> {
        self.order.iter().map(|&s| mk(self.kind, s as usize, self.gens[s as usize])).collect()
    }
    pub fn iter(&self) -> impl Iterator<Item = (u64, &T)> {
        self.order.iter().filter_map(move |&s| {
            let s = s as usize;
            self.items[s].as_ref().map(|v| (mk(self.kind, s, self.gens[s]), v))
        })
    }
}

#[derive(Clone, Debug)]
pub struct Vertex {
    pub p: Vec3,
    dflt: [Option<u64>; 3],
    bones: Vec<u64>,
    weights: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct Normal {
    v: Vec3,
    auto: bool,
}

#[derive(Clone, Debug)]
pub struct Face {
    pub v: Vec<u64>,
    pub n: Vec<u64>,
    pub uv: Vec<u64>,
    pub c: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct Bone {
    name: String,
    cf: Xform,
    parent: u64,
    virt: bool,
}

/// What changed since the renderer last copied the mesh (kept only while
/// a MeshPart shows it, `Mesh::live`): value edits by id, or `layout` for
/// anything that changes which corners exist or which ids they use.
#[derive(Clone, Debug, Default)]
pub struct Journal {
    pub layout: bool,
    pub verts: Vec<u64>,
    pub normals: Vec<u64>,
    pub uvs: Vec<u64>,
    pub colors: Vec<u64>,
}

impl Journal {
    pub fn is_empty(&self) -> bool {
        !self.layout && self.verts.is_empty() && self.normals.is_empty() && self.uvs.is_empty() && self.colors.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct Mesh {
    pub n: u64,
    pub gen: u64,
    pub fixed: bool,
    /// A MeshPart draws it (CreateMeshPartAsync): edits go in `journal`.
    pub live: bool,
    pub journal: Journal,
    pub verts: Slab<Vertex>,
    pub normals: Slab<Normal>,
    pub uvs: Slab<Vec2>,
    pub colors: Slab<([f32; 3], f32)>,
    pub faces: Slab<Face>,
    bones: Slab<Bone>,
    /// FacsActionUnit value → (bone, cframe) pairs.
    facs: BTreeMap<u32, Vec<(u64, Xform)>>,
    /// Sorted FacsActionUnit values (2 or 3) → pose.
    correctives: Vec<(Vec<u32>, Vec<(u64, Xform)>)>,
    /// Vertex → the faces using it, in face order (`vertex_corners`: one
    /// GetVertexColors per vertex of a 7000-face mesh was 0.3 s). Built on
    /// first use; dropped by every call that can change a face (`call`).
    vert_faces: std::cell::OnceCell<HashMap<u64, Vec<u64>>>,
}

/// sin² of the angle at `p` between `a - p` and `b - p`: a corner's weight
/// in an automatic normal (Studio 0.747: a 45° or 135° corner counts half a
/// right angle, 30° a quarter, whatever the edge lengths).
pub fn corner_weight(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let (e1, e2) = (a - p, b - p);
    let d = e1.length_squared() * e2.length_squared();
    if d <= 0.0 {
        return 0.0;
    }
    e1.cross(e2).length_squared() / d
}

/// Adds a zero-area triangle so the corners' bounds centre on `centre`.
fn pad_about(corners: &mut Vec<(Vec3, Vec3, Vec2, [f32; 4])>, centre: Option<Vec3>) -> bool {
    let Some(c) = centre else { return false };
    if corners.is_empty() {
        return false;
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for k in corners.iter() {
        lo = lo.min(k.0);
        hi = hi.max(k.0);
    }
    let (a, b) = (c * 2.0 - lo, c * 2.0 - hi);
    for p in [a, b, b] {
        corners.push((p, Vec3::Y, Vec2::ZERO, [1.0; 4]));
    }
    true
}

impl Default for Mesh {
    fn default() -> Self {
        Mesh {
            n: 0,
            gen: 0,
            fixed: false,
            live: false,
            journal: Journal::default(),
            verts: Slab::new(K_VERTEX),
            normals: Slab::new(K_NORMAL),
            uvs: Slab::new(K_UV),
            colors: Slab::new(K_COLOR),
            faces: Slab::new(K_FACE),
            bones: Slab::new(K_BONE),
            vert_faces: Default::default(),
            facs: BTreeMap::new(),
            correctives: Vec::new(),
        }
    }
}

/// Studio's id error: the wrong kind, or not an id at all.
fn want(id: f64, kind: u64) -> mlua::Error {
    if id == 0.0 {
        return rt_err("Invalid id");
    }
    if id < 0.0 || !id.is_finite() {
        return rt_err(format!(
            "Unexpected EditableMesh id type. Expected {} id, received Unknown id",
            kind_name(kind)
        ));
    }
    let raw = id as u64;
    let raw_kind = (raw >> 32) % 8;
    let low = raw & 0xffff_ffff;
    if raw_kind == 7 {
        return rt_err(format!(
            "Unexpected EditableMesh id type. Expected {} id, received Unknown id",
            kind_name(kind)
        ));
    }
    if raw_kind == kind && low == 0 {
        return rt_err("Invalid id");
    }
    match parse(id) {
        Some((k, _, _)) if k != kind => rt_err(format!(
            "Unexpected EditableMesh id type. Expected {} id, received {} id",
            kind_name(kind),
            kind_name(k)
        )),
        Some(_) => rt_err("Invalid id"),
        None => rt_err(format!(
            "Unexpected EditableMesh id type. Expected {} id, received value that doesn't appear to be an id",
            kind_name(kind)
        )),
    }
}

fn check_fixed(m: &Mesh) -> mlua::Result<()> {
    if m.fixed {
        return Err(rt_err(
            "EditableMesh is fixed-size, adding or removing elements is not allowed in-experience",
        ));
    }
    Ok(())
}

fn second_diagonal(p: [Vec3; 4]) -> bool {
    (p[1] - p[3]).length_squared() < (p[0] - p[2]).length_squared()
}

impl Mesh {
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut it = self.verts.iter().map(|(_, v)| v.p);
        let first = it.next()?;
        Some(it.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))))
    }

    pub fn pos(&self, id: u64) -> Option<Vec3> {
        self.verts.get(id).map(|v| v.p)
    }

    fn face_normal(&self, f: &Face) -> Vec3 {
        let p: Vec<Vec3> = f.v.iter().filter_map(|v| self.pos(*v)).collect();
        if p.len() < 3 {
            return Vec3::ZERO;
        }
        let mut n = Vec3::ZERO;
        for i in 1..p.len() - 1 {
            n += (p[i] - p[0]).cross(p[i + 1] - p[0]);
        }
        n
    }

    /// A normal's value: an automatic one is the sum of the unit normals
    /// of the faces that use it, each weighted by sin² of the face's angle
    /// at the corner that uses it (`corner_weight`).
    pub fn normal_value(&self, id: u64) -> Option<Vec3> {
        let n = self.normals.get(id)?;
        if !n.auto {
            return Some(n.v);
        }
        let mut s = Vec3::ZERO;
        for (_, f) in self.faces.iter() {
            if !f.n.contains(&id) {
                continue;
            }
            let fnm = self.face_normal(f).normalize_or_zero();
            for (i, n) in f.n.iter().enumerate() {
                if *n == id {
                    s += fnm * self.face_corner_weight(f, i);
                }
            }
        }
        Some(s.normalize_or_zero())
    }

    fn face_corner_weight(&self, f: &Face, i: usize) -> f32 {
        let k = f.v.len();
        let (Some(p), Some(a), Some(b)) =
            (self.pos(f.v[i]), self.pos(f.v[(i + 1) % k]), self.pos(f.v[(i + k - 1) % k]))
        else {
            return 0.0;
        };
        corner_weight(p, a, b)
    }

    /// Every automatic normal's value in one pass over the faces (the
    /// per-normal `normal_value` walked every face for each corner:
    /// quadratic, ~4 ms for a 650-triangle snapshot).
    pub fn auto_normals(&self) -> HashMap<u64, Vec3> {
        let mut out: HashMap<u64, Vec3> = HashMap::new();
        for (_, f) in self.faces.iter() {
            if !f.n.iter().any(|n| self.normals.get(*n).is_some_and(|n| n.auto)) {
                continue;
            }
            let fnm = self.face_normal(f).normalize_or_zero();
            for (i, n) in f.n.iter().enumerate() {
                if self.normals.get(*n).is_some_and(|n| n.auto) {
                    *out.entry(*n).or_insert(Vec3::ZERO) += fnm * self.face_corner_weight(f, i);
                }
            }
        }
        for v in out.values_mut() {
            *v = v.normalize_or_zero();
        }
        out
    }

    /// Whether normal `id` is automatic.
    pub fn normal_is_auto(&self, id: u64) -> bool {
        self.normals.get(id).is_some_and(|n| n.auto)
    }

    /// An explicit normal's value (None: automatic or gone).
    pub fn normal_set(&self, id: u64) -> Option<Vec3> {
        self.normals.get(id).filter(|n| !n.auto).map(|n| n.v)
    }

    /// Triangles as (face id, [corner index; 3]) (quads split along shorter diagonal).
    pub fn tris(&self) -> Vec<(u64, &Face, [usize; 3])> {
        let mut out = Vec::new();
        for (id, f) in self.faces.iter() {
            if f.v.len() == 4 {
                let p = |i: usize| self.pos(f.v[i]).unwrap_or(Vec3::ZERO);
                if second_diagonal([p(0), p(1), p(2), p(3)]) {
                    out.push((id, f, [1, 2, 3]));
                    out.push((id, f, [3, 0, 1]));
                } else {
                    out.push((id, f, [0, 1, 2]));
                    out.push((id, f, [2, 3, 0]));
                }
            } else if f.v.len() >= 3 {
                out.push((id, f, [0, 1, 2]));
            }
        }
        out
    }

    /// Query triangles (FindClosestPointOnSurface, RaycastLocal): quad fan from
    /// shorter diagonal start (adapted from `roblox-engine-emulator` `src/meshes.rs`).
    fn query_tris(&self) -> Vec<(u64, &Face, [usize; 3])> {
        let mut out = Vec::new();
        for (id, f) in self.faces.iter() {
            if f.v.len() == 4 {
                let p = |i: usize| self.pos(f.v[i]).unwrap_or(Vec3::ZERO);
                if second_diagonal([p(0), p(1), p(2), p(3)]) {
                    out.push((id, f, [1, 2, 3]));
                    out.push((id, f, [1, 3, 0]));
                } else {
                    out.push((id, f, [0, 1, 2]));
                    out.push((id, f, [0, 2, 3]));
                }
            } else if f.v.len() >= 3 {
                out.push((id, f, [0, 1, 2]));
            }
        }
        out
    }

    fn vertex_default(&mut self, v: u64, which: usize) -> u64 {
        if let Some(id) = self.verts.get(v).and_then(|x| x.dflt[which]) {
            let alive = match which {
                0 => self.normals.get(id).is_some(),
                1 => self.uvs.get(id).is_some(),
                _ => self.colors.get(id).is_some(),
            };
            if alive {
                return id;
            }
        }
        let id = match which {
            0 => self.normals.add(Normal { v: Vec3::ZERO, auto: true }),
            1 => self.uvs.add(Vec2::ZERO),
            _ => self.colors.add(([1.0; 3], 1.0)),
        };
        if let Some(x) = self.verts.get_mut(v) {
            x.dflt[which] = Some(id);
        }
        id
    }

    pub fn add_face(&mut self, vs: &[u64]) -> mlua::Result<u64> {
        for v in vs {
            if self.verts.get(*v).is_none() {
                return Err(want(*v as f64, K_VERTEX));
            }
        }
        let n = vs.iter().map(|v| self.vertex_default(*v, 0)).collect();
        let uv = vs.iter().map(|v| self.vertex_default(*v, 1)).collect();
        let c = vs.iter().map(|v| self.vertex_default(*v, 2)).collect();
        Ok(self.faces.add(Face { v: vs.to_vec(), n, uv, c }))
    }

    pub fn add_vertex(&mut self, p: Vec3) -> u64 {
        self.verts.add(Vertex { p, dflt: [None; 3], bones: Vec::new(), weights: Vec::new() })
    }

    pub fn add_normal(&mut self, v: Option<Vec3>) -> u64 {
        self.normals.add(Normal { v: v.unwrap_or(Vec3::ZERO), auto: v.is_none() })
    }

    pub fn add_uv(&mut self, v: Vec2) -> u64 {
        self.uvs.add(v)
    }

    pub fn add_color(&mut self, c: [f32; 3], a: f32) -> u64 {
        self.colors.add((c, a))
    }

    /// Positions, normals, uvs and colours as triangle corners (for the
    /// renderer snapshot and CSG).
    pub fn corners(&self) -> Vec<(Vec3, Vec3, Vec2, [f32; 4])> {
        let auto = self.auto_normals();
        let value = |id: u64| auto.get(&id).copied().or_else(|| self.normal_set(id));
        let mut out = Vec::new();
        for (_, f, k) in self.tris() {
            let Some(p) = k.iter().map(|&i| self.pos(f.v[i])).collect::<Option<Vec<_>>>() else { continue };
            let flat = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
            for (j, &i) in k.iter().enumerate() {
                let n = f.n.get(i).and_then(|n| value(*n)).filter(|n| n.length_squared() > 1e-12).unwrap_or(flat);
                let uv = f.uv.get(i).and_then(|u| self.uvs.get(*u).copied()).unwrap_or(Vec2::ZERO);
                let c = f.c.get(i).and_then(|c| self.colors.get(*c).copied()).unwrap_or(([1.0; 3], 1.0));
                out.push((p[j], n, uv, [c.0[0], c.0[1], c.0[2], c.1]));
            }
        }
        out
    }

    /// SetColor without the generic call path: false when `id` is not one
    /// of its colours (the caller then takes the normal path for the error).
    pub fn set_color_rgb(&mut self, id: f64, rgb: [f32; 3]) -> bool {
        if !matches!(parse(id), Some((K_COLOR, _, _))) {
            return false;
        }
        let Some(x) = self.colors.get_mut(id as u64) else { return false };
        x.0 = rgb;
        if self.live && !self.journal.layout {
            self.journal.colors.push(id as u64);
        }
        true
    }

    /// Whether it has bones (its snapshot is then a skinned 4.00 mesh).
    pub fn skinned(&self) -> bool {
        self.bones.iter().next().is_some()
    }

    /// The (vertex, normal, UV, colour) ids behind each corner of
    /// `corners()` (same order and skips; u64::MAX where a face has none).
    pub fn corner_ids(&self) -> Vec<[u64; 4]> {
        let mut out = Vec::new();
        for (_, f, k) in self.tris() {
            if k.iter().any(|&i| self.pos(f.v[i]).is_none()) {
                continue;
            }
            let at = |l: &Vec<u64>, i: usize| l.get(i).copied().unwrap_or(u64::MAX);
            out.extend(k.iter().map(|&i| [f.v[i], at(&f.n, i), at(&f.uv, i), at(&f.c, i)]));
        }
        out
    }

    /// A UV's value.
    pub fn uv(&self, id: u64) -> Option<Vec2> {
        self.uvs.get(id).copied()
    }

    /// A colour's value (RGB, alpha).
    pub fn color(&self, id: u64) -> Option<([f32; 3], f32)> {
        self.colors.get(id).copied()
    }

    /// The vertex behind each corner of `corners()` (same order and skips).
    fn corner_vertices(&self) -> Vec<u64> {
        let mut out = Vec::new();
        for (_, f, k) in self.tris() {
            if k.iter().any(|&i| self.pos(f.v[i]).is_none()) {
                continue;
            }
            out.extend(k.iter().map(|&i| f.v[i]));
        }
        out
    }

    /// Whether this EditableMesh has at least one triangle face.
    pub fn has_triangles(&self) -> bool {
        self.faces.iter().any(|(_, f)| f.v.len() >= 3)
    }

    /// The mesh as binary mesh bytes (one vertex per face corner) and its
    /// bounds: 2.00, or with bones a skinned 4.00 (bones in mesh space from
    /// their CFrames, each corner's four largest weights, subsets of at
    /// most 26 bones), which the skinning path (skin.rs) deforms like any
    /// skinned .mesh: Studio's CreateMeshPartAsync part from a boned
    /// EditableMesh is skinned (HasSkinnedMesh true, AUDIT.md (f)).
    pub fn to_mesh_bytes(&self) -> (Vec<u8>, Vec3, Vec3) {
        self.to_mesh_bytes_about(None)
    }

    /// `to_mesh_bytes`, its bounds centred on `centre` when given (one
    /// zero-area triangle stretches them): a live re-snapshot keeps the
    /// first snapshot's mesh-to-part offset, as Studio's part keeps drawing
    /// the mesh where it was when edits grow its bounds.
    pub fn to_mesh_bytes_about(&self, centre: Option<Vec3>) -> (Vec<u8>, Vec3, Vec3) {
        if self.skinned() {
            return self.to_skinned_bytes(centre);
        }
        let mut corners = self.corners();
        pad_about(&mut corners, centre);
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let mut verts: Vec<u8> = Vec::with_capacity(corners.len() * 40);
        for (p, n, uv, c) in &corners {
            lo = lo.min(*p);
            hi = hi.max(*p);
            for x in [p.x, p.y, p.z, n.x, n.y, n.z, uv.x, uv.y, 0.0] {
                verts.extend_from_slice(&x.to_le_bytes());
            }
            for x in c {
                verts.push((x.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        let nfaces = (corners.len() / 3) as u32;
        let mut out = b"version 2.00\n".to_vec();
        out.extend_from_slice(&12u16.to_le_bytes());
        out.push(40);
        out.push(12);
        out.extend_from_slice(&(nfaces * 3).to_le_bytes());
        out.extend_from_slice(&nfaces.to_le_bytes());
        out.extend_from_slice(&verts);
        for i in 0..nfaces * 3 {
            out.extend_from_slice(&i.to_le_bytes());
        }
        if nfaces == 0 {
            (lo, hi) = (Vec3::ZERO, Vec3::ZERO);
        }
        (out, lo, hi)
    }

    /// Builds a `rustudio_core::mesh::Facs` rig from this mesh's stored FACS
    /// poses and correctives (None when empty).
    pub fn to_facs(&self) -> Option<rustudio_core::mesh::Facs> {
        if self.facs.is_empty() && self.correctives.is_empty() {
            return None;
        }
        // Collect referenced bones in mesh bone order.
        let mut ref_bones: HashSet<u64> = HashSet::new();
        for pose in self.facs.values() {
            for (b, _) in pose {
                ref_bones.insert(*b);
            }
        }
        for (_, pose) in &self.correctives {
            for (b, _) in pose {
                ref_bones.insert(*b);
            }
        }
        let mut bone_ids: Vec<u64> = Vec::new();
        let mut bone_names: Vec<String> = Vec::new();
        for (id, b) in self.bones.iter() {
            if ref_bones.contains(&id) {
                bone_ids.push(id);
                bone_names.push(b.name.clone());
            }
        }
        if bone_ids.is_empty() {
            return None;
        }
        let bone_row: HashMap<u64, usize> = bone_ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();

        // Collect all referenced FacsActionUnit enum values in ascending order.
        let mut action_set: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        for (&a, pose) in &self.facs {
            if !pose.is_empty() {
                action_set.insert(a);
            }
        }
        for (acts, pose) in &self.correctives {
            if !pose.is_empty() {
                for &a in acts {
                    action_set.insert(a);
                }
            }
        }
        let mut actions: Vec<u32> = Vec::new();
        let mut controls: Vec<String> = Vec::new();
        for a in action_set {
            if let Some(item) = LEnumItem::from_value("FacsActionUnit", a) {
                actions.push(a);
                controls.push(item.name);
            }
        }
        if controls.is_empty() {
            return None;
        }
        let ctrl_col: HashMap<u32, usize> = actions.iter().enumerate().map(|(i, &a)| (a, i)).collect();

        let mut two: Vec<[u16; 2]> = Vec::new();
        let mut two_poses: Vec<&[(u64, Xform)]> = Vec::new();
        let mut three: Vec<[u16; 3]> = Vec::new();
        let mut three_poses: Vec<&[(u64, Xform)]> = Vec::new();
        for (acts, pose) in &self.correctives {
            if pose.is_empty() {
                continue;
            }
            if acts.len() == 2 {
                if let (Some(&c0), Some(&c1)) = (ctrl_col.get(&acts[0]), ctrl_col.get(&acts[1])) {
                    two.push([c0 as u16, c1 as u16]);
                    two_poses.push(pose.as_slice());
                }
            } else if acts.len() == 3 {
                if let (Some(&c0), Some(&c1), Some(&c2)) =
                    (ctrl_col.get(&acts[0]), ctrl_col.get(&acts[1]), ctrl_col.get(&acts[2]))
                {
                    three.push([c0 as u16, c1 as u16, c2 as u16]);
                    three_poses.push(pose.as_slice());
                }
            }
        }
        let rows = bone_ids.len();
        let cols = controls.len() + two.len() + three.len();
        let mut mats: [Vec<f32>; 6] = std::array::from_fn(|_| vec![0.0f32; rows * cols]);
        let write_col = |mats: &mut [Vec<f32>; 6], col: usize, pose: &[(u64, Xform)]| {
            for &(b, xf) in pose {
                let Some(&row) = bone_row.get(&b) else { continue };
                let idx = row * cols + col;
                let (rx, ry, rz) = xf.rot.to_euler(glam::EulerRot::XYZ);
                let vals = [xf.pos.x, xf.pos.y, xf.pos.z, rx.to_degrees(), ry.to_degrees(), rz.to_degrees()];
                for k in 0..6 {
                    mats[k][idx] = vals[k];
                }
            }
        };
        for (&a, pose) in &self.facs {
            if let Some(&col) = ctrl_col.get(&a) {
                write_col(&mut mats, col, pose);
            }
        }
        let two_base = controls.len();
        for (i, pose) in two_poses.iter().enumerate() {
            write_col(&mut mats, two_base + i, pose);
        }
        let three_base = two_base + two.len();
        for (i, pose) in three_poses.iter().enumerate() {
            write_col(&mut mats, three_base + i, pose);
        }
        Some(rustudio_core::mesh::Facs { bones: bone_names, controls, mats, cols, two, three })
    }

    fn to_skinned_bytes(&self, centre: Option<Vec3>) -> (Vec<u8>, Vec3, Vec3) {
        let mut corners = self.corners();
        let mut cv = self.corner_vertices();
        if pad_about(&mut corners, centre) {
            cv.extend([u64::MAX; 3]);
        }
        let order: Vec<u64> = self.bones.iter().map(|(id, _)| id).collect();
        let index = |id: u64| order.iter().position(|b| *b == id);
        // Per corner: up to four (bone index, u8 weight), largest first.
        let infl: Vec<Vec<(usize, u8)>> = cv
            .iter()
            .map(|v| {
                let x = self.verts.get(*v);
                let mut w: Vec<(usize, u8)> = x
                    .map(|x| x.bones.iter().zip(&x.weights).filter_map(|(b, w)| Some((index(*b)?, *w))).filter(|p| p.1 > 0).collect())
                    .unwrap_or_default();
                w.sort_by(|a, b| b.1.cmp(&a.1));
                w.truncate(4);
                w
            })
            .collect();
        // Subsets: whole triangles, at most 26 bones each.
        let mut subsets: Vec<(usize, usize, Vec<usize>)> = Vec::new(); // (first corner, corners, bones)
        for t in 0..corners.len() / 3 {
            let need: Vec<usize> = (0..3).flat_map(|k| infl[t * 3 + k].iter().map(|p| p.0)).collect();
            let fits = subsets.last().is_some_and(|s| {
                let mut u = s.2.clone();
                u.extend(need.iter().copied());
                u.sort();
                u.dedup();
                u.len() <= 26
            });
            if !fits {
                subsets.push((t * 3, 0, Vec::new()));
            }
            let s = subsets.last_mut().expect("pushed");
            s.1 += 3;
            for b in need {
                if !s.2.contains(&b) {
                    s.2.push(b);
                }
            }
        }
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let mut verts: Vec<u8> = Vec::with_capacity(corners.len() * 40);
        for (p, n, uv, c) in &corners {
            lo = lo.min(*p);
            hi = hi.max(*p);
            for x in [p.x, p.y, p.z, n.x, n.y, n.z, uv.x, uv.y, 0.0] {
                verts.extend_from_slice(&x.to_le_bytes());
            }
            for x in c {
                verts.push((x.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        let mut env = Vec::with_capacity(corners.len() * 8);
        for s in &subsets {
            for c in s.0..s.0 + s.1 {
                let mut ids = [0u8; 4];
                let mut ws = [0u8; 4];
                for (k, (b, w)) in infl[c].iter().enumerate() {
                    ids[k] = s.2.iter().position(|x| x == b).unwrap_or(0) as u8;
                    ws[k] = *w;
                }
                env.extend_from_slice(&ids);
                env.extend_from_slice(&ws);
            }
        }
        let mut names = Vec::new();
        let mut bones = Vec::new();
        for id in &order {
            let b = self.bones.get(*id).expect("listed");
            let off = names.len() as u32;
            names.extend_from_slice(b.name.as_bytes());
            names.push(0);
            let parent = index(b.parent).map(|p| p as u16).unwrap_or(0xFFFF);
            bones.extend_from_slice(&off.to_le_bytes());
            bones.extend_from_slice(&parent.to_le_bytes());
            bones.extend_from_slice(&parent.to_le_bytes());
            bones.extend_from_slice(&1.0f32.to_le_bytes()); // culling radius (> 0: Studio needs one)
            let r = b.cf.rot;
            for row in 0..3 {
                for col in 0..3 {
                    bones.extend_from_slice(&r.col(col)[row].to_le_bytes());
                }
            }
            for x in [b.cf.pos.x, b.cf.pos.y, b.cf.pos.z] {
                bones.extend_from_slice(&x.to_le_bytes());
            }
        }
        let nv = corners.len() as u32;
        let nf = nv / 3;
        let facs_bytes = self.to_facs().map(|f| rustudio_core::mesh::encode_facs_block(&f));
        let mut out = if facs_bytes.is_some() {
            b"version 5.00\n".to_vec()
        } else {
            b"version 4.00\n".to_vec()
        };
        let header_size: u16 = if facs_bytes.is_some() { 32 } else { 24 };
        out.extend_from_slice(&header_size.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&nv.to_le_bytes());
        out.extend_from_slice(&nf.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&(order.len() as u16).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&(subsets.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        if let Some(fb) = &facs_bytes {
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&(fb.len() as u32).to_le_bytes());
        }
        out.extend_from_slice(&verts);
        out.extend_from_slice(&env);
        for i in 0..nv {
            out.extend_from_slice(&i.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&nf.to_le_bytes());
        out.extend_from_slice(&bones);
        out.extend_from_slice(&names);
        for s in &subsets {
            for x in [s.0 as u32 / 3, s.1 as u32 / 3, s.0 as u32, s.1 as u32, s.2.len() as u32] {
                out.extend_from_slice(&x.to_le_bytes());
            }
            for k in 0..26 {
                out.extend_from_slice(&s.2.get(k).map(|b| *b as u16).unwrap_or(0xFFFF).to_le_bytes());
            }
        }
        if let Some(fb) = &facs_bytes {
            out.extend_from_slice(fb);
        }
        if nf == 0 {
            (lo, hi) = (Vec3::ZERO, Vec3::ZERO);
        }
        (out, lo, hi)
    }

    /// A mesh file as AssetService:CreateEditableMeshAsync loads it in
    /// Studio 0.747 (checks/mesh-deform/tools/idprobe.py, AUDIT.md (f)):
    /// - 3.00 and later: every stored vertex in file order, unused ones
    ///   too, each with its own normal, UV and colour id (in that order);
    ///   faces (LOD0) in file order. A Layered-clothing cage (2.00, 4949
    ///   vertices) keeps all of them.
    /// - 2.00: vertices equal in position, normal, UV and colour are one,
    ///   numbered in the order the faces first use them; unused ones are
    ///   dropped (the jacket cage's two vertices that differ only in their
    ///   colour bytes stay two: 4949).
    /// Ids are numbered as Studio's (kind << 32 | index), so scripts that
    /// edit by id or by list index reach the same vertices.
    ///
    /// A skinned file (4.00+, `skin`) keeps its skeleton, as in Studio 0.747
    /// (checks/mesh-deform/AUDIT.md (f), "EditableMesh from a skinned file"):
    /// the bones in file order (name, mesh-space bind CFrame, parent, not
    /// virtual; a root's parent reads 0) and every vertex's four envelope
    /// slots as stored, zero weights included. A MeshPart made from it is
    /// skinned and deforms with Bones named like the mesh's.
    pub fn from_stored(
        d: &rustudio_core::mesh::Stored,
        skin: Option<&rustudio_core::mesh::Skin>,
        facs: Option<&rustudio_core::mesh::Facs>,
    ) -> Mesh {
        let mut m = Mesh::default();
        let bone_ids: Vec<u64> = match skin {
            Some(sk) if d.major >= 4 && sk.vertex_bones.len() == d.pos.len() => {
                let ids: Vec<u64> = sk
                    .bones
                    .iter()
                    .map(|b| m.bones.add(Bone { name: b.name.clone(), cf: Xform { pos: b.pos, rot: b.rot }, parent: 0, virt: false }))
                    .collect();
                for (b, id) in sk.bones.iter().zip(&ids) {
                    if let (Some(p), Some(x)) = (b.parent.and_then(|p| ids.get(p).copied()), m.bones.get_mut(*id)) {
                        x.parent = p;
                    }
                }
                ids
            }
            _ => Vec::new(),
        };
        if let Some(f) = facs {
            if !bone_ids.is_empty() && f.cols > 0 {
                let name_to_id: HashMap<String, u64> = m
                    .bones
                    .iter()
                    .map(|(id, b)| (b.name.clone(), id))
                    .collect();
                let mut facs_bone_ids: Vec<Option<u64>> = Vec::with_capacity(f.bones.len());
                for bname in &f.bones {
                    let bid = name_to_id.get(bname).copied();
                    if let Some(id) = bid {
                        if let Some(b) = m.bones.get_mut(id) {
                            b.virt = true;
                        }
                    }
                    facs_bone_ids.push(bid);
                }
                let enum_items = rustudio_core::doc::db().enums.get("FacsActionUnit");
                let ctrl_actions: Vec<Option<u32>> = f
                    .controls
                    .iter()
                    .map(|c| {
                        let prop = rustudio_core::mesh::control_property(c);
                        enum_items.and_then(|e| e.items.get(prop).or_else(|| e.items.get(c.as_str())).copied())
                    })
                    .collect();
                let read_col = |col: usize| -> Vec<(u64, Xform)> {
                    let mut pose = Vec::new();
                    for (row, bid) in facs_bone_ids.iter().enumerate() {
                        let Some(id) = *bid else { continue };
                        let idx = row * f.cols + col;
                        let px = f.mats[0].get(idx).copied().unwrap_or(0.0);
                        let py = f.mats[1].get(idx).copied().unwrap_or(0.0);
                        let pz = f.mats[2].get(idx).copied().unwrap_or(0.0);
                        let rx = f.mats[3].get(idx).copied().unwrap_or(0.0);
                        let ry = f.mats[4].get(idx).copied().unwrap_or(0.0);
                        let rz = f.mats[5].get(idx).copied().unwrap_or(0.0);
                        if px.abs() < 1e-7 && py.abs() < 1e-7 && pz.abs() < 1e-7 && rx.abs() < 1e-5 && ry.abs() < 1e-5 && rz.abs() < 1e-5 {
                            continue;
                        }
                        let rot = glam::Mat3::from_euler(glam::EulerRot::XYZ, rx.to_radians(), ry.to_radians(), rz.to_radians());
                        pose.push((id, Xform { pos: Vec3::new(px, py, pz), rot }));
                    }
                    pose.sort_by_key(|(id, _)| *id);
                    pose
                };
                for (col, act) in ctrl_actions.iter().enumerate() {
                    let Some(a) = *act else { continue };
                    let pose = read_col(col);
                    if !pose.is_empty() {
                        m.facs.insert(a, pose);
                    }
                }
                let two_base = f.controls.len();
                for (i, pair) in f.two.iter().enumerate() {
                    if let (Some(Some(a0)), Some(Some(a1))) = (ctrl_actions.get(pair[0] as usize), ctrl_actions.get(pair[1] as usize)) {
                        let pose = read_col(two_base + i);
                        if !pose.is_empty() {
                            let mut key = vec![*a0, *a1];
                            key.sort_unstable();
                            key.dedup();
                            if key.len() == 2 {
                                m.correctives.push((key, pose));
                            }
                        }
                    }
                }
                let three_base = two_base + f.two.len();
                for (i, triple) in f.three.iter().enumerate() {
                    if let (Some(Some(a0)), Some(Some(a1)), Some(Some(a2))) = (
                        ctrl_actions.get(triple[0] as usize),
                        ctrl_actions.get(triple[1] as usize),
                        ctrl_actions.get(triple[2] as usize),
                    ) {
                        let pose = read_col(three_base + i);
                        if !pose.is_empty() {
                            let mut key = vec![*a0, *a1, *a2];
                            key.sort_unstable();
                            key.dedup();
                            if key.len() == 3 {
                                m.correctives.push((key, pose));
                            }
                        }
                    }
                }
            }
        }
        let mut own = |m: &mut Mesh, i: usize| -> (u64, u64, u64, u64) {
            let v = m.add_vertex(d.pos[i]);
            let n = m.normals.add(Normal { v: d.nrm[i], auto: false });
            let u = m.uvs.add(d.uv[i]);
            let c = d.col[i];
            let c = m.colors.add(([c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0], c[3] as f32 / 255.0));
            if let Some(x) = m.verts.get_mut(v) {
                x.dflt = [Some(n), Some(u), Some(c)];
            }
            (v, n, u, c)
        };
        let ids: Vec<Option<(u64, u64, u64, u64)>> = if d.major <= 2 {
            let mut key: HashMap<[u32; 9], (u64, u64, u64, u64)> = HashMap::new();
            let mut map = vec![None; d.pos.len()];
            for f in &d.faces {
                for &i in f {
                    let i = i as usize;
                    if map[i].is_some() {
                        continue;
                    }
                    let (p, n, u) = (d.pos[i], d.nrm[i], d.uv[i]);
                    let c = u32::from_le_bytes(d.col[i]);
                    let [a0, a1, a2, a3, a4, a5, a6, a7] = [p.x, p.y, p.z, n.x, n.y, n.z, u.x, u.y].map(f32::to_bits);
                    let k = [a0, a1, a2, a3, a4, a5, a6, a7, c];
                    let got = match key.get(&k) {
                        Some(x) => *x,
                        None => {
                            let x = own(&mut m, i);
                            key.insert(k, x);
                            x
                        }
                    };
                    map[i] = Some(got);
                }
            }
            map
        } else {
            (0..d.pos.len())
                .map(|i| {
                    let x = own(&mut m, i);
                    if let (false, Some(sk)) = (bone_ids.is_empty(), skin) {
                        let (bs, ws) = (sk.vertex_bones[i], sk.vertex_weights[i]);
                        if let Some(v) = m.verts.get_mut(x.0) {
                            for k in 0..4 {
                                if let Some(b) = bone_ids.get(bs[k] as usize) {
                                    v.bones.push(*b);
                                    v.weights.push(ws[k]);
                                }
                            }
                        }
                    }
                    Some(x)
                })
                .collect()
        };
        for f in &d.faces {
            let c: Vec<(u64, u64, u64, u64)> = f.iter().filter_map(|&i| ids[i as usize]).collect();
            if c.len() == 3 {
                m.faces.add(Face {
                    v: c.iter().map(|x| x.0).collect(),
                    n: c.iter().map(|x| x.1).collect(),
                    uv: c.iter().map(|x| x.2).collect(),
                    c: c.iter().map(|x| x.3).collect(),
                });
            }
        }
        m
    }

    /// A mesh file's triangles: corners at one position share a vertex, as
    /// the file's indices do.
    pub fn from_mesh_data(d: &rustudio_core::mesh::MeshData) -> Mesh {
        let mut m = Mesh::default();
        let key3 = |v: Vec3| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
        let mut vmap: HashMap<[u32; 3], u64> = HashMap::new();
        let mut nmap: HashMap<[u32; 3], u64> = HashMap::new();
        let mut umap: HashMap<[u32; 2], u64> = HashMap::new();
        let mut cmap: HashMap<[u32; 4], u64> = HashMap::new();
        for t in 0..d.positions.len() / 3 {
            let mut f = Face { v: vec![], n: vec![], uv: vec![], c: vec![] };
            for k in 0..3 {
                let i = t * 3 + k;
                let p = d.positions[i];
                let v = *vmap.entry(key3(p)).or_insert_with(|| m.add_vertex(p));
                f.v.push(v);
                let n = d.normals.get(i).copied().unwrap_or(Vec3::Y);
                f.n.push(*nmap.entry(key3(n)).or_insert_with(|| m.normals.add(Normal { v: n, auto: false })));
                let uv = d.uvs.get(i).copied().unwrap_or(Vec2::ZERO);
                f.uv.push(*umap.entry([uv.x.to_bits(), uv.y.to_bits()]).or_insert_with(|| m.uvs.add(uv)));
                let c = d.colors.get(i).copied().unwrap_or(glam::Vec4::ONE);
                f.c.push(*cmap.entry(c.to_array().map(f32::to_bits)).or_insert_with(|| m.colors.add(([c.x, c.y, c.z], c.w))));
            }
            for (k, v) in f.v.iter().enumerate() {
                if let Some(x) = m.verts.get_mut(*v) {
                    x.dflt[0].get_or_insert(f.n[k]);
                    x.dflt[1].get_or_insert(f.uv[k]);
                    x.dflt[2].get_or_insert(f.c[k]);
                }
            }
            m.faces.add(f);
        }
        m
    }
}

// ------------------------------------------------------------------ Lua

fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

fn idv(v: &Value) -> f64 {
    num(v).unwrap_or(-1.0)
}

fn ud<T: Clone + 'static>(v: &Value) -> Option<T> {
    if let Some(x) = crate::ltypes::vec_any::<T>(v) {
        return Some(x);
    }
    match v {
        Value::UserData(u) => u.borrow::<T>().ok().map(|x| x.clone()),
        _ => None,
    }
}

fn v3(v: &Value) -> Option<Vec3> {
    ud::<LVector3>(v).map(|v| v.0)
}

fn v2(v: &Value) -> Option<Vec2> {
    ud::<LVector2>(v).map(|v| v.0)
}

fn cf(v: &Value) -> Option<Xform> {
    ud::<LCFrame>(v).map(|v| v.0)
}

fn enum_of(v: &Value) -> Option<LEnumItem> {
    ud::<LEnumItem>(v)
}

fn ids_of(v: &Value) -> Vec<f64> {
    match v {
        Value::Table(t) => t.clone().sequence_values::<Value>().filter_map(Result::ok).map(|v| idv(&v)).collect(),
        _ => Vec::new(),
    }
}

fn table_arg(v: &Value, name: &str, i: usize) -> mlua::Result<Table> {
    match v {
        Value::Table(t) => Ok(t.clone()),
        Value::Nil => Err(rt_err(format!("Argument {i} missing or nil"))),
        other => Err(rt_err(format!("Unable to cast {} to Array", lua_type_name(other)))).map_err(|e| {
            let _ = name;
            e
        }),
    }
}

fn lua_type_name(v: &Value) -> &'static str {
    match v {
        Value::Number(_) | Value::Integer(_) => "double",
        Value::String(_) => "string",
        Value::Boolean(_) => "bool",
        _ => "value",
    }
}

fn list(lua: &Lua, ids: impl IntoIterator<Item = u64>) -> mlua::Result<Value> {
    let t = lua.create_table()?;
    for (i, id) in ids.into_iter().enumerate() {
        t.raw_set(i + 1, id as f64)?;
    }
    Ok(Value::Table(t))
}

fn one(v: Value) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_iter([v]))
}

fn none() -> mlua::Result<MultiValue> {
    Ok(MultiValue::new())
}

fn v3v(lua: &Lua, v: Vec3) -> mlua::Result<Value> {
    Ok(LVector3(v).into_value())
}

fn v2v(lua: &Lua, v: Vec2) -> mlua::Result<Value> {
    Ok(Value::UserData(lua.create_userdata(LVector2(v))?))
}

fn cfv(lua: &Lua, x: Xform) -> mlua::Result<Value> {
    Ok(LCFrame(x).into_lua(lua)?)
}

fn colv(lua: &Lua, c: [f32; 3]) -> mlua::Result<Value> {
    Ok(Value::UserData(lua.create_userdata(LColor3(c))?))
}

fn facs_value(lua: &Lua, v: u32) -> mlua::Result<Value> {
    match LEnumItem::from_value("FacsActionUnit", v) {
        Some(e) => enum_value(lua, e),
        None => Ok(Value::Number(v as f64)),
    }
}

#[allow(dead_code)]
pub const METHODS: &[(&str, &str)] = &[
    ("Destroy", "EditableMesh"),
    ("AddVertex", "EditableMesh"),
    ("AddNormal", "EditableMesh"),
    ("AddUV", "EditableMesh"),
    ("AddColor", "EditableMesh"),
    ("AddTriangle", "EditableMesh"),
    ("AddFace", "EditableMesh"),
    ("AddBone", "EditableMesh"),
    ("RemoveFace", "EditableMesh"),
    ("RemoveUnused", "EditableMesh"),
    ("RemoveBone", "EditableMesh"),
    ("Clear", "EditableMesh"),
    ("GetVertices", "EditableMesh"),
    ("GetFaces", "EditableMesh"),
    ("GetNormals", "EditableMesh"),
    ("GetUVs", "EditableMesh"),
    ("GetColors", "EditableMesh"),
    ("GetBones", "EditableMesh"),
    ("GetPosition", "EditableMesh"),
    ("SetPosition", "EditableMesh"),
    ("GetNormal", "EditableMesh"),
    ("SetNormal", "EditableMesh"),
    ("ResetNormal", "EditableMesh"),
    ("GetUV", "EditableMesh"),
    ("SetUV", "EditableMesh"),
    ("GetColor", "EditableMesh"),
    ("SetColor", "EditableMesh"),
    ("GetColorAlpha", "EditableMesh"),
    ("SetColorAlpha", "EditableMesh"),
    ("GetFaceVertices", "EditableMesh"),
    ("SetFaceVertices", "EditableMesh"),
    ("GetFaceNormals", "EditableMesh"),
    ("SetFaceNormals", "EditableMesh"),
    ("GetFaceUVs", "EditableMesh"),
    ("SetFaceUVs", "EditableMesh"),
    ("GetFaceColors", "EditableMesh"),
    ("SetFaceColors", "EditableMesh"),
    ("GetVertexFaces", "EditableMesh"),
    ("GetAdjacentVertices", "EditableMesh"),
    ("GetAdjacentFaces", "EditableMesh"),
    ("GetCenter", "EditableMesh"),
    ("GetSize", "EditableMesh"),
    ("RaycastLocal", "EditableMesh"),
    ("FindClosestVertex", "EditableMesh"),
    ("FindVerticesWithinSphere", "EditableMesh"),
    ("FindClosestPointOnSurface", "EditableMesh"),
    ("BatchAdd", "EditableMesh"),
    ("BatchSetValues", "EditableMesh"),
    ("BatchGetValues", "EditableMesh"),
    ("BatchRemove", "EditableMesh"),
    ("BatchGetFaceAttributes", "EditableMesh"),
    ("BatchGetVertexAttributes", "EditableMesh"),
    ("BatchGetVertexFaceAttributes", "EditableMesh"),
    ("BatchSetFaceAttributes", "EditableMesh"),
    ("BatchSetVertexFaceAttributes", "EditableMesh"),
    ("GetBoneByName", "EditableMesh"),
    ("GetBoneCFrame", "EditableMesh"),
    ("GetBoneIsVirtual", "EditableMesh"),
    ("GetBoneName", "EditableMesh"),
    ("GetBoneParent", "EditableMesh"),
    ("SetBoneCFrame", "EditableMesh"),
    ("SetBoneIsVirtual", "EditableMesh"),
    ("SetBoneName", "EditableMesh"),
    ("SetBoneParent", "EditableMesh"),
    ("GetVertexBones", "EditableMesh"),
    ("GetVertexBoneWeights", "EditableMesh"),
    ("SetVertexBones", "EditableMesh"),
    ("SetVertexBoneWeights", "EditableMesh"),
    ("GetFacesWithAttribute", "EditableMesh"),
    ("GetFacesWithColor", "EditableMesh"),
    ("GetFacesWithNormal", "EditableMesh"),
    ("GetFacesWithUV", "EditableMesh"),
    ("GetVerticesWithAttribute", "EditableMesh"),
    ("GetVerticesWithColor", "EditableMesh"),
    ("GetVerticesWithNormal", "EditableMesh"),
    ("GetVerticesWithUV", "EditableMesh"),
    ("GetVertexNormals", "EditableMesh"),
    ("GetVertexUVs", "EditableMesh"),
    ("GetVertexColors", "EditableMesh"),
    ("GetVertexFaceNormal", "EditableMesh"),
    ("GetVertexFaceUV", "EditableMesh"),
    ("GetVertexFaceColor", "EditableMesh"),
    ("SetVertexFaceNormal", "EditableMesh"),
    ("SetVertexFaceUV", "EditableMesh"),
    ("SetVertexFaceColor", "EditableMesh"),
    ("IdDebugString", "EditableMesh"),
    ("MergeVertices", "EditableMesh"),
    ("Triangulate", "EditableMesh"),
    ("GetFacsPose", "EditableMesh"),
    ("GetFacsPoses", "EditableMesh"),
    ("GetFacsCorrectivePose", "EditableMesh"),
    ("GetFacsCorrectivePoses", "EditableMesh"),
    ("SetFacsPose", "EditableMesh"),
    ("SetFacsBonePose", "EditableMesh"),
    ("SetFacsCorrectivePose", "EditableMesh"),
];

/// Which corner attribute list (0 normal, 1 uv, 2 colour) a kind is.
fn attr_slot(kind: u64) -> Option<usize> {
    match kind {
        K_NORMAL => Some(0),
        K_UV => Some(1),
        K_COLOR => Some(2),
        _ => None,
    }
}

fn corner_list(f: &Face, which: usize) -> &Vec<u64> {
    match which {
        0 => &f.n,
        1 => &f.uv,
        _ => &f.c,
    }
}

fn corner_list_mut(f: &mut Face, which: usize) -> &mut Vec<u64> {
    match which {
        0 => &mut f.n,
        1 => &mut f.uv,
        _ => &mut f.c,
    }
}

/// Enum.MeshAttribute: Vertex 0, Normal 1, Color 2, UV 3, Face 4 → kind.
fn mesh_attr_kind(v: &Value) -> mlua::Result<u64> {
    if let Some(e) = enum_of(v) {
        if e.enum_type != "MeshAttribute" {
            return Err(rt_err(format!("Invalid type '{}' for enum 'MeshAttribute'", e.enum_type)));
        }
        return Ok(match e.value {
            0 => K_VERTEX,
            1 => K_NORMAL,
            2 => K_COLOR,
            3 => K_UV,
            _ => K_FACE,
        });
    }
    Err(rt_err("Invalid value for enum 'MeshAttribute'"))
}

fn lua_typeof(v: &Value) -> &'static str {
    match v {
        Value::Nil => "nil",
        Value::Boolean(_) => "boolean",
        Value::Integer(_) | Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Table(_) => "table",
        Value::Function(_) => "function",
        Value::Thread(_) => "thread",
        Value::Buffer(_) => "buffer",
        Value::Vector(_) => "Vector3",
        Value::UserData(_) => "userdata",
        _ => "userdata",
    }
}

fn luau_int64_arg(v: &Value, arg_pos: usize, method: Option<&str>) -> mlua::Result<i64> {
    match v {
        Value::Integer(n) => Ok(*n),
        Value::Number(n) => Ok(n.round() as i64),
        other => {
            let to = match method {
                Some(m) => format!(" to '{m}'"),
                None => String::new(),
            };
            Err(rt_err(format!(
                "invalid argument #{arg_pos}{to} (int64 expected, got {})",
                lua_typeof(other)
            )))
        }
    }
}

fn elem_id_num(v: &Value, method: &str, label: &str, idx: usize) -> mlua::Result<f64> {
    match v {
        Value::Number(n) => Ok(n.trunc()),
        Value::Integer(n) => Ok(*n as f64),
        Value::String(s) => s
            .to_str()
            .ok()
            .and_then(|st| st.trim().parse::<f64>().ok())
            .map(|n| n.trunc())
            .ok_or_else(|| rt_err(format!("{method}: {label} at index {idx} is not a number"))),
        _ => Err(rt_err(format!("{method}: {label} at index {idx} is not a number"))),
    }
}

fn loose_id(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.trunc(),
        Value::Integer(n) => *n as f64,
        Value::String(s) => s
            .to_str()
            .ok()
            .and_then(|st| st.trim().parse::<f64>().ok())
            .map_or(0.0, |n| n.trunc()),
        _ => 0.0,
    }
}

/// Vertex id resolution for AddTriangle / AddFace (adapted from `roblox-engine-emulator` `src/meshes.rs`).
fn triangle_vertex(m: &Mesh, raw: i64) -> mlua::Result<u64> {
    let invalid = || rt_err(format!("Unable to add new triangle, vertex id {raw} is invalid"));
    if raw <= 0 {
        return Err(invalid());
    }
    let u = raw as u64;
    let kind = (u >> 32) % 8;
    if kind == 7 {
        return Err(rt_err("Unexpected Attribute Type"));
    }
    if kind == K_VERTEX {
        if m.verts.get(u).is_some() {
            return Ok(u);
        }
        return Err(invalid());
    }
    if kind == K_NORMAL {
        if let Some(slot) = m.normals.slot(u) {
            if m.verts.items.get(slot).and_then(|x| x.as_ref()).is_some() {
                let vid = mk(K_VERTEX, slot, m.verts.gens[slot]);
                return Ok(vid);
            }
        }
        return Err(invalid());
    }
    Err(invalid())
}

impl Mesh {
    fn check(&self, id: f64, kind: u64) -> mlua::Result<u64> {
        let ok = match kind {
            K_VERTEX => self.verts.get(id as u64).is_some(),
            K_NORMAL => self.normals.get(id as u64).is_some(),
            K_UV => self.uvs.get(id as u64).is_some(),
            K_COLOR => self.colors.get(id as u64).is_some(),
            K_FACE => self.faces.get(id as u64).is_some(),
            _ => self.bones.get(id as u64).is_some(),
        };
        if ok && parse(id).is_some() {
            Ok(id as u64)
        } else {
            Err(want(id, kind))
        }
    }

    fn face(&self, id: f64) -> mlua::Result<&Face> {
        let id = self.check(id, K_FACE)?;
        Ok(self.faces.get(id).expect("checked"))
    }

    fn bone(&self, id: f64) -> mlua::Result<&Bone> {
        let id = self.check(id, K_BONE)?;
        Ok(self.bones.get(id).expect("checked"))
    }

    fn corner(&self, v: f64, f: f64) -> mlua::Result<(u64, usize)> {
        let fid = self.check(f, K_FACE)?;
        let v_id = if parse(v).is_some_and(|(k, _, _)| k == K_VERTEX) { Some(v as u64) } else { None };
        let face = self.faces.get(fid).expect("checked");
        let k = v_id
            .and_then(|vv| face.v.iter().position(|x| *x == vv))
            .ok_or_else(|| rt_err("vertexId not found on requested face"))?;
        Ok((fid, k))
    }

    fn pair_corner(&self, method: &str, idx: usize, v: f64, f: f64) -> mlua::Result<(u64, usize)> {
        let v = self.check(v, K_VERTEX)?;
        let fid = self.check(f, K_FACE)?;
        let face = self.faces.get(fid).expect("checked");
        let k = face
            .v
            .iter()
            .position(|x| *x == v)
            .ok_or_else(|| rt_err(format!("{method}: vertexId not found on requested face at index {idx}")))?;
        Ok((fid, k))
    }

    /// Corners using attribute `id` in LIFO face order (adapted from `roblox-engine-emulator`).
    fn attr_corners_lifo(&self, id: u64) -> Vec<(u64, u64)> {
        let Some((kind, _, _)) = parse(id as f64) else { return vec![] };
        let Some(which) = attr_slot(kind) else { return vec![] };
        let faces: Vec<(u64, &Face)> = self.faces.iter().collect();
        let mut out = Vec::new();
        for (fid, f) in faces.into_iter().rev() {
            let l = corner_list(f, which);
            for k in (0..l.len()).rev() {
                if l[k] == id {
                    out.push((fid, f.v[k]));
                }
            }
        }
        out
    }

    fn vertex_corners(&self, v: u64, which: usize) -> Vec<u64> {
        let index = self.vert_faces.get_or_init(|| {
            let mut m: HashMap<u64, Vec<u64>> = HashMap::new();
            for (id, f) in self.faces.iter() {
                for x in &f.v {
                    let l = m.entry(*x).or_default();
                    if l.last() != Some(&id) {
                        l.push(id);
                    }
                }
            }
            m
        });
        let mut out = Vec::new();
        // Studio stores vertex-to-face adjacency LIFO (newest face first).
        for f in index.get(&v).into_iter().flatten().rev().filter_map(|id| self.faces.get(*id)) {
            for (k, x) in f.v.iter().enumerate() {
                if *x == v {
                    out.push(corner_list(f, which)[k]);
                }
            }
        }
        out
    }

    fn vertex_faces_lifo(&self, v: u64, include_duplicates: bool) -> Vec<u64> {
        let faces: Vec<(u64, &Face)> = self.faces.iter().collect();
        let mut out = Vec::new();
        for (fid, f) in faces.into_iter().rev() {
            if include_duplicates {
                for &x in &f.v {
                    if x == v {
                        out.push(fid);
                    }
                }
            } else if f.v.contains(&v) {
                out.push(fid);
            }
        }
        out
    }

    fn check_virtual(&self, bone: u64) -> mlua::Result<()> {
        let b = self.bones.get(bone).expect("checked");
        if !b.virt {
            return Err(rt_err(format!(
                "Only virtual bones can be used in Facs Poses, unable to use bone \"{}\", id {}",
                b.name, bone
            )));
        }
        Ok(())
    }

    fn closest_on_tri(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, Vec3) {
        // Ericson, Real-Time Collision Detection 5.1.5, with barycentrics.
        let ab = b - a;
        let ac = c - a;
        let ap = p - a;
        let d1 = ab.dot(ap);
        let d2 = ac.dot(ap);
        if d1 <= 0.0 && d2 <= 0.0 {
            return (a, Vec3::X);
        }
        let bp = p - b;
        let d3 = ab.dot(bp);
        let d4 = ac.dot(bp);
        if d3 >= 0.0 && d4 <= d3 {
            return (b, Vec3::Y);
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let v = d1 / (d1 - d3);
            return (a + ab * v, Vec3::new(1.0 - v, v, 0.0));
        }
        let cp = p - c;
        let d5 = ab.dot(cp);
        let d6 = ac.dot(cp);
        if d6 >= 0.0 && d5 <= d6 {
            return (c, Vec3::Z);
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let w = d2 / (d2 - d6);
            return (a + ac * w, Vec3::new(1.0 - w, 0.0, w));
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
            return (b + (c - b) * w, Vec3::new(0.0, 1.0 - w, w));
        }
        let denom = 1.0 / (va + vb + vc);
        let v = vb * denom;
        let w = vc * denom;
        (a + ab * v + ac * w, Vec3::new(1.0 - v - w, v, w))
    }
}

fn ray_tri(o: Vec3, d: Vec3, t: [Vec3; 3]) -> Option<(f32, Vec3)> {
    let e1 = t[1] - t[0];
    let e2 = t[2] - t[0];
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - t[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let tt = e2.dot(q) * inv;
    (0.0..1.0).contains(&tt).then_some((tt, Vec3::new(1.0 - u - v, u, v)))
}

/// One EditableMesh method on `m`. Returns Ok(None) for a name that isn't
/// an EditableMesh method.
/// Records a successful edit in the journal of a mesh a MeshPart shows:
/// value edits by id, anything that changes the drawn layout as `layout`.
/// Edits that change nothing drawn (new unused vertices / normals / UVs /
/// colours, FACS poses) leave it alone.
pub fn note_edit(m: &mut Mesh, name: &str, args: &MultiValue) {
    if !m.live || m.journal.layout {
        return;
    }
    let id1 = idv(&arg(args, 1)) as u64;
    let j = &mut m.journal;
    match name {
        "SetPosition" => j.verts.push(id1),
        "SetNormal" | "ResetNormal" => j.normals.push(id1),
        "SetUV" => j.uvs.push(id1),
        "SetColor" | "SetColorAlpha" => j.colors.push(id1),
        "BatchSetValues" => {
            for id in ids_of(&arg(args, 1)) {
                let id = id as u64;
                match parse(id as f64).map(|p| p.0) {
                    Some(K_VERTEX) => j.verts.push(id),
                    Some(K_NORMAL) => j.normals.push(id),
                    Some(K_UV) => j.uvs.push(id),
                    Some(K_COLOR) => j.colors.push(id),
                    _ => j.layout = true,
                }
            }
        }
        "AddVertex" | "AddNormal" | "AddUV" | "AddColor" => {}
        _ => j.layout = true,
    }
    // A huge backlog costs more to replay than a fresh copy.
    if j.verts.len() + j.normals.len() + j.uvs.len() + j.colors.len() > 1 << 20 {
        *j = Journal { layout: true, ..Default::default() };
    }
}

pub fn call(lua: &Lua, m: &mut Mesh, name: &str, args: &MultiValue) -> mlua::Result<Option<MultiValue>> {
    // The call a per-frame vertex painter makes thousands of times: no
    // argument copies, no walk down the name list.
    if name == "SetColor" {
        if let (Some(Value::Number(id)), Some(Value::UserData(u))) = (args.get(1), args.get(2)) {
            if let (Ok(c), Some((K_COLOR, _, _))) = (u.borrow::<LColor3>(), parse(*id)) {
                if let Some(x) = m.colors.get_mut(*id as u64) {
                    x.0 = c.0;
                    return Ok(Some(MultiValue::new()));
                }
            }
        }
    }
    // (anything but a read or a plain value write may change which faces
    // use a vertex)
    if !(name.starts_with("Get")
        || name.starts_with("BatchGet")
        || name.starts_with("Find")
        || name.starts_with("Raycast")
        || matches!(name, "SetPosition" | "SetNormal" | "ResetNormal" | "SetUV" | "SetColor" | "SetColorAlpha"))
    {
        m.vert_faces = Default::default();
    }
    let a1 = arg(args, 1);
    let a2 = arg(args, 2);
    let a3 = arg(args, 3);
    let id1 = idv(&a1);
    let r = match name {
        "AddVertex" => {
            check_fixed(m)?;
            let p = v3(&a1).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            one(Value::Number(m.add_vertex(p) as f64))
        }
        "AddNormal" => {
            check_fixed(m)?;
            let n = v3(&a1);
            one(Value::Number(m.add_normal(n) as f64))
        }
        "AddUV" => {
            check_fixed(m)?;
            let p = v2(&a1).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            one(Value::Number(m.add_uv(p) as f64))
        }
        "AddColor" => {
            check_fixed(m)?;
            let c = ud::<LColor3>(&a1).map(|c| c.0).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let a = num(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))? as f32;
            one(Value::Number(m.add_color(c, a) as f64))
        }
        "AddTriangle" => {
            check_fixed(m)?;
            let vs = [loose_id(&a1) as i64, loose_id(&a2) as i64, loose_id(&a3) as i64];
            let mut ok = Vec::with_capacity(3);
            for v in vs {
                ok.push(triangle_vertex(m, v)?);
            }
            one(Value::Number(m.add_face(&ok)? as f64))
        }
        "AddFace" => {
            // Adapted from `roblox-engine-emulator` `src/meshes.rs` AddFace.
            check_fixed(m)?;
            if matches!(a1, Value::Table(_)) {
                return Err(rt_err(
                    "AddFace takes vertex IDs as separate arguments, e.g. AddFace(v0, v1, v2).",
                ));
            }
            let count = args.len().saturating_sub(1);
            if count != 3 && count != 4 {
                return Err(rt_err(format!(
                    "AddFace called with {count} vertices, currently only supports 3 or 4 vertices"
                )));
            }
            let mut ids = Vec::with_capacity(count);
            for at in 1..=count {
                ids.push(luau_int64_arg(&arg(args, at), at + 1, None)?);
            }
            let mut ok = Vec::with_capacity(count);
            for v in ids {
                ok.push(triangle_vertex(m, v)?);
            }
            one(Value::Number(m.add_face(&ok)? as f64))
        }
        "RemoveFace" => {
            check_fixed(m)?;
            if !matches!(parse(id1), Some((K_FACE, _, _))) {
                return Err(want(id1, K_FACE));
            }
            let fid = id1 as u64;
            if m.faces.get(fid).is_none() {
                return Err(rt_err("Invalid faceId"));
            }
            m.faces.remove(fid);
            none()
        }
        "BatchRemove" => {
            check_fixed(m)?;
            if args.len() != 2 {
                return Err(rt_err("BatchRemove: expects 1 argument (faceIds)"));
            }
            let Value::Table(t) = &a1 else {
                return Err(rt_err("BatchRemove: faceIds must be an array"));
            };
            let mut ok = Vec::with_capacity(t.raw_len());
            for i in 1..=t.raw_len() {
                let raw: Value = t.raw_get(i)?;
                let id = loose_id(&raw);
                if !matches!(parse(id), Some((K_FACE, _, _))) {
                    return Err(want(id, K_FACE));
                }
                let fid = id as u64;
                if m.faces.get(fid).is_none() {
                    return Err(rt_err("Invalid faceId"));
                }
                ok.push(fid);
            }
            for f in ok {
                m.faces.remove(f);
            }
            none()
        }
        "RemoveUnused" => {
            check_fixed(m)?;
            let mut used: HashSet<u64> = HashSet::new();
            for (_, f) in m.faces.iter() {
                used.extend(f.v.iter().chain(&f.n).chain(&f.uv).chain(&f.c));
            }
            let mut removed = Vec::new();
            for id in m.verts.ids() {
                if !used.contains(&id) {
                    m.verts.remove(id);
                    removed.push(id);
                }
            }
            for id in m.normals.ids() {
                if !used.contains(&id) {
                    m.normals.remove(id);
                    removed.push(id);
                }
            }
            for id in m.colors.ids() {
                if !used.contains(&id) {
                    m.colors.remove(id);
                    removed.push(id);
                }
            }
            for id in m.uvs.ids() {
                if !used.contains(&id) {
                    m.uvs.remove(id);
                    removed.push(id);
                }
            }
            one(list(lua, removed)?)
        }
        "Clear" => {
            check_fixed(m)?;
            let (n, gen, fixed, live) = (m.n, m.gen, m.fixed, m.live);
            *m = Mesh { n, gen, fixed, live, ..Default::default() };
            none()
        }
        "GetVertices" => one(list(lua, m.verts.ids())?),
        "GetFaces" => one(list(lua, m.faces.ids())?),
        "GetNormals" => one(list(lua, m.normals.ids())?),
        "GetUVs" => one(list(lua, m.uvs.ids())?),
        "GetColors" => one(list(lua, m.colors.ids())?),
        "GetBones" => one(list(lua, m.bones.ids())?),
        "GetPosition" => {
            let v = m.check(id1, K_VERTEX)?;
            one(v3v(lua, m.pos(v).unwrap_or(Vec3::ZERO))?)
        }
        "SetPosition" => {
            let v = m.check(id1, K_VERTEX)?;
            let p = v3(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            m.verts.get_mut(v).expect("checked").p = p;
            none()
        }
        "GetNormal" => {
            let n = m.check(id1, K_NORMAL)?;
            one(v3v(lua, m.normal_value(n).unwrap_or(Vec3::ZERO))?)
        }
        "SetNormal" => {
            let n = m.check(id1, K_NORMAL)?;
            let v = v3(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            *m.normals.get_mut(n).expect("checked") = Normal { v, auto: false };
            none()
        }
        "ResetNormal" => {
            let n = m.check(id1, K_NORMAL)?;
            m.normals.get_mut(n).expect("checked").auto = true;
            none()
        }
        "GetUV" => {
            let u = m.check(id1, K_UV)?;
            one(v2v(lua, *m.uvs.get(u).expect("checked"))?)
        }
        "SetUV" => {
            let u = m.check(id1, K_UV)?;
            let v = v2(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            *m.uvs.get_mut(u).expect("checked") = v;
            none()
        }
        "GetColor" => {
            let c = m.check(id1, K_COLOR)?;
            one(colv(lua, m.colors.get(c).expect("checked").0)?)
        }
        "GetColorAlpha" => {
            let c = m.check(id1, K_COLOR)?;
            one(Value::Number(m.colors.get(c).expect("checked").1 as f64))
        }
        "SetColor" => {
            let c = m.check(id1, K_COLOR)?;
            let v = ud::<LColor3>(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            m.colors.get_mut(c).expect("checked").0 = v.0;
            none()
        }
        "SetColorAlpha" => {
            let c = m.check(id1, K_COLOR)?;
            let a = num(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            m.colors.get_mut(c).expect("checked").1 = a as f32;
            none()
        }
        "GetFaceVertices" | "GetFaceNormals" | "GetFaceUVs" | "GetFaceColors" => {
            if args.len() != 2 {
                return Err(rt_err("EditableMesh function: expects 1 argument"));
            }
            if !matches!(a1, Value::Integer(_) | Value::Number(_)) {
                return Err(rt_err(format!("invalid argument #2 to '{name}' (int64 expected, got {})", a1.type_name())));
            }
            let f = m.face(id1)?;
            let l = match name {
                "GetFaceVertices" => &f.v,
                "GetFaceNormals" => &f.n,
                "GetFaceUVs" => &f.uv,
                _ => &f.c,
            };
            one(list(lua, l.clone())?)
        }
        "SetFaceVertices" => {
            let fid = m.check(id1, K_FACE)?;
            let Value::Table(t) = &a2 else {
                return Err(rt_err("SetFaceVertices: second argument should be an array"));
            };
            let len = t.raw_len();
            if len != 3 && len != 4 {
                return Err(rt_err("SetFaceVertices: only 3 or 4 vertices supported"));
            }
            let mut ok = Vec::with_capacity(len);
            for i in 1..=len {
                let raw: Value = t.raw_get(i)?;
                let id = loose_id(&raw);
                ok.push(m.check(id, K_VERTEX)?);
            }
            let old_len = m.faces.get(fid).expect("checked").v.len();
            if len > old_len {
                let extra_v = ok[3];
                let dn = m.vertex_default(extra_v, 0);
                let du = m.vertex_default(extra_v, 1);
                let dc = m.vertex_default(extra_v, 2);
                let f = m.faces.get_mut(fid).expect("checked");
                f.v = ok;
                f.n.push(dn);
                f.uv.push(du);
                f.c.push(dc);
            } else {
                let f = m.faces.get_mut(fid).expect("checked");
                f.v = ok;
                f.n.truncate(len);
                f.uv.truncate(len);
                f.c.truncate(len);
            }
            none()
        }
        "SetFaceNormals" | "SetFaceUVs" | "SetFaceColors" => {
            let (kind, which) = match name {
                "SetFaceNormals" => (K_NORMAL, 0),
                "SetFaceUVs" => (K_UV, 1),
                _ => (K_COLOR, 2),
            };
            let fid = m.check(id1, K_FACE)?;
            let Value::Table(t) = &a2 else {
                return Err(rt_err("EditableMesh function: second argument should be a table"));
            };
            let need = m.faces.get(fid).expect("checked").v.len();
            let len = t.raw_len();
            if len != need {
                return Err(rt_err("Number of attributes provided does not match face"));
            }
            for i in 1..=len {
                let raw: Value = t.raw_get(i)?;
                let id = loose_id(&raw);
                let checked = m.check(id, kind)?;
                let f = m.faces.get_mut(fid).expect("checked");
                corner_list_mut(f, which)[i - 1] = checked;
            }
            none()
        }
        "GetVertexFaces" => {
            if args.len() != 2 {
                return Err(rt_err("EditableMesh function: expects 1 argument"));
            }
            if !matches!(a1, Value::Integer(_) | Value::Number(_)) {
                return Err(rt_err(format!("invalid argument #2 to '{name}' (int64 expected, got {})", a1.type_name())));
            }
            let v = m.check(id1, K_VERTEX)?;
            one(list(lua, m.vertex_faces_lifo(v, true))?)
        }
        "GetAdjacentVertices" => {
            let v = m.check(id1, K_VERTEX)?;
            let mut out: Vec<u64> = Vec::new();
            for (_, f) in m.faces.iter() {
                let n = f.v.len();
                for k in 0..n {
                    if f.v[k] == v {
                        for x in [f.v[(k + n - 1) % n], f.v[(k + 1) % n]] {
                            if x != v && !out.contains(&x) {
                                out.push(x);
                            }
                        }
                    }
                }
            }
            one(list(lua, out)?)
        }
        "GetAdjacentFaces" => {
            let fid = m.check(id1, K_FACE)?;
            let f = m.faces.get(fid).expect("checked");
            let edges = |f: &Face| -> Vec<(u64, u64)> {
                let n = f.v.len();
                (0..n).map(|k| (f.v[k], f.v[(k + 1) % n])).collect()
            };
            let mine = edges(f);
            let out: Vec<u64> = m
                .faces
                .iter()
                .filter(|(id, g)| *id != fid && edges(g).iter().any(|(a, b)| mine.contains(&(*b, *a))))
                .map(|(id, _)| id)
                .collect();
            one(list(lua, out)?)
        }
        "GetCenter" => one(v3v(lua, m.bounds().map(|(lo, hi)| (lo + hi) * 0.5).unwrap_or(Vec3::ZERO))?),
        "GetSize" => one(v3v(lua, m.bounds().map(|(lo, hi)| hi - lo).unwrap_or(Vec3::ZERO))?),
        "RaycastLocal" => {
            let o = v3(&a1).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let d = v3(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            let mut best: Option<(f32, u64, Vec3, [u64; 3])> = None;
            for (fid, f, k) in m.query_tris() {
                let (Some(p0), Some(p1), Some(p2)) = (m.pos(f.v[k[0]]), m.pos(f.v[k[1]]), m.pos(f.v[k[2]])) else { continue };
                if let Some((t, bary)) = ray_tri(o, d, [p0, p1, p2]) {
                    if best.is_none_or(|b| t < b.0) {
                        best = Some((t, fid, bary, [f.v[k[0]], f.v[k[1]], f.v[k[2]]]));
                    }
                }
            }
            match best {
                None => none(),
                Some((t, f, b, vs)) => Ok(MultiValue::from_iter([
                    Value::Number(f as f64),
                    v3v(lua, o + d * t)?,
                    v3v(lua, b)?,
                    Value::Number(vs[0] as f64),
                    Value::Number(vs[1] as f64),
                    Value::Number(vs[2] as f64),
                ])),
            }
        }
        "FindClosestPointOnSurface" => {
            let p = v3(&a1).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let mut best: Option<(f32, u64, Vec3, Vec3, [u64; 3])> = None;
            for (fid, f, k) in m.query_tris() {
                let (Some(q0), Some(q1), Some(q2)) = (m.pos(f.v[k[0]]), m.pos(f.v[k[1]]), m.pos(f.v[k[2]])) else { continue };
                let (c, bary) = Mesh::closest_on_tri(p, q0, q1, q2);
                let d = c.distance_squared(p);
                if best.is_none_or(|b| d < b.0) {
                    best = Some((d, fid, c, bary, [f.v[k[0]], f.v[k[1]], f.v[k[2]]]));
                }
            }
            match best {
                None => return Err(rt_err("EditableMesh Error: Empty Result")),
                Some((_, f, c, b, vs)) => Ok(MultiValue::from_iter([
                    Value::Number(f as f64),
                    v3v(lua, c)?,
                    v3v(lua, b)?,
                    Value::Number(vs[0] as f64),
                    Value::Number(vs[1] as f64),
                    Value::Number(vs[2] as f64),
                ])),
            }
        }
        "FindClosestVertex" => {
            let p = v3(&a1).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let best = m.verts.iter().map(|(id, v)| (id, v.p.distance_squared(p))).min_by(|a, b| a.1.total_cmp(&b.1));
            one(Value::Number(best.map(|b| b.0).unwrap_or(0) as f64))
        }
        "FindVerticesWithinSphere" => {
            let r = num(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))? as f32;
            let c = v3(&a1).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let reach = r * r;
            one(list(lua, m.verts.iter().filter(|(_, v)| v.p.distance_squared(c) <= reach).map(|(i, _)| i))?)
        }
        "BatchAdd" => {
            check_fixed(m)?;
            let kind = mesh_attr_kind(&a1)?;
            let t = table_arg(&a2, name, 2)?;
            let vals: Vec<Value> = t.sequence_values::<Value>().filter_map(Result::ok).collect();
            let mut out = Vec::with_capacity(vals.len());
            for v in &vals {
                let id = match kind {
                    K_VERTEX => m.add_vertex(v3(v).ok_or_else(|| rt_err("BatchAdd: Vector3 expected"))?),
                    K_NORMAL => m.add_normal(v3(v)),
                    K_UV => m.add_uv(v2(v).ok_or_else(|| rt_err("BatchAdd: Vector2 expected"))?),
                    K_COLOR => m.add_color(ud::<LColor3>(v).map(|c| c.0).ok_or_else(|| rt_err("BatchAdd: Color3 expected"))?, 1.0),
                    _ => {
                        let vs = ids_of(v);
                        if vs.len() != 3 && vs.len() != 4 {
                            return Err(rt_err(format!(
                                "AddFace called with {} vertices, currently only supports 3 or 4 vertices",
                                vs.len()
                            )));
                        }
                        let mut ok = Vec::new();
                        for x in vs {
                            ok.push(m.check(x, K_VERTEX)?);
                        }
                        m.add_face(&ok)?
                    }
                };
                out.push(id);
            }
            one(list(lua, out)?)
        }
        "BatchSetValues" => {
            if args.len() != 3 {
                return Err(rt_err("BatchSetValues: expects 2 arguments (ids, values)"));
            }
            if !matches!(a1, Value::Table(_)) {
                return Err(rt_err("BatchSetValues: ids must be an array"));
            }
            if !matches!(a2, Value::Table(_)) {
                return Err(rt_err("BatchSetValues: values must be an array"));
            }
            let ids = ids_of(&a1);
            let vals: Vec<Value> = match &a2 {
                Value::Table(t) => t.clone().sequence_values::<Value>().filter_map(Result::ok).collect(),
                _ => Vec::new(),
            };
            if ids.len() != vals.len() {
                return Err(rt_err("Number of ids and values must match"));
            }
            for (id, v) in ids.iter().zip(&vals) {
                let kind = parse(*id).map(|p| p.0).unwrap_or(0);
                let id = m.check(*id, if kind == 0 { K_VERTEX } else { kind })?;
                match kind {
                    K_VERTEX => m.verts.get_mut(id).expect("checked").p = v3(v).ok_or_else(|| rt_err("Vector3 expected"))?,
                    K_NORMAL => *m.normals.get_mut(id).expect("checked") = Normal { v: v3(v).ok_or_else(|| rt_err("Vector3 expected"))?, auto: false },
                    K_UV => *m.uvs.get_mut(id).expect("checked") = v2(v).ok_or_else(|| rt_err("Vector2 expected"))?,
                    K_COLOR => m.colors.get_mut(id).expect("checked").0 = ud::<LColor3>(v).ok_or_else(|| rt_err("Color3 expected"))?.0,
                    _ => {
                        let vs = ids_of(v);
                        let mut ok = Vec::new();
                        for x in vs {
                            ok.push(m.check(x, K_VERTEX)?);
                        }
                        m.faces.get_mut(id).expect("checked").v = ok;
                    }
                }
            }
            none()
        }
        "BatchGetValues" => {
            if args.len() != 2 {
                return Err(rt_err("BatchGetValues: expects 1 argument (ids)"));
            }
            if !matches!(a1, Value::Table(_)) {
                return Err(rt_err("BatchGetValues: ids must be an array"));
            }
            let ids = ids_of(&a1);
            let t = lua.create_table()?;
            for (i, id) in ids.iter().enumerate() {
                let kind = parse(*id).map(|p| p.0).unwrap_or(0);
                let id = m.check(*id, if kind == 0 { K_VERTEX } else { kind })?;
                let v = match kind {
                    K_VERTEX => v3v(lua, m.pos(id).unwrap_or(Vec3::ZERO))?,
                    K_NORMAL => v3v(lua, m.normal_value(id).unwrap_or(Vec3::ZERO))?,
                    K_UV => v2v(lua, *m.uvs.get(id).expect("checked"))?,
                    K_COLOR => colv(lua, m.colors.get(id).expect("checked").0)?,
                    K_FACE => list(lua, m.faces.get(id).expect("checked").v.clone())?,
                    _ => Value::Nil,
                };
                t.raw_set(i + 1, v)?;
            }
            one(Value::Table(t))
        }
        "BatchGetVertexAttributes" => {
            const METHOD: &str = "BatchGetVertexAttributes";
            if args.len() != 3 {
                return Err(rt_err(format!("{METHOD}: expects 2 arguments (attr, vertexIds)")));
            }
            let kind = mesh_attr_kind(&a1)?;
            if kind == K_VERTEX {
                return Err(rt_err(format!("{METHOD}: Enum.MeshAttribute.Vertex is not supported")));
            }
            let Value::Table(arr) = &a2 else {
                return Err(rt_err(format!("{METHOD}: ids must be an array")));
            };
            let t = lua.create_table()?;
            for i in 1..=arr.raw_len() {
                let raw: Value = arr.raw_get(i)?;
                let v_num = elem_id_num(&raw, METHOD, "id", i)?;
                let v = m.check(v_num, K_VERTEX)?;
                let x = match attr_slot(kind) {
                    Some(w) => list(lua, m.vertex_corners(v, w))?,
                    None => list(lua, m.vertex_faces_lifo(v, true))?,
                };
                t.raw_set(i, x)?;
            }
            one(Value::Table(t))
        }
        "BatchGetFaceAttributes" => {
            const METHOD: &str = "BatchGetFaceAttributes";
            if args.len() != 3 {
                return Err(rt_err(format!("{METHOD}: expects 2 arguments (attr, faceIds)")));
            }
            let kind = mesh_attr_kind(&a1)?;
            if kind == K_FACE {
                return Err(rt_err(format!("{METHOD}: Enum.MeshAttribute.Face is not supported")));
            }
            let Value::Table(arr) = &a2 else {
                return Err(rt_err(format!("{METHOD}: ids must be an array")));
            };
            let t = lua.create_table()?;
            for i in 1..=arr.raw_len() {
                let raw: Value = arr.raw_get(i)?;
                let f_num = elem_id_num(&raw, METHOD, "id", i)?;
                let f = m.face(f_num)?;
                let l = match attr_slot(kind) {
                    Some(w) => corner_list(f, w).clone(),
                    None => f.v.clone(),
                };
                t.raw_set(i, list(lua, l)?)?;
            }
            one(Value::Table(t))
        }
        "BatchGetVertexFaceAttributes" => {
            const METHOD: &str = "BatchGetVertexFaceAttributes";
            if args.len() != 4 {
                return Err(rt_err(format!("{METHOD}: expects 3 arguments (attr, vertexIds, faceIds)")));
            }
            let kind = mesh_attr_kind(&a1)?;
            if kind == K_VERTEX {
                return Err(rt_err(format!("{METHOD}: Enum.MeshAttribute.Vertex is not supported")));
            }
            if kind == K_FACE {
                return Err(rt_err(format!("{METHOD}: Enum.MeshAttribute.Face is not supported")));
            }
            let Value::Table(vt) = &a2 else {
                return Err(rt_err(format!("{METHOD}: vertexIds must be an array")));
            };
            let Value::Table(ft) = &a3 else {
                return Err(rt_err(format!("{METHOD}: faceIds must be an array")));
            };
            let n = vt.raw_len();
            if n != ft.raw_len() {
                return Err(rt_err(format!("{METHOD}: vertexIds and faceIds arrays must be the same length")));
            }
            let mut out = Vec::with_capacity(n);
            for i in 1..=n {
                let vr: Value = vt.raw_get(i)?;
                let fr: Value = ft.raw_get(i)?;
                let v = elem_id_num(&vr, METHOD, "vertexId", i)?;
                let f = elem_id_num(&fr, METHOD, "faceId", i)?;
                let (fid, k) = m.pair_corner(METHOD, i, v, f)?;
                let face = m.faces.get(fid).expect("checked");
                out.push(match attr_slot(kind) {
                    Some(w) => corner_list(face, w)[k],
                    None => face.v[k],
                });
            }
            one(list(lua, out)?)
        }
        "BatchSetFaceAttributes" => {
            const METHOD: &str = "BatchSetFaceAttributes";
            if args.len() != 3 {
                return Err(rt_err(format!("{METHOD}: expects 2 arguments (faceIds, attributeIdArrays)")));
            }
            let Value::Table(ft) = &a1 else {
                return Err(rt_err(format!("{METHOD}: faceIds must be an array")));
            };
            let Value::Table(at) = &a2 else {
                return Err(rt_err(format!("{METHOD}: attributeIdArrays must be an array of arrays")));
            };
            let n = ft.raw_len();
            if n != at.raw_len() {
                return Err(rt_err(format!("{METHOD}: faceIds and attributeIdArrays must be the same length")));
            }
            if n == 0 {
                return Ok(Some(MultiValue::new()));
            }
            let first_arr: Value = at.raw_get(1)?;
            let Value::Table(first_t) = first_arr else {
                return Err(rt_err(format!("{METHOD}: element 1 of attributeIdArrays is not an array")));
            };
            let kind = if first_t.raw_len() > 0 {
                let first_v: Value = first_t.raw_get(1)?;
                let id0 = elem_id_num(&first_v, METHOD, "attributeId", 1)
                    .map_err(|_| rt_err(format!("{METHOD}: attributeId at face 1 corner 1 is not a number")))?;
                parse(id0).map(|p| p.0).unwrap_or(0)
            } else {
                0
            };
            if !matches!(kind, K_VERTEX | K_NORMAL | K_COLOR | K_UV) {
                return Err(rt_err(format!("{METHOD}: unsupported attribute ID type")));
            }
            for i in 1..=n {
                let fr: Value = ft.raw_get(i)?;
                let f_num = elem_id_num(&fr, METHOD, "faceId", i)?;
                let fid = m.check(f_num, K_FACE)?;
                let arr_v: Value = at.raw_get(i)?;
                let Value::Table(inner) = arr_v else {
                    return Err(rt_err(format!("{METHOD}: element {i} of attributeIdArrays is not an array")));
                };
                let corners = m.faces.get(fid).expect("checked").v.len();
                let ilen = inner.raw_len();
                if ilen != corners {
                    return Err(rt_err(format!("{METHOD}: inner array at index {i} has {ilen} elements but face has {corners} corners")));
                }
                if kind == K_VERTEX {
                    let mut ok = Vec::with_capacity(corners);
                    for c in 1..=corners {
                        let cv: Value = inner.raw_get(c)?;
                        let id = elem_id_num(&cv, METHOD, "attributeId", c)
                            .map_err(|_| rt_err(format!("{METHOD}: attributeId at face {i} corner {c} is not a number")))?;
                        ok.push(m.check(id, K_VERTEX)?);
                    }
                    m.faces.get_mut(fid).expect("checked").v = ok;
                } else {
                    let w = attr_slot(kind).unwrap();
                    for c in 1..=corners {
                        let cv: Value = inner.raw_get(c)?;
                        let id = elem_id_num(&cv, METHOD, "attributeId", c)
                            .map_err(|_| rt_err(format!("{METHOD}: attributeId at face {i} corner {c} is not a number")))?;
                        let checked = m.check(id, kind)?;
                        corner_list_mut(m.faces.get_mut(fid).expect("checked"), w)[c - 1] = checked;
                    }
                }
            }
            none()
        }
        "BatchSetVertexFaceAttributes" => {
            const METHOD: &str = "BatchSetVertexFaceAttributes";
            if args.len() != 4 {
                return Err(rt_err(format!("{METHOD}: expects 3 arguments (vertexIds, faceIds, attributeIds)")));
            }
            let Value::Table(vt) = &a1 else {
                return Err(rt_err(format!("{METHOD}: vertexIds must be an array")));
            };
            let n = vt.raw_len();
            let Value::Table(ft) = &a2 else {
                return Err(rt_err(format!("{METHOD}: faceIds must be an array the same size as vertexIds")));
            };
            if ft.raw_len() != n {
                return Err(rt_err(format!("{METHOD}: faceIds must be an array the same size as vertexIds")));
            }
            let Value::Table(xt) = &a3 else {
                return Err(rt_err(format!("{METHOD}: attributeIds must be an array the same size as vertexIds")));
            };
            if xt.raw_len() != n {
                return Err(rt_err(format!("{METHOD}: attributeIds must be an array the same size as vertexIds")));
            }
            if n == 0 {
                return Ok(Some(MultiValue::new()));
            }
            let first_x: Value = xt.raw_get(1)?;
            let x0 = elem_id_num(&first_x, METHOD, "attributeId", 1)?;
            let kind = if x0 >= 0.0 { ((x0 as u64) >> 32) % 8 } else { 0 };
            if !matches!(kind, K_NORMAL | K_COLOR | K_UV) {
                return Err(rt_err(format!("{METHOD}: unsupported attribute ID type {kind}")));
            }
            let which = attr_slot(kind).unwrap();
            for i in 1..=n {
                let vr: Value = vt.raw_get(i)?;
                let fr: Value = ft.raw_get(i)?;
                let xr: Value = xt.raw_get(i)?;
                let v = elem_id_num(&vr, METHOD, "vertexId", i)?;
                let f = elem_id_num(&fr, METHOD, "faceId", i)?;
                let x = elem_id_num(&xr, METHOD, "attributeId", i)?;
                let (fid, k) = m.pair_corner(METHOD, i, v, f)?;
                let checked = m.check(x, kind)?;
                corner_list_mut(m.faces.get_mut(fid).expect("checked"), which)[k] = checked;
            }
            none()
        }
        "GetVertexFaceNormal" | "GetVertexFaceUV" | "GetVertexFaceColor" => {
            let (fid, k) = m.corner(id1, idv(&a2))?;
            let w = match name {
                "GetVertexFaceNormal" => 0,
                "GetVertexFaceUV" => 1,
                _ => 2,
            };
            one(Value::Number(corner_list(m.faces.get(fid).expect("checked"), w)[k] as f64))
        }
        "SetVertexFaceNormal" | "SetVertexFaceUV" | "SetVertexFaceColor" => {
            let (fid, k) = m.corner(id1, idv(&a2))?;
            let (w, kind) = match name {
                "SetVertexFaceNormal" => (0, K_NORMAL),
                "SetVertexFaceUV" => (1, K_UV),
                _ => (2, K_COLOR),
            };
            let x = m.check(idv(&a3), kind)?;
            corner_list_mut(m.faces.get_mut(fid).expect("checked"), w)[k] = x;
            none()
        }
        "GetVertexNormals" | "GetVertexUVs" | "GetVertexColors" => {
            if args.len() != 2 {
                return Err(rt_err("EditableMesh function: expects 1 argument"));
            }
            if !matches!(a1, Value::Integer(_) | Value::Number(_)) {
                return Err(rt_err(format!("invalid argument #2 to '{name}' (int64 expected, got {})", a1.type_name())));
            }
            let v = m.check(id1, K_VERTEX)?;
            let w = match name {
                "GetVertexNormals" => 0,
                "GetVertexUVs" => 1,
                _ => 2,
            };
            one(list(lua, m.vertex_corners(v, w))?)
        }
        "GetFacesWithColor" | "GetFacesWithNormal" | "GetFacesWithUV" | "GetVerticesWithColor"
        | "GetVerticesWithNormal" | "GetVerticesWithUV" => {
            if args.len() != 2 {
                return Err(rt_err("EditableMesh function: expects 1 argument"));
            }
            let raw = luau_int64_arg(&a1, 2, Some(name))? as f64;
            let kind = if name.ends_with("Color") {
                K_COLOR
            } else if name.ends_with("Normal") {
                K_NORMAL
            } else {
                K_UV
            };
            let id = m.check(raw, kind)?;
            let corners = m.attr_corners_lifo(id);
            let out: Vec<u64> = corners
                .into_iter()
                .map(|(f, v)| if name.starts_with("GetFaces") { f } else { v })
                .collect();
            one(list(lua, out)?)
        }
        "GetFacesWithAttribute" | "GetVerticesWithAttribute" => {
            let want_faces = name == "GetFacesWithAttribute";
            if args.len() < 2 || a1.is_nil() {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            if !matches!(a1, Value::Integer(_) | Value::Number(_)) {
                let kind_name = match &a1 {
                    Value::Table(t) if t.raw_len() > 0 => "Array",
                    Value::Table(_) => "Dictionary",
                    Value::Boolean(_) => "bool",
                    Value::String(_) => "string",
                    _ => a1.type_name(),
                };
                return Err(rt_err(format!("Unable to cast {kind_name} to int64")));
            }
            let raw = luau_int64_arg(&a1, 2, Some(name))? as f64;
            let kind = parse(raw).map(|p| p.0).unwrap_or(0);
            let mut out: Vec<u64> = Vec::new();
            let mut push = |id: u64| {
                if !out.contains(&id) {
                    out.push(id);
                }
            };
            match kind {
                K_VERTEX => {
                    let v = m.check(raw, K_VERTEX)?;
                    if want_faces {
                        for fid in m.vertex_faces_lifo(v, false) {
                            push(fid);
                        }
                    } else if !m.vertex_faces_lifo(v, false).is_empty() {
                        push(v);
                    }
                }
                K_FACE if !want_faces => {
                    let fid = m.check(raw, K_FACE)?;
                    for &v in &m.faces.get(fid).expect("checked").v {
                        push(v);
                    }
                }
                K_NORMAL | K_COLOR | K_UV => {
                    let id = m.check(raw, kind)?;
                    let corners = m.attr_corners_lifo(id);
                    if want_faces {
                        if let Some(&(first_f, first_v)) = corners.first() {
                            push(first_f);
                            for fid in m.vertex_faces_lifo(first_v, false) {
                                push(fid);
                            }
                        }
                    } else {
                        let mut vs: Vec<u64> = corners.into_iter().map(|(_, v)| v).collect();
                        vs.sort_unstable();
                        vs.dedup();
                        for v in vs {
                            push(v);
                        }
                    }
                }
                _ => return Err(rt_err("Invalid attribute type index used")),
            }
            one(list(lua, out)?)
        }
        "IdDebugString" => {
            let id: i64 = match &a1 {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                Value::Integer(n) => *n,
                Value::Number(n) => n.round() as i64,
                Value::String(s) => s
                    .to_str()
                    .ok()
                    .and_then(|st| st.trim().parse::<f64>().ok())
                    .map(|n| n.round() as i64)
                    .ok_or_else(|| rt_err("Unable to cast string to int64"))?,
                other => return Err(rt_err(format!("Unable to cast {} to int64", lua_type_name(other)))),
            };
            let s = if id == 0 || id == i64::MIN {
                "Invalid".to_string()
            } else {
                let u = id as u64;
                let low = (u & 0xffff_ffff) as u32;
                let high = (u >> 32) as u32;
                let kind = (high % 8) as u64;
                let gen = high / 8;
                let letter = match kind {
                    0 => "?",
                    1 => "v",
                    2 => "n",
                    3 => "c",
                    4 => "u",
                    5 => "f",
                    6 => "b",
                    _ => "",
                };
                if gen != 0 {
                    format!("{letter}{low},{}", (gen.wrapping_add(1)) & 0x1fff_ffff)
                } else {
                    format!("{letter}{low}")
                }
            };
            one(Value::String(lua.create_string(&s)?))
        }
        "MergeVertices" => {
            // Adapted from `roblox-engine-emulator` `src/meshes.rs::merge_vertices`.
            let tol = match &a1 {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                Value::Number(n) => *n as f32,
                Value::Integer(n) => *n as f32,
                Value::Boolean(b) => if *b { 1.0 } else { 0.0 },
                Value::String(s) => s
                    .to_str()
                    .ok()
                    .and_then(|st| st.trim().parse::<f32>().ok())
                    .ok_or_else(|| rt_err("Unable to cast string to float"))?,
                other => return Err(rt_err(format!("Unable to cast {} to float", lua_type_name(other)))),
            };
            let reach = tol * tol;
            // Slot order: lower slot index first.
            let mut vs: Vec<(usize, u64, Vec3)> = m
                .verts
                .items
                .iter()
                .enumerate()
                .filter_map(|(s, v)| v.as_ref().map(|v| (s, mk(K_VERTEX, s, m.verts.gens[s]), v.p)))
                .collect();
            vs.sort_unstable_by_key(|(s, _, _)| *s);
            let mut targets: Vec<(u64, u64)> = Vec::new();
            for i in 0..vs.len() {
                let (_, a, pa) = vs[i];
                for &(_, b, pb) in &vs[..i] {
                    if pa.distance_squared(pb) <= reach {
                        targets.push((a, b));
                        break;
                    }
                }
            }
            let lookup: HashMap<u64, u64> = targets.iter().copied().collect();
            for s in m.faces.order.clone() {
                if let Some(f) = m.faces.items[s as usize].as_mut() {
                    for v in f.v.iter_mut() {
                        if let Some(&t) = lookup.get(v) {
                            *v = t;
                        }
                    }
                }
            }
            let mut taken: HashMap<u64, usize> = HashMap::new();
            for &(_, to) in &targets {
                *taken.entry(to).or_insert(0) += 1;
            }
            let t = lua.create_table()?;
            for (from, to) in targets {
                if taken.get(&to).copied().unwrap_or(0) >= 2 {
                    t.raw_set(format!("{from}"), to as f64)?;
                }
            }
            one(Value::Table(t))
        }
        "Triangulate" => {
            for fid in m.faces.ids() {
                let f = m.faces.get(fid).expect("listed").clone();
                if f.v.len() != 4 {
                    continue;
                }
                let p = |i: usize| m.pos(f.v[i]).unwrap_or(Vec3::ZERO);
                let (k1, k2) = if second_diagonal([p(0), p(1), p(2), p(3)]) {
                    ([1, 2, 3], [3, 0, 1])
                } else {
                    ([0, 1, 2], [2, 3, 0])
                };
                let pick = |l: &Vec<u64>, k: [usize; 3]| k.iter().map(|&i| l[i]).collect::<Vec<_>>();
                let tri = |k: [usize; 3]| Face { v: pick(&f.v, k), n: pick(&f.n, k), uv: pick(&f.uv, k), c: pick(&f.c, k) };
                m.faces.remove(fid);
                m.faces.add(tri(k1));
                m.faces.add(tri(k2));
            }
            none()
        }
        // ---------------------------------------------------------- bones
        "AddBone" => {
            let t = match &a1 {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                Value::Table(t) => t.clone(),
                other => {
                    return Err(rt_err(format!(
                        "Unable to cast {} to Dictionary",
                        crate::runtime::ext::cast_type_name(other)
                    )));
                }
            };
            for pair in t.clone().pairs::<Value, Value>() {
                let (k, _) = pair?;
                let k = match &k {
                    Value::String(s) => s.to_str()?.to_string(),
                    other => format!("{other:?}"),
                };
                if !matches!(k.as_str(), "Name" | "CFrame" | "Virtual" | "ParentId") {
                    return Err(rt_err(format!("Unexpected entry in table: {k}")));
                }
            }
            let name_raw = match t.get::<Value>("Name")? {
                Value::Nil => return Err(rt_err("Missing bone Name value")),
                Value::String(s) => s.as_bytes().to_vec(),
                _ => return Err(rt_err("Variant cast failed")),
            };
            let name_bytes = name_raw.split(|&b| b == 0).next().unwrap_or(&[]);
            let name = String::from_utf8_lossy(name_bytes).into_owned();
            let cframe = match t.get::<Value>("CFrame")? {
                Value::Nil => return Err(rt_err("Missing bone CFrame value")),
                v => cf(&v).ok_or_else(|| rt_err("Variant cast failed"))?,
            };
            let virt = match t.get::<Value>("Virtual")? {
                Value::Nil => return Err(rt_err("Missing bone Virtual value")),
                Value::Boolean(b) => b,
                _ => return Err(rt_err("Variant cast failed")),
            };
            let parent = match t.get::<Value>("ParentId")? {
                Value::Nil => 0,
                v => m.check(idv(&v), K_BONE)?,
            };
            if name.is_empty() {
                return Err(rt_err("EditableMesh Error: Bone name missing"));
            }
            if name.len() > 100 {
                return Err(rt_err("EditableMesh Error: Bone name too long"));
            }
            if m.bones.iter().any(|(_, b)| b.name == name) {
                return Err(rt_err("EditableMesh Error: Bone name already exists in the mesh"));
            }
            one(Value::Number(m.bones.add(Bone { name, cf: cframe, parent, virt }) as f64))
        }
        "RemoveBone" => {
            let b = m.check(id1, K_BONE)?;
            m.bones.remove(b);
            for s in m.bones.order.clone() {
                if let Some(x) = m.bones.items[s as usize].as_mut() {
                    if x.parent == b {
                        x.parent = 0;
                    }
                }
            }
            for s in m.verts.order.clone() {
                if let Some(v) = m.verts.items[s as usize].as_mut() {
                    if let Some(i) = v.bones.iter().position(|x| *x == b) {
                        v.bones.remove(i);
                        if i < v.weights.len() {
                            v.weights.remove(i);
                        }
                    }
                }
            }
            for pose in m.facs.values_mut() {
                pose.retain(|(x, _)| *x != b);
            }
            for (_, pose) in m.correctives.iter_mut() {
                pose.retain(|(x, _)| *x != b);
            }
            none()
        }
        "GetBoneByName" => {
            let s = match &a1 {
                Value::String(s) => s.to_str()?.to_string(),
                _ => return Err(rt_err("Argument 1 missing or nil")),
            };
            let b = m.bones.iter().find(|(_, b)| b.name == s).map(|(i, _)| i);
            one(Value::Number(b.ok_or_else(|| rt_err(format!("No bone named \"{s}\"")))? as f64))
        }
        "GetBoneCFrame" => one(cfv(lua, m.bone(id1)?.cf)?),
        "GetBoneIsVirtual" => one(Value::Boolean(m.bone(id1)?.virt)),
        "GetBoneName" => one(Value::String(lua.create_string(&m.bone(id1)?.name)?)),
        "GetBoneParent" => one(Value::Number(m.bone(id1)?.parent as f64)),
        "SetBoneCFrame" => {
            let b = m.check(id1, K_BONE)?;
            let x = cf(&a2).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            m.bones.get_mut(b).expect("checked").cf = x;
            none()
        }
        "SetBoneIsVirtual" => {
            let b = m.check(id1, K_BONE)?;
            let v = !matches!(a2, Value::Nil | Value::Boolean(false));
            m.bones.get_mut(b).expect("checked").virt = v;
            none()
        }
        "SetBoneName" => {
            let b = m.check(id1, K_BONE)?;
            let raw = match &a2 {
                Value::Nil => return Err(rt_err("Argument 2 missing or nil")),
                Value::String(s) => s.as_bytes().to_vec(),
                other => {
                    return Err(rt_err(format!(
                        "Unable to cast {} to string",
                        crate::runtime::ext::cast_type_name(other)
                    )));
                }
            };
            let bytes = raw.split(|&c| c == 0).next().unwrap_or(&[]);
            let s = String::from_utf8_lossy(bytes).into_owned();
            if s.is_empty() {
                return Err(rt_err("EditableMesh Error: Bone name missing"));
            }
            if s.len() > 100 {
                return Err(rt_err("EditableMesh Error: Bone name too long"));
            }
            if m.bones.iter().any(|(id, bone)| id != b && bone.name == s) {
                return Err(rt_err("EditableMesh Error: Bone name already exists in the mesh"));
            }
            m.bones.get_mut(b).expect("checked").name = s;
            none()
        }
        "SetBoneParent" => {
            let b = m.check(id1, K_BONE)?;
            let p = idv(&a2);
            let p = if p == 0.0 { 0 } else { m.check(p, K_BONE)? };
            // A bone can't become its own ancestor.
            let mut at = p;
            while at != 0 {
                if at == b {
                    return Err(rt_err("EditableMesh Error: Invalid bone parent"));
                }
                at = m.bones.get(at).map(|x| x.parent).unwrap_or(0);
            }
            m.bones.get_mut(b).expect("checked").parent = p;
            none()
        }
        "GetVertexBones" => {
            let v = m.check(id1, K_VERTEX)?;
            one(list(lua, m.verts.get(v).expect("checked").bones.clone())?)
        }
        "GetVertexBoneWeights" => {
            let v = m.check(id1, K_VERTEX)?;
            let t = lua.create_table()?;
            for (i, w) in m.verts.get(v).expect("checked").weights.iter().enumerate() {
                t.raw_set(i + 1, (*w as f32 / 255.0) as f64)?;
            }
            one(Value::Table(t))
        }
        "SetVertexBones" => {
            let v = m.check(id1, K_VERTEX)?;
            let mut ok = Vec::new();
            for b in ids_of(&a2) {
                ok.push(m.check(b, K_BONE)?);
            }
            let x = m.verts.get_mut(v).expect("checked");
            x.weights.resize(ok.len(), 0);
            x.bones = ok;
            none()
        }
        "SetVertexBoneWeights" => {
            let v = m.check(id1, K_VERTEX)?;
            let ws: Vec<f64> = match &a2 {
                Value::Table(t) => t.clone().sequence_values::<f64>().filter_map(Result::ok).collect(),
                _ => Vec::new(),
            };
            let x = m.verts.get_mut(v).expect("checked");
            if ws.len() != x.bones.len() {
                return Err(rt_err("Number of bone weights provided does not match number of bone ids"));
            }
            x.weights = ws.iter().map(|w| (w.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
            none()
        }
        // ----------------------------------------------------------- FACS
        "GetFacsPoses" => {
            let t = lua.create_table()?;
            for (i, a) in m.facs.iter().filter(|(_, p)| !p.is_empty()).map(|(a, _)| *a).enumerate() {
                t.raw_set(i + 1, facs_value(lua, a)?)?;
            }
            one(Value::Table(t))
        }
        "GetFacsPose" => {
            let a = facs_arg(&a1)?;
            let pose = m.facs.get(&a).cloned().unwrap_or_default();
            pose_out(lua, &pose)
        }
        "SetFacsPose" => {
            if m.fixed {
                return Err(rt_err("EditableMesh is fixed-size, adding or removing elements is not allowed in-experience"));
            }
            let a = facs_arg(&a1)?;
            let pose = pose_in(m, &a2, &a3)?;
            if pose.is_empty() {
                m.facs.remove(&a);
            } else {
                m.facs.insert(a, pose);
            }
            none()
        }
        "SetFacsBonePose" => {
            if m.fixed {
                return Err(rt_err("EditableMesh is fixed-size, adding or removing elements is not allowed in-experience"));
            }
            let a = facs_arg(&a1)?;
            let b = m.check(idv(&a2), K_BONE)?;
            m.check_virtual(b)?;
            let x = match &a3 {
                Value::Nil => return Err(rt_err("Argument 3 missing or nil")),
                other => cf(other).ok_or_else(|| {
                    rt_err(format!(
                        "Unable to cast {} to CoordinateFrame",
                        crate::runtime::ext::cast_type_name(other)
                    ))
                })?,
            };
            let pose = m.facs.entry(a).or_default();
            let is_id = x.pos.length_squared() == 0.0
                && (x.rot.x_axis - Vec3::X).length_squared() < 1e-12
                && (x.rot.y_axis - Vec3::Y).length_squared() < 1e-12
                && (x.rot.z_axis - Vec3::Z).length_squared() < 1e-12;
            if is_id {
                pose.retain(|(y, _)| *y != b);
                if pose.is_empty() {
                    m.facs.remove(&a);
                }
            } else {
                match pose.iter_mut().find(|(y, _)| *y == b) {
                    Some(p) => p.1 = x,
                    None => {
                        pose.push((b, x));
                        pose.sort_by_key(|(id, _)| *id);
                    }
                }
            }
            none()
        }
        "GetFacsCorrectivePoses" => {
            let t = lua.create_table()?;
            for (i, (acts, _)) in m.correctives.iter().enumerate() {
                let inner = lua.create_table()?;
                for (j, a) in acts.iter().enumerate() {
                    inner.raw_set(j + 1, facs_value(lua, *a)?)?;
                }
                t.raw_set(i + 1, inner)?;
            }
            one(Value::Table(t))
        }
        "GetFacsCorrectivePose" => {
            let acts = corrective_key(&a1)?;
            let pose = m.correctives.iter().find(|(k, _)| *k == acts).map(|(_, p)| p.clone()).unwrap_or_default();
            pose_out(lua, &pose)
        }
        "SetFacsCorrectivePose" => {
            if m.fixed {
                return Err(rt_err("EditableMesh is fixed-size, adding or removing elements is not allowed in-experience"));
            }
            let acts = corrective_key(&a1)?;
            let pose = pose_in(m, &a2, &a3)?;
            if pose.is_empty() {
                m.correctives.retain(|(k, _)| k != &acts);
            } else {
                match m.correctives.iter_mut().find(|(k, _)| *k == acts) {
                    Some(c) => c.1 = pose,
                    None => m.correctives.push((acts, pose)),
                }
            }
            none()
        }
        _ => return Ok(None),
    };
    r.map(Some)
}

fn facs_arg(v: &Value) -> mlua::Result<u32> {
    if let Some(e) = enum_of(v) {
        if e.enum_type == "FacsActionUnit" {
            return Ok(e.value);
        }
        return Err(rt_err(format!("Unable to cast {} to FacsActionUnit", e.enum_type)));
    }
    match v {
        Value::Nil => Err(rt_err("Argument 1 missing or nil")),
        Value::Integer(n) if *n >= 0 && LEnumItem::from_value("FacsActionUnit", *n as u32).is_some() => Ok(*n as u32),
        Value::Number(n) if n.is_finite() => {
            let t = n.trunc();
            if t >= 0.0 && t <= u32::MAX as f64 && LEnumItem::from_value("FacsActionUnit", t as u32).is_some() {
                Ok(t as u32)
            } else {
                Err(rt_err("Unable to cast double to FacsActionUnit"))
            }
        }
        Value::Integer(_) | Value::Number(_) => Err(rt_err("Unable to cast double to FacsActionUnit")),
        Value::String(s) => {
            let name = s.to_str()?.to_string();
            rustudio_core::doc::db()
                .enums
                .get("FacsActionUnit")
                .and_then(|e| e.items.get(name.as_str()).copied())
                .ok_or_else(|| rt_err("Unable to cast string to FacsActionUnit"))
        }
        other => Err(rt_err(format!(
            "Unable to cast {} to FacsActionUnit",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn corrective_key(v: &Value) -> mlua::Result<Vec<u32>> {
    if matches!(v, Value::Nil) {
        return Err(rt_err("Argument 1 missing or nil"));
    }
    let mut acts: Vec<u32> = match v {
        Value::Table(t) => t
            .clone()
            .sequence_values::<Value>()
            .filter_map(Result::ok)
            .filter_map(|v| facs_arg(&v).ok())
            .collect(),
        _ => Vec::new(),
    };
    if !(2..=3).contains(&acts.len()) {
        return Err(rt_err("Correctives must have 2 or 3 FACS controls"));
    }
    let orig_len = acts.len();
    acts.sort_unstable();
    acts.dedup();
    if acts.len() != orig_len {
        return Err(rt_err("Unable to use actions together in a corrective"));
    }
    Ok(acts)
}

fn pose_in(m: &Mesh, bones: &Value, cframes: &Value) -> mlua::Result<Vec<(u64, Xform)>> {
    let bt = match bones {
        Value::Table(t) => t,
        other => {
            return Err(rt_err(format!(
                "Unable to cast {} to Array",
                crate::runtime::ext::cast_type_name(other)
            )));
        }
    };
    let ct = match cframes {
        Value::Table(t) => t,
        other => {
            return Err(rt_err(format!(
                "Unable to cast {} to Array",
                crate::runtime::ext::cast_type_name(other)
            )));
        }
    };
    let bs: Vec<Value> = bt.clone().sequence_values::<Value>().filter_map(Result::ok).collect();
    let cs: Vec<Value> = ct.clone().sequence_values::<Value>().filter_map(Result::ok).collect();
    if bs.len() != cs.len() {
        return Err(rt_err(format!(
            "boneIds and cframes size mismatch ({} and {})",
            bs.len(),
            cs.len()
        )));
    }
    let mut out: Vec<(u64, Xform)> = Vec::new();
    for (bv, c) in bs.into_iter().zip(cs) {
        let bid = match bv {
            Value::Integer(n) => n as f64,
            Value::Number(n) => n,
            _ => return Err(rt_err("Variant cast failed")),
        };
        let b = m.check(bid, K_BONE)?;
        m.check_virtual(b)?;
        let x = cf(&c).ok_or_else(|| rt_err("Variant cast failed"))?;
        let is_id = x.pos.length_squared() == 0.0
            && (x.rot.x_axis - Vec3::X).length_squared() < 1e-12
            && (x.rot.y_axis - Vec3::Y).length_squared() < 1e-12
            && (x.rot.z_axis - Vec3::Z).length_squared() < 1e-12;
        if is_id {
            out.retain(|(id, _)| *id != b);
        } else if let Some(entry) = out.iter_mut().find(|(id, _)| *id == b) {
            entry.1 = x;
        } else {
            out.push((b, x));
        }
    }
    out.sort_by_key(|(id, _)| *id);
    Ok(out)
}

fn pose_out(lua: &Lua, pose: &[(u64, Xform)]) -> mlua::Result<MultiValue> {
    let bs = lua.create_table()?;
    let cs = lua.create_table()?;
    for (i, (b, x)) in pose.iter().enumerate() {
        bs.raw_set(i + 1, *b as f64)?;
        cs.raw_set(i + 1, cfv(lua, *x)?)?;
    }
    Ok(MultiValue::from_iter([Value::Table(bs), Value::Table(cs)]))
}


#[cfg(test)]
mod skinned_file_tests {
    use super::*;

    /// Studio 0.747, CreateEditableMeshAsync on the probe minifig
    /// (a generated 23-bone test mesh): 23 bones in file order, roots'
    /// parent 0, none virtual, each vertex's four stored slots as they are.
    #[test]
    fn skinned_file_keeps_its_skeleton() {
        for bytes in [
            &include_bytes!("../../../checks/mesh-deform/meshes/minifig-v400.mesh")[..],
            &include_bytes!("../../../checks/mesh-deform/meshes/minifig-v600.mesh")[..],
        ] {
            let st = rustudio_core::mesh::stored(bytes).unwrap();
            let skin = rustudio_core::mesh::parse(bytes).unwrap().skin;
            let m = Mesh::from_stored(&st, skin.as_ref(), None);
            let bones = m.bones.ids();
            assert_eq!(bones.len(), 23);
            assert_eq!(bones[0], (K_BONE << 32) | 1);
            let index = |b: u64| bones.iter().position(|x| *x == b).map(|i| i + 1).unwrap_or(0);
            let parents: Vec<usize> = bones[..6].iter().map(|b| index(m.bones.get(*b).unwrap().parent)).collect();
            assert_eq!(parents, [0, 1, 2, 3, 4, 5]);
            let hips = m.bones.get(bones[1]).unwrap();
            assert_eq!((hips.name.as_str(), hips.cf.pos, hips.virt), ("Hips", Vec3::new(0.0, 2.4, 0.0), false));
            let verts = m.verts.ids();
            assert_eq!(verts.len(), 1006);
            let slots = |i: usize| {
                let v = m.verts.get(verts[i - 1]).unwrap();
                (v.bones.iter().map(|b| index(*b)).collect::<Vec<_>>(), v.weights.clone())
            };
            assert_eq!(slots(1), (vec![12, 1, 2, 1], vec![220, 20, 15, 0]));
            assert_eq!(slots(500), (vec![16, 4, 5, 1], vec![246, 5, 4, 0]));
            assert_eq!(slots(1000), (vec![22, 23, 21, 1], vec![112, 65, 65, 13]));
            assert!(m.skinned());
        }
    }

    #[test]
    fn editable_mesh_facs_serializes_and_round_trips() {
        let mut m = Mesh::default();
        let v0 = m.add_vertex(Vec3::new(0.0, 0.0, 0.0));
        let v1 = m.add_vertex(Vec3::new(1.0, 0.0, 0.0));
        let v2 = m.add_vertex(Vec3::new(0.0, 1.0, 0.0));
        m.add_face(&[v0, v1, v2]).unwrap();
        let b_jaw = m.bones.add(Bone {
            name: "Jaw".into(),
            cf: Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: glam::Mat3::IDENTITY },
            parent: 0,
            virt: true,
        });
        for v in [v0, v1, v2] {
            let x = m.verts.get_mut(v).unwrap();
            x.bones = vec![b_jaw];
            x.weights = vec![255];
        }
        let jaw_drop = rustudio_core::doc::db().enums["FacsActionUnit"].items["JawDrop"];
        let pucker = rustudio_core::doc::db().enums["FacsActionUnit"].items["Pucker"];
        let mut corr = vec![jaw_drop, pucker];
        corr.sort_unstable();
        m.facs.insert(
            jaw_drop,
            vec![(
                b_jaw,
                Xform {
                    pos: Vec3::new(0.0, -0.4, 0.0),
                    rot: glam::Mat3::from_euler(glam::EulerRot::XYZ, 20.0f32.to_radians(), 0.0, 0.0),
                },
            )],
        );
        m.correctives.push((
            corr.clone(),
            vec![(b_jaw, Xform { pos: Vec3::new(0.0, 0.1, 0.0), rot: glam::Mat3::IDENTITY })],
        ));

        let (bytes, _, _) = m.to_mesh_bytes();
        assert!(bytes.starts_with(b"version 5.00\n"));
        let facs = rustudio_core::mesh::parse_mesh_facs(&bytes).expect("v5.00 FACS block parsed");
        let posed = rustudio_core::mesh::pose(&facs, &|c| match c {
            "JawDrop" => 1.0,
            "Pucker" => 0.5,
            _ => 0.0,
        });
        assert_eq!(posed.len(), 1);
        assert_eq!(posed[0].0, "Jaw");
        assert!((posed[0].1[1] - (-0.35)).abs() < 1e-4, "expected y=-0.35, got {:?}", posed[0].1);
        assert!((posed[0].2[0] - 20.0).abs() < 1e-3, "expected rx=20 deg, got {:?}", posed[0].2);

        // Round-trip back through Mesh::from_stored keeps FACS poses, correctives, and virtual flag.
        let st = rustudio_core::mesh::stored(&bytes).unwrap();
        let skin = rustudio_core::mesh::parse(&bytes).unwrap().skin;
        let round = Mesh::from_stored(&st, skin.as_ref(), Some(&facs));
        let bid = round.bones.ids()[0];
        assert!(round.bones.get(bid).unwrap().virt);
        assert!(round.facs.contains_key(&jaw_drop));
        assert_eq!(round.correctives.len(), 1);
        assert_eq!(round.correctives[0].0, corr);
    }
}
