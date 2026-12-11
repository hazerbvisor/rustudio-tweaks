//! Skinned MeshParts: the mesh's bones and weights (mesh.rs `Skin`) driven
//! by Bone instances, as Studio 0.747 skins them (measured with marker
//! captures, checks/mesh-deform/AUDIT.md):
//! - Each mesh bone is matched by name with a Bone under the MeshPart, else
//!   under another part of its assembly (jointed: Weld, WeldConstraint,
//!   Motor6D, …; an importer's "Bones under the root part" rig). Its current
//!   frame is the Bone's TransformedWorldCFrame (CFrame × Transform up the
//!   chain); a mesh bone with no Bone follows its parent bone rigidly.
//! - Its bind frame is the mesh's own bone frame, centred like the vertices,
//!   position scaled by Size / InitialSize, rotation as is.
//! - Linear blend: each vertex moves by Σ wᵢ (currentᵢ × bindᵢ⁻¹), with the
//!   file's u8 weights / 255 NOT renormalised, blended in world space, so
//!   weight missing from 255 pulls the vertex toward the world origin.
//! Deformed on the GPU (skin_gpu.rs) when a part's bones move; a skinned
//! mesh whose bones are all at rest (and whose weights are whole) draws the
//! shared mesh untouched.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use glam::{Mat3, Vec2, Vec3, Vec4};
use rbx_dom_weak::types::{Ref, Variant};

use rustudio_core::doc::Document;
use rustudio_core::math::Xform;

/// A skinned mesh in the renderer's normalized space (unit box), with what
/// is needed to deform it.
pub struct Base {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub uvs: Vec<Vec2>,
    pub colors: Vec<Vec4>,
    pub extent: Vec3,
    pub center: Vec3,
    pub skin: rustudio_core::mesh::Skin,
    /// Unique vertices: the first corner of each, and each corner's vertex.
    pub firsts: Vec<u32>,
    pub corner_unique: Vec<u32>,
    /// The mesh's FACS rig (dynamic heads), posed by a FaceControls child.
    pub facs: Option<rustudio_core::mesh::Facs>,
    /// Every corner's weights sum to 255/255 (else even the rest pose
    /// moves: Studio pulls the missing weight toward the world origin).
    pub whole: bool,
}

/// Parsed skinned meshes by content id (None: not skinned / unreadable).
static BASES: std::sync::LazyLock<Mutex<HashMap<String, Option<Arc<Base>>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// The skinned base of a mesh, parsed once from its bytes.
pub fn base(id: &str, bytes: &[u8]) -> Option<Arc<Base>> {
    if !rustudio_core::assets::place_content_ok(id) {
        return None;
    }
    if let Some(b) = BASES.lock().ok()?.get(id) {
        return b.clone();
    }
    let b = parse_base(bytes);
    if let Ok(mut g) = BASES.lock() {
        g.insert(id.to_string(), b.clone());
    }
    rustudio_core::assets::bump_mesh_generation();
    b
}

/// Skinned bases being parsed on the asset workers (`base_async`), each
/// with its ticket: one forgotten meanwhile (`forget_base`) is dropped.
static PARSING: std::sync::LazyLock<Mutex<(u64, HashMap<String, u64>)>> =
    std::sync::LazyLock::new(|| Mutex::new((0, HashMap::new())));

