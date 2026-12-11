//! MeshPart collision geometry, by Enum.CollisionFidelity:
//!
//! - Box (2): the part's box (physics.rs builds it, no mesh needed).
//! - Hull (1): one convex hull of the mesh's vertices.
//! - Default (0) and PreciseConvexDecomposition (3): an approximate convex
//!   decomposition of the mesh (parry's V-HACD). Studio decomposes with its
//!   own HACD, tuned by fast-ints read from Studio:
//!   HACDConcavityMillionth 10 000 000 against HACDNormalizationDistanceMillionth
//!   1 000 000 000, i.e. pieces may be at most 1% of the mesh's size concave;
//!   rustudio decomposes at that concavity (docs/MECHANICS.md, "Collision").
//!
//! Hulls are kept in the mesh's unit box (−0.5..0.5, the same space as
//! assets::mesh_triangles), so one decomposition serves every part using the
//! mesh: each part stretches the hull points to its Size (a stretched convex
//! set stays convex). Decompositions run on background threads; results are
//! kept in memory and in ~/.cache/rustudio/collision (asset ids never change,
//! so a second run doesn't decompose again).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use glam::Vec3;
use rapier3d::parry::transformation::vhacd::{VHACDParameters, VHACD};
use rapier3d::prelude as rp;

/// Enum.CollisionFidelity values (Roblox docs).
pub const FIDELITY_DEFAULT: u32 = 0;
pub const FIDELITY_HULL: u32 = 1;
pub const FIDELITY_BOX: u32 = 2;
pub const FIDELITY_PRECISE: u32 = 3;

/// Convex pieces in the mesh's unit box.
pub type Hulls = Arc<Vec<Vec<Vec3>>>;

#[derive(Clone)]
enum State {
    Pending,
    Ready(Hulls),
    Failed,
    /// The mesh's bytes weren't there yet (still downloading at spawn: a character's
    /// Head asked before its mesh arrived stayed a box for good): asked again after
    /// a moment.
    Missing(rustudio_core::time::Instant),
}

struct Store {
    states: Mutex<HashMap<(String, u32), State>>,
    queue: Mutex<VecDeque<(String, u32)>>,
    wake: Condvar,
}

/// Bump when the decomposition settings change (old cache files are ignored).
const CACHE_VERSION: &str = "hacd-c0.01-v1";

fn store() -> &'static Store {
    static S: OnceLock<Store> = OnceLock::new();
    S.get_or_init(|| {
        // On wasm32 (single-threaded) and iOS (strict 3 GiB Jetsam cap), do not
        // spawn V-HACD worker threads: anchored meshes use exact trimeshes
        // directly and moving/Hull meshes compute a single convex hull.
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .saturating_sub(2)
            .clamp(1, 8);
        for _ in 0..workers {
            std::thread::Builder::new()
                .name("collision".into())
                .spawn(|| loop {
                    let job = {
                        let s = store();
                        let mut q = s.queue.lock().expect("collision queue");
                        loop {
                            if let Some(j) = q.pop_front() {
                                break j;
                            }
                            q = s.wake.wait(q).expect("collision queue");
                        }
                    };
                    let result = compute(&job.0, job.1);
                    let st = match result {
                        Some(h) => State::Ready(Arc::new(h)),
                        None => State::Failed,
                    };
                    store()
                        .states
                        .lock()
                        .expect("collision states")
                        .insert(job, st);
                })
                .ok();
        }
        }
        Store {
            states: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    })
}

/// V-HACD settings for a fidelity: concavity 0.01 from Studio's HACD flags;
/// the voxel grid is V-HACD's own default 64³ for Precise and half that for
/// Default, which Roblox documents as the coarser of the two.
pub fn params(fidelity: u32) -> VHACDParameters {
    let resolution = if cfg!(any(target_os = "ios", target_os = "android")) {
        // 24³ (~14k voxels vs 262k at 64³) avoids 100+ MiB per-mesh spikes on iOS.
        24
    } else if fidelity == FIDELITY_PRECISE {
        64
    } else {
        32
    };
    VHACDParameters {
        concavity: 0.01,
        resolution,
        ..Default::default()
    }
}

/// (queued jobs, cached entries) in the background collision decomposition store.
pub fn stats() -> (usize, usize) {
    let s = store();
    let q = s.queue.lock().map(|g| g.len()).unwrap_or(0);
    let st = s.states.lock().map(|g| g.len()).unwrap_or(0);
    (q, st)
}

