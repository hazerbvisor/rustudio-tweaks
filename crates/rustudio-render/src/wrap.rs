//! Layered clothing: Accessories whose Handle has a WrapLayer, fitted onto
//! the character's WrapTarget cages (Studio 0.747, checks/mesh-deform/AUDIT.md (d)).
//!
//! - Each body MeshPart's WrapTarget names its outer cage mesh, placed by
//!   CageOrigin in the part and stretched like the part's mesh (Size over the
//!   mesh's own extent).
//! - A WrapLayer names the garment's inner cage (ReferenceMeshContent, at
//!   ReferenceOrigin) and outer cage (CageMeshContent, at CageOrigin).
//!   Cages are cut from Roblox's one cage template, so a garment's inner cage
//!   vertex and a body cage vertex are the same point of the template when
//!   their UVs are equal: that pairs them.
//! - Layers go on in Order (lowest first): each layer fits its inner cage onto
//!   the current target surface via Studio's radial basis cage field
//!   (`cage_rbf.rs`). The same inner-cage field deforms the garment's render
//!   mesh and expands its covered outer-cage vertices (scaled by `Puffiness`,
//!   which controls how far the outer cage sits for subsequent layers while
//!   leaving the layer's own mesh unchanged). Uncovered regions carry the
//!   previous surface forward unchanged.
//! - The fit is made once, in the pose the character has then; per frame the
//!   garment is skinned (skin_gpu.rs), not fitted again: Studio moves a
//!   garment point by the garment mesh's own weights, each mesh bone being
//!   the body part of the same name, times that part's motion since the fit
//!   (marker garments in Studio: 0.004 studs; with the sleeves weighted to
//!   the upper arm nothing moved when the elbow bent). AutoSkin
//!   EnabledOverride, or a garment without weights, takes the weights from
//!   the body cage points nearest to it instead.
//! - A garment is drawn with the body part its accessory is held to.
//!
//! Fitting runs on a background thread once per set of garments.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use glam::{Vec2, Vec3};
use rbx_dom_weak::types::{Ref, Variant};

use rustudio_core::doc::Document;
use rustudio_core::math::Xform;
use crate::scene::{content_string, f32_of, vec3_of, xform_of};

/// A garment piece drawn with one body part, in that part's space.
#[derive(Clone)]
pub struct Piece {
    pub part: Ref,
    /// The garment's Handle (its texture and colour).
    pub handle: Ref,
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub uvs: Vec<Vec2>,
}

/// A fitted garment as a skinned mesh whose bones are body parts.
pub struct Garment {
    /// The garment's Handle (its texture and colour).
    pub handle: Ref,
    /// The body part it is drawn with (the most weight) and its space.
    pub owner: Ref,
    /// The garment in `owner`'s fitting-time space (skin.rs Base: unit box
    /// positions, bones = `parts`).
    pub base: Arc<crate::skin::Base>,
    /// Per bone: the body part and its CFrame when fitted.
    pub parts: Vec<(Ref, Xform)>,
    /// A key for the GPU skinning source (unique per fitting and layer).
    pub key: String,
}

/// Everything fitted on one character.
pub struct Fitted {
    pub pieces: Vec<Piece>,
    pub garments: Vec<Garment>,
    /// Garment vertices that found their inner cage point on the target by
    /// UV, out of all inner-cage vertices (per layer, in Order).
    pub matched: Vec<(usize, usize)>,
}

struct Target {
    part: Ref,
    name: String,
    xf: Xform,
    size: Vec3,
    initial_size: Option<Vec3>,
    mesh: String,
    cage: String,
    origin: Xform,
}

struct Layer {
    handle: Ref,
    xf: Xform,
    size: Vec3,
    initial_size: Option<Vec3>,
    mesh: String,
    inner: String,
    inner_origin: Xform,
    outer: String,
    outer_origin: Xform,
    order: i32,
    puffiness: f32,
    auto_skin: AutoSkin,
    /// The body part the accessory is held to (the garment is drawn with it).
    attached: Option<Ref>,
}

/// WrapLayer.AutoSkin: where a garment's per-frame skinning weights come
/// from. Disabled / EnabledPreserve keep the garment mesh's own weights
/// (its bones are named like the body parts); EnabledOverride, or a garment
/// with no weights, takes them from the body it fits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AutoSkin {
    Disabled,
    EnabledPreserve,
    EnabledOverride,
}

struct Job {
    targets: Vec<Target>,
    layers: Vec<Layer>,
}

#[derive(Clone)]
enum State {
    Pending,
    Ready(Arc<Fitted>),
    Failed(String),
}

fn states() -> &'static Mutex<HashMap<String, State>> {
    static S: OnceLock<Mutex<HashMap<String, State>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The body part a layered accessory's Handle is held to (its