/// Bumped when a skinned base parsed on the asset workers is in.
static BASE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Changes when `base_async` has a new base ready (the parts waiting on it
/// are redone).
pub fn base_generation() -> u64 {
    BASE_GEN.load(std::sync::atomic::Ordering::Acquire)
}

/// `base`, parsed on the asset workers (as Roblox's MeshContentProvider
/// parses meshes on its worker, asset_work.rs): Some once parsed (None
/// inside: not skinned), None while it parses.
pub fn base_async(id: &str, bytes: Arc<Vec<u8>>) -> Option<Option<Arc<Base>>> {
    if !rustudio_core::assets::place_content_ok(id) {
        return Some(None);
    }
    if let Some(b) = BASES.lock().ok()?.get(id) {
        return Some(b.clone());
    }
    if rustudio_core::assets::sync_decode() {
        return Some(base(id, &bytes));
    }
    let mut p = PARSING.lock().ok()?;
    if p.1.contains_key(id) {
        return None;
    }
    p.0 += 1;
    let ticket = p.0;
    p.1.insert(id.to_string(), ticket);
    let id = id.to_string();
    rustudio_core::asset_work::spawn(move || {
        let b = parse_base(&bytes);
        let Ok(mut p) = PARSING.lock() else { return };
        if p.1.get(&id) != Some(&ticket) {
            return;
        }
        p.1.remove(&id);
        if let Ok(mut g) = BASES.lock() {
            g.insert(id, b);
        }
        drop(p);
        rustudio_core::assets::bump_mesh_generation();
        BASE_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    });
    None
}

fn parse_base(bytes: &[u8]) -> Option<Arc<Base>> {
    rustudio_core::mesh::parse(bytes).ok().and_then(|m| {
        let skin = m.skin.clone()?;
        if skin.corner_bones.len() != m.positions.len() || skin.bones.is_empty() {
            return None;
        }
        let extent = (m.max - m.min).max(Vec3::splat(1e-4));
        let center = (m.max + m.min) * 0.5;
        let colors = m.gpu_colors();
        let (firsts, corner_unique) = uniques(&skin.corner_vertex, m.positions.len());
        let whole = skin.corner_weights.iter().all(|w| (w.iter().sum::<f32>() - 1.0).abs() < 1e-3);
        Some(Arc::new(Base {
            whole,
            firsts,
            corner_unique,
            positions: m.positions.iter().map(|p| (*p - center) / extent).collect(),
            normals: m.normals.iter().map(|n| *n * extent).collect(),
            uvs: m.uvs,
            colors,
            extent,
            center,
            skin,
            facs: rustudio_core::mesh::parse_mesh_facs(bytes),
        }))
    })
}

/// The skinned base of a mesh already parsed by `base`, without its bytes.
/// Drops the skin base of `id` (its bytes changed: a live EditableMesh).
pub fn forget_base(id: &str) {
    if let Ok(mut b) = BASES.lock() {
        b.remove(id);
    }
    if let Ok(mut p) = PARSING.lock() {
        p.1.remove(id);
    }
    rustudio_core::assets::bump_mesh_generation();
    rig_changed();
}

/// A live skinned EditableMesh's colour / UV edits written into its parsed
/// base in place (corner of the mesh file, value; colours RGBA 0..1): the
/// base as it now is, or None when there is nothing to patch in place (not
/// parsed yet, held elsewhere right now, no vertex colours in it, or the
/// corners don't line up) and the caller rebuilds from fresh bytes.
pub fn patch_base(id: &str, colors: &[(u32, [f32; 4])], uvs: &[(u32, [f32; 2])]) -> Option<Arc<Base>> {
    let mut g = BASES.lock().ok()?;
    let arc = g.get_mut(id)?.as_mut()?;
    let b = Arc::get_mut(arc)?;
    let n = b.positions.len();
    // (corner i of the file is corner i here: one file vertex per corner)
    let lined = |i: u32| (i as usize) < n && b.skin.corner_vertex.get(i as usize) == Some(&i);
    if (!colors.is_empty() && b.colors.len() != n) || (!uvs.is_empty() && b.uvs.len() != n) {
        return None;
    }
    if !colors.iter().all(|c| lined(c.0)) || !uvs.iter().all(|u| lined(u.0)) {
        return None;
    }
    for (i, c) in colors {
        // (`MeshData::gpu_colors`: a vertex colour tint, alpha −1 − a)
        b.colors[*i as usize] = Vec4::new(c[0], c[1], c[2], -1.0 - c[3]);
    }
    for (i, u) in uvs {
        b.uvs[*i as usize] = Vec2::from_array(*u);
    }
    Some(arc.clone())
}

pub fn cached_base(id: &str) -> Option<Arc<Base>> {
    BASES.lock().ok()?.get(id).cloned().flatten()
}

/// Tests: `id`'s skinned base, as if parsed from its bytes.
#[cfg(test)]
pub(crate) fn cache_base(id: &str, base: Base) {
    BASES.lock().expect("bases").insert(id.to_string(), Some(Arc::new(base)));
}

/// A skinned part's triangles as drawn this frame (unit box, like
/// assets::mesh_triangles), or None at rest / not skinned.
pub fn posed_triangles(doc: &Document, part: Ref, id: &str) -> Option<Vec<[Vec3; 3]>> {
    let base = cached_base(id)?;
    if !lookup(doc, part, &base).any {
        return None;
    }
    let (mats, scale, origin) = pose(doc, part, &base)?;
    let (p, _) = deform(&base, &mats, scale, origin);
    Some(p.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect())
}

/// Groups corners by mesh vertex: (first corner of each vertex, corner →
/// vertex slot). Without vertex ids every corner is its own vertex.
fn uniques(corner_vertex: &[u32], corners: usize) -> (Vec<u32>, Vec<u32>) {
    if corner_vertex.len() != corners {
        return ((0..corners as u32).collect(), (0..corners as u32).collect());
    }
    let mut slot: HashMap<u32, u32> = HashMap::new();
    let mut firsts = Vec::new();
    let mut map = Vec::with_capacity(corners);
    for (c, v) in corner_vertex.iter().enumerate() {
        let s = *slot.entry(*v).or_insert_with(|| {
            firsts.push(c as u32);
            firsts.len() as u32 - 1
        });
        map.push(s);
    }
    (firsts, map)
}

/// Topmost non-container `Model` ancestor of `part` (below `Workspace` /
/// `WorldModel` / `DataModel`), passing through `Accessory`, `Folder`, and
/// nested `Model`s so skinned meshes anywhere in a character or rig assembly
/// find their assembly's Bones and rigid joints.
fn rig_scope(doc: &Document, part: Ref) -> Option<Ref> {
    let mut best = None;
    let mut cur = doc.dom.get_by_ref(part)?.parent();
    while let Some(i) = doc.dom.get_by_ref(cur) {
        let cls = i.class.as_str();
        if matches!(cls, "Workspace" | "DataModel" | "WorldModel" | "ViewportFrame") {
            break;
        }
        if rustudio_core::doc::is_a(cls, "Model") {
            best = Some(cur);
        }
        let p = i.parent();
        if p.is_none() {
            break;
        }
        cur = p;
    }
    best
}

/// Collects enabled rigid joints parented directly under `part` (used when a
/// part has no `Model` ancestor, e.g. directly under `Workspace`).
fn local_joint_edges(doc: &Document, part: Ref, out: &mut Vec<(Ref, Ref, Ref)>) {
    let Some(inst) = doc.dom.get_by_ref(part) else { return };
    for &c in inst.children() {
        let Some(ci) = doc.dom.get_by_ref(c) else { continue };
        if rustudio_core::body::is_rigid_joint(&ci.class) && rustudio_core::body::joint_enabled(doc, c) {
            if let Some((a, b)) = rustudio_core::body::joint_parts(doc, c) {
                if a != b {
                    out.push((a, b, c));
                }
            }
        }
    }
}

/// The parts whose Bones skin `part`: itself, then the parts jointed to it
/// (its assembly: Studio finds an importer rig's Bones under the root part).
pub fn bone_hosts(doc: &Document, part: Ref) -> Vec<Ref> {
    let mut hosts = vec![part];
    let mut edges = Vec::new();
    if let Some(model) = rig_scope(doc, part) {
        for i in doc.dom.descendants_of(model) {
            if rustudio_core::body::is_rigid_joint(&i.class) && rustudio_core::body::joint_enabled(doc, i.referent()) {
                if let Some((a, b)) = rustudio_core::body::joint_parts(doc, i.referent()) {
                    edges.push((a, b));
                }
            }
        }
        let mut at = 0;
        while at < hosts.len() {
            let h = hosts[at];
            for (a, b) in &edges {
                for (x, y) in [(*a, *b), (*b, *a)] {
                    if x == h && !hosts.contains(&y) {
                        hosts.push(y);
                    }
                }
            }
            at += 1;
        }
    } else {
        let mut at = 0;
        let mut local = Vec::new();
        while at < hosts.len() {
            let h = hosts[at];
            local.clear();
            local_joint_edges(doc, h, &mut local);
            for &(a, b, _) in &local {
                for (x, y) in [(a, b), (b, a)] {
                    if x == h && !hosts.contains(&y) {
                        hosts.push(y);
                    }
                }
            }
            at += 1;
        }
    }
    hosts
}

/// Whether a part is skinned by Bones (its own or its assembly's) or has a
/// FaceControls child (only those parts are skinned).
/// `has_bones` from the cached bone lookup once the mesh is parsed (the
/// assembly walk then runs only when the rig changes).
pub fn part_has_bones(doc: &Document, part: Ref, mesh: &str) -> bool {
    match cached_base(mesh) {
        Some(base) => lookup(doc, part, &base).any,
        None => has_bones(doc, part),
    }
}

pub fn has_bones(doc: &Document, part: Ref) -> bool {
    let gen = RIG_GEN.load(std::sync::atomic::Ordering::Relaxed);
    let mut all = RIG_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() > 8 && !all.contains_key(&doc.id) {
        all.clear();
    }
    let index = all.entry(doc.id).or_default();
    if index.gen != gen {
        *index = RigIndex { gen, ..Default::default() };
    }
    if *index.parts.entry(part).or_insert_with(|| rigged_below(doc, part, true)) {
        return true;
    }
    // A Bone under another part of its assembly (`bone_hosts`): the joints
    // under its topmost Model, grouped once per model.
    let Some(model) = rig_scope(doc, part) else {
        // Part outside any Model (e.g. directly under Workspace): inspect only
        // its local rigid-joint neighborhood without scanning Workspace.
        let hosts = bone_hosts(doc, part);
        return hosts.into_iter().skip(1).any(|h| rigged_below(doc, h, false));
    };
    let rig = index.models.entry(model).or_insert_with(|| {
        let _s = rustudio_core::bench::scope("skin_model_rig");
        rigged_below(doc, model, false).then(|| ModelRig::build(doc, model))
    });
    rig.as_ref().is_some_and(|rig| rig.group.get(&part).is_some_and(|g| rig.with_bones[*g as usize]))
}

/// Whether `part` is jointed to at least one other part inside its assembly
/// (candidate for S15 / BasePart-driven skinning when its mesh has skin data).
pub fn part_in_jointed_model(doc: &Document, part: Ref) -> bool {
    let Some(model) = rig_scope(doc, part) else {
        let mut local = Vec::new();
        local_joint_edges(doc, part, &mut local);
        return local.iter().any(|&(a, b, _)| a == part || b == part);
    };
    let gen = RIG_GEN.load(std::sync::atomic::Ordering::Relaxed);
    let mut all = RIG_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() > 8 && !all.contains_key(&doc.id) {
        all.clear();
    }
    let index = all.entry(doc.id).or_default();
    if index.gen != gen {
        *index = RigIndex { gen, ..Default::default() };
    }
    // (a model `has_bones` found no Bone below is grouped now: its groups
    // all without bones, as has_bones would have them)
    let rig = index.models.entry(model).or_insert(None);
    if rig.is_none() {
        let _s = rustudio_core::bench::scope("skin_model_rig");
        *rig = Some(ModelRig::build(doc, model));
    }
    rig.as_ref().is_some_and(|rig| rig.group.contains_key(&part))
}

/// Rest-pose CFrame of every BasePart in `part`'s jointed assembly, relative
/// to `part` (`rest[part] = Identity`, `rest[B] = P_rest⁻¹ × B_rest`),
/// computed from the assembly's enabled rigid joints (Motor6D / Weld /
/// RigidConstraint / WeldConstraint / AnimationConstraint) with joint
/// `Transform = Identity` — matching Studio's `Skeleton::computeTransforms`
/// rest pose and `FastCluster` BasePart skinning.
/// Also returns the rigid joints traversed in `part`'s connected component.
fn assembly_rest_poses(doc: &Document, part: Ref) -> (HashMap<Ref, Xform>, Vec<Ref>) {
    let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
    let mut rest = HashMap::new();
    rest.insert(part, ident);
    let mut used_joints = Vec::new();
    let att_local = |a: Ref, p: Ref| -> Xform {
        let mut chain = Vec::new();
        let mut cur = a;
        while cur != p {
            let Some(i) = doc.dom.get_by_ref(cur) else { break };
            if rustudio_core::doc::is_a(&i.class, "Attachment") {
                chain.push(cf(doc, cur, "CFrame"));
            }
            cur = i.parent();
        }
        let mut out = ident;
        for step in chain.into_iter().rev() {
            out = mul(&out, &step);
        }
        out
    };
    let joint_edge = |j: Ref, class: &str| -> Option<(Ref, Ref, Xform)> {
        if class == "WeldConstraint" {
            rustudio_core::body::joint_parts(doc, j).map(|(p0, p1)| {
                let rel = mul(&inv(&cf(doc, p0, "CFrame")), &cf(doc, p1, "CFrame"));
                (p0, p1, rel)
            })
        } else if class == "RigidConstraint" || class == "AnimationConstraint" {
            // (an AnimationConstraint's attachments may sit under Bones;
            // the rest pose takes their frames without Bone.Transform)
            let pr = |k: &str| match doc.prop(j, k) {
                Some(Variant::Ref(x)) if x.is_some() => Some(x),
                _ => None,
            };
            pr("Attachment0").zip(pr("Attachment1")).and_then(|(a0, a1)| {
                let p0 = rustudio_core::body::attachment_part(doc, a0)?;
                let p1 = rustudio_core::body::attachment_part(doc, a1)?;
                let rel = mul(&att_local(a0, p0), &inv(&att_local(a1, p1)));
                Some((p0, p1, rel))
            })
        } else {
            rustudio_core::body::joint_frames(doc, j)
                .map(|(p0, p1, c0, c1)| (p0, p1, mul(&c0, &inv(&c1))))
        }
    };
    let mut adj: HashMap<Ref, Vec<(Ref, Xform, Ref)>> = HashMap::new();
    if let Some(model) = rig_scope(doc, part) {
        for i in doc.dom.descendants_of(model) {
            let j = i.referent();
            if !rustudio_core::body::is_rigid_joint(&i.class)
                || !rustudio_core::body::joint_enabled(doc, j)
            {
                continue;
            }
            if let Some((p0, p1, rel)) = joint_edge(j, &i.class) {
                if p0 != p1 {
                    adj.entry(p0).or_default().push((p1, rel, j));
                    adj.entry(p1).or_default().push((p0, inv(&rel), j));
                }
            }
        }
    } else {
        for h in bone_hosts(doc, part) {
            let Some(inst) = doc.dom.get_by_ref(h) else { continue };
            for &c in inst.children() {
                let Some(ci) = doc.dom.get_by_ref(c) else { continue };
                if !rustudio_core::body::is_rigid_joint(&ci.class)
                    || !rustudio_core::body::joint_enabled(doc, c)
                {
                    continue;
                }
                if let Some((p0, p1, rel)) = joint_edge(c, &ci.class) {
                    if p0 != p1 {
                        adj.entry(p0).or_default().push((p1, rel, c));
                        adj.entry(p1).or_default().push((p0, inv(&rel), c));
                    }
                }
            }
        }
    }
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(part);
    while let Some(cur) = queue.pop_front() {
        let cur_xf = rest[&cur];
        if let Some(neighbors) = adj.get(&cur) {
            for (next, step, j) in neighbors {
                if !rest.contains_key(next) {
                    rest.insert(*next, mul(&cur_xf, step));
                    used_joints.push(*j);
                    queue.push_back(*next);
                }
            }
        }
    }
    (rest, used_joints)
}

/// Which parts are skinned (for `has_bones`) and how each model's parts are
/// jointed (also `part_in_jointed_model`), valid until the rig changes, as
/// the bone lookups are: filled in per part and per model as they are
/// asked about. (It was a walk of the whole document on every rig change:
/// 10 ms each time a character with a dynamic head arrived.)
#[derive(Default)]
struct RigIndex {
    gen: u64,
    /// Part → a Bone or FaceControls is below it.
    parts: HashMap<Ref, bool>,
    /// Model → its jointed groups (None: no Bone below the model, and its
    /// joints not asked about).
    models: HashMap<Ref, Option<ModelRig>>,
}

/// The rigid joints under one model as groups of jointed parts (what
/// `bone_hosts` walks, for every part of the model at once).
struct ModelRig {
    group: HashMap<Ref, u32>,
    /// Per group: some part of it has a Bone below it.
    with_bones: Vec<bool>,
}

/// Whether a Bone (or, with `face`, a FaceControls) is below `r`.
fn rigged_below(doc: &Document, r: Ref, face: bool) -> bool {
    doc.dom.descendants_of(r).any(|i| i.class == "Bone" || (face && i.class == "FaceControls"))
}

impl ModelRig {
    fn build(doc: &Document, model: Ref) -> Self {
        let mut slot: HashMap<Ref, u32> = HashMap::new();
        let mut parent: Vec<u32> = Vec::new();
        fn find(parent: &mut [u32], mut i: u32) -> u32 {
            while parent[i as usize] != i {
                parent[i as usize] = parent[parent[i as usize] as usize];
                i = parent[i as usize];
            }
            i
        }
        for i in doc.dom.descendants_of(model) {
            if rustudio_core::body::is_rigid_joint(&i.class) && rustudio_core::body::joint_enabled(doc, i.referent()) {
                if let Some((a, b)) = rustudio_core::body::joint_parts(doc, i.referent()) {
                    let mut at = |r: Ref| {
                        *slot.entry(r).or_insert_with(|| {
                            parent.push(parent.len() as u32);
                            parent.len() as u32 - 1
                        })
                    };
                    let (a, b) = (at(a), at(b));
                    let (a, b) = (find(&mut parent, a), find(&mut parent, b));
                    parent[a as usize] = b;
                }
            }
        }
        let mut with_bones = vec![false; parent.len()];
        let mut group = HashMap::with_capacity(slot.len());
        for (r, i) in slot {
            let g = find(&mut parent, i);
            group.insert(r, g);
            if !with_bones[g as usize] {
                with_bones[g as usize] = rigged_below(doc, r, false);
            }
        }
        ModelRig { group, with_bones }
    }
}

static RIG_INDEX: std::sync::LazyLock<Mutex<HashMap<u64, RigIndex>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// What a skinned part redraws on: its FaceControls and the Bones that
/// skin it. With its mesh's skeleton known (`mesh`'s base parsed): only the
/// Bones its mesh bones resolve to and the Bones / Attachments above them
/// (a Bone the mesh doesn't use moving doesn't redraw it); else every Bone
/// of its assembly.
pub fn deps_of(doc: &Document, part: Ref, mesh: Option<&str>) -> Vec<Ref> {
    if let Some(base) = mesh.and_then(cached_base) {
        return lookup(doc, part, &base).deps.clone();
    }
    // No FaceControls below the part and no Bone in its jointed assembly
    // (has_bones, from the rig index built once per model): nothing to
    // find. Walking the whole model for joints for every mesh part made
    // opening a large test place (50k parts) spend 10 s here.
    if !has_bones(doc, part) {
        return Vec::new();
    }
    let mut out = face_controls(doc, part);
    out.extend(bones_of(doc, part));
    out
}

fn face_controls(doc: &Document, part: Ref) -> Vec<Ref> {
    doc.dom.descendants_of(part).filter(|i| i.class == "FaceControls").map(|i| i.referent()).collect()
}

/// Bumped when Bones or FaceControls are added, removed, or moved (invalidates
/// `RigIndex::bone_above`/`face_above`, which walks the whole document).
static BONE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Bumped when rigid joints or Bones/FaceControls change topology (invalidates
/// per-model joint groups and bone lookups without re-walking the whole DOM).
static RIG_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn rig_changed() {
    BONE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    RIG_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Rigid joint topology changed (no Bone/FaceControls added or moved): drop
/// cached `ModelRig` groups and `LOOKUPS`, keeping `RigIndex::bone_above`.
pub fn joints_changed() {
    RIG_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Invalidates one part's cached bone lookup (e.g. a joint in its assembly
/// changed `C0`/`C1`), without touching any other part or `RigIndex`.
pub fn forget_lookup(part: Ref) {
    if let Ok(mut m) = LOOKUPS.lock() {
        m.remove(&part);
    }
}

/// Whether instances of this class are Bone / FaceControls (affect `BONE_GEN`).
pub fn bone_class(class: &str) -> bool {
    matches!(class, "Bone" | "FaceControls")
}

/// Whether instances of this class change which Bones skin a part.
pub fn rig_class(class: &str) -> bool {
    bone_class(class) || rustudio_core::body::is_rigid_joint(class)
}

/// What drives one mesh bone: a Bone instance, or a BasePart in the same
/// jointed assembly (S15 / R15 skinned body parts: Studio's
/// `ModelTransformSourceBasePart` / `FastCluster`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Bone(Ref),
    Part(Ref),
}

/// A part's mesh bones resolved to Bone or jointed BasePart instances (by
/// mesh bone index), and what it redraws on.
pub struct Lookup {
    gen: u64,
    doc: u64,
    pub bones: Vec<Option<Target>>,
    /// For each `Target::Part(B)`: `B_rest⁻¹ × P_rest` (precomputed from the
    /// assembly's joint rest pose, cached until `RIG_GEN` changes).
    pub part_rest: Vec<Option<Xform>>,
    pub deps: Vec<Ref>,
    /// The part is skinned: Bones (its own or its assembly's), FaceControls,
    /// or jointed BaseParts (S15 / R15).
    pub any: bool,
}

static LOOKUPS: std::sync::LazyLock<Mutex<HashMap<Ref, (usize, Arc<Lookup>)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// The part's bone lookup for this mesh (cached until the rig changes):
/// mesh bone name → the part's own Bone of that name, else a Bone of its
/// assembly, else a jointed BasePart of its assembly (S15 / R15).
pub fn lookup(doc: &Document, part: Ref, base: &Base) -> Arc<Lookup> {
    let gen = RIG_GEN.load(std::sync::atomic::Ordering::Relaxed);
    let key = base as *const Base as usize;
    if let Some((k, l)) = LOOKUPS.lock().ok().and_then(|m| m.get(&part).cloned()) {
        if k == key && l.gen == gen && l.doc == doc.id && l.bones.len() == base.skin.bones.len() {
            return l;
        }
    }
    let _s = rustudio_core::bench::scope("skin_lookup");
    let mut own_bones: HashMap<&str, Ref> = HashMap::new();
    let mut other_bones: HashMap<&str, Ref> = HashMap::new();
    fn collect_bones<'d>(doc: &'d Document, h: Ref, dst: &mut HashMap<&'d str, Ref>) {
        for i in doc.dom.descendants_of(h) {
            if i.class == "Bone" {
                dst.entry(i.name.as_str()).or_insert(i.referent());
            }
        }
    }
    collect_bones(doc, part, &mut own_bones);
    // Walk the assembly's joints only when some mesh bone has no Bone on
    // `part` itself (the BFS over the model's joints is the costly part).
    let mut rest_map: HashMap<Ref, Xform> = HashMap::new();
    let mut rest_joints: Vec<Ref> = Vec::new();
    let mut part_by_name: HashMap<&str, Ref> = HashMap::new();
    if base.skin.bones.iter().any(|b| !own_bones.contains_key(b.name.as_str())) {
        (rest_map, rest_joints) = assembly_rest_poses(doc, part);
        if rest_map.len() > 1 {
            if let Some(i) = doc.dom.get_by_ref(part) {
                part_by_name.insert(i.name.as_str(), part);
            }
            for &h in rest_map.keys() {
                if h == part {
                    continue;
                }
                collect_bones(doc, h, &mut other_bones);
                if let Some(i) = doc.dom.get_by_ref(h) {
                    part_by_name.entry(i.name.as_str()).or_insert(h);
                }
            }
        }
    }
    let mut bones: Vec<Option<Target>> = Vec::with_capacity(base.skin.bones.len());
    let mut part_rest: Vec<Option<Xform>> = Vec::with_capacity(base.skin.bones.len());
    let mut has_other_part = false;
    let mut has_bone_target = false;
    for b in &base.skin.bones {
        if let Some(&r) = own_bones.get(b.name.as_str()) {
            has_bone_target = true;
            bones.push(Some(Target::Bone(r)));
            part_rest.push(None);
        } else if let Some(&p) = part_by_name.get(b.name.as_str()) {
            if p != part {
                has_other_part = true;
            }
            bones.push(Some(Target::Part(p)));
            part_rest.push(rest_map.get(&p).map(inv));
        } else if let Some(&r) = other_bones.get(b.name.as_str()) {
            has_bone_target = true;
            bones.push(Some(Target::Bone(r)));
            part_rest.push(None);
        } else {
            bones.push(None);
            part_rest.push(None);
        }
    }
    let mut deps = face_controls(doc, part);
    let any = !deps.is_empty()
        || !own_bones.is_empty()
        || has_bone_target
        || has_other_part
        || has_bones(doc, part);
    let mut seen: std::collections::HashSet<Ref> = deps.iter().copied().collect();
    for t in bones.iter().flatten() {
        match *t {
            Target::Bone(b) => {
                // The Bone and the Bones / Attachments above it (its frame's chain).
                let mut cur = b;
                while let Some(i) = doc.dom.get_by_ref(cur) {
                    if rustudio_core::doc::is_a(&i.class, "BasePart") || !seen.insert(cur) {
                        break;
                    }
                    if i.class == "Bone" || rustudio_core::doc::is_a(&i.class, "Attachment") {
                        deps.push(cur);
                    }
                    cur = i.parent();
                }
            }
            Target::Part(p) if has_other_part => {
                if seen.insert(p) {
                    deps.push(p);
                }
            }
            Target::Part(_) => {}
        }
    }
    // When another jointed BasePart drives this mesh, moving `part` itself
    // also changes `part_inv * other_part`, so `part` must re-skin on its own
    // CFrame change (otherwise scene.rs treats it as a rigid move).
    if has_other_part {
        if seen.insert(part) {
            deps.push(part);
        }
        for j in rest_joints {
            if seen.insert(j) {
                deps.push(j);
            }
        }
    }
    let l = Arc::new(Lookup { gen, doc: doc.id, bones, part_rest, deps, any });
    if let Ok(mut m) = LOOKUPS.lock() {
        m.insert(part, (key, l.clone()));
    }
    l
}

/// A destroyed / redrawn-without-skin part's cached lookups, last palettes,
/// and deformed-copy mesh slots go. Returns the freed mesh slot indices so
/// `Renderer::free_skin_slot` can release their GPU buffers and recycle them.
pub fn forget_part(part: Ref) -> Vec<u32> {
    if let Ok(mut m) = LOOKUPS.lock() {
        m.remove(&part);
    }
    if let Ok(mut m) = LAST.lock() {
        m.retain(|(r, _), _| *r != part);
    }
    let mut freed = Vec::new();
    if let Ok(mut s) = SLOTS.lock() {
        s.retain(|(r, _), (idx, _)| {
            if *r == part {
                freed.push(*idx);
                false
            } else {
                true
            }
        });
    }
    freed
}

/// Bulk-remaps GPU skin slot and last-pose bindings across an Edit ↔ Play
/// document switch (`surviving: old_ref -> new_ref`). Bone `LOOKUPS` are
/// cleared so the next pose resolves bone targets in the new document.
pub fn rekey_parts(surviving: &rustc_hash::FxHashMap<Ref, Ref>) {
    if let Ok(mut m) = LOOKUPS.lock() {
        m.clear();
    }
    if !surviving.iter().any(|(o, n)| o != n) {
        return;
    }
    if let Ok(mut s) = SLOTS.lock() {
        let old = std::mem::take(&mut *s);
        for ((r, tag), val) in old {
            let nr = surviving.get(&r).copied().unwrap_or(r);
            s.insert((nr, tag), val);
        }
    }
    if let Ok(mut m) = LAST.lock() {
        let old = std::mem::take(&mut *m);
        for ((r, tag), val) in old {
            let nr = surviving.get(&r).copied().unwrap_or(r);
            m.insert((nr, tag), val);
        }
    }
}

/// Drops all per-part skinning lookups, cached palettes, and deformed GPU mesh
/// slot bindings (called when switching to a new place and resetting the
/// renderer's mesh pool).
pub fn clear_slots() {
    if let Ok(mut m) = LOOKUPS.lock() {
        m.clear();
    }
    if let Ok(mut m) = LAST.lock() {
        m.clear();
    }
    if let Ok(mut s) = SLOTS.lock() {
        s.clear();
    }
}

/// FACS offsets (bone name → local frame) from the part's FaceControls.
fn facs_offsets(doc: &Document, part: Ref, base: &Base, scale: Vec3) -> HashMap<String, Xform> {
    let mut out = HashMap::new();
    let Some(f) = &base.facs else { return out };
    let Some(fc) = doc
        .dom
        .get_by_ref(part)
        .and_then(|i| i.children().iter().copied().find(|c| doc.class_of(*c).is_some_and(|k| k == "FaceControls")))
    else {
        return out;
    };
    let value = |c: &str| {
        if let Some(&v) = doc.visual_facs.get(&(fc, rbx_dom_weak::ustr(c))) {
            return v;
        }
        match doc.prop(fc, c) {
            Some(Variant::Float32(v)) => v,
            Some(Variant::Float64(v)) => v as f32,
            _ => 0.0,
        }
    };
    for (name, p, r) in rustudio_core::mesh::pose(f, &value) {
        if p == [0.0; 3] && r == [0.0; 3] {
            continue;
        }
        let rot = Mat3::from_euler(glam::EulerRot::XYZ, r[0].to_radians(), r[1].to_radians(), r[2].to_radians());
        out.insert(name, Xform { pos: Vec3::from(p) * scale, rot });
    }
    out
}

/// The Bones that may skin a part: its own descendants first, then the
/// other parts of its assembly's (by name, the first one wins).
pub fn bones_of(doc: &Document, part: Ref) -> Vec<Ref> {
    bone_hosts(doc, part)
        .into_iter()
        .flat_map(|h| doc.dom.descendants_of(h).filter(|i| i.class == "Bone").map(|i| i.referent()).collect::<Vec<_>>())
        .collect()
}

fn cf(doc: &Document, r: Ref, k: &str) -> Xform {
    match doc.prop(r, k) {
        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
        _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
    }
}

fn mul(a: &Xform, b: &Xform) -> Xform {
    Xform { pos: a.pos + a.rot * b.pos, rot: a.rot * b.rot }
}

fn inv(a: &Xform) -> Xform {
    let rt = a.rot.transpose();
    Xform { pos: -(rt * a.pos), rot: rt }
}

/// TransformedWorldCFrames of Bones, memoised up the chain (one pass per
/// part per frame rather than a walk to the part for every Bone): the
/// parent's (Bone / Attachment: its transformed frame; BasePart: CFrame)
/// × CFrame × Transform, as attachment.rs composes them.
struct Frames<'a> {
    doc: &'a Document,
    memo: &'a mut rustc_hash::FxHashMap<Ref, Xform>,
}

/// Bone frames computed this frame, shared by every part that reads them
/// (a character's MeshParts over one skeleton evaluate it once), valid
/// while the document's revision holds.
struct WorldMemo {
    doc: u64,
    revision: u64,
    memo: rustc_hash::FxHashMap<Ref, Xform>,
}

static WORLD: std::sync::LazyLock<Mutex<WorldMemo>> =
    std::sync::LazyLock::new(|| Mutex::new(WorldMemo { doc: 0, revision: 0, memo: Default::default() }));

impl Frames<'_> {
    fn world_with_facs(&mut self, r: Ref, facs: Option<&HashMap<String, Xform>>) -> Xform {
        if let Some(x) = self.memo.get(&r) {
            return *x;
        }
        let doc = self.doc;
        let id = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let Some(i) = doc.dom.get_by_ref(r) else { return id };
        let mut local = cf(doc, r, "CFrame");
        if i.class == "Bone" {
            let bone_tr = cf(doc, r, "Transform");
            local = mul(&local, &bone_tr);
            // Compose FaceControls FACS offset onto animated or static Bones.
            // Skip only if avatar_face::step() already baked the exact FACS
            // offset into Bone.Transform (avoids double-application in Play).
            if let Some(l) = facs.and_then(|f| f.get(&i.name)).copied() {
                let already_applied = (bone_tr.pos - l.pos).length_squared() < 1e-6
                    && bone_tr.rot.abs_diff_eq(l.rot, 1e-4);
                if !already_applied {
                    local = mul(&local, &l);
                }
            }
        }
        // The nearest Attachment / BasePart above (Models and folders skipped).
        let mut up = i.parent();
        let parent = loop {
            let Some(p) = doc.dom.get_by_ref(up) else { break id };
            if rustudio_core::doc::is_a(&p.class, "Attachment") {
                break self.world_with_facs(up, facs);
            }
            if rustudio_core::doc::is_a(&p.class, "BasePart") {
                break if p.class == "Terrain" {
                    id
                } else {
                    rustudio_core::doc::xform_of(doc, up).unwrap_or(id)
                };
            }
            up = p.parent();
        };
        let w = mul(&parent, &local);
        self.memo.insert(r, w);
        w
    }
}