/// Drops cached collision hulls and queued jobs under mobile/iOS memory pressure.
pub fn clear_cache() {
    let s = store();
    if let Ok(mut q) = s.queue.lock() {
        q.clear();
    }
    if let Ok(mut st) = s.states.lock() {
        st.clear();
    }
    if let Some(m) = UNIT_PIECES_DONE.get() {
        if let Ok(mut g) = m.write() {
            g.clear();
        }
    }
    if let Some(m) = TOUCH_HULL_DONE.get() {
        if let Ok(mut g) = m.write() {
            g.clear();
        }
    }
    if let Some(m) = TRIMESH_UNIT.get() {
        if let Ok(mut g) = m.write() {
            g.clear();
        }
    }
}

fn cache_file(id: &str, fidelity: u32) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (CACHE_VERSION, id, fidelity).hash(&mut h);
    rustudio_core::assets::cache_dir()
        .join("collision")
        .join(format!("{:016x}.bin", h.finish()))
}

fn load_cached(id: &str, fidelity: u32) -> Option<Vec<Vec<Vec3>>> {
    let b = std::fs::read(cache_file(id, fidelity)).ok()?;
    let mut at = 0usize;
    let mut u32_at = |b: &[u8]| -> Option<u32> {
        let v = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?);
        at += 4;
        Some(v)
    };
    let n = u32_at(&b)? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let m = u32_at(&b)? as usize;
        let mut pts = Vec::with_capacity(m);
        for _ in 0..m {
            let x = f32::from_bits(u32_at(&b)?);
            let y = f32::from_bits(u32_at(&b)?);
            let z = f32::from_bits(u32_at(&b)?);
            pts.push(Vec3::new(x, y, z));
        }
        out.push(pts);
    }
    Some(out)
}

fn save_cached(id: &str, fidelity: u32, hulls: &[Vec<Vec3>]) {
    let mut b = Vec::new();
    b.extend_from_slice(&(hulls.len() as u32).to_le_bytes());
    for h in hulls {
        b.extend_from_slice(&(h.len() as u32).to_le_bytes());
        for p in h {
            for c in [p.x, p.y, p.z] {
                b.extend_from_slice(&c.to_bits().to_le_bytes());
            }
        }
    }
    let path = cache_file(id, fidelity);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, b);
}

/// Welds unit-box triangles into indexed vertices + faces.
fn weld_unit_triangles(tris: &[[Vec3; 3]]) -> Option<(Vec<rp::Vector>, Vec<[u32; 3]>)> {
    let mut index: HashMap<[u32; 3], u32> = HashMap::new();
    let mut verts = Vec::new();
    let mut faces = Vec::with_capacity(tris.len());
    for t in tris.iter() {
        let mut f = [0u32; 3];
        for (k, p) in t.iter().enumerate() {
            let key = [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
            f[k] = *index.entry(key).or_insert_with(|| {
                verts.push(rp::Vector::new(p.x, p.y, p.z));
                (verts.len() - 1) as u32
            });
        }
        if f[0] != f[1] && f[1] != f[2] && f[0] != f[2] {
            faces.push(f);
        }
    }
    (!faces.is_empty()).then_some((verts, faces))
}

/// The mesh's vertices (welded) and triangles in its unit box.
fn mesh_geometry(id: &str) -> Option<(Vec<rp::Vector>, Vec<[u32; 3]>)> {
    let tris = rustudio_core::assets::mesh_triangles(id)?;
    weld_unit_triangles(&tris)
}

/// Normalizes raw triangle-list vertex positions into the unit box `[-0.5, 0.5]`
/// (matching `assets::mesh_triangles`) and computes convex hulls for `fidelity`.
pub fn compute_from_positions(positions: &[Vec3], fidelity: u32) -> Option<Vec<Vec<Vec3>>> {
    if positions.len() < 3 {
        return None;
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for &p in positions {
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let centre = (lo + hi) * 0.5;
    let ext = (hi - lo).max(Vec3::splat(1e-5));
    let mut tris = Vec::with_capacity(positions.len() / 3);
    for c in positions.chunks_exact(3) {
        if c.iter().all(|p| p.is_finite()) {
            tris.push([
                (c[0] - centre) / ext,
                (c[1] - centre) / ext,
                (c[2] - centre) / ext,
            ]);
        }
    }
    let (verts, faces) = weld_unit_triangles(&tris)?;
    decompose_geometry(&verts, &faces, fidelity, "<inline>")
}

fn decompose_geometry(
    verts: &[rp::Vector],
    faces: &[[u32; 3]],
    fidelity: u32,
    label: &str,
) -> Option<Vec<Vec<Vec3>>> {
    if fidelity != FIDELITY_HULL && is_convex(verts, faces) {
        return Some(vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]);
    }
    let hulls: Vec<Vec<Vec3>> = if fidelity == FIDELITY_HULL {
        vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]
    } else {
        let decomposed = rustudio_core::crash::recoverable(|| {
            let decomp = VHACD::decompose(&params(fidelity), verts, faces, true);
            decomp
                .compute_exact_convex_hulls(verts, faces)
                .into_iter()
                .map(|(pts, _)| {
                    pts.iter()
                        .map(|v| Vec3::new(v.x, v.y, v.z))
                        .collect::<Vec<_>>()
                })
                .filter(|p| p.len() >= 4)
                .collect::<Vec<_>>()
        });
        match decomposed {
            Ok(h) => h,
            Err(_) => {
                eprintln!("collision: decomposition of {label} failed; using its convex hull");
                vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]
            }
        }
    };
    (!hulls.is_empty()).then_some(hulls)
}