/// AccessoryWeld / AccessoryRigidConstraint / weld): the garment is drawn
/// with that part.
fn attached_part(doc: &Document, handle: Ref) -> Option<Ref> {
    let h = doc.dom.get_by_ref(handle)?;
    for c in h.children() {
        let Some(class) = doc.class_of(*c) else { continue };
        let other = |a: &str, b: &str| -> Option<Ref> {
            let pa = match doc.prop(*c, a) {
                Some(Variant::Ref(r)) => r,
                _ => Ref::none(),
            };
            let pb = match doc.prop(*c, b) {
                Some(Variant::Ref(r)) => r,
                _ => Ref::none(),
            };
            let (pa, pb) = if class == "RigidConstraint" {
                let up = |r: Ref| doc.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
                (up(pa), up(pb))
            } else {
                (pa, pb)
            };
            if pa == handle && !pb.is_none() {
                Some(pb)
            } else if pb == handle && !pa.is_none() {
                Some(pa)
            } else {
                None
            }
        };
        let got = match class.as_str() {
            "RigidConstraint" => other("Attachment0", "Attachment1"),
            "Weld" | "ManualWeld" | "WeldConstraint" | "Motor6D" => other("Part0", "Part1"),
            _ => None,
        };
        if got.is_some() {
            return got;
        }
    }
    None
}

/// Whether `part` draws one of `model`'s layered garments (the part its
/// accessory is held to): it then redraws when the other body parts move,
/// the garment being skinned to them.
pub fn draws_garment(doc: &Document, model: Ref, part: Ref) -> bool {
    let Some(m) = doc.dom.get_by_ref(model) else { return false };
    // Characters are Models: a MeshPart straight under Workspace (or a
    // Folder) holds no garment, and scanning its thousands of siblings for
    // every such part made reading a place quadratic.
    if m.class != "Model" {
        return false;
    }
    m.children().iter().any(|c| {
        doc.class_of(*c).is_some_and(|k| rustudio_core::doc::is_a(&k, "Accoutrement"))
            && rustudio_core::default_scripts::child_named(doc, *c, "Handle")
                .is_some_and(|h| is_layered_handle(doc, h) && attached_part(doc, h) == Some(part))
    })
}

/// Changes whenever a fitting finished.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Another thread's character work finished (hsr.rs): redraw.
pub fn bump_generation() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub enum Lookup {
    /// No layered clothing on this character.
    None,
    Pending,
    Ready(Arc<Fitted>),
    Failed(String),
}

fn child_of_class(doc: &Document, parent: Ref, class: &str) -> Option<Ref> {
    doc.dom
        .get_by_ref(parent)?
        .children()
        .iter()
        .copied()
        .find(|c| doc.class_of(*c).is_some_and(|k| k == class))
}

fn cf(doc: &Document, r: Ref, key: &str) -> Xform {
    match doc.prop(r, key) {
        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
    }
}

fn content(doc: &Document, r: Ref, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| content_string(doc.prop(r, k)))
        .filter(|s| !s.is_empty())
}

/// Whether a part is a layered garment's Handle (drawn through its
/// character/mannequin's fitting, not on its own).
pub fn is_layered_handle(doc: &Document, part: Ref) -> bool {
    child_of_class(doc, part, "WrapLayer")
        .is_some_and(|w| !matches!(doc.prop(w, "Enabled"), Some(Variant::Bool(false))))
        && doc
            .dom
            .get_by_ref(part)
            .and_then(|p| doc.dom.get_by_ref(p.parent()))
            .and_then(|acc| doc.dom.get_by_ref(acc.parent()))
            .is_some_and(|m| {
                m.children().iter().any(|c| {
                    doc.class_of(*c).is_some_and(|k| {
                        k == "Humanoid"
                            || (k == "MeshPart" && child_of_class(doc, *c, "WrapTarget").is_some())
                    })
                })
            })
}