/// The skinning matrices (current × bind⁻¹, in part space), or None when
/// every bone is at its bind pose.
pub fn matrices(doc: &Document, part: Ref, base: &Base, scale: Vec3) -> Option<Vec<Xform>> {
    let look = lookup(doc, part, base);
    let facs = if base.facs.is_some() { facs_offsets(doc, part, base, scale) } else { HashMap::new() };
    let mut world = WORLD.lock().unwrap_or_else(|e| e.into_inner());
    if world.doc != doc.id || world.revision != doc.revision {
        world.doc = doc.id;
        world.revision = doc.revision;
        world.memo.clear();
    }
    let mut facs_memo = rustc_hash::FxHashMap::default();
    let mut frames = if facs.is_empty() {
        Frames { doc, memo: &mut world.memo }
    } else {
        // Keep FACS-posed bone frames isolated from the shared skeleton cache
        // while propagating parent FACS offsets hierarchically to child Bones.
        drop(world);
        Frames { doc, memo: &mut facs_memo }
    };
    let facs_opt = (!facs.is_empty()).then_some(&facs);
    let n = base.skin.bones.len();
    let bind: Vec<Xform> = base
        .skin
        .bones
        .iter()
        .map(|b| Xform { pos: (b.pos - base.center) * scale, rot: b.rot })
        .collect();
    let bind_inv: Vec<Xform> = bind.iter().map(inv).collect();
    let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
    let part_inv = inv(&rustudio_core::doc::xform_of(doc, part).unwrap_or(ident));
    let mut mats: Vec<Option<Xform>> = vec![None; n];
    // Parents come before children in Roblox meshes; resolve in passes.
    for _ in 0..n.max(1) {
        let mut progress = false;
        for i in 0..n {
            if mats[i].is_some() {
                continue;
            }
            let sb = &base.skin.bones[i];
            match look.bones[i] {
                Some(Target::Bone(b)) => {
                    let now = mul(&part_inv, &frames.world_with_facs(b, facs_opt));
                    mats[i] = Some(mul(&now, &bind_inv[i]));
                    progress = true;
                }
                Some(Target::Part(p)) => {
                    let m = if p == part {
                        ident
                    } else if let Some(pr) = look.part_rest[i] {
                        let p_xf = rustudio_core::doc::xform_of(doc, p).unwrap_or(ident);
                        mul(&part_inv, &mul(&p_xf, &pr))
                    } else {
                        ident
                    };
                    mats[i] = Some(m);
                    progress = true;
                }
                None => {
                    // No Bone or BasePart: follows its parent rigidly, times
                    // any FaceControls FACS offset for this bone.
                    let local = facs.get(&sb.name).copied();
                    let apply_facs = |base_m: Xform| match local {
                        Some(l) => mul(&base_m, &mul(&bind[i], &mul(&l, &bind_inv[i]))),
                        None => base_m,
                    };
                    match sb.parent {
                        None => {
                            mats[i] = Some(apply_facs(ident));
                            progress = true;
                        }
                        Some(p) => {
                            if let Some(pm) = mats[p] {
                                mats[i] = Some(apply_facs(pm));
                                progress = true;
                            }
                        }
                    }
                }
            }
        }
        if !progress {
            break;
        }
    }
    let mats: Vec<Xform> = mats.into_iter().map(|m| m.unwrap_or(ident)).collect();
    let rest = mats
        .iter()
        .all(|m| m.pos.length_squared() < 1e-10 && m.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5));
    (!rest || !base.whole).then_some(mats)
}