/// How far (unit box) a mesh's surface may dip under its convex hull and
/// still be one convex piece: Studio's HACD concavity, 1% of the size.
const CONVEX_TOLERANCE: f32 = 0.01;

/// Whether the mesh's surface lies on its own convex hull (to within
/// `CONVEX_TOLERANCE`): its vertices, edge midpoints and face centres. HACD
/// measures concavity on the surface, so such a mesh is one piece in Studio
/// even when it isn't closed. Converted brushes often aren't (the source game's brush
/// hulls drop faces: Map 3's spawn-stair ramp has no lower slope), and
/// V-HACD's flood fill leaks through the hole and leaves most of the solid
/// out (the ramp's lower half was hollow: players walked into its middle).
fn is_convex(verts: &[rp::Vector], faces: &[[u32; 3]]) -> bool {
    use rapier3d::parry::transformation::try_convex_hull;
    // (flat or degenerate meshes fail here and go to V-HACD as before)
    let Ok(Ok((hp, hf))) = rustudio_core::crash::recoverable(|| try_convex_hull(verts)) else {
        return false;
    };
    if hf.len() < 4 {
        return false;
    }
    let centre = hp.iter().fold(rp::Vector::ZERO, |a, p| a + *p) / hp.len() as f32;
    let planes: Vec<(rp::Vector, rp::Vector)> = hf
        .iter()
        .filter_map(|f| {
            let [a, b, c] = f.map(|i| hp[i as usize]);
            let n = (b - a).cross(c - a);
            let len = n.length();
            (len > 1e-9).then(|| {
                let n = n / len;
                // Outward, away from the hull's middle.
                (a, if n.dot(a - centre) < 0.0 { -n } else { n })
            })
        })
        .collect();
    if planes.len() < 4 {
        return false;
    }
    // How deep a point lies under the hull's surface.
    let depth = |p: rp::Vector| planes.iter().map(|(a, n)| n.dot(*a - p)).fold(f32::INFINITY, f32::min);
    faces.iter().all(|f| {
        let [a, b, c] = f.map(|i| verts[i as usize]);
        [a, b, c, (a + b) * 0.5, (b + c) * 0.5, (c + a) * 0.5, (a + b + c) / 3.0]
            .into_iter()
            .all(|p| depth(p) <= CONVEX_TOLERANCE)
    })
}

/// Computes the hulls for a mesh (no caching; runs on a worker).
fn compute(id: &str, fidelity: u32) -> Option<Vec<Vec<Vec3>>> {
    // A convex mesh is its own hull at every fidelity (checked before the
    // disk cache: older cache files hold V-HACD's pieces of these).
    let geometry = (fidelity != FIDELITY_HULL).then(|| mesh_geometry(id)).flatten();
    if let Some((verts, faces)) = &geometry {
        if is_convex(verts, faces) {
            return Some(vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]);
        }
    }
    if let Some(h) = load_cached(id, fidelity) {
        return Some(h);
    }
    let (verts, faces) = geometry.or_else(|| mesh_geometry(id))?;
    let hulls = decompose_geometry(&verts, &faces, fidelity, id)?;
    save_cached(id, fidelity, &hulls);
    Some(hulls)
}

/// What a part's collider can use right now.
pub enum Lookup {
    Ready(Hulls),
    /// Being computed: ask again later.
    Pending,
    /// The mesh isn't available here (or can't be decomposed).
    Unavailable,
}