/// The fitted layered clothing of the character `model` (queued on first ask).
pub fn fitted(doc: &Document, model: Ref) -> Lookup {
    let Some(m) = doc.dom.get_by_ref(model) else {
        return Lookup::None;
    };
    let mut targets = Vec::new();
    let mut layers = Vec::new();
    for c in m.children() {
        let Some(class) = doc.class_of(*c) else {
            continue;
        };
        if class == "MeshPart" {
            if let Some(w) = child_of_class(doc, *c, "WrapTarget") {
                let (Some(mesh), Some(cage), Some(xf)) = (
                    content(doc, *c, &["MeshContent", "MeshId"]),
                    content(doc, w, &["CageMeshContent", "CageMeshId"]),
                    xform_of(doc, *c),
                ) else {
                    continue;
                };
                targets.push(Target {
                    part: *c,
                    name: doc.dom.get_by_ref(*c).map(|i| i.name.clone()).unwrap_or_default(),
                    xf,
                    size: vec3_of(doc.prop(*c, "Size")).unwrap_or(Vec3::ONE),
                    initial_size: crate::skin::initial_size_of(doc, *c),
                    mesh,
                    cage,
                    origin: cf(doc, w, "CageOrigin"),
                });
            }
        } else if class == "Accessory" {
            let Some(h) = rustudio_core::default_scripts::child_named(doc, *c, "Handle") else {
                continue;
            };
            if !is_layered_handle(doc, h) {
                continue;
            }
            let Some(w) = child_of_class(doc, h, "WrapLayer") else {
                continue;
            };
            let (Some(mesh), Some(inner), Some(outer), Some(xf)) = (
                content(doc, h, &["MeshContent", "MeshId"]),
                content(doc, w, &["ReferenceMeshContent", "ReferenceMeshId"]),
                content(doc, w, &["CageMeshContent", "CageMeshId"]),
                xform_of(doc, h),
            ) else {
                continue;
            };
            layers.push(Layer {
                handle: h,
                xf,
                size: vec3_of(doc.prop(h, "Size")).unwrap_or(Vec3::ONE),
                initial_size: crate::skin::initial_size_of(doc, h),
                mesh,
                inner,
                inner_origin: cf(doc, w, "ReferenceOrigin"),
                outer,
                outer_origin: cf(doc, w, "CageOrigin"),
                order: match doc.prop(w, "Order") {
                    Some(Variant::Int32(o)) => o,
                    Some(Variant::Int64(o)) => o as i32,
                    _ => 1,
                },
                attached: attached_part(doc, h),
                auto_skin: match doc.prop(w, "AutoSkin") {
                    Some(Variant::Enum(e)) if e.to_u32() == 1 => AutoSkin::EnabledPreserve,
                    Some(Variant::Enum(e)) if e.to_u32() == 2 => AutoSkin::EnabledOverride,
                    _ => AutoSkin::Disabled,
                },
                // Studio clamps Puffiness to [-1, 1] in its setter (Studio:
                // maxss .rdata Studio = -1, minss Studio = 1); default 1
                // (FInt WrapPuffinessDefaultPercent = 100). The fit doesn't use it:
                // Studio 0.747's jacket draws pixel-identical at Puffiness 0.1,
                // 0.5 and 1 (set through the description, or on the WrapLayer
                // and refitted; checks/mesh-deform/AUDIT.md (d)).
                puffiness: f32_of(doc.prop(w, "Puffiness"))
                    .unwrap_or(rustudio_core::mech::WRAP_PUFFINESS_DEFAULT)
                    .clamp(
                        rustudio_core::mech::WRAP_PUFFINESS_MIN,
                        rustudio_core::mech::WRAP_PUFFINESS_MAX,
                    ),
            });
        }
    }
    if layers.is_empty() || targets.is_empty() {
        return Lookup::None;
    }
    layers.sort_by_key(|l| l.order);
    let key = format!(
        "{model:?}|{}|{}",
        targets
            .iter()
            .map(|t| format!("{:?}:{}:{}", t.part, t.mesh, t.cage))
            .collect::<Vec<_>>()
            .join(","),
        layers
            .iter()
            .map(|l| format!(
                "{:?}:{}:{}:{}:{}:{}:{:?}",
                l.handle, l.mesh, l.inner, l.outer, l.order, l.puffiness, l.auto_skin
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut s = states().lock().unwrap_or_else(|e| e.into_inner());
    match s.get(&key) {
        Some(State::Ready(f)) => return Lookup::Ready(f.clone()),
        Some(State::Pending) => return Lookup::Pending,
        Some(State::Failed(e)) => return Lookup::Failed(e.clone()),
        None => {}
    }
    s.insert(key.clone(), State::Pending);
    drop(s);
    let job = Job { targets, layers };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("layered clothing".into())
        .spawn(move || {
            let st = match fit(&job) {
                Ok(f) => State::Ready(Arc::new(f)),
                Err(e) => State::Failed(e),
            };
            states()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, st);
            GENERATION.fetch_add(1, Ordering::Relaxed);
        })
        .ok();
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let mut ids: Vec<String> = Vec::new();
        for t in &job.targets {
            ids.push(t.mesh.clone());
            ids.push(t.cage.clone());
        }
        for l in &job.layers {
            ids.push(l.mesh.clone());
            ids.push(l.inner.clone());
            ids.push(l.outer.clone());
        }
        ids.sort();
        ids.dedup();
        for id in &ids {
            let _ = rustudio_core::assets::prefetch_content_async(id).await;
        }
        rustudio_core::studio_vfs::sleep_ms(0).await;
        let st = match fit(&job) {
            Ok(f) => State::Ready(Arc::new(f)),
            Err(e) => State::Failed(e),
        };
        states()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, st);
        GENERATION.fetch_add(1, Ordering::Relaxed);
    });
    Lookup::Pending
}

fn mesh(id: &str) -> Result<rustudio_core::mesh::MeshData, String> {
    let b = rustudio_core::assets::content_blocking(id)?;
    rustudio_core::mesh::parse(&b).map_err(|e| format!("{id}: {e}"))
}

/// A cage's distinct vertices (position, uv), welded from the triangle list.
fn cage_points(m: &rustudio_core::mesh::MeshData) -> Vec<(Vec3, Vec2)> {
    let mut seen = HashMap::new();
    let mut out = Vec::new();
    for (p, uv) in m.positions.iter().zip(&m.uvs) {
        let k = (
            (p.x * 1e4) as i64,
            (p.y * 1e4) as i64,
            (p.z * 1e4) as i64,
            (uv.x * 1e5) as i64,
            (uv.y * 1e5) as i64,
        );
        if seen.insert(k, ()).is_none() {
            out.push((*p, *uv));
        }
    }
    out
}