/// Deformed positions and normals (normalized space) for the matrices:
/// each mesh vertex once, copied to its corners. `origin` is the world
/// origin in part space (studs): the weight a vertex lacks from 1 pulls it
/// there, as Studio blends in world space.
pub fn deform(base: &Base, mats: &[Xform], scale: Vec3, origin: Vec3) -> (Vec<Vec3>, Vec<Vec3>) {
    let to_part = base.extent * scale;
    let from_part = Vec3::ONE / to_part.max(Vec3::splat(1e-6));
    let one = |i: usize| -> (Vec3, Vec3) {
        let pp = base.positions[i] * to_part;
        // Rest-space normal in part space (inverse-transpose of rest scale):
        // `base.normals` stores `n_mesh * extent`, so `* from_part` gives `n_mesh / scale`.
        let n = (base.normals[i] * from_part).normalize_or_zero();
        let ids = base.skin.corner_bones[i];
        let ws = base.skin.corner_weights[i];
        let mut q = Vec3::ZERO;
        let mut m = Vec3::ZERO;
        let mut total = 0.0;
        for k in 0..4 {
            let w = ws[k];
            if w <= 0.0 {
                continue;
            }
            if let Some(x) = mats.get(ids[k] as usize) {
                q += (x.pos + x.rot * pp) * w;
                m += (x.rot * n) * w;
                total += w;
            }
        }
        // (u8 weights: a real shortfall is ≥ 1/255; below 1e-4 it is rounding.)
        let short = 1.0 - total;
        if short.abs() > 1e-4 {
            q += origin * short;
        }
        // Multiply by `to_part` so the vertex shader's `normal / s` (where `s == to_part`)
        // recovers the exact deformed part-space normal even under non-uniform scale.
        (q * from_part, m.normalize_or_zero() * to_part)
    };
    let verts: Vec<(Vec3, Vec3)> = base.firsts.iter().map(|&c| one(c as usize)).collect();
    let mut pos = Vec::with_capacity(base.positions.len());
    let mut nrm = Vec::with_capacity(base.positions.len());
    for (c, u) in base.corner_unique.iter().enumerate() {
        match verts.get(*u as usize) {
            Some((p, n)) => {
                pos.push(*p);
                nrm.push(*n);
            }
            None => {
                let (p, n) = one(c);
                pos.push(p);
                nrm.push(n);
            }
        }
    }
    (pos, nrm)
}