/// True while a mesh collider is waiting on background work (V-HACD on native,
/// or async mesh download on single-threaded `wasm32`).
pub fn is_pending(id: &str, fidelity: u32) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = fidelity;
        if rustudio_core::assets::mesh_triangles(id).is_some() {
            return false;
        }
        return rustudio_core::assets::asset_ref(id).is_some_and(|a| {
            matches!(
                rustudio_core::assets::public_prefetch(a.id),
                rustudio_core::assets::Fetch::Pending
            )
        });
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        let _ = (id, fidelity);
        false
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        matches!(hulls(id, fidelity), Lookup::Pending)
    }
}

/// The convex pieces for a mesh at a fidelity (Hull, Default or Precise),
/// starting the work in the background the first time.
pub fn hulls(id: &str, fidelity: u32) -> Lookup {
    // On single-threaded wasm32 there are no V-HACD worker threads; wait for
    // remote mesh bytes via async prefetch, then compute a fast convex hull
    // inline (anchored Default/Precise parts use `col::trimesh` in physics.rs).
    #[cfg(target_arch = "wasm32")]
    let fidelity = {
        let _ = fidelity;
        if rustudio_core::assets::mesh_triangles(id).is_none() {
            if is_pending(id, FIDELITY_HULL) {
                return Lookup::Pending;
            }
            return Lookup::Unavailable;
        }
        FIDELITY_HULL
    };
    // On iOS, never queue background V-HACD decompositions (which can spike
    // RAM by hundreds of MiB when thousands of MeshParts enter Workspace at
    // once). Anchored Default/Precise MeshParts use `col::trimesh` directly in
    // physics.rs, while Hull / unanchored callers get a fast single convex hull.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    let fidelity = {
        let _ = fidelity;
        FIDELITY_HULL
    };
    let s = store();
    let key = (id.to_string(), fidelity);
    {
        let mut states = s.states.lock().expect("collision states");
        match states.get(&key) {
            Some(State::Ready(h)) => return Lookup::Ready(h.clone()),
            Some(State::Pending) => return Lookup::Pending,
            Some(State::Failed) => return Lookup::Unavailable,
            Some(State::Missing(t)) if t.elapsed() < std::time::Duration::from_millis(500) => return Lookup::Unavailable,
            Some(State::Missing(_)) | None => {}
        }
        // Hull is cheap: do it here; decompositions go to the workers.
        if fidelity == FIDELITY_HULL {
            let st = match compute(id, fidelity) {
                Some(h) => State::Ready(Arc::new(h)),
                None if rustudio_core::assets::mesh_triangles(id).is_none() => State::Missing(rustudio_core::time::Instant::now()),
                None => State::Failed,
            };
            #[cfg(any(target_os = "ios", target_os = "android"))]
            if states.len() >= 256 {
                states.clear();
            }
            states.insert(key, st.clone());
            return match st {
                State::Ready(h) => Lookup::Ready(h),
                _ => Lookup::Unavailable,
            };
        }
        if rustudio_core::assets::mesh_triangles(id).is_none() {
            states.insert(key, State::Missing(rustudio_core::time::Instant::now()));
            return Lookup::Unavailable;
        }
        states.insert(key.clone(), State::Pending);
    }
    s.queue.lock().expect("collision queue").push_back(key);
    s.wake.notify_one();
    Lookup::Pending
}

/// Waits (up to `timeout`) for a pending decomposition: for tests.
#[allow(dead_code)]
pub fn wait_ready(id: &str, fidelity: u32, timeout: std::time::Duration) -> Lookup {
    let start = rustudio_core::time::Instant::now();
    let mut fetched = false;
    loop {
        match hulls(id, fidelity) {
            Lookup::Pending if start.elapsed() < timeout => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            // The mesh's bytes are not here yet (still downloading): fetch them now rather
            // than taking the box and asking again 500 ms of wall clock later — that made a
            // part change shape on a load-dependent tick (RUSTUDIO_DETERMINISTIC runs,
            // CHAR-NOTES round CHAR-5 §4).
            Lookup::Unavailable if !fetched && rustudio_core::assets::mesh_triangles(id).is_none() => {
                fetched = true;
                let _ = rustudio_core::assets::content_blocking(id);
                if rustudio_core::assets::mesh_triangles(id).is_none() {
                    return Lookup::Unavailable;
                }
                store().states.lock().expect("collision states").remove(&(id.to_string(), fidelity));
            }
            other => return other,
        }
    }
}