/// Mesh-space point → world, the way a MeshPart stretches its mesh: the
/// part's Size over the render mesh's own extent (`fit`), then `origin` in
/// the part, then the part.
fn place(xf: &Xform, origin: &Xform, fit: Vec3, p: Vec3) -> Vec3 {
    xf.apply(origin.apply(p * fit))
}

fn fit_scale(size: Vec3, initial_size: Option<Vec3>, m: &rustudio_core::mesh::MeshData) -> Vec3 {
    let base = initial_size.unwrap_or_else(|| m.max - m.min);
    size / base.max(Vec3::splat(1e-4))
}

/// UV key for pairing template vertices.
fn uv_key(uv: Vec2) -> (i64, i64) {
    ((uv.x * 1e4).round() as i64, (uv.y * 1e4).round() as i64)
}

/// Applies Studio's `Puffiness` interpolation to an expanded outer-cage vertex:
/// positive puffiness lerps from the previous surface toward the expanded outer
/// cage (`1.0` = full expansion, `0.0` = flush with previous surface); negative
/// puffiness compresses from the previous surface toward the base body cage.
fn apply_puffiness(prev: Vec3, expanded: Vec3, base: Vec3, puffiness: f32) -> Vec3 {
    if puffiness >= 0.0 {
        prev.lerp(expanded, puffiness)
    } else {
        prev.lerp(base, -puffiness)
    }
}

/// Minimum outer-vs-inner displacement squared (`1e-3` studs) for a cage vertex
/// to count as covered by a garment layer.
const COVER_EPS_SQ: f32 = 1e-6;

/// A cage the next layer fits onto: world positions, uvs, owning part.
struct Surface {
    points: Vec<Vec3>,
    uvs: Vec<Vec2>,
    parts: Vec<usize>,
}

fn nearest_k(points: &[Vec3], p: Vec3, k: usize) -> Vec<(usize, f32)> {
    let mut best: Vec<(usize, f32)> = Vec::with_capacity(k + 1);
    for (i, q) in points.iter().enumerate() {
        let d = q.distance_squared(p);
        if best.len() < k || d < best[best.len() - 1].1 {
            let at = best.partition_point(|b| b.1 <= d);
            best.insert(at, (i, d));
            best.truncate(k);
        }
    }
    best
}