/// The world origin in a part's space (studs).
pub fn origin_of(doc: &Document, part: Ref) -> Vec3 {
    let xf = rustudio_core::doc::xform_of(doc, part)
        .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    inv(&xf).pos
}

/// Explicit `InitialSize` or `MeshSize` stored on `part` (ignoring reflection
/// defaults and zero/non-finite placeholders).
pub fn initial_size_of(doc: &Document, part: Ref) -> Option<Vec3> {
    let inst = doc.dom.get_by_ref(part)?;
    for k in ["InitialSize", "MeshSize"] {
        if let Some(Variant::Vector3(v)) = inst.properties.get(&rbx_dom_weak::ustr(k)) {
            let v = Vec3::new(v.x, v.y, v.z);
            if v.is_finite() && v.min_element() > 1e-4 {
                return Some(v);
            }
        }
    }
    None
}

/// The part's Size / InitialSize (mesh units → studs), else Size / extent.
pub fn scale_of(doc: &Document, part: Ref, base: &Base) -> Vec3 {
    let size = match doc.prop(part, "Size") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => base.extent,
    };
    match initial_size_of(doc, part) {
        Some(i) => size / i,
        None => size / base.extent,
    }
}

/// Per-part mesh slots holding deformed copies (index, corner count), by
/// part and tag (0: the part's mesh, DECAL_TAG + face: its decals).
static SLOTS: std::sync::LazyLock<Mutex<HashMap<(Ref, u32), (u32, usize)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// The palette each part's slot was last skinned with (part, tag): a part
/// redone with the same pose skips the skinning pass.
static LAST: std::sync::LazyLock<Mutex<HashMap<(Ref, u32), (usize, Vec<Xform>, Vec3, Vec3)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether slot (`part`, `tag`) already holds this pose of `base`; if not,
/// remembers it as the one about to be drawn.
pub fn same_pose(part: Ref, tag: u32, base: &Base, palette: &[Xform], scale: Vec3, origin: Vec3) -> bool {
    let Ok(mut m) = LAST.lock() else { return false };
    let key = base as *const Base as usize;
    let eq = |a: &Xform, b: &Xform| a.pos == b.pos && a.rot == b.rot;
    if let Some((k, p, s, o)) = m.get(&(part, tag)) {
        if *k == key && *s == scale && *o == origin && p.len() == palette.len() && p.iter().zip(palette).all(|(a, b)| eq(a, b)) {
            return true;
        }
    }
    m.insert((part, tag), (key, palette.to_vec(), scale, origin));
    false
}

/// Slot tag of a skinned R15 body part's classic-clothing atlas copy.
pub const R15_CLOTHING_TAG: u32 = 1;

/// Slot tag of a skinned part's decal copy for a face (`slot_of_tag`).
pub const DECAL_TAG: u32 = 16;

/// A skinned R15 body part's base with UVs remapped into the composited
/// classic-clothing atlas (`assets::r15_atlas_uvs`), cached by `(key, part_name)`.
pub fn r15_clothing_base(base: &Base, key: &str, part_name: &str) -> Option<Arc<Base>> {
    static CLOTHING: std::sync::LazyLock<Mutex<HashMap<String, Option<Arc<Base>>>>> =
        std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
    let k = format!("{key}|r15cloth|{part_name}");
    if let Some(b) = CLOTHING.lock().ok()?.get(&k) {
        return b.clone();
    }
    let b = rustudio_core::assets::r15_atlas_uvs(part_name, &base.uvs).map(|uvs| {
        Arc::new(Base {
            positions: base.positions.clone(),
            normals: base.normals.clone(),
            uvs,
            colors: Vec::new(),
            extent: base.extent,
            center: base.center,
            skin: base.skin.clone(),
            firsts: base.firsts.clone(),
            corner_unique: base.corner_unique.clone(),
            facs: None,
            whole: base.whole,
        })
    });
    if let Ok(mut g) = CLOTHING.lock() {
        g.insert(k, b.clone());
    }
    b
}

/// RUSTUDIO_SKIN_CPU=1: deform on the CPU and re-upload (the old path,
/// kept for comparison and for machines without compute).
pub fn cpu_skinning() -> bool {
    static CPU: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CPU.get_or_init(|| std::env::var_os("RUSTUDIO_SKIN_CPU").is_some_and(|v| v != "0"))
}

/// This frame's pose of a skinned part: the palette (current × bind⁻¹ per
/// mesh bone, part space) and the part's scale, or None at rest.
pub fn pose(doc: &Document, part: Ref, base: &Base) -> Option<(Vec<Xform>, Vec3, Vec3)> {
    let scale = scale_of(doc, part, base);
    let _sc = rustudio_core::bench::scope("skin_matrices");
    let mats = matrices(doc, part, base, scale)?;
    Some((mats, scale, origin_of(doc, part)))
}

/// The part's deformed-copy slot from an earlier frame.
pub fn slot_of(part: Ref, corners: usize) -> Option<u32> {
    slot_of_tag(part, 0, corners)
}

pub fn set_slot(part: Ref, idx: u32, corners: usize) {
    set_slot_tag(part, 0, idx, corners)
}

pub fn slot_of_tag(part: Ref, tag: u32, corners: usize) -> Option<u32> {
    SLOTS.lock().ok()?.get(&(part, tag)).copied().filter(|(_, len)| *len == corners).map(|(i, _)| i)
}

pub fn set_slot_tag(part: Ref, tag: u32, idx: u32, corners: usize) {
    if let Ok(mut s) = SLOTS.lock() {
        s.insert((part, tag), (idx, corners));
    }
}

/// Decal / Texture on a skinned MeshPart, as Studio 0.747 draws it
/// (checks/mesh-deform/AUDIT.md (g), tools/decalprobe.py): the image is
/// projected in bind pose onto the mesh triangles whose geometric normal
/// (mesh space, unscaled; vertex normals don't count) points most along
/// the face's axis, planar over the part's box face, and those triangles
/// then deform with the skin. The projection is from the mesh file's own
/// coordinates (a mesh not centred on its bounds takes the image off
/// centre, clamped at its edges). The copy shares the mesh's bones, so the
/// part's skin palette drives it. None: no triangle faces that way.
pub fn decal_base(base: &Base, key: &str, face: u32) -> Option<Arc<Base>> {
    static DECALS: std::sync::LazyLock<Mutex<HashMap<String, Option<Arc<Base>>>>> =
        std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
    let k = format!("{key}|decal{face}");
    if let Some(b) = DECALS.lock().ok()?.get(&k) {
        return b.clone();
    }
    let mut out = Base {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        colors: Vec::new(),
        extent: base.extent,
        center: base.center,
        skin: rustudio_core::mesh::Skin {
            bones: base.skin.bones.clone(),
            corner_bones: Vec::new(),
            corner_weights: Vec::new(),
            corner_vertex: Vec::new(),
            vertex_bones: Vec::new(),
            vertex_weights: Vec::new(),
        },
        firsts: Vec::new(),
        corner_unique: Vec::new(),
        facs: None,
        whole: base.whole,
    };
    let with_ids = base.skin.corner_vertex.len() == base.positions.len();
    for t in 0..base.positions.len() / 3 {
        let p: [Vec3; 3] = std::array::from_fn(|k| base.positions[t * 3 + k]);
        // (normalized positions × extent = mesh space)
        let geo = (p[1] - p[0]).cross(p[2] - p[0]) * Vec3::new(
            base.extent.y * base.extent.z,
            base.extent.x * base.extent.z,
            base.extent.x * base.extent.y,
        );
        if crate::scene::decal_face_of(geo) != Some(face) {
            continue;
        }
        let n_norm = ((p[1] - p[0]).cross(p[2] - p[0])).normalize_or_zero();
        for (k, v) in p.iter().enumerate() {
            let c = t * 3 + k;
            out.positions.push(*v + n_norm * 0.0005);
            out.normals.push(geo.normalize_or_zero() * base.extent);
            // (from the mesh file's own coordinates, not re-centred on its
            // bounds: Studio's rows on the minifig, bounds centre y 2.95,
            // sit 2.95 studs off a centred projection; past the image's
            // edge it clamps)
            out.uvs.push(crate::scene::decal_face_uv(face, *v + base.center / base.extent));
            out.skin.corner_bones.push(base.skin.corner_bones[c]);
            out.skin.corner_weights.push(base.skin.corner_weights[c]);
            if with_ids {
                out.skin.corner_vertex.push(base.skin.corner_vertex[c]);
            }
        }
    }
    let b = (!out.positions.is_empty()).then(|| {
        let (firsts, corner_unique) = uniques(&out.skin.corner_vertex, out.positions.len());
        out.firsts = firsts;
        out.corner_unique = corner_unique;
        Arc::new(out)
    });
    if let Ok(mut g) = DECALS.lock() {
        g.insert(k, b.clone());
    }
    b
}