/// A collider shape from unit-box hulls stretched to a part's size.
///
/// Stretching a convex piece keeps its vertices and faces, so each piece is
/// made once at unit size (`unit_pieces`) and a part's piece is a stretched
/// copy (`ConvexPolyhedron::scaled`), not a new hull of the stretched
/// points: a QuickHull per piece for every part size took 85-130 µs a
/// MeshPart, 230 ms for a streamed batch of ~1,900.
pub fn shape_from_hulls(hulls: &Hulls, size: Vec3) -> Option<rp::SharedShape> {
    let s = rp::Vector::new(size.x, size.y, size.z);
    let mut parts: Vec<(rp::Pose, rp::SharedShape)> = unit_pieces(hulls)
        .iter()
        .filter_map(|p| p.clone().scaled(s))
        .map(|p| (rp::Pose::IDENTITY, rp::SharedShape::new(p)))
        .collect();
    match parts.len() {
        0 => None,
        1 => parts.pop().map(|(_, s)| s),
        _ => Some(rp::SharedShape::compound(parts)),
    }
}

/// Each piece's convex hull at unit size (pieces with no volume left out),
/// kept per hull set. The set is held with its entry, so its address isn't
/// reused while listed.
type UnitPieces = Arc<Vec<rapier3d::parry::shape::ConvexPolyhedron>>;
static UNIT_PIECES_DONE: OnceLock<std::sync::RwLock<HashMap<usize, (Hulls, UnitPieces)>>> = OnceLock::new();

fn unit_pieces(hulls: &Hulls) -> UnitPieces {
    let cache = UNIT_PIECES_DONE.get_or_init(Default::default);
    let key = Arc::as_ptr(hulls) as usize;
    if let Ok(g) = cache.read() {
        if let Some((_, out)) = g.get(&key) {
            return out.clone();
        }
    }
    let out: UnitPieces = Arc::new(
        hulls
            .iter()
            .filter_map(|h| {
                let pts: Vec<rp::Vector> = h.iter().map(|p| rp::Vector::new(p.x, p.y, p.z)).collect();
                rapier3d::parry::shape::ConvexPolyhedron::from_convex_hull(&pts)
            })
            .collect(),
    );
    if let Ok(mut m) = cache.write() {
        if m.len() >= 4096 {
            m.clear();
        }
        m.insert(key, (hulls.clone(), out.clone()));
    }
    out
}

/// A convex hull reduced to its extreme points along 50 fixed directions
/// (the 26 of a cube's faces, edges and corners plus 24 between them): the
/// touch shape of a moving non-colliding mesh, which is re-bounded every
/// step. Hulls with few points are returned as they are.
///
/// Each input's result is kept: the same (cached) mesh shape is reduced
/// again whenever a body is built or a character's signature is checked,
/// which for a character's non-colliding mesh accessories was every frame
/// (measured: ~2 % of a large game's gameplay thread). The input is held
/// with its entry, so its address isn't reused while listed.
type TouchHullDone = HashMap<usize, (rp::SharedShape, rp::SharedShape)>;
static TOUCH_HULL_DONE: OnceLock<std::sync::RwLock<TouchHullDone>> = OnceLock::new();

pub fn touch_hull(s: &rp::SharedShape) -> rp::SharedShape {
    let cache = TOUCH_HULL_DONE.get_or_init(Default::default);
    let key = Arc::as_ptr(&s.0) as *const () as usize;
    if let Ok(g) = cache.read() {
        if let Some((_, out)) = g.get(&key) {
            return out.clone();
        }
    }
    let out = touch_hull_uncached(s);
    if let Ok(mut m) = cache.write() {
        let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
        if m.len() >= cap {
            m.clear();
        }
        m.insert(key, (s.clone(), out.clone()));
    }
    out
}

fn touch_hull_uncached(s: &rp::SharedShape) -> rp::SharedShape {
    let Some(c) = s.as_convex_polyhedron() else { return s.clone() };
    let pts = c.points();
    if pts.len() <= 50 {
        return s.clone();
    }
    let mut dirs: Vec<rp::Vector> = Vec::new();
    for x in -1i32..=1 {
        for y in -1i32..=1 {
            for z in -1i32..=1 {
                if (x, y, z) != (0, 0, 0) {
                    dirs.push(rp::Vector::new(x as f32, y as f32, z as f32));
                }
            }
        }
    }
    for (a, b) in [(1.0f32, 0.5f32), (0.5, 1.0)] {
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                dirs.push(rp::Vector::new(sx * a, sy * b, 0.0));
                dirs.push(rp::Vector::new(0.0, sx * a, sy * b));
                dirs.push(rp::Vector::new(sy * b, 0.0, sx * a));
            }
        }
    }
    let mut keep: Vec<rp::Vector> = Vec::new();
    for d in dirs {
        if let Some(p) = pts.iter().copied().max_by(|a, b| a.dot(d).total_cmp(&b.dot(d))) {
            if !keep.iter().any(|k| (*k - p).length_squared() < 1e-8) {
                keep.push(p);
            }
        }
    }
    rp::SharedShape::convex_hull(&keep).unwrap_or_else(|| s.clone())
}