fn fit(job: &Job) -> Result<Fitted, String> {
    // Body cages in world space.
    let mut surface = Surface {
        points: Vec::new(),
        uvs: Vec::new(),
        parts: Vec::new(),
    };
    let parts: Vec<(Ref, Xform)> = job.targets.iter().map(|t| (t.part, t.xf)).collect();
    for (ti, t) in job.targets.iter().enumerate() {
        let render = mesh(&t.mesh)?;
        let cage = mesh(&t.cage)?;
        let s = fit_scale(t.size, t.initial_size, &render);
        for (p, uv) in cage_points(&cage) {
            surface.points.push(place(&t.xf, &t.origin, s, p));
            surface.uvs.push(uv);
            surface.parts.push(ti);
        }
    }
    let base_points = surface.points.clone();
    // Static UV index over the body's composed template cage (kept in place across
    // layers so uncovered regions never drift or drop template vertices).
    let by_uv: HashMap<(i64, i64), usize> = surface
        .uvs
        .iter()
        .enumerate()
        .map(|(i, uv)| (uv_key(*uv), i))
        .collect();
    let mut pieces = Vec::new();
    let mut garments = Vec::new();
    let mut matched = Vec::new();
    for l in &job.layers {
        let render = mesh(&l.mesh)?;
        let inner = mesh(&l.inner)?;
        let outer = mesh(&l.outer)?;
        let s = fit_scale(l.size, l.initial_size, &render);
        // Inner cage: where it is, and where its template point is on the target.
        let inner_pts = cage_points(&inner);
        let mut rest = Vec::with_capacity(inner_pts.len());
        let mut goal = Vec::with_capacity(inner_pts.len());
        let mut owner = Vec::with_capacity(inner_pts.len());
        let mut hits = 0;
        let mut on_target = Vec::with_capacity(inner_pts.len());
        let mut matched_inner: HashMap<(i64, i64), (Vec3, usize)> = HashMap::new();
        for (p, uv) in &inner_pts {
            let at = place(&l.xf, &l.inner_origin, s, *p);
            let k = uv_key(*uv);
            let j = match by_uv.get(&k) {
                Some(&j) => {
                    hits += 1;
                    on_target.push(true);
                    matched_inner.insert(k, (at, j));
                    j
                }
                // Not on the template: the nearest target point by UV (used only
                // by the IDW fallback / part-ownership lookup, not RBF centres).
                None => {
                    on_target.push(false);
                    surface
                        .uvs
                        .iter()
                        .enumerate()
                        .min_by(|a, b| {
                            a.1.distance_squared(*uv)
                                .total_cmp(&b.1.distance_squared(*uv))
                        })
                        .map(|(j, _)| j)
                        .unwrap_or(0)
                }
            };
            rest.push(at);
            goal.push(surface.points.get(j).copied().unwrap_or(at));
            owner.push(surface.parts.get(j).copied().unwrap_or(0));
        }
        matched.push((hits, inner_pts.len()));
        if rest.is_empty() {
            continue;
        }
        // Studio's layered-clothing cage field (cage_rbf.rs): solve a single
        // inner-cage RBF from matched template inner vertices to the current
        // surface, then evaluate it on both the garment's render mesh and its
        // covered outer-cage vertices (those displaced from the inner cage).
        // Because the inner-cage RBF includes a linear polynomial, garment
        // thickness and flare scale and rotate with the body's local shape
        // instead of clamping to unscaled mannequin offsets, while also solving
        // a ~2x smaller (8x faster) system per layer.
        let outer_pts = cage_points(&outer);
        let mut covered_by_surf: HashMap<usize, (Vec3, f32)> = HashMap::new();
        for (p, uv) in &outer_pts {
            let at_out = place(&l.xf, &l.outer_origin, s, *p);
            if let Some(&(at_in, surf_idx)) = matched_inner.get(&uv_key(*uv)) {
                let d2 = at_out.distance_squared(at_in);
                if d2 > COVER_EPS_SQ {
                    match covered_by_surf.get_mut(&surf_idx) {
                        Some(entry) if d2 > entry.1 => *entry = (at_out, d2),
                        None => {
                            covered_by_surf.insert(surf_idx, (at_out, d2));
                        }
                        _ => {}
                    }
                }
            }
        }
        let covered_outer: Vec<(usize, Vec3)> = covered_by_surf
            .into_iter()
            .map(|(surf_idx, (at_out, _))| (surf_idx, at_out))
            .collect();
        let corner_world: Vec<Vec3> = render
            .positions
            .iter()
            .map(|p| l.xf.apply((*p - (render.min + render.max) * 0.5) * s))
            .collect();
        let rbf_fit = {
            let mut c_rest = Vec::with_capacity(hits);
            let mut c_goal = Vec::with_capacity(hits);
            for k in 0..inner_pts.len() {
                if on_target[k] {
                    c_rest.push(rest[k]);
                    c_goal.push(goal[k]);
                }
            }
            // Each distinct render vertex once, followed by the covered outer-cage points.
            let mut uniq: Vec<Vec3> = Vec::new();
            let mut at: HashMap<[u32; 3], usize> = HashMap::new();
            let corner_ix: Vec<usize> = corner_world
                .iter()
                .map(|p| *at.entry(p.to_array().map(f32::to_bits)).or_insert_with(|| {
                    uniq.push(*p);
                    uniq.len() - 1
                }))
                .collect();
            let nu = uniq.len();
            uniq.extend(covered_outer.iter().map(|(_, p)| *p));
            rustudio_core::cage_rbf::fit_points(&c_rest, &c_goal, &uniq).map(|q| {
                let corners: Vec<Vec3> = corner_ix.iter().map(|i| q[*i]).collect();
                (corners, q[nu..].to_vec())
            })
        };
        // Fit a point bound to the inner cage: where it goes, its main
        // body part and its weight per body part (target index, weight).
        let fit_weighted = |p: Vec3| -> (Vec3, usize, Vec<(usize, f32)>) {
            let near = nearest_k(&rest, p, 4);
            let ws: Vec<f32> = near.iter().map(|(_, d)| 1.0 / (d + 1e-6)).collect();
            let total: f32 = ws.iter().sum();
            let (mut base, mut to) = (Vec3::ZERO, Vec3::ZERO);
            let mut per: Vec<(usize, f32)> = Vec::new();
            for ((i, _), w) in near.iter().zip(&ws) {
                base += rest[*i] * (w / total);
                to += goal[*i] * (w / total);
                let o = owner[*i];
                match per.iter_mut().find(|e| e.0 == o) {
                    Some(e) => e.1 += w / total,
                    None => per.push((o, w / total)),
                }
            }
            (to + (p - base), owner[near[0].0], per)
        };
        // Compute fitted world positions, per-part skin weights, and post-RBF
        // deformed normals in one pass (avoids evaluating fit_weighted twice).
        let n_corners = render.positions.len();
        let mut pos_w = Vec::with_capacity(n_corners);
        let mut primary_owner = Vec::with_capacity(n_corners);
        let mut infl: Vec<Vec<(usize, f32)>> = Vec::with_capacity(n_corners);
        let mut weight_by_part = vec![0f32; parts.len()];
        // The garment's own weights (Studio, AutoSkin Disabled: sleeve
        // markers weighted to the upper arm stay with it when the elbow
        // bends): each mesh bone is the body part of the same name, a
        // bone with no such part its nearest named ancestor's.
        let own = render.skin.as_ref().filter(|_| l.auto_skin != AutoSkin::EnabledOverride);
        let bone_part: Vec<Option<usize>> = own
            .map(|sk| {
                (0..sk.bones.len())
                    .map(|b| {
                        let mut at = Some(b);
                        while let Some(i) = at {
                            if let Some(t) = job.targets.iter().position(|t| t.name == sk.bones[i].name) {
                                return Some(t);
                            }
                            at = sk.bones[i].parent;
                        }
                        None
                    })
                    .collect()
            })
            .unwrap_or_default();
        let fallback = job
            .targets
            .iter()
            .position(|t| t.name == "LowerTorso")
            .or_else(|| job.targets.iter().position(|t| t.name == "UpperTorso"))
            .unwrap_or(0);
        for i in 0..n_corners {
            let (q, o, mut per) = fit_weighted(corner_world[i]);
            let q = rbf_fit.as_ref().map_or(q, |(f, _)| f[i]);
            if let Some(sk) = own {
                // Raw u8/255 weights, as a skinned MeshPart uses them.
                per.clear();
                for k in 0..4 {
                    let (b, w) = (sk.corner_bones[i][k] as usize, sk.corner_weights[i][k]);
                    if w <= 0.0 || b >= sk.bones.len() {
                        continue;
                    }
                    let t = bone_part[b].unwrap_or(fallback);
                    match per.iter_mut().find(|e| e.0 == t) {
                        Some(e) => e.1 += w,
                        None => per.push((t, w)),
                    }
                }
                for e in &per {
                    weight_by_part[e.0] += e.1;
                }
            } else {
                per.sort_by(|a, b| b.1.total_cmp(&a.1));
                per.truncate(4);
                let t: f32 = per.iter().map(|e| e.1).sum();
                for e in &mut per {
                    e.1 /= t.max(1e-6);
                    weight_by_part[e.0] += e.1;
                }
            }
            pos_w.push(q);
            primary_owner.push(o);
            infl.push(per);
        }
        let src_nrm_w: Vec<Vec3> = (0..n_corners)
            .map(|i| (l.xf.rot * render.normals.get(i).copied().unwrap_or(Vec3::Y)).normalize_or_zero())
            .collect();
        let nrm_w = deformed_normals(&corner_world, &src_nrm_w, &pos_w);

        // The garment itself, cut by body part.
        let mut by_part: HashMap<usize, Piece> = HashMap::new();
        for tri in 0..n_corners / 3 {
            let i0 = tri * 3;
            let o = if primary_owner[i0 + 1] == primary_owner[i0 + 2] {
                primary_owner[i0 + 1]
            } else {
                primary_owner[i0]
            };
            let (part, pxf) = parts[o];
            let inv = pxf.inverse();
            let piece = by_part.entry(o).or_insert_with(|| Piece {
                part,
                handle: l.handle,
                positions: Vec::new(),
                normals: Vec::new(),
                uvs: Vec::new(),
            });
            for k in 0..3 {
                let i = i0 + k;
                piece.positions.push(inv.apply(pos_w[i]));
                piece.normals.push((inv.rot * nrm_w[i]).normalize_or_zero());
                piece
                    .uvs
                    .push(render.uvs.get(i).copied().unwrap_or_default());
            }
        }
        pieces.extend(by_part.into_values());
        // The same garment as one mesh skinned to the body parts.
        {
            // Drawn with the part the accessory is held to (scene.rs redraws
            // that part when the others move), else the one with most weight.
            let main = l
                .attached
                .and_then(|a| parts.iter().position(|p| p.0 == a))
                .unwrap_or_else(|| (0..parts.len()).max_by(|a, b| weight_by_part[*a].total_cmp(&weight_by_part[*b])).unwrap_or(0));
            let (owner_ref, owner_xf) = parts[main];
            let inv = owner_xf.inverse();
            let local: Vec<Vec3> = pos_w.iter().map(|p| inv.apply(*p)).collect();
            let (lo, hi) = local.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(a, b), p| (a.min(*p), b.max(*p)));
            let center = (lo + hi) * 0.5;
            let extent = (hi - lo).max(Vec3::splat(1e-4));
            // Bones: the body parts used, at their place in the owner's space.
            let used: Vec<usize> = (0..parts.len()).filter(|i| weight_by_part[*i] > 0.0 || *i == main).collect();
            let bones: Vec<rustudio_core::mesh::SkinBone> = used
                .iter()
                .map(|&i| {
                    // (skin.rs binds at pos − center: the garment's own centre frame)
                    let b = parts[i].1;
                    let x = Xform { pos: inv.apply(b.pos), rot: inv.rot * b.rot };
                    rustudio_core::mesh::SkinBone { name: format!("{:?}", parts[i].0), parent: None, rot: x.rot, pos: x.pos }
                })
                .collect();
            let corner_bones = infl
                .iter()
                .map(|per| {
                    let mut ids = [0u16; 4];
                    for (k, e) in per.iter().enumerate() {
                        ids[k] = used.iter().position(|u| *u == e.0).unwrap_or(0) as u16;
                    }
                    ids
                })
                .collect();
            let corner_weights = infl
                .iter()
                .map(|per| {
                    let mut ws = [0f32; 4];
                    for (k, e) in per.iter().enumerate() {
                        ws[k] = e.1;
                    }
                    ws
                })
                .collect();
            let n = local.len();
            let base = crate::skin::Base {
                positions: local.iter().map(|p| (*p - center) / extent).collect(),
                normals: (0..n)
                    .map(|i| (inv.rot * nrm_w[i]).normalize_or_zero() * extent)
                    .collect(),
                uvs: (0..n).map(|i| render.uvs.get(i).copied().unwrap_or_default()).collect(),
                colors: Vec::new(),
                extent,
                center,
                skin: rustudio_core::mesh::Skin {
                    bones,
                    corner_bones,
                    corner_weights,
                    corner_vertex: (0..n as u32).collect(),
                    vertex_bones: Vec::new(),
                    vertex_weights: Vec::new(),
                },
                firsts: (0..n as u32).collect(),
                corner_unique: (0..n as u32).collect(),
                facs: None,
                whole: true,
            };
            garments.push(Garment {
                handle: l.handle,
                owner: owner_ref,
                base: Arc::new(base),
                parts: used.iter().map(|&i| parts[i]).collect(),
                key: format!("wrap:{}:{:?}", GENERATION.load(Ordering::Relaxed), l.handle),
            });
        }
        // Advance only the template vertices covered by this layer's outer cage
        // (scaled by Puffiness), carrying uncovered body regions forward
        // unchanged so unrelated layers (e.g. shoes, jackets) never drift or
        // corrupt the surface worn by subsequent layers (e.g. skirts).
        for (k, &(surf_idx, at_out)) in covered_outer.iter().enumerate() {
            let expanded = match &rbf_fit {
                Some((_, f)) => f[k],
                None => fit_weighted(at_out).0,
            };
            let prev = surface.points[surf_idx];
            surface.points[surf_idx] =
                apply_puffiness(prev, expanded, base_points[surf_idx], l.puffiness);
        }
    }
    Ok(Fitted { pieces, garments, matched })
}