/// The renderer mesh to draw a skinned part with this frame on the CPU
/// path: a deformed copy in the part's own slot (uploaded with
/// `upload(slot, …)`, `slot` None for a new one), or None at rest.
pub fn skinned_mesh(
    doc: &Document,
    part: Ref,
    base: &Base,
    upload: &mut dyn FnMut(Option<u32>, &[Vec3], &[Vec3], &[Vec2], &[Vec4]) -> u32,
) -> Option<u32> {
    let (mats, scale, origin) = pose(doc, part, base)?;
    let sc = rustudio_core::bench::scope("skin_deform");
    let (p, n) = deform(base, &mats, scale, origin);
    drop(sc);
    let have = slot_of(part, p.len());
    let _sc = rustudio_core::bench::scope("skin_upload");
    let idx = upload(have, &p, &n, &base.uvs, &base.colors);
    // Bench: vertex bytes sent (a full Vertex per corner).
    rustudio_core::bench::add("skin_upload_bytes", 0.0, p.len() as u64 * 64);
    set_slot(part, idx, p.len());
    Some(idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::mesh::{Skin, SkinBone};

    fn base() -> Base {
        // Two corners: one fully on bone 0, one fully on bone 1 (child).
        Base {
            positions: vec![Vec3::new(0.0, 0.5, 0.0), Vec3::new(0.0, -0.5, 0.0)],
            normals: vec![Vec3::Z, Vec3::Z],
            uvs: vec![Vec2::ZERO; 2],
            colors: Vec::new(),
            extent: Vec3::ONE,
            center: Vec3::ZERO,
            facs: None,
            whole: true,
            firsts: vec![0, 1],
            corner_unique: vec![0, 1],
            skin: Skin {
                bones: vec![
                    SkinBone { name: "Root".into(), parent: None, rot: Mat3::IDENTITY, pos: Vec3::ZERO },
                    SkinBone { name: "Jaw".into(), parent: Some(0), rot: Mat3::IDENTITY, pos: Vec3::new(0.0, -0.5, 0.0) },
                ],
                corner_bones: vec![[0, 0, 0, 0], [1, 0, 0, 0]],
                corner_weights: vec![[1.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]],
                corner_vertex: vec![0, 1],
                vertex_bones: Vec::new(),
                vertex_weights: Vec::new(),
            },
        }
    }

    #[test]
    fn a_turned_child_bone_moves_only_its_corners() {
        let b = base();
        // Jaw rotated 90° about X around its own origin at (0,-0.5,0): the
        // corner sitting on the jaw origin stays, so move it off first.
        let mut b2 = base();
        b2.positions[1] = Vec3::new(0.0, -0.5, 0.25);
        let jaw_now = Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: Mat3::from_rotation_x(std::f32::consts::FRAC_PI_2) };
        let bind_jaw = Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: Mat3::IDENTITY };
        let mats = vec![Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }, mul(&jaw_now, &inv(&bind_jaw))];
        let (p, _) = deform(&b2, &mats, Vec3::ONE, Vec3::ZERO);
        assert!(p[0].abs_diff_eq(Vec3::new(0.0, 0.5, 0.0), 1e-5));
        // (0,0,0.25) relative to the jaw turned 90° about X → (0,-0.25,0).
        assert!(p[1].abs_diff_eq(Vec3::new(0.0, -0.75, 0.0), 1e-5), "{:?}", p[1]);
        let _ = b;
    }

    // deps_of's early out (has_bones) gives what the full walk gives: a
    // Bone or FaceControls on the part, on a welded part of its model, on
    // an unjointed part of that model, or nowhere.
    #[test]
    fn deps_of_early_out_matches_the_walk() {
        use rbx_dom_weak::InstanceBuilder;
        let walk = |doc: &rustudio_core::doc::Document, part: Ref| {
            let mut out = face_controls(doc, part);
            out.extend(bones_of(doc, part));
            out
        };
        for case in 0..5 {
            let mut doc = rustudio_core::doc::Document::new_place();
            let ws = doc.workspace().unwrap();
            let model = doc.dom.insert(ws, InstanceBuilder::new("Model"));
            let parts: Vec<Ref> = (0..6)
                .map(|i| doc.dom.insert(model, InstanceBuilder::new("MeshPart").with_name(format!("P{i}"))))
                .collect();
            let loose = doc.dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("Loose"));
            // P0-P1-P2 welded; P3-P4 welded; P5 alone.
            for (a, b) in [(0, 1), (1, 2), (3, 4)] {
                doc.dom.insert(model, InstanceBuilder::new("Weld")
                    .with_property("Part0", parts[a])
                    .with_property("Part1", parts[b]));
            }
            match case {
                1 => { doc.dom.insert(parts[2], InstanceBuilder::new("Bone").with_name("B")); }
                2 => { doc.dom.insert(parts[4], InstanceBuilder::new("FaceControls")); }
                3 => { doc.dom.insert(parts[5], InstanceBuilder::new("Bone").with_name("C")); }
                4 => { doc.dom.insert(loose, InstanceBuilder::new("Bone").with_name("D")); }
                _ => {}
            }
            rig_changed();
            for &p in parts.iter().chain([&loose]) {
                assert_eq!(deps_of(&doc, p, None), walk(&doc, p), "case {case}");
            }
            // (the welded group finds its Bone through the joints)
            assert_eq!(!deps_of(&doc, parts[0], None).is_empty(), case == 1, "case {case}");
        }
    }

    // An AnimationConstraint whose Attachment0 sits under Bones (a skinned
    // rig's shoulder on the clavicle) joins its parts in the rest pose, at
    // the bones' frames without their Transforms.
    #[test]
    fn rest_pose_joins_through_bones_without_their_transforms() {
        use rbx_dom_weak::InstanceBuilder;
        let cfv = |p: Vec3, r: Mat3| Variant::CFrame(Xform { pos: p, rot: r }.to_cframe());
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model"));
        let torso = doc.dom.insert(model, InstanceBuilder::new("MeshPart").with_name("UpperTorso"));
        let arm = doc.dom.insert(model, InstanceBuilder::new("MeshPart").with_name("LeftUpperArm"));
        let clavicle = doc.dom.insert(torso, InstanceBuilder::new("Bone")
            .with_property("CFrame", cfv(Vec3::new(-1.0, 1.0, 0.0), Mat3::IDENTITY))
            .with_property("Transform", cfv(Vec3::new(0.0, 5.0, 0.0), Mat3::from_rotation_z(1.0))));
        let a0 = doc.dom.insert(clavicle, InstanceBuilder::new("Attachment")
            .with_property("CFrame", cfv(Vec3::new(-0.5, 0.0, 0.0), Mat3::IDENTITY)));
        let a1 = doc.dom.insert(arm, InstanceBuilder::new("Attachment")
            .with_property("CFrame", cfv(Vec3::new(0.0, 0.5, 0.0), Mat3::IDENTITY)));
        doc.dom.insert(arm, InstanceBuilder::new("AnimationConstraint")
            .with_property("Attachment0", a0)
            .with_property("Attachment1", a1));
        let (rest, _) = assembly_rest_poses(&doc, torso);
        let at = rest.get(&arm).expect("the arm is in the torso's assembly");
        assert!(at.pos.abs_diff_eq(Vec3::new(-1.5, 0.5, 0.0), 1e-5), "{:?}", at.pos);
        assert!(at.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5));
    }

    #[test]
    fn bone_instances_drive_the_mesh() {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("Head")
            .with_property("Size", rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0))
            .with_property("InitialSize", rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0)));
        let bind = Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: Mat3::IDENTITY };
        let turn = Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(std::f32::consts::FRAC_PI_2) };
        doc.dom.insert(part, InstanceBuilder::new("Bone").with_name("Jaw")
            .with_property("CFrame", bind.to_cframe())
            .with_property("Transform", turn.to_cframe()));
        let mut b = base();
        b.positions[1] = Vec3::new(0.0, -0.5, 0.25);
        assert!(has_bones(&doc, part));
        let mats = matrices(&doc, part, &b, Vec3::ONE).expect("a moved bone");
        let (p, _) = deform(&b, &mats, Vec3::ONE, Vec3::ZERO);
        assert!(p[0].abs_diff_eq(Vec3::new(0.0, 0.5, 0.0), 1e-5));
        assert!(p[1].abs_diff_eq(Vec3::new(0.0, -0.75, 0.0), 1e-5), "{:?}", p[1]);
        // Back at rest: the shared mesh draws.
        let jaw = doc.dom.get_by_ref(part).unwrap().children()[0];
        doc.dom.get_by_ref_mut(jaw).unwrap().properties.insert(rbx_dom_weak::ustr("Transform"), Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe()));
        // A property write is journalled (it bumps the revision the Bone frame memo keys on).
        doc.mark_prop(jaw, rbx_dom_weak::ustr("Transform"));
        assert!(matrices(&doc, part, &b, Vec3::ONE).is_none());
    }

    #[test]
    fn s15_baseparts_deform_seamlessly_across_motor6d() {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Avatar"));
        let lower_rest = Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY };
        let upper_rest = Xform { pos: Vec3::new(0.0, 3.0, 0.0), rot: Mat3::IDENTITY };
        // Joint at world y = 2.5: C0 = (0, +0.5, 0) in LowerTorso, C1 = (0, -0.5, 0) in UpperTorso.
        let c0 = Xform { pos: Vec3::new(0.0, 0.5, 0.0), rot: Mat3::IDENTITY };
        let c1 = Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: Mat3::IDENTITY };
        let lower = doc.dom.insert(
            model,
            InstanceBuilder::new("MeshPart")
                .with_name("LowerTorso")
                .with_property("CFrame", lower_rest.to_cframe())
                .with_property("Size", rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0))
                .with_property("InitialSize", rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0)),
        );
        let upper = doc.dom.insert(
            model,
            InstanceBuilder::new("MeshPart")
                .with_name("UpperTorso")
                .with_property("CFrame", upper_rest.to_cframe())
                .with_property("Size", rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0))
                .with_property("InitialSize", rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0)),
        );
        doc.dom.insert(
            upper,
            InstanceBuilder::new("Motor6D")
                .with_name("Waist")
                .with_property("Part0", Variant::Ref(lower))
                .with_property("Part1", Variant::Ref(upper))
                .with_property("C0", c0.to_cframe())
                .with_property("C1", c1.to_cframe()),
        );
        rig_changed();

        // Both meshes have arbitrary Blender bone rotations (non-identity) like real S15 assets.
        let blender_rot = Mat3::from_euler(glam::EulerRot::XYZ, 2.5, -0.7, 1.2);
        let make_s15_base = |seam_local: Vec3| Base {
            positions: vec![seam_local],
            normals: vec![Vec3::Z],
            uvs: vec![Vec2::ZERO],
            colors: Vec::new(),
            extent: Vec3::ONE,
            center: Vec3::ZERO,
            facs: None,
            whole: true,
            firsts: vec![0],
            corner_unique: vec![0],
            skin: Skin {
                bones: vec![
                    SkinBone { name: "Root".into(), parent: None, rot: Mat3::IDENTITY, pos: Vec3::ZERO },
                    SkinBone { name: "LowerTorso".into(), parent: Some(0), rot: blender_rot, pos: Vec3::new(1.0, -2.0, 0.3) },
                    SkinBone { name: "UpperTorso".into(), parent: Some(1), rot: blender_rot.transpose(), pos: Vec3::new(-0.4, 0.8, 0.2) },
                ],
                corner_bones: vec![[1, 2, 0, 0]],
                corner_weights: vec![[0.5, 0.5, 0.0, 0.0]],
                corner_vertex: vec![0],
                vertex_bones: Vec::new(),
                vertex_weights: Vec::new(),
            },
        };
        // Seam vertex at world (0.2, 2.5, 0.3): local (0.2, +0.5, 0.3) in LowerTorso, (0.2, -0.5, 0.3) in UpperTorso.
        let lower_base = make_s15_base(Vec3::new(0.2, 0.5, 0.3));
        let upper_base = make_s15_base(Vec3::new(0.2, -0.5, 0.3));

        // 1. At rest: matrices() returns None even with arbitrary Blender bone rotations.
        assert!(part_in_jointed_model(&doc, lower));
        assert!(lookup(&doc, lower, &lower_base).any);
        assert!(lookup(&doc, upper, &upper_base).any);
        assert!(matrices(&doc, lower, &lower_base, Vec3::ONE).is_none());
        assert!(matrices(&doc, upper, &upper_base, Vec3::ONE).is_none());
        // Both parts depend on both LowerTorso and UpperTorso so either moving re-skins both.
        let ldeps = &lookup(&doc, lower, &lower_base).deps;
        assert!(ldeps.contains(&lower) && ldeps.contains(&upper), "{ldeps:?}");

        // 2. Bend Waist 45° around X + 20° around Z: UpperTorso = LowerTorso * C0 * T * inv(C1).
        let t = Xform { pos: Vec3::ZERO, rot: Mat3::from_euler(glam::EulerRot::XYZ, 0.785, 0.0, 0.35) };
        let upper_now = mul(&mul(&mul(&lower_rest, &c0), &t), &inv(&c1));
        doc.dom
            .get_by_ref_mut(upper)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("CFrame"), Variant::CFrame(upper_now.to_cframe()));
        doc.mark_prop(upper, rbx_dom_weak::ustr("CFrame"));

        let lm = matrices(&doc, lower, &lower_base, Vec3::ONE).expect("lower deforms");
        let um = matrices(&doc, upper, &upper_base, Vec3::ONE).expect("upper deforms");
        let (lp, _) = deform(&lower_base, &lm, Vec3::ONE, origin_of(&doc, lower));
        let (up, _) = deform(&upper_base, &um, Vec3::ONE, origin_of(&doc, upper));
        let l_world = lower_rest.apply(lp[0]);
        let u_world = upper_now.apply(up[0]);
        assert!(
            l_world.abs_diff_eq(u_world, 1e-5),
            "seam gap! lower={l_world:?} upper={u_world:?}"
        );
    }

    /// An S15 skinned arm (a catalog body whose meshes have no Bone
    /// instances: their bones are the rig's parts, Root, …, RightUpperArm,
    /// RightLowerArm) on an R15 rig jointed by AnimationConstraints, as a
    /// place file or Team Create holds one (StarterPlayer.AvatarJointUpgrade
    /// rigs; the constraint's Part0 / Part1 are neither saved nor
    /// replicated). Bending the elbow moves the upper arm mesh's vertices
    /// weighted to RightLowerArm with the lower arm, and the two meshes meet
    /// at the elbow.
    #[test]
    fn s15_limb_follows_its_bone_parts_across_animation_constraints() {
        use rbx_dom_weak::InstanceBuilder;
        let v3 = |x: f32, y: f32, z: f32| rbx_dom_weak::types::Vector3::new(x, y, z);
        let at = |p: Vec3| Xform { pos: p, rot: Mat3::IDENTITY };
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        let upper_rest = at(Vec3::new(1.5, 0.5, 0.0));
        let lower_rest = at(Vec3::new(1.5, -0.5, 0.0));
        let limb = |name: &str, cf: Xform, elbow_y: f32| {
            InstanceBuilder::new("MeshPart")
                .with_name(name)
                .with_property("CFrame", cf.to_cframe())
                .with_property("Size", v3(1.0, 1.0, 1.0))
                .with_property("InitialSize", v3(1.0, 1.0, 1.0))
                .with_child(
                    InstanceBuilder::new("Attachment")
                        .with_name("RightElbowRigAttachment")
                        .with_property("CFrame", at(Vec3::new(0.0, elbow_y, 0.0)).to_cframe()),
                )
        };
        let upper = doc.dom.insert(model, limb("RightUpperArm", upper_rest, -0.5));
        let lower = doc.dom.insert(model, limb("RightLowerArm", lower_rest, 0.5));
        let (a0, a1) = (doc.dom.get_by_ref(upper).unwrap().children()[0], doc.dom.get_by_ref(lower).unwrap().children()[0]);
        doc.dom.insert(
            lower,
            InstanceBuilder::new("AnimationConstraint")
                .with_name("RightElbow")
                .with_property("Attachment0", Variant::Ref(a0))
                .with_property("Attachment1", Variant::Ref(a1)),
        );
        // A weld whose Part1 is gone (a tool's handle destroyed while it was
        // welded) holds nothing: the rig is read past it (it panicked in
        // `descendants_of` before).
        let gone = doc.dom.insert(model, InstanceBuilder::new("Part").with_name("Handle"));
        doc.dom.insert(model, InstanceBuilder::new("Weld").with_property("Part0", Variant::Ref(upper)).with_property("Part1", Variant::Ref(gone)));
        doc.dom.destroy(gone);
        rig_changed();
        // The mesh's bones as the file has them (mesh space = the part's,
        // the limb bones turned 180° about X), one vertex at the elbow seam
        // split between the two bones and one below it on RightLowerArm.
        let flip = Mat3::from_diagonal(Vec3::new(1.0, -1.0, -1.0));
        let arm_base = |verts: Vec<Vec3>, bones: Vec<[u16; 4]>, weights: Vec<[f32; 4]>, part_y: f32| {
            let n = verts.len();
            // (bone positions in this mesh's space: the part's centre at part_y)
            let bone = |name: &str, parent: Option<usize>, rot: Mat3, y: f32| SkinBone { name: name.into(), parent, rot, pos: Vec3::new(0.0, y - part_y, 0.0) };
            Base {
                positions: verts,
                normals: vec![Vec3::Z; n],
                uvs: vec![Vec2::ZERO; n],
                colors: Vec::new(),
                extent: Vec3::ONE,
                center: Vec3::ZERO,
                facs: None,
                whole: true,
                firsts: (0..n as u32).collect(),
                corner_unique: (0..n as u32).collect(),
                skin: Skin {
                    bones: vec![
                        bone("Root", None, Mat3::IDENTITY, -1.0),
                        bone("HumanoidRootNode", Some(0), Mat3::IDENTITY, -1.0),
                        bone("RightUpperArm", Some(1), flip, 0.75),
                        bone("RightLowerArm", Some(2), flip, 0.0),
                    ],
                    corner_bones: bones,
                    corner_weights: weights,
                    corner_vertex: (0..n as u32).collect(),
                    vertex_bones: Vec::new(),
                    vertex_weights: Vec::new(),
                },
            }
        };
        let half = [0.5, 0.5, 0.0, 0.0];
        let whole = [1.0, 0.0, 0.0, 0.0];
        // Upper arm mesh: seam (0.3, 0, 0.2) world → local y -0.5; overlap at y -0.7.
        let upper_base = arm_base(
            vec![Vec3::new(0.3, -0.5, 0.2), Vec3::new(0.3, -0.7, 0.2)],
            vec![[2, 3, 0, 0], [3, 0, 0, 0]],
            vec![half, whole],
            0.5,
        );
        let lower_base = arm_base(vec![Vec3::new(0.3, 0.5, 0.2)], vec![[2, 3, 0, 0]], vec![half], -0.5);

        // AnimationConstraint-jointed parts are one jointed model: skinned.
        assert_eq!(rustudio_core::body::joint_parts(&doc, doc.dom.get_by_ref(lower).unwrap().children()[1]), Some((upper, lower)));
        assert!(part_in_jointed_model(&doc, upper));
        assert!(lookup(&doc, upper, &upper_base).any);
        assert!(lookup(&doc, upper, &upper_base).deps.contains(&lower));
        assert!(matrices(&doc, upper, &upper_base, Vec3::ONE).is_none(), "at rest");

        // Bend the elbow 90° about X (the constraint's Transform):
        // lower = upper × Attachment0 × T × Attachment1⁻¹.
        let t = Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(std::f32::consts::FRAC_PI_2) };
        let lower_now = mul(&mul(&mul(&upper_rest, &at(Vec3::new(0.0, -0.5, 0.0))), &t), &inv(&at(Vec3::new(0.0, 0.5, 0.0))));
        doc.dom.get_by_ref_mut(lower).unwrap().properties.insert(rbx_dom_weak::ustr("CFrame"), Variant::CFrame(lower_now.to_cframe()));
        doc.mark_prop(lower, rbx_dom_weak::ustr("CFrame"));

        let um = matrices(&doc, upper, &upper_base, Vec3::ONE).expect("the upper arm deforms");
        let lm = matrices(&doc, lower, &lower_base, Vec3::ONE).expect("the lower arm deforms");
        let (up, _) = deform(&upper_base, &um, Vec3::ONE, origin_of(&doc, upper));
        let (lp, _) = deform(&lower_base, &lm, Vec3::ONE, origin_of(&doc, lower));
        // The overlap vertex rides on the lower arm: its rest point in the
        // lower arm's frame, carried by the lower arm's pose now.
        let rest_world = upper_rest.apply(Vec3::new(0.3, -0.7, 0.2));
        let follows = lower_now.apply(inv(&lower_rest).apply(rest_world));
        assert!(upper_rest.apply(up[1]).abs_diff_eq(follows, 1e-5), "{:?} vs {follows:?}", upper_rest.apply(up[1]));
        assert!(!follows.abs_diff_eq(rest_world, 1e-2), "the bend moves it");
        // Both meshes put the seam vertex at the same place.
        let (us, ls) = (upper_rest.apply(up[0]), lower_now.apply(lp[0]));
        assert!(us.abs_diff_eq(ls, 1e-5), "seam gap: upper {us:?} lower {ls:?}");
    }

    #[test]
    fn initial_size_ignores_zero_and_falls_back_to_mesh_size() {
        use rbx_dom_weak::types::Vector3;
        use rbx_dom_weak::InstanceBuilder;

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let p_none = doc.dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("NoInit"));
        assert_eq!(initial_size_of(&doc, p_none), None);

        let p_zero = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("ZeroInit")
                .with_property("InitialSize", Vector3::new(0.0, 0.0, 0.0))
                .with_property("MeshSize", Vector3::new(2.0, 4.0, 2.0)),
        );
        assert_eq!(initial_size_of(&doc, p_zero), Some(Vec3::new(2.0, 4.0, 2.0)));
    }

    #[test]
    fn s15_part_beats_dynamic_head_bone_of_same_name() {
        use rbx_dom_weak::types::Vector3;
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::mesh::{Skin, SkinBone};

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let m = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("S15"));
        let torso = doc.dom.insert(
            m,
            InstanceBuilder::new("MeshPart")
                .with_name("UpperTorso")
                .with_property("Size", Vector3::new(2.0, 2.0, 1.0))
                .with_property("CFrame", Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY }.to_cframe()),
        );
        let head = doc.dom.insert(
            m,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("Size", Vector3::new(1.2, 1.2, 1.2))
                .with_property("CFrame", Xform { pos: Vec3::new(0.0, 3.6, 0.0), rot: Mat3::IDENTITY }.to_cframe()),
        );
        doc.dom.insert(
            head,
            InstanceBuilder::new("Bone")
                .with_name("Head")
                .with_property("CFrame", Xform { pos: Vec3::new(0.0, -0.2, 0.0), rot: Mat3::from_rotation_x(0.8) }.to_cframe()),
        );
        doc.dom.insert(
            head,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", Variant::Ref(torso))
                .with_property("Part1", Variant::Ref(head))
                .with_property("C0", Xform { pos: Vec3::new(0.0, 1.0, 0.0), rot: Mat3::IDENTITY }.to_cframe())
                .with_property("C1", Xform { pos: Vec3::new(0.0, -0.6, 0.0), rot: Mat3::IDENTITY }.to_cframe()),
        );

        let base = Base {
            positions: vec![Vec3::ZERO; 3],
            normals: vec![Vec3::Y; 3],
            uvs: vec![Vec2::ZERO; 3],
            colors: vec![Vec4::ONE; 3],
            extent: Vec3::new(2.0, 2.0, 1.0),
            center: Vec3::ZERO,
            skin: Skin {
                bones: vec![
                    SkinBone { name: "UpperTorso".into(), parent: None, pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                    SkinBone { name: "Head".into(), parent: Some(0), pos: Vec3::new(0.0, 1.6, 0.0), rot: Mat3::IDENTITY },
                ],
                corner_bones: vec![[0, 1, 0, 0]; 3],
                corner_weights: vec![[0.5, 0.5, 0.0, 0.0]; 3],
                corner_vertex: vec![0, 1, 2],
                vertex_bones: vec![],
                vertex_weights: vec![],
            },
            firsts: vec![0, 1, 2],
            corner_unique: vec![0, 1, 2],
            facs: None,
            whole: true,
        };
        let l = lookup(&doc, torso, &base);
        assert!(matches!(l.bones[0], Some(Target::Part(p)) if p == torso));
        assert!(
            matches!(l.bones[1], Some(Target::Part(p)) if p == head),
            "UpperTorso's Head bone must bind to sibling Part(Head), not Head's internal Bone: {:?}",
            l.bones[1]
        );
    }

    #[test]
    fn facs_composes_onto_animated_bones_without_double_applying() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        use rustudio_core::mesh::{Facs, Skin, SkinBone};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        let head = dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("CFrame", Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())
                .with_property("Size", rbx_dom_weak::types::Vector3::new(2.0, 2.0, 2.0)),
        );
        let anim_tr = Xform {
            pos: Vec3::new(0.0, 0.5, 0.0),
            rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4),
        };
        let jaw = dom.insert(
            head,
            InstanceBuilder::new("Bone")
                .with_name("Jaw")
                .with_property("CFrame", Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())
                .with_property("Transform", anim_tr.to_cframe()),
        );
        let _lip = dom.insert(
            jaw,
            InstanceBuilder::new("Bone")
                .with_name("LowerLip")
                .with_property("CFrame", Xform { pos: Vec3::new(0.0, -0.2, 0.0), rot: Mat3::IDENTITY }.to_cframe())
                .with_property("Transform", Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe()),
        );
        let _fc = dom.insert(
            head,
            InstanceBuilder::new("FaceControls")
                .with_name("FaceControls")
                .with_property("JawDrop", Variant::Float32(1.0)),
        );
        let mut doc = Document::from_play_dom(dom, "facs_test".into());

        let facs = Facs {
            bones: vec!["Jaw".into()],
            controls: vec!["JawDrop".into()],
            cols: 1,
            mats: [vec![0.0], vec![-0.25], vec![0.0], vec![0.0], vec![0.0], vec![0.0]],
            two: vec![],
            three: vec![],
        };
        let base = Base {
            positions: vec![Vec3::ZERO; 3],
            normals: vec![Vec3::Y; 3],
            uvs: vec![Vec2::ZERO; 3],
            colors: vec![Vec4::ONE; 3],
            extent: Vec3::splat(2.0),
            center: Vec3::ZERO,
            skin: Skin {
                bones: vec![
                    SkinBone { name: "Jaw".into(), parent: None, pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                    SkinBone { name: "LowerLip".into(), parent: Some(0), pos: Vec3::new(0.0, -0.2, 0.0), rot: Mat3::IDENTITY },
                ],
                corner_bones: vec![[0, 1, 0, 0]; 3],
                corner_weights: vec![[0.5, 0.5, 0.0, 0.0]; 3],
                corner_vertex: vec![0, 1, 2],
                vertex_bones: vec![],
                vertex_weights: vec![],
            },
            firsts: vec![0, 1, 2],
            corner_unique: vec![0, 1, 2],
            facs: Some(facs),
            whole: true,
        };

        // 1. Animated Jaw (pos.y = +0.5) + FACS JawDrop (pos.y = -0.25) -> net pos.y = +0.25,
        //    and child LowerLip inherits Jaw's composed transform.
        let mats = matrices(&doc, head, &base, Vec3::ONE).expect("animated + FACS must produce matrices");
        assert!((mats[0].pos.y - 0.25).abs() < 1e-4, "expected Jaw pos.y=0.25, got {:?}", mats[0].pos);
        assert!((mats[1].pos.y - 0.25).abs() < 1e-4, "expected child LowerLip to inherit Jaw FACS, got {:?}", mats[1].pos);

        // 2. When avatar_face::step() already baked the exact FACS offset into Bone.Transform,
        //    matrices() must NOT double-apply it (pos.y stays -0.25, not -0.50).
        let facs_only = Xform { pos: Vec3::new(0.0, -0.25, 0.0), rot: Mat3::IDENTITY };
        doc.dom
            .get_by_ref_mut(jaw)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("Transform"), Variant::CFrame(facs_only.to_cframe()));
        doc.revision += 1;
        let mats2 = matrices(&doc, head, &base, Vec3::ONE).expect("baked FACS must produce matrices");
        assert!((mats2[0].pos.y - (-0.25)).abs() < 1e-4, "must not double-apply baked FACS, got {:?}", mats2[0].pos);
    }

    #[test]
    fn assembly_scope_finds_bones_across_accessory_folder_nested_model_and_workspace() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));

        // 1. Character Model with RootPart holding a Bone, and skinned MeshParts
        //    under an Accessory, a Folder, and a nested sub-Model.
        let character = dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        let root_part = dom.insert(character, InstanceBuilder::new("MeshPart").with_name("RootPart"));
        let _root_bone = dom.insert(root_part, InstanceBuilder::new("Bone").with_name("Spine"));

        let acc = dom.insert(character, InstanceBuilder::new("Accessory").with_name("Coat"));
        let acc_handle = dom.insert(acc, InstanceBuilder::new("MeshPart").with_name("Handle"));
        dom.insert(
            acc_handle,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(root_part))
                .with_property("Part1", Variant::Ref(acc_handle)),
        );

        let folder = dom.insert(character, InstanceBuilder::new("Folder").with_name("Armor"));
        let folder_part = dom.insert(folder, InstanceBuilder::new("MeshPart").with_name("Chest"));
        dom.insert(
            folder_part,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(root_part))
                .with_property("Part1", Variant::Ref(folder_part)),
        );

        let sub_model = dom.insert(character, InstanceBuilder::new("Model").with_name("SubRig"));
        let sub_part = dom.insert(sub_model, InstanceBuilder::new("MeshPart").with_name("Limb"));
        dom.insert(
            sub_part,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(root_part))
                .with_property("Part1", Variant::Ref(sub_part)),
        );

        // 2. Two parts directly under Workspace welded together (no Model ancestor).
        let ws_root = dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("WsRoot"));
        let _ws_bone = dom.insert(ws_root, InstanceBuilder::new("Bone").with_name("WsBone"));
        let ws_child = dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("WsChild"));
        dom.insert(
            ws_child,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(ws_root))
                .with_property("Part1", Variant::Ref(ws_child)),
        );

        let doc = Document::from_play_dom(dom, "scope_test".into());
        for (label, part, expected_host) in [
            ("Accessory", acc_handle, root_part),
            ("Folder", folder_part, root_part),
            ("NestedModel", sub_part, root_part),
            ("Workspace", ws_child, ws_root),
        ] {
            let hosts = bone_hosts(&doc, part);
            assert!(hosts.contains(&expected_host), "{label}: bone_hosts missing root host");
            assert!(has_bones(&doc, part), "{label}: has_bones should be true");
            assert!(part_in_jointed_model(&doc, part), "{label}: part_in_jointed_model should be true");
        }
    }

    #[test]
    fn deform_non_uniform_scale_preserves_rotated_normal() {
        use rustudio_core::mesh::{Skin, SkinBone};

        // Rest normal points along +X; mesh extent is (1, 1, 1), part scale is (2, 1, 1),
        // and the bone rotates +90° around Z so +X rotates to +Y.
        let base = Base {
            positions: vec![Vec3::new(0.5, 0.0, 0.0); 3],
            normals: vec![Vec3::X; 3],
            uvs: vec![Vec2::ZERO; 3],
            colors: vec![Vec4::ONE; 3],
            extent: Vec3::ONE,
            center: Vec3::ZERO,
            skin: Skin {
                bones: vec![SkinBone { name: "Root".into(), parent: None, pos: Vec3::ZERO, rot: Mat3::IDENTITY }],
                corner_bones: vec![[0, 0, 0, 0]; 3],
                corner_weights: vec![[1.0, 0.0, 0.0, 0.0]; 3],
                corner_vertex: vec![0, 1, 2],
                vertex_bones: vec![],
                vertex_weights: vec![],
            },
            firsts: vec![0, 1, 2],
            corner_unique: vec![0, 1, 2],
            facs: None,
            whole: true,
        };
        let scale = Vec3::new(2.0, 1.0, 1.0);
        let to_part = base.extent * scale;
        let mats = vec![Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2) }];
        let (_pos, nrm) = deform(&base, &mats, scale, Vec3::ZERO);
        // Vertex shader divides `v.normal` by `s = to_part` and normalizes.
        let shaded = (nrm[0] / to_part).normalize();
        assert!((shaded - Vec3::Y).length() < 1e-5, "expected +Y normal, got {shaded:?}");
    }
}

#[cfg(test)]
mod cache_probe {
    /// `SKIN_PROBE=path cargo test skin::cache_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe_mesh_file() {
        let Ok(p) = std::env::var("SKIN_PROBE") else { return };
        let b = std::fs::read(p).unwrap();
        let m = rustudio_core::mesh::parse(&b).unwrap();
        println!("corners {} skin {:?}", m.positions.len(), m.skin.as_ref().map(|s| (s.bones.len(), s.corner_bones.len())));
        if let Some(s) = &m.skin {
            for bn in s.bones.iter().take(8) {
                println!("bone {} parent {:?} pos {:?}", bn.name, bn.parent, bn.pos);
            }
        }
        let f = rustudio_core::mesh::parse_mesh_facs(&b);
        println!("facs {:?}", f.as_ref().map(|f| (f.bones.len(), f.controls.len(), f.cols, f.two.len(), f.three.len())));
        if let Some(f) = f {
            println!("controls {:?}", &f.controls);
            println!("bones {:?}", &f.bones[..f.bones.len().min(12)]);
        }
    }
}