/// The mesh's own triangles stretched to a part's size (an anchored part's
/// shape while its decomposition is being computed). The mesh is welded
/// and its tree built once at unit size; each size stretches a copy (a
/// tree stretched per axis still bounds its triangles), where welding and
/// building it again for every part size cost ~15-25 ms a streamed batch.
static TRIMESH_UNIT: OnceLock<std::sync::RwLock<HashMap<String, rapier3d::parry::shape::TriMesh>>> = OnceLock::new();

pub fn trimesh(id: &str, size: Vec3) -> Option<rp::SharedShape> {
    use rapier3d::parry::shape::TriMesh;
    let cache = TRIMESH_UNIT.get_or_init(Default::default);
    let unit = match cache.read().ok().and_then(|g| g.get(id).cloned()) {
        Some(u) => u,
        None => {
            // (no entry while the bytes aren't here: asked again next time)
            let (verts, faces) = mesh_geometry(id)?;
            let u = TriMesh::new(verts, faces).ok()?;
            if let Ok(mut m) = cache.write() {
                if m.len() >= 1024 {
                    m.clear();
                }
                m.insert(id.to_string(), u.clone());
            }
            u
        }
    };
    Some(rp::SharedShape::new(unit.scaled(rp::Vector::new(size.x, size.y, size.z))))
}