/// Recomputes vertex normals after non-rigid RBF cage deformation by rotating
/// each authored vertex normal with its incident triangles' local tangent-frame
/// deformation rotation (`D * S^T`), weighted by deformed triangle area and
/// welded across coincident corners sharing the same authored normal (preserving
/// both smooth curved cloth and crisp authored hard edges, and bit-exact when
/// undeformed). Runs once during background fit (zero per-frame cost).
fn deformed_normals(src_pos: &[Vec3], src_nrm: &[Vec3], dst_pos: &[Vec3]) -> Vec<Vec3> {
    let n = src_pos.len();
    if n < 3 || src_nrm.len() != n || dst_pos.len() != n {
        return src_nrm.to_vec();
    }
    let key_of = |i: usize| -> ([i64; 3], [i32; 3]) {
        let p = src_pos[i];
        let nn = src_nrm[i];
        (
            [
                (p.x * 1e4).round() as i64,
                (p.y * 1e4).round() as i64,
                (p.z * 1e4).round() as i64,
            ],
            [
                (nn.x * 100.0).round() as i32,
                (nn.y * 100.0).round() as i32,
                (nn.z * 100.0).round() as i32,
            ],
        )
    };
    let mut keys = Vec::with_capacity(n);
    let mut accum: HashMap<([i64; 3], [i32; 3]), Vec3> = HashMap::with_capacity(n / 2);
    for i in 0..n {
        keys.push(key_of(i));
    }
    for tri in 0..n / 3 {
        let i0 = tri * 3;
        let sa = src_pos[i0 + 1] - src_pos[i0];
        let sb = src_pos[i0 + 2] - src_pos[i0];
        let sn_raw = sa.cross(sb);
        let da = dst_pos[i0 + 1] - dst_pos[i0];
        let db = dst_pos[i0 + 2] - dst_pos[i0];
        let dn_raw = da.cross(db);
        let area = dn_raw.length();
        let rot = if sn_raw.length_squared() > 1e-12
            && area > 1e-6
            && sa.length_squared() > 1e-12
            && da.length_squared() > 1e-12
        {
            let ns = sn_raw.normalize();
            let us = sa.normalize();
            let vs = ns.cross(us);
            let nd = dn_raw / area;
            let ud = da.normalize();
            let vd = nd.cross(ud);
            let s_mat = glam::Mat3::from_cols(us, vs, ns);
            let d_mat = glam::Mat3::from_cols(ud, vd, nd);
            d_mat * s_mat.transpose()
        } else {
            glam::Mat3::IDENTITY
        };
        let w = area.max(1e-6);
        for k in 0..3 {
            let idx = i0 + k;
            let rotated = rot * src_nrm[idx];
            *accum.entry(keys[idx]).or_insert(Vec3::ZERO) += rotated * w;
        }
    }
    (0..n)
        .map(|i| {
            let sum = accum.get(&keys[i]).copied().unwrap_or(src_nrm[i]);
            if sum.length_squared() > 1e-12 {
                sum.normalize()
            } else {
                src_nrm[i].normalize_or_zero()
            }
        })
        .collect()
}