/// An L-shaped prism as OBJ text (our own geometry, for the tests): the
/// L fills x, y in 0..2 except the 1..2 × 1..2 corner, z in 0..1. In the
/// unit box that empty corner is x, y in 0..0.5.
pub fn l_prism_obj() -> String {
    let l = [
        [0.0f32, 0.0],
        [2.0, 0.0],
        [2.0, 1.0],
        [1.0, 1.0],
        [1.0, 2.0],
        [0.0, 2.0],
    ];
    let mut pos: Vec<[f32; 3]> = Vec::new();
    let mut tri = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| pos.extend([a, b, c]);
    // Caps: the L as two rectangles, wound outward.
    for (z, flip) in [(0.0f32, true), (1.0, false)] {
        for quad in [[0usize, 1, 2, 3], [0, 3, 4, 5]] {
            let p = |i: usize| [l[quad[i]][0], l[quad[i]][1], z];
            if flip {
                tri(p(0), p(2), p(1));
                tri(p(0), p(3), p(2));
            } else {
                tri(p(0), p(1), p(2));
                tri(p(0), p(2), p(3));
            }
        }
    }
    for i in 0..6 {
        let (a, b) = (l[i], l[(i + 1) % 6]);
        tri([a[0], a[1], 0.0], [b[0], b[1], 0.0], [b[0], b[1], 1.0]);
        tri([a[0], a[1], 0.0], [b[0], b[1], 1.0], [a[0], a[1], 1.0]);
    }
    let mut obj = String::new();
    for p in &pos {
        obj += &format!("v {} {} {}\n", p[0], p[1], p[2]);
    }
    for i in 0..pos.len() / 3 {
        obj += &format!("f {} {} {}\n", i * 3 + 1, i * 3 + 2, i * 3 + 3);
    }
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A part's shape from the pieces made once at unit size and stretched
    /// (`shape_from_hulls`, `trimesh`) is the shape made from the stretched
    /// points as it was: the same volume, box, inside and face normals.
    #[test]
    fn stretched_unit_shapes_match_shapes_of_stretched_points() {
        let id = "rbxtemp://rustudio/test/l-shape-stretch.obj";
        rustudio_core::assets::register_generated(id, l_prism_obj().into_bytes());
        std::env::set_var("RUSTUDIO_CACHE_DIR", std::env::temp_dir().join("rustudio-collision-test"));
        let Lookup::Ready(dec) = wait_ready(id, FIDELITY_PRECISE, std::time::Duration::from_secs(60)) else {
            panic!("decomposition")
        };
        let iso = rp::Pose::IDENTITY;
        for size in [Vec3::new(3.0, 1.0, 7.0), Vec3::new(0.2, 12.0, 1.5), Vec3::splat(2.0)] {
            let s = rp::Vector::new(size.x, size.y, size.z);
            let old: Vec<(rp::Pose, rp::SharedShape)> = dec
                .iter()
                .filter_map(|h| rp::SharedShape::convex_hull(&h.iter().map(|p| rp::Vector::new(p.x, p.y, p.z) * s).collect::<Vec<_>>()))
                .map(|sh| (iso, sh))
                .collect();
            let old = rp::SharedShape::compound(old);
            // Each stretched piece's face normals are its faces' own: the
            // plane along a normal through the farthest point holds a face's
            // three or more corners.
            for unit in unit_pieces(&dec).iter() {
                let stretched = unit.clone().scaled(s).unwrap();
                for f in stretched.faces() {
                    let d: Vec<f32> = stretched.points().iter().map(|p| p.dot(f.normal)).collect();
                    let top = d.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    let on = d.iter().filter(|x| **x > top - 1e-4 * size.max_element()).count();
                    assert!(on >= 3, "{size}: face normal {} touches {on} corners", f.normal);
                }
            }
            // (twice: the second from the kept pieces)
            // QuickHull drops points within its epsilon of a face, which isn't
            // the same set at unit size and stretched: the volumes agree to
            // well under 1 % (the L's exact one is 0.75 × the box), and points
            // clear of the surface are inside or out alike.
            for _ in 0..2 {
                let new = shape_from_hulls(&dec, size).unwrap();
                let (va, vb) = (old.mass_properties(1.0).mass(), new.mass_properties(1.0).mass());
                assert!((va - vb).abs() < 1e-2 * va, "{size}: volume {vb} vs {va}");
                let (a, b) = (old.compute_local_aabb(), new.compute_local_aabb());
                assert!((a.mins - b.mins).length() < 1e-4 && (a.maxs - b.maxs).length() < 1e-4, "{size}: box");
                for k in 0..200u32 {
                    let f = |i: u32| ((k * 7919 + i * 104729) % 1000) as f32 / 1000.0 - 0.5;
                    let q = rp::Vector::new(f(1), f(2), f(3)) * s;
                    if old.distance_to_local_point(q, true) < 0.05 * size.min_element() {
                        continue;
                    }
                    assert_eq!(old.contains_local_point(q), new.contains_local_point(q), "{size}: {q}");
                }
            }
            let (verts, faces) = mesh_geometry(id).unwrap();
            let old = rp::SharedShape::trimesh(verts.iter().map(|v| *v * s).collect(), faces).unwrap();
            for _ in 0..2 {
                let new = trimesh(id, size).unwrap();
                let (a, b) = (old.compute_local_aabb(), new.compute_local_aabb());
                assert!((a.mins - b.mins).length() < 1e-4 && (a.maxs - b.maxs).length() < 1e-4, "{size}: mesh box");
                for k in 0..50u32 {
                    let f = |i: u32| ((k * 7919 + i * 104729) % 1000) as f32 / 1000.0 - 0.5;
                    let ray = rp::Ray::new(rp::Vector::new(f(1), f(2), -1.0) * s, rp::Vector::new(0.0, 0.0, 1.0));
                    let (ta, tb) = (old.cast_local_ray(&ray, 100.0, true), new.cast_local_ray(&ray, 100.0, true));
                    assert!(ta.zip(tb).map_or(ta.is_none() && tb.is_none(), |(x, y)| (x - y).abs() < 1e-4), "{size}: ray {ta:?} vs {tb:?}");
                }
            }
        }
    }

    /// A moving sensor's touch hull: at most 50 points, the same extent
    /// along the axes, and inside the full hull.
    #[test]
    fn touch_hull_keeps_the_extremes_with_few_points() {
        let mut pts = Vec::new();
        let mut s: u32 = 12345;
        for _ in 0..400 {
            let mut r = || { s ^= s << 13; s ^= s >> 17; s ^= s << 5; (s % 10000) as f32 / 10000.0 - 0.5 };
            let v = rp::Vector::new(r(), r(), r());
            pts.push(v.normalize() * 5.5);
        }
        let full = rp::SharedShape::convex_hull(&pts).unwrap();
        let n_full = full.as_convex_polyhedron().unwrap().points().len();
        assert!(n_full > 50, "{n_full}");
        let t = touch_hull(&full);
        let c = t.as_convex_polyhedron().unwrap();
        assert!(c.points().len() <= 50, "{}", c.points().len());
        let ext = |pts: &[rp::Vector], d: rp::Vector| pts.iter().map(|p| p.dot(d)).fold(f32::MIN, f32::max);
        for d in [rp::Vector::X, rp::Vector::NEG_X, rp::Vector::Y, rp::Vector::NEG_Y, rp::Vector::Z, rp::Vector::NEG_Z] {
            assert!((ext(c.points(), d) - ext(&pts, d)).abs() < 1e-4, "extent along {d:?}");
        }
        // A sphere-ish hull loses at most a little volume.
        let v = |s: &rp::SharedShape| s.mass_properties(1.0).mass();
        assert!(v(&t) > 0.8 * v(&full) && v(&t) <= v(&full) + 1e-3, "{} vs {}", v(&t), v(&full));
    }

    #[test]
    fn hull_and_decomposition_of_an_l_shape() {
        let id = "rbxtemp://rustudio/test/l-shape.obj";
        rustudio_core::assets::register_generated(id, l_prism_obj().into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-collision-test"),
        );
        let Lookup::Ready(hull) = hulls(id, FIDELITY_HULL) else {
            panic!("hull")
        };
        assert_eq!(hull.len(), 1);
        let Lookup::Ready(dec) =
            wait_ready(id, FIDELITY_PRECISE, std::time::Duration::from_secs(60))
        else {
            panic!("decomposition")
        };
        assert!(
            dec.len() >= 2,
            "an L needs at least two convex pieces, got {}",
            dec.len()
        );
        // The notch (x, y in the empty quarter) is outside every piece.
        let shape = shape_from_hulls(&dec, Vec3::splat(2.0)).unwrap();
        let notch = rp::Vector::new(0.3, 0.3, 0.0); // unit box ×2: in the empty corner, inside the hull
        let inside = shape.contains_local_point(notch);
        assert!(!inside, "decomposition fills the notch");
        let hull_shape = shape_from_hulls(&hull, Vec3::splat(2.0)).unwrap();
        assert!(
            hull_shape.contains_local_point(notch),
            "a hull does fill it"
        );
        // The solid bar under the corner is inside a piece.
        let bar = rp::Vector::new(0.5, -0.5, 0.0);
        assert!(
            shape.contains_local_point(bar),
            "decomposition misses the bar"
        );
    }

    /// Map 3's spawn-stair ramp clip (the source game brush hull H2019 in the live place's
    /// fbx pack_025): a wedge missing its lower slope face. Studio collides
    /// with the whole wedge; V-HACD's flood fill leaked through the hole
    /// and left the lower half hollow.
    #[test]
    fn open_convex_mesh_is_one_solid_piece() {
        let v: [[f32; 3]; 12] = [
            [0.5, -0.5, 0.5], [0.5, -0.5, -0.5], [0.5, -0.437, -0.5], [0.5, -0.058, -0.112],
            [0.5, 0.5, 0.471], [0.5, 0.5, 0.5], [-0.5, -0.5, -0.5], [-0.5, -0.5, 0.5],
            [-0.5, -0.437, -0.5], [-0.5, 0.5, 0.5], [-0.5, 0.5, 0.471], [-0.5, -0.058, -0.112],
        ];
        let f: [[usize; 3]; 18] = [
            [0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 5], [6, 1, 0], [6, 0, 7], [2, 1, 6], [2, 6, 8], [7, 0, 5],
            [7, 5, 9], [10, 9, 5], [10, 5, 4], [11, 10, 4], [11, 4, 3], [9, 10, 11], [9, 11, 8], [9, 8, 6], [9, 6, 7],
        ];
        let mut obj = String::new();
        for p in v {
            obj += &format!("v {} {} {}\n", p[0], p[1], p[2]);
        }
        for t in f {
            obj += &format!("f {} {} {}\n", t[0] + 1, t[1] + 1, t[2] + 1);
        }
        let id = "rbxtemp://rustudio/test/open-ramp.obj";
        rustudio_core::assets::register_generated(id, obj.into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-collision-test"),
        );
        let Lookup::Ready(dec) = wait_ready(id, FIDELITY_DEFAULT, std::time::Duration::from_secs(60)) else {
            panic!("decomposition")
        };
        assert_eq!(dec.len(), 1, "a convex brush is one piece");
        // Sized as in the map: 9.6 × 7.68 × 11.04. Inside the ramp, just
        // under the missing slope (z near the low end) and deep inside.
        let size = Vec3::new(9.6, 7.68, 11.04);
        let shape = shape_from_hulls(&dec, size).unwrap();
        for p in [[0.0f32, -0.3, -0.3], [0.3, -0.45, -0.45], [0.0, 0.0, 0.2]] {
            let q = rp::Vector::new(p[0] * size.x, p[1] * size.y, p[2] * size.z);
            assert!(shape.contains_local_point(q), "{p:?} is inside the ramp");
        }
        // Above the slope stays out.
        let above = rp::Vector::new(0.0, 0.2 * size.y, -0.3 * size.z);
        assert!(!shape.contains_local_point(above));
    }
}