/// This frame's palette for a garment (bone i: its body part's motion since
/// the fitting, in the garment's centre frame), or None while every part
/// keeps its fitting-time place relative to the owner.
pub fn garment_palette(doc: &Document, g: &Garment) -> Option<Vec<Xform>> {
    let owner_now = xform_of(doc, g.owner)?;
    let owner_fit = g.parts.iter().find(|p| p.0 == g.owner).map(|p| p.1)?;
    let (oi, fi) = (owner_now.inverse(), owner_fit.inverse());
    let c = g.base.center;
    let mut moved = false;
    let mut out = Vec::with_capacity(g.parts.len());
    for (part, fit) in &g.parts {
        let now = xform_of(doc, *part).unwrap_or(*fit);
        let a = Xform { pos: oi.apply(now.pos), rot: oi.rot * now.rot };
        let b = Xform { pos: fi.apply(fit.pos), rot: fi.rot * fit.rot };
        let bi = b.inverse();
        let m = Xform { pos: a.apply(bi.pos), rot: a.rot * bi.rot };
        moved |= m.pos.length_squared() > 1e-10 || !m.rot.abs_diff_eq(glam::Mat3::IDENTITY, 1e-6);
        out.push(Xform { pos: m.rot * c + m.pos - c, rot: m.rot });
    }
    let _ = moved;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    #[test]
    fn deformed_normals_preserve_identity_and_rotate_with_bend() {
        let src_pos = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let src_nrm = vec![Vec3::Y; 3];
        // Undeformed: bit-exact preservation.
        let same = deformed_normals(&src_pos, &src_nrm, &src_pos);
        for n in &same {
            assert!((*n - Vec3::Y).length() < 1e-5, "undeformed normal drifted: {n:?}");
        }
        // Rotated 90 deg around X so +Y becomes +Z (or -Z): normal must follow.
        let rot = glam::Mat3::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let dst_pos: Vec<Vec3> = src_pos.iter().map(|&p| rot * p).collect();
        let bent = deformed_normals(&src_pos, &src_nrm, &dst_pos);
        let expected = rot * Vec3::Y;
        for n in &bent {
            assert!((*n - expected).length() < 1e-5, "expected {expected:?}, got {n:?}");
        }
    }

    #[test]
    fn is_layered_handle_accepts_mannequin_with_wrap_target() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        let mannequin = dom.insert(ws, InstanceBuilder::new("Model").with_name("Mannequin"));
        let torso = dom.insert(mannequin, InstanceBuilder::new("MeshPart").with_name("Torso"));
        let _target = dom.insert(torso, InstanceBuilder::new("WrapTarget").with_name("WrapTarget"));
        let acc = dom.insert(mannequin, InstanceBuilder::new("Accessory").with_name("Jacket"));
        let handle = dom.insert(acc, InstanceBuilder::new("MeshPart").with_name("Handle"));
        let _layer = dom.insert(handle, InstanceBuilder::new("WrapLayer").with_name("WrapLayer"));
        let doc = Document::from_play_dom(dom, "wrap_test".into());
        assert!(is_layered_handle(&doc, handle), "WrapLayer on non-Humanoid Model with WrapTarget must fit");
    }

    #[test]
    fn apply_puffiness_interpolates_positive_and_negative() {
        let base = Vec3::new(0.0, 0.0, 1.0);
        let prev = Vec3::new(0.0, 0.0, 1.2);
        let expanded = Vec3::new(0.0, 0.0, 1.6);
        assert!((apply_puffiness(prev, expanded, base, 1.0) - expanded).length() < 1e-6);
        assert!((apply_puffiness(prev, expanded, base, 0.0) - prev).length() < 1e-6);
        assert!(
            (apply_puffiness(prev, expanded, base, 0.5) - Vec3::new(0.0, 0.0, 1.4)).length() < 1e-6
        );
        assert!(
            (apply_puffiness(prev, expanded, base, -0.5) - Vec3::new(0.0, 0.0, 1.1)).length() < 1e-6
        );
        assert!((apply_puffiness(prev, expanded, base, -1.0) - base).length() < 1e-6);
    }

    #[test]
    fn inner_cage_rbf_scales_garment_flare_with_body_proportions() {
        // An inner mannequin cube scaled 2x onto a larger body must scale an
        // exterior garment point (e.g. flared skirt / garter) by 2x rather than
        // pinning it to an unscaled mannequin offset.
        let inner: Vec<Vec3> = [-1.0f32, 1.0]
            .into_iter()
            .flat_map(|x| {
                [-1.0f32, 1.0]
                    .into_iter()
                    .flat_map(move |y| [-1.0f32, 1.0].into_iter().map(move |z| Vec3::new(x, y, z)))
            })
            .collect();
        let body: Vec<Vec3> = inner.iter().map(|&p| p * Vec3::new(2.0, 1.5, 2.0)).collect();
        let flare = Vec3::new(1.5, 0.0, -1.5);
        let fitted = rustudio_core::cage_rbf::fit_points(&inner, &body, &[flare]).unwrap();
        assert!(
            (fitted[0] - Vec3::new(3.0, 0.0, -3.0)).length() < 1e-4,
            "expected 2x scaled flare (3, 0, -3), got {:?}",
            fitted[0]
        );
    }
}
