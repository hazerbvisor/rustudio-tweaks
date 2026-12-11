//! rapier3d physics for Play / Run.
//!
//! Parts joined by welds (Weld, WeldConstraint, Snap, Glue, Motor6D…) form an
//! assembly, as in Roblox: an assembly with an anchored part is anchored and
//! its parts become fixed colliders built once; any other assembly is one
//! dynamic rigid body carrying a compound collider (one collider per part).
//! CanCollide=false parts are sensors (they still report touches) and the
//! player's character is a kinematic capsule. Changes come from the
//! document's change journal, so only the assemblies that changed are rebuilt.
//!
//! Body movers (BodyForce, BodyVelocity, BodyPosition, BodyGyro, …) and the
//! mover constraints (VectorForce, LinearVelocity, AlignPosition, …) push
//! dynamic assemblies with forces and torques recomputed before every step.
//! Terrain is a set of fixed triangle-mesh colliders built from its voxels.

#[path = "physics_rope.rs"]
mod rope;
#[path = "physics_client.rs"]
pub mod client;
#[path = "physics_client_link.rs"]
pub mod client_link;
#[path = "physics_joints.rs"]
mod joints;
#[path = "physics_humanoid.rs"]
pub mod hum_body;

// Fixed hasher (FxHash): iteration over these maps decides body creation, removal and
// stepping order, and under RUSTUDIO_DETERMINISTIC (counter refs) must be the same on every
// run; std's RandomState differs per process.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::sync::Mutex;

use glam::{Mat3, Quat, Vec3};
use rapier3d::control::{CharacterAutostep, CharacterLength, KinematicCharacterController};
use rapier3d::prelude as rp;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use rustudio_core::doc::{self, enum_u32, f32_of, vec3_of, xform_of, Document};
use rustudio_core::math::Xform;
use rustudio_core::mech;
use rustudio_core::mech::PhysicalProperties;
use rustudio_core::body::{attachment_part, is_rigid_joint, joint_enabled, joint_frames, joint_parts};
use rustudio_core::terrain;

fn rv(v: Vec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

fn gv(v: rp::Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn pose(xf: &Xform) -> rp::Pose {
    let q = Quat::from_mat3(&xf.rot).normalize();
    rp::Pose::from_parts(rv(xf.pos), rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w))
}

fn joint_transform_pose(doc: &Document, j: Ref) -> rp::Pose {
    let Some(inst) = doc.dom.get_by_ref(j) else {
        return rp::Pose::IDENTITY;
    };
    if !matches!(inst.class.as_str(), "Motor" | "Motor6D" | "AnimationConstraint") {
        return rp::Pose::IDENTITY;
    }
    if let Some(Variant::CFrame(cf)) = inst.properties.get(&rustudio_core::ukey!("Transform")) {
        let xf = Xform::from_cframe(cf);
        if xf.pos.length_squared() > 1e-12 || !xf.rot.abs_diff_eq(Mat3::IDENTITY, 1e-6) {
            return pose(&xf);
        }
    }
    if matches!(inst.class.as_str(), "Motor" | "Motor6D") {
        let angle = match inst.properties.get(&rustudio_core::ukey!("CurrentAngle")) {
            Some(Variant::Float32(v)) if v.is_finite() => *v,
            Some(Variant::Float64(v)) if v.is_finite() => *v as f32,
            _ => 0.0,
        };
        if angle != 0.0 {
            return rp::Pose::from_parts(rp::Vector::ZERO, rp::Rotation::from_rotation_z(angle));
        }
    }
    rp::Pose::IDENTITY
}

// ------------------------------------------------------------------ mass

/// A part's Size as a Vec3 (absent: None, so `part_mass` uses Vec3::ONE).
fn part_size(d: &Document, r: Ref) -> Option<Vec3> {
    match d.prop(r, "Size") {
        Some(Variant::Vector3(v)) => Some(Vec3::new(v.x, v.y, v.z)),
        _ => None,
    }
}

/// The PhysicalProperties a part simulates with.
pub fn phys_props(d: &Document, r: Ref) -> PhysicalProperties {
    if let Some(Variant::PhysicalProperties(rbx_dom_weak::types::PhysicalProperties::Custom(c))) =
        d.prop(r, "CustomPhysicalProperties")
    {
        let mut p = PhysicalProperties::for_material("Plastic");
        p.density = c.density();
        p.friction = c.friction();
        p.elasticity = c.elasticity();
        p.friction_weight = c.friction_weight();
        p.elasticity_weight = c.elasticity_weight();
        return p;
    }
    let mat = enum_u32(d.prop(r, "Material"))
        .and_then(|v| doc::enum_item_name("Material", v))
        .unwrap_or_else(|| "Plastic".into());
    PhysicalProperties::for_material(&mat)
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Block,
    Ball,
    Cylinder,
    Wedge,
    CornerWedge,
}

fn shape(d: &Document, r: Ref, class: &str) -> Shape {
    match class {
        "WedgePart" => return Shape::Wedge,
        "CornerWedgePart" => return Shape::CornerWedge,
        "Part" | "Seat" | "SpawnLocation" | "SkateboardPlatform" | "VehicleSeat" | "Platform" => {}
        _ => return Shape::Block,
    }
    match enum_u32(d.prop(r, "Shape")) {
        Some(0) => Shape::Ball,
        Some(2) => Shape::Cylinder,
        Some(3) => Shape::Wedge,
        Some(4) => Shape::CornerWedge,
        _ => Shape::Block,
    }
}

/// One part's own mass (Massless ignored), centre of mass in its frame and
/// principal inertia about that centre (its axes).
#[derive(Clone, Copy)]
pub struct PMass {
    pub mass: f32,
    pub com: Vec3,
    pub inertia: Vec3,
}

/// `r` is the Handle of an Accessory (Accoutrement) worn by a character
/// (a Model with a Humanoid).
pub fn accessory_handle_on_character(d: &Document, r: Ref) -> bool {
    let Some(i) = d.dom.get_by_ref(r) else { return false };
    if i.name != "Handle" {
        return false;
    }
    let Some(acc) = d.dom.get_by_ref(i.parent()) else { return false };
    if !rustudio_core::doc::is_a(&acc.class, "Accoutrement") {
        return false;
    }
    d.dom
        .get_by_ref(acc.parent())
        .is_some_and(|m| m.children().iter().any(|c| d.dom.get_by_ref(*c).is_some_and(|k| k.class == "Humanoid")))
}

pub fn part_mass(d: &Document, r: Ref) -> PMass {
    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
    if class == "Terrain" {
        return PMass { mass: 0.0, com: Vec3::ZERO, inertia: Vec3::ZERO };
    }
    // An accessory's Handle on a character weighs nothing: Studio 0.747,
    // a Handle Part of 5.6 mass reads GetMass() 0 once Humanoid:AddAccessory
    // has it (Massless and CustomPhysicalProperties untouched, CanCollide
    // false), and the character's AssemblyMass stays 14.2551 / 12.6
    // (checks/humanoid-physics/measure/accessory-mass.md).
    if accessory_handle_on_character(d, r) {
        return PMass { mass: 0.0, com: Vec3::ZERO, inertia: Vec3::ZERO };
    }
    own_mass(d, r)
}

/// A part's mass from its shape, size and density, whatever it is part of
/// (`part_mass` without a character's weightless accessory Handles).
fn own_mass(d: &Document, r: Ref) -> PMass {
    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
    let s = part_size(d, r).unwrap_or(Vec3::ONE).max(Vec3::splat(0.05));
    let rho = phys_props(d, r).density;
    // A part's volume comes from its physics geometry when that
    // is a mesh: a character's Head weighs its mesh (Studio's default R15 Head
    // 0.7729, box 1.1133), its body parts their box (physics_humanoid.rs).
    if let Some(m) = head_mesh_mass(d, r, &class, s, rho) {
        return m;
    }
    if let Some(pm) = unscaled_mesh_mass(d, r, &class, s, rho) {
        return PMass { mass: pm.mass, com: pm.com, inertia: Vec3::new(pm.i[0], pm.i[4], pm.i[8]) };
    }
    let box_i = |m: f32, s: Vec3| {
        Vec3::new(s.y * s.y + s.z * s.z, s.x * s.x + s.z * s.z, s.x * s.x + s.y * s.y) * (m / 12.0)
    };
    match shape(d, r, &class) {
        Shape::Block => {
            let m = rho * s.x * s.y * s.z;
            PMass { mass: m, com: Vec3::ZERO, inertia: box_i(m, s) }
        }
        Shape::Ball => {
            let rr = s.min_element() * 0.5;
            let m = rho * 4.0 / 3.0 * std::f32::consts::PI * rr * rr * rr;
            PMass { mass: m, com: Vec3::ZERO, inertia: Vec3::splat(0.4 * m * rr * rr) }
        }
        Shape::Cylinder => {
            let rr = s.y.min(s.z) * 0.5;
            let m = rho * std::f32::consts::PI * rr * rr * s.x;
            let side = m * (3.0 * rr * rr + s.x * s.x) / 12.0;
            PMass { mass: m, com: Vec3::ZERO, inertia: Vec3::new(0.5 * m * rr * rr, side, side) }
        }
        Shape::Wedge => {
            let m = rho * s.x * s.y * s.z * 0.5;
            PMass { mass: m, com: Vec3::new(0.0, -s.y / 6.0, s.z / 6.0), inertia: box_i(m, s) }
        }
        Shape::CornerWedge => {
            let m = rho * s.x * s.y * s.z / 3.0;
            PMass { mass: m, com: Vec3::new(s.x / 8.0, -s.y / 4.0, -s.z / 8.0), inertia: box_i(m, s) }
        }
    }
}

/// The Studio solver's mass record of a part (solver/mass.rs, STEP §5b [L2]): shape code
/// prim, size, density. None where `part_mass` takes another route (terrain, a worn
/// accessory's Handle, a character's mesh Head).
pub fn studio_part_mass(d: &Document, r: Ref) -> Option<crate::solver::mass::PartMass> {
    use crate::solver::mass;
    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
    if class == "Terrain" || accessory_handle_on_character(d, r) {
        return None;
    }
    let size = part_size(d, r).unwrap_or(Vec3::ONE);
    let rho = phys_props(d, r).density;
    let clamped = size.max(Vec3::splat(0.05));
    if head_mesh_mass(d, r, &class, clamped, rho).is_some() {
        return None;
    }
    if let Some(pm) = unscaled_mesh_mass(d, r, &class, clamped, rho) {
        return Some(pm);
    }
    let code = match shape(d, r, &class) {
        Shape::Ball => mass::BALL,
        Shape::Cylinder => mass::CYLINDER,
        Shape::Block => mass::BLOCK,
        Shape::Wedge => mass::WEDGE,
        Shape::CornerWedge => mass::CORNER_WEDGE,
    };
    Some(mass::part(code, size, rho))
}

/// Authored mesh/union mass properties (`UnscaledVolume`, `UnscaledCofm`,
/// `UnscaledVolInertiaDiags`, `UnscaledVolInertiaOffDiags`) scaled from
/// `InitialSize` to current `Size` by `solver::mass::scale`.
fn unscaled_mesh_mass(
    d: &Document,
    r: Ref,
    class: &str,
    s: Vec3,
    rho: f32,
) -> Option<crate::solver::mass::PartMass> {
    if class != "MeshPart" && !doc::is_a(class, "PartOperation") {
        return None;
    }
    if !rho.is_finite() || rho <= 0.0 {
        return None;
    }
    let vol = match d.prop(r, "UnscaledVolume") {
        Some(Variant::Float32(v)) => v,
        Some(Variant::Float64(v)) => v as f32,
        _ => return None,
    };
    if !vol.is_finite() || vol <= 1e-6 {
        return None;
    }
    let cofm = vec3_of(d.prop(r, "UnscaledCofm")).unwrap_or(Vec3::ZERO);
    let diag = vec3_of(d.prop(r, "UnscaledVolInertiaDiags"))?;
    let off = vec3_of(d.prop(r, "UnscaledVolInertiaOffDiags")).unwrap_or(Vec3::ZERO);
    if !cofm.is_finite() || !diag.is_finite() || !off.is_finite() {
        return None;
    }
    let initial = vec3_of(d.prop(r, "InitialSize"))
        .or_else(|| vec3_of(d.prop(r, "MeshSize")))
        .filter(|v| v.is_finite() && v.min_element() > 1e-4)
        .unwrap_or(s);
    let scale = s / initial;
    if !scale.is_finite() || scale.min_element() <= 1e-5 {
        return None;
    }
    let unit_i = [
        diag.x, off.x, off.y,
        off.x, diag.y, off.z,
        off.y, off.z, diag.z,
    ];
    let (v, c, i) = crate::solver::mass::scale(vol, [cofm.x, cofm.y, cofm.z], unit_i, [scale.x, scale.y, scale.z]);
    let mass = rho * v;
    if !mass.is_finite() || mass <= 1e-6 {
        return None;
    }
    let mut di = [0.0f32; 9];
    for k in 0..9 {
        di[k] = rho * i[k];
        if !di[k].is_finite() {
            return None;
        }
    }
    // Sylvester's criterion: inertia tensor must be strictly positive-definite.
    let m1 = di[0];
    let m2 = di[0] * di[4] - di[1] * di[1];
    let m3 = di[0] * (di[4] * di[8] - di[5] * di[5])
        - di[1] * (di[1] * di[8] - di[5] * di[2])
        + di[2] * (di[1] * di[5] - di[4] * di[2]);
    if m1 <= 1e-7 || m2 <= 1e-12 || m3 <= 1e-18 {
        return None;
    }
    let com = Vec3::from(c);
    if !com.is_finite() {
        return None;
    }
    Some(crate::solver::mass::PartMass { mass, com, i: di })
}

/// A Humanoid character's MeshPart Head: mass, centre and inertia of its
/// collision mesh (cached per mesh and size).
fn head_mesh_mass(d: &Document, r: Ref, class: &str, s: Vec3, rho: f32) -> Option<PMass> {
    if class != "MeshPart" || d.dom.get_by_ref(r)?.name != "Head" {
        return None;
    }
    let parent = d.dom.get_by_ref(r)?.parent();
    let has_humanoid = d.dom.get_by_ref(parent)?.children().iter().any(|c| d.class_of(*c).is_some_and(|k| k == "Humanoid"));
    if !has_humanoid {
        return None;
    }
    let id = match d.prop(r, "MeshId") {
        Some(Variant::ContentId(c)) => c.as_str().to_string(),
        Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
        _ => return None,
    };
    let fid = enum_u32(d.prop(r, "CollisionFidelity")).unwrap_or(crate::collision::FIDELITY_DEFAULT);
    static MESH_MASS_CACHE: std::sync::OnceLock<std::sync::RwLock<HashMap<(String, [u32; 3], u32), (f32, Vec3, Vec3)>>> =
        std::sync::OnceLock::new();
    let cache = MESH_MASS_CACHE.get_or_init(Default::default);
    let key = (id.clone(), s.to_array().map(f32::to_bits), fid);
    let unit = cache.read().ok().and_then(|c| c.get(&key).copied()).or_else(|| {
        let crate::collision::Lookup::Ready(h) = crate::collision::hulls(&id, fid) else { return None };
        let shape = crate::collision::shape_from_hulls(&h, s)?;
        let mp = shape.mass_properties(1.0);
        let pi = mp.principal_inertia();
        let com = mp.local_com;
        let v = (mp.mass(), Vec3::new(com.x, com.y, com.z), Vec3::new(pi.x, pi.y, pi.z));
        if let Ok(mut c) = cache.write() {
            c.insert(key, v);
        }
        Some(v)
    })?;
    Some(PMass { mass: unit.0 * rho, com: unit.1, inertia: unit.2 * rho })
}


/// The Humanoid's body box (HumShape's box, root frame) with its vertical
/// edges cut off (round 26): at a wall's end Studio's box pivots round the
/// edge and gets free ~0.3 studs before a square box would (movement-wall
/// wall_jump_diag); the cut edge slides round it the same way and its
/// slanted normal turns the body as the pivot does. Running and Climbing
/// both move it.
fn hum_body_shape(sh: &HumShape) -> rp::SharedShape {
    let half = (sh.box_hi - sh.box_lo) * 0.5;
    let cut = mech::HUMANOID_BOX_CHAMFER.min(half.x.min(half.z) * 0.6);
    let mut hull = Vec::with_capacity(16);
    for sy in [-1.0f32, 1.0] {
        for (sx, sz) in [(1.0f32, 1.0f32), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
            let y = sy * half.y;
            hull.push(rp::Vector::new(sx * half.x, y, sz * (half.z - cut)));
            hull.push(rp::Vector::new(sx * (half.x - cut), y, sz * half.z));
        }
    }
    rp::SharedShape::convex_hull(&hull).unwrap_or_else(|| rp::SharedShape::cuboid(half.x, half.y, half.z))
}

fn yaw_rot(yaw: f32) -> rp::Rotation {
    let q = Quat::from_rotation_y(yaw);
    rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w)
}

fn xform(p: &rp::Pose) -> Xform {
    let q = p.rotation;
    Xform {
        pos: gv(p.translation),
        rot: Mat3::from_quat(Quat::from_xyzw(q.x, q.y, q.z, q.w).normalize()),
    }
}

/// Studio(prim, s) with s = Size clamped per axis by Studio
/// (`0.05 < s ? s : 0.05`, .rdata Studio..): a ball takes min(s) on all
/// three axes, a cylinder (along x) (x, min(y, z), min(y, z)); other shapes s as is. A
/// mesh (prim = 6) reads its geometry (Studio(prim), not read): s here.
fn studio_extent(sig: &Sig) -> glam::Vec3 {
    let c = |x: f32| if 0.05 < x { x } else { 0.05 };
    let s = glam::Vec3::new(c(sig.size.x), c(sig.size.y), c(sig.size.z));
    match sig.kind {
        1 if sig.mesh.is_none() => glam::Vec3::splat(s.min_element()),
        2 if sig.mesh.is_none() => {
            let m = s.y.min(s.z);
            glam::Vec3::new(s.x, m, m)
        }
        _ => s,
    }
}

/// What a part's collider depends on; a change means rebuilding its assembly.
#[derive(Debug, Clone, PartialEq)]
struct Sig {
    anchored: bool,
    collide: bool,
    size: Vec3,
    /// 0 block, 1 ball, 2 cylinder, 3 wedge, 4 corner wedge.
    kind: u8,
    /// A MeshPart's mesh and its Enum.CollisionFidelity.
    mesh: Option<std::sync::Arc<str>>,
    fidelity: u32,
    /// A moving MeshPart's stored collision pieces (physics_mesh registry
    /// id, 0 = none) and their stretch (Size / InitialSize).
    pieces: u32,
    piece_scale: Vec3,
    /// The part's own friction and elasticity (its material's or its
    /// CustomPhysicalProperties': contacts mix both sides').
    friction: f32,
    elasticity: f32,
    /// Their weights in a contact's mix (FrictionWeight, ElasticityWeight).
    friction_weight: f32,
    elasticity_weight: f32,
    /// A moving part's mass as GetMass reads it (0 while anchored: its
    /// body is fixed), Massless, and RootPriority (-127..=127).
    mass: f32,
    massless: bool,
    root_priority: i32,
    fluid_forces: bool,
}

fn root_priority(doc: &Document, r: Ref) -> i32 {
    match doc.prop(r, "RootPriority") {
        Some(Variant::Int32(n)) => n.clamp(-127, 127),
        Some(Variant::Int64(n)) => (n as i32).clamp(-127, 127),
        Some(Variant::Float32(n)) if n.is_finite() => (n.round() as i32).clamp(-127, 127),
        Some(Variant::Float64(n)) if n.is_finite() => (n.round() as i32).clamp(-127, 127),
        _ => 0,
    }
}

/// How strongly a part claims its assembly's root once Anchored, Massless
/// and RootPriority tie: its largest face (the product of its two largest
/// dimensions, each at least 0.05) times 20 for a Seat, VehicleSeat or
/// SkateboardPlatform, 10 for a part named HumanoidRootPart, 5 for one
/// named Torso, 1 otherwise. So a car's 2×1×2 VehicleSeat (80) roots it
/// over its 6×1×10 chassis (60), and a server takes the car's states only
/// for the seat [verified: matches Roblox; the creator docs' Assemblies
/// page states the same order].
pub fn root_weight(doc: &Document, r: Ref) -> f32 {
    let Some(inst) = doc.dom.get_by_ref(r) else { return 0.0 };
    let s = match inst.properties.get(&ustr("Size")) {
        Some(Variant::Vector3(s)) => Vec3::new(s.x, s.y, s.z).max(Vec3::splat(0.05)),
        _ => Vec3::ONE,
    };
    let mut d = s.to_array();
    d.sort_by(f32::total_cmp);
    let multiplier = if matches!(inst.class.as_str(), "Seat" | "VehicleSeat" | "SkateboardPlatform") {
        20.0
    } else if inst.name == "HumanoidRootPart" {
        10.0
    } else if inst.name == "Torso" {
        5.0
    } else {
        1.0
    };
    d[2] * d[1] * multiplier
}

/// A part's claim to be its assembly's root, in Studio's order: Anchored,
/// then not Massless, then RootPriority, then `root_weight`.
fn root_claim(doc: &Document, r: Ref) -> ((bool, bool, i32), f32) {
    let anchored = matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)));
    let massless = matches!(doc.prop(r, "Massless"), Some(Variant::Bool(true)));
    ((anchored, !massless, root_priority(doc, r)), root_weight(doc, r))
}

fn claim_cmp(a: &((bool, bool, i32), f32), b: &((bool, bool, i32), f32)) -> std::cmp::Ordering {
    a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1))
}

/// Each assembly's root (`groups`: the parts of each rigidly joined
/// assembly) where constraints join assemblies into a mechanism (`links`:
/// the two parts holding each constraint's attachments). Roblox roots a
/// mechanism at the part with the strongest claim (`root_claim`) among all
/// its parts; every other assembly's root is the part through which the
/// mechanism reaches it from there, the part holding the constraint's
/// attachment, whatever that part's own claim. A car's wheel (a massless
/// 0.5×0.9×0.9 hub welded to a 3×3×3 collision box, hung from the chassis
/// by a CylindricalConstraint and a SpringConstraint on the hub) is rooted
/// at its hub, though the box alone would root it; the same wheel on a
/// lighter base roots at its box and the base at the part holding the
/// attachment [verified: matches Roblox, `AssemblyRootPart` read by a
/// server script for Cylindrical, Hinge, Spring, Rope and BallSocket constraints,
/// with the base anchored or not; an AlignPosition joins nothing]. An
/// anchored end roots the mechanism from outside it. Where several
/// constraints reach one assembly, the strongest-claimed link joins it
/// first (a maximum spanning tree grown from the root: an estimate of
/// Roblox's spanning tree, not checked against it).
pub fn mechanism_roots(doc: &Document, groups: &[Vec<Ref>], links: &[(Ref, Ref)]) -> Vec<Ref> {
    let mut group_of: HashMap<Ref, usize> = HashMap::default();
    for (gi, g) in groups.iter().enumerate() {
        for r in g {
            group_of.insert(*r, gi);
        }
    }
    let best = |parts: &mut dyn Iterator<Item = Ref>| parts.max_by(|a, b| claim_cmp(&root_claim(doc, *a), &root_claim(doc, *b)));
    let mut roots: Vec<Option<Ref>> = groups.iter().map(|g| best(&mut g.iter().copied())).collect();
    // Each link from both ends: (from group or None for an anchored or
    // unsimulated part, the far group, the part it enters by).
    let mut adj: Vec<Vec<(usize, Ref, Ref)>> = vec![Vec::new(); groups.len()];
    let mut entries: Vec<(Ref, usize)> = Vec::new();
    for &(a, b) in links {
        match (group_of.get(&a).copied(), group_of.get(&b).copied()) {
            (Some(ga), Some(gb)) if ga != gb => {
                adj[ga].push((gb, a, b));
                adj[gb].push((ga, b, a));
            }
            (Some(ga), None) if root_claim(doc, b).0 .0 => entries.push((a, ga)),
            (None, Some(gb)) if root_claim(doc, a).0 .0 => entries.push((b, gb)),
            _ => {}
        }
    }
    let mut seen = vec![false; groups.len()];
    for start in 0..groups.len() {
        if seen[start] || (adj[start].is_empty() && !entries.iter().any(|e| e.1 == start)) {
            continue;
        }
        // The mechanism: every group the links reach from `start`.
        let mut members = vec![start];
        seen[start] = true;
        let mut i = 0;
        while i < members.len() {
            for &(g, _, _) in &adj[members[i]] {
                if !seen[g] {
                    seen[g] = true;
                    members.push(g);
                }
            }
            i += 1;
        }
        // Grown from its anchored ends if it has any, else from the part
        // with the strongest claim.
        let mut placed: HashSet<usize> = HashSet::default();
        let mut frontier: Vec<(usize, Ref)> = entries.iter().filter(|e| members.contains(&e.1)).map(|e| (e.1, e.0)).collect();
        if frontier.is_empty() {
            let top = members.iter().copied().filter_map(|g| roots[g].map(|r| (g, r))).max_by(|a, b| claim_cmp(&root_claim(doc, a.1), &root_claim(doc, b.1)));
            frontier.extend(top);
        }
        while let Some(k) = (0..frontier.len()).max_by(|&x, &y| claim_cmp(&root_claim(doc, frontier[x].1), &root_claim(doc, frontier[y].1))) {
            let (g, entry) = frontier.swap_remove(k);
            if !placed.insert(g) {
                continue;
            }
            roots[g] = Some(entry);
            for &(far, _, by) in &adj[g] {
                if !placed.contains(&far) {
                    frontier.push((far, by));
                }
            }
        }
    }
    roots.into_iter().zip(groups).map(|(r, g)| r.unwrap_or(g[0])).collect()
}

/// Lightweight pose + size read for `follow_client`: avoids `part_sig`'s
/// MeshId String allocation and shape/collision reads when only CFrame and Size
/// are compared.
fn part_pose_size(doc: &Document, r: Ref, cframe_key: rbx_dom_weak::Ustr, size_key: rbx_dom_weak::Ustr) -> Option<(Xform, Vec3)> {
    pose_size_in(doc, r, doc.dom.get_by_ref(r)?, cframe_key, size_key)
}

/// `part_pose_size` of `r` whose instance `inst` is in hand.
fn pose_size_in(doc: &Document, r: Ref, inst: &rbx_dom_weak::Instance, cframe_key: rbx_dom_weak::Ustr, size_key: rbx_dom_weak::Ustr) -> Option<(Xform, Vec3)> {
    let xf = match inst.properties.get(&cframe_key) {
        Some(Variant::CFrame(c)) => Xform::from_cframe(c).orthonormalized(),
        _ => xform_of(doc, r)?,
    };
    let size = match inst.properties.get(&size_key) {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => vec3_of(doc.prop(r, "Size")).unwrap_or(Vec3::new(4.0, 1.2, 2.0)),
    }
    .max(Vec3::splat(0.05));
    Some((xf, size))
}

fn part_sig(doc: &Document, r: Ref) -> Option<(Xform, Sig)> {
    let class = doc.class_of(r)?;
    let xf = xform_of(doc, r)?;
    let size = vec3_of(doc.prop(r, "Size"))
        .unwrap_or(Vec3::new(4.0, 1.2, 2.0))
        .max(Vec3::splat(0.05));
    let kind = match class.as_str() {
        "WedgePart" => 3,
        "CornerWedgePart" => 4,
        c if doc::is_a(c, "Part") => match enum_u32(doc.prop(r, "Shape")) {
            Some(0) => 1,
            Some(2) => 2,
            Some(3) => 3,
            Some(4) => 4,
            _ => 0,
        },
        _ => 0,
    };
    let anchored = matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)));
    let collide = !matches!(doc.prop(r, "CanCollide"), Some(Variant::Bool(false)));
    let mut pieces = 0;
    let mut piece_scale = Vec3::ONE;
    let (mesh, fidelity) = if class == "MeshPart" {
        let id = match doc.prop(r, "MeshId") {
            Some(Variant::ContentId(c)) => c.as_str().to_string(),
            Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        let mut fid = enum_u32(doc.prop(r, "CollisionFidelity"))
            .unwrap_or(crate::collision::FIDELITY_DEFAULT);
        // Every MeshPart (anchored or moving) collides as Studio's physics
        // does: with the convex pieces stored in its PhysicalConfigData, at
        // the fidelity they were made for (a place file doesn't save
        // CollisionFidelity for MeshParts: Studio takes it from the blob, so
        // a Box blob is a box and a PreciseConvexDecomposition blob stays
        // precise instead of falling back to coarse Default V-HACD once the
        // render mesh downloads).
        fid = crate::physics_mesh::fidelity(doc, r).unwrap_or(fid);
        if let Some((crate::physics_mesh::Geometry::Pieces(p), pid)) = crate::physics_mesh::of_part_id(doc, r) {
            if p.fidelity == fid && pid != 0 {
                pieces = pid;
                let initial = vec3_of(doc.prop(r, "InitialSize"))
                    .or_else(|| vec3_of(doc.prop(r, "MeshSize")))
                    .filter(|v| v.max_element() > 0.0)
                    .unwrap_or(size);
                piece_scale = crate::physics_mesh::scale(initial, size);
            }
        }
        (
            (!id.is_empty()).then(|| std::sync::Arc::from(id.as_str())),
            fid,
        )
    } else if doc::is_a(class.as_str(), "PartOperation") {
        let mesh = rustudio_core::mesh::union_mesh(doc, r).map(|m| std::sync::Arc::from(m.id));
        // A union collides with the convex pieces Studio stored in its
        // PhysicalConfigData, at the fidelity they were made for (the file
        // has no CollisionFidelity for unions either), anchored or not. Its
        // own decomposition of the render mesh at Default turned a test place's
        // Graveyard ground (stored: PreciseConvexDecomposition, 22 pieces)
        // into one convex blob 63 studs across, on which its loose stones
        // never came to rest.
        let fid = crate::physics_mesh::fidelity(doc, r).unwrap_or(crate::collision::FIDELITY_DEFAULT);
        if let Some((crate::physics_mesh::Geometry::Pieces(p), pid)) = crate::physics_mesh::of_part_id(doc, r) {
            if p.fidelity == fid && pid != 0 {
                pieces = pid;
                let initial = vec3_of(doc.prop(r, "InitialSize")).unwrap_or(size);
                piece_scale = crate::physics_mesh::scale(initial, size);
            }
        }
        (mesh, fid)
    } else {
        (None, crate::collision::FIDELITY_BOX)
    };
    // Contacts use each part's own friction and elasticity, bodies each
    // part's own mass (Studio: the material's PhysicalProperties or the
    // part's CustomPhysicalProperties). Every part was Plastic at density
    // 0.7 here: a script's 20-mass platform (density 0.3125) weighed 44.8 on
    // its spring (checks/humanoid-physics probe T18).
    let props = phys_props(doc, r);
    Some((
        xf,
        Sig {
            anchored,
            collide,
            size,
            kind,
            mesh,
            fidelity,
            pieces,
            piece_scale,
            friction: props.friction,
            elasticity: props.elasticity,
            friction_weight: props.friction_weight,
            elasticity_weight: props.elasticity_weight,
            mass: if anchored { 0.0 } else { part_mass(doc, r).mass },
            massless: matches!(doc.prop(r, "Massless"), Some(Variant::Bool(true))),
            root_priority: root_priority(doc, r),
            fluid_forces: !matches!(doc.prop(r, "EnableFluidForces"), Some(Variant::Bool(false))),
        },
    ))
}

type MeshShapeKey = (String, u32, [u32; 3], bool);
static MESH_SHAPES: std::sync::OnceLock<std::sync::RwLock<HashMap<MeshShapeKey, (rp::SharedShape, bool)>>> =
    std::sync::OnceLock::new();

/// Drops cached Rapier mesh shapes, collision decompositions, and `PhysicalConfigData`
/// collider caches on the current thread + global stores (used under iOS memory pressure
/// and on Play stop).
pub fn clear_caches() {
    if let Some(m) = MESH_SHAPES.get() {
        if let Ok(mut g) = m.write() {
            g.clear();
        }
    }
    crate::collision::clear_cache();
    crate::physics_mesh::clear_shape_caches();
}

/// Drops all physics/collision caches including decoded `PhysicalConfigData` pieces
/// once no live `Physics` world exists (on Play stop).
pub fn clear_all_caches() {
    if let Some(m) = MESH_SHAPES.get() {
        if let Ok(mut g) = m.write() {
            g.clear();
        }
    }
    crate::collision::clear_cache();
    crate::physics_mesh::clear_all_caches();
}

/// A MeshPart's collider by its CollisionFidelity (collision.rs): Box → its
/// box; Hull → the mesh's convex hull; Default / PreciseConvexDecomposition →
/// the convex decomposition. While a decomposition is still being computed
/// an anchored part collides with the mesh's own triangles and a moving one
/// with the hull; `pending` asks for a rebuild once it is ready.
fn mesh_shape(sig: &Sig) -> Option<(rp::SharedShape, bool)> {
    use crate::collision as col;
    let id = sig.mesh.as_deref()?;
    if sig.fidelity == col::FIDELITY_BOX {
        return None;
    }
    // Built shapes by (mesh, fidelity, exact size, anchored): a map's copies
    // of one asset share their collider shape (SharedShape is an Arc).
    // Building each one (convex hulls / a trimesh BVH) was ~2.7 s when the live place's
    // Giant map (48k parts) was cloned in.
    let cache = MESH_SHAPES.get_or_init(Default::default);
    let key: MeshShapeKey = (id.to_string(), sig.fidelity, sig.size.to_array().map(f32::to_bits), sig.anchored);
    if let Some((s, pending)) = cache.read().ok().and_then(|m| m.get(&key).cloned()) {
        if !pending || col::is_pending(id, sig.fidelity) {
            return Some((s, pending));
        }
    }
    let built = mesh_shape_uncached(sig, id);
    if let Some(b) = &built {
        if let Ok(mut m) = cache.write() {
            let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 50_000 };
            if m.len() > cap {
                m.clear();
            }
            m.insert(key, b.clone());
        }
    }
    built
}

fn mesh_shape_uncached(sig: &Sig, id: &str) -> Option<(rp::SharedShape, bool)> {
    use crate::collision::{self as col, Lookup};
    #[cfg(target_arch = "wasm32")]
    {
        // On single-threaded wasm32 there are no V-HACD worker threads:
        // - Anchored Default/Precise MeshParts use exact triangle meshes
        //   (fast to build and preserves concave terrain, rooms, and stairs).
        // - Hull or unanchored MeshParts use a fast inline convex hull.
        // - If mesh bytes are still downloading, keep a temporary box marked
        //   `pending = true` so `mesh_pending` rebuilds the collider once ready.
        let interim_box = || {
            let h = (sig.size * 0.5).max(Vec3::splat(0.025));
            rp::SharedShape::cuboid(h.x, h.y, h.z)
        };
        if sig.anchored && sig.fidelity != col::FIDELITY_HULL {
            if let Some(s) = col::trimesh(id, sig.size) {
                return Some((s, false));
            }
            return col::is_pending(id, sig.fidelity).then(|| (interim_box(), true));
        }
        return match col::hulls(id, col::FIDELITY_HULL) {
            Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size).map(|s| (s, false)),
            Lookup::Pending => Some((interim_box(), true)),
            Lookup::Unavailable => None,
        };
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        // On mobile (tight RAM caps), never run V-HACD on top of interim
        // trimeshes: anchored Default/Precise MeshParts keep exact concave
        // trimesh collision directly, while Hull or unanchored MeshParts use a
        // single convex hull.
        if sig.anchored && sig.fidelity != col::FIDELITY_HULL {
            return col::trimesh(id, sig.size).map(|s| (s, false));
        }
        return match col::hulls(id, col::FIDELITY_HULL) {
            Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size).map(|s| (s, false)),
            Lookup::Pending | Lookup::Unavailable => None,
        };
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
    // RUSTUDIO_DETERMINISTIC=1 (test runs): wait for the decomposition, so the part has
    // its final shape from its first tick on every run (the workers finish on wall time).
    let found = if rbx_dom_weak::deterministic() {
        col::wait_ready(id, sig.fidelity, std::time::Duration::from_secs(60))
    } else {
        col::hulls(id, sig.fidelity)
    };
    match found {
        Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size).map(|s| (s, false)),
        Lookup::Unavailable => None,
        Lookup::Pending => {
            let interim = if sig.anchored {
                col::trimesh(id, sig.size)
            } else {
                match col::hulls(id, col::FIDELITY_HULL) {
                    Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size),
                    _ => None,
                }
            };
            interim.map(|s| (s, true))
        }
    }
    }
}

fn rounded_cylinders() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::solver::kind() != crate::solver::SolverKind::Rapier
            && std::env::var("RUSTUDIO_SOLVER_ROUND_CYLINDERS").as_deref() != Ok("0")
    })
}

/// The collider shape for a part, the shape's own offset inside the part,
/// and whether a better (mesh) shape is still on its way.
fn collider(sig: &Sig) -> (rp::ColliderBuilder, rp::Pose, bool) {
    let h = sig.size * 0.5;
    let pts = |list: &[[f32; 3]]| -> Vec<rp::Vector> {
        list.iter()
            .map(|p| rp::Vector::new(p[0] * h.x, p[1] * h.y, p[2] * h.z))
            .collect()
    };
    let mut offset = rp::Pose::IDENTITY;
    let mut pending = false;
    // A moving CanCollide=false mesh only reports touches (it never pushes
    // anything): it touches as its convex hull (reduced to 50 extreme
    // points), not its decomposition. A compound of convex pieces on a moving
    // body is re-bounded piece by piece every step: Place B's 25–60 client
    // tumbleweeds (an 11-hull non-colliding mesh each) cost ~10 ms a step
    // that way, 0.6 ms as hulls.
    // (A Box fidelity, or a mesh the caller dropped, keeps the box.)
    // On iOS, CanCollide=false decorative MeshParts (foliage, props, fog
    // planes) stay plain cuboid sensors so cloning tens of thousands of
    // non-colliding meshes into Workspace never builds trimeshes or convex hulls.
    let mesh = if cfg!(any(target_os = "ios", target_os = "android")) && !sig.collide {
        None
    } else {
        let stored = (sig.pieces != 0 && sig.mesh.is_some() && sig.fidelity != crate::collision::FIDELITY_BOX)
            .then(|| crate::physics_mesh::collider_shape(sig.pieces, sig.piece_scale, !sig.collide, sig.anchored))
            .flatten();
        if let Some(s) = stored {
            Some((if sig.collide { s } else { crate::collision::touch_hull(&s) }, false))
        } else if !sig.collide
            && !sig.anchored
            && sig.mesh.is_some()
            && sig.fidelity != crate::collision::FIDELITY_BOX
        {
            let mut hull = sig.clone();
            hull.fidelity = crate::collision::FIDELITY_HULL;
            mesh_shape(&hull).map(|(s, p)| (crate::collision::touch_hull(&s), p))
        } else {
            mesh_shape(sig)
        }
    };
    let b = match sig.kind {
        _ if mesh.is_some() => {
            let (shape, p) = mesh.expect("mesh shape");
            pending = p;
            rp::ColliderBuilder::new(shape)
        }
        1 => rp::ColliderBuilder::ball(h.min_element()),
        2 => {
            // Roblox cylinders run along X; rapier's along Y.
            offset = rp::Pose::from_parts(
                rp::Vector::ZERO,
                rp::Rotation::from_rotation_z(-std::f32::consts::FRAC_PI_2),
            );
            if rounded_cylinders() {
                // Studio, GEOM §4: the collision support
                // shape shrinks the core by 0.05 and dilates it by that margin.
                // Assembly mass still comes from the unrounded part geometry.
                const MARGIN: f32 = 0.05;
                let h = h.max(Vec3::splat(0.025));
                rp::ColliderBuilder::round_cylinder(
                    (h.x - MARGIN).max(0.0),
                    (h.y.min(h.z) - MARGIN).max(0.0),
                    MARGIN,
                )
            } else {
                rp::ColliderBuilder::cylinder(h.x, h.y.min(h.z))
            }
        }
        3 => rp::ColliderBuilder::convex_hull(&pts(&[
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, -1.0, 1.0],
            [-1.0, -1.0, 1.0],
            [-1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
        ]))
        .unwrap_or_else(|| rp::ColliderBuilder::cuboid(h.x, h.y, h.z)),
        4 => rp::ColliderBuilder::convex_hull(&pts(&[
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, -1.0, 1.0],
            [-1.0, -1.0, 1.0],
            [1.0, 1.0, -1.0],
        ]))
        .unwrap_or_else(|| rp::ColliderBuilder::cuboid(h.x, h.y, h.z)),
        _ => rp::ColliderBuilder::cuboid(h.x, h.y, h.z),
    };
    // An off-centre union (GeometryService keeps the main part's CFrame):
    // its shape (mesh or Box fidelity) sits where its geometry is.
    // (Stored pieces are already placed about the part's CFrame.)
    let off = sig.mesh.as_deref().filter(|_| sig.pieces == 0).map(rustudio_core::mesh_bvh::union_offset).unwrap_or(Vec3::ZERO) * sig.size;
    if off != Vec3::ZERO {
        offset = rp::Pose::from_parts(rp::Vector::new(off.x, off.y, off.z), rp::Rotation::IDENTITY);
    }
    let b = b
        .friction(sig.friction)
        .restitution(sig.elasticity)
        .user_data(hum_body::weights_data(sig.friction_weight, sig.elasticity_weight))
        .density(mech::PART_DENSITY)
        .sensor(!sig.collide)
        .active_events(rp::ActiveEvents::COLLISION_EVENTS);
    (b, offset, pending)
}

/// In the client world a fixed collider moved by less than this (studs, and
/// 1 − |q·q'|) stays put; the server's follow every write exactly.
pub(super) const FOLLOWER_EPS_POS: f32 = 0.05;
pub(super) const FOLLOWER_EPS_ROT: f32 = 1e-6;

// ------------------------------------------------------------------ movers

/// Legacy BodyMovers act on their parent part; the mover constraints act on
/// Attachment0's parent part.
fn is_mover_class(class: &str) -> bool {
    matches!(
        class,
        "BodyForce"
            | "BodyThrust"
            | "BodyVelocity"
            | "BodyPosition"
            | "BodyGyro"
            | "BodyAngularVelocity"
            | "VectorForce"
            | "Torque"
            | "LinearVelocity"
            | "AlignPosition"
            | "AlignOrientation"
            | "AngularVelocity"
            | "RocketPropulsion"
    )
}

fn is_legacy_mover(class: &str) -> bool {
    class.starts_with("Body") || class == "RocketPropulsion"
}

/// Enum.ActuatorRelativeTo (and BodyThrust's part space).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Frame {
    World,
    Att0,
    Att1,
    Part,
}

fn actuator_frame(v: Option<u32>) -> Frame {
    match v {
        Some(0) => Frame::Att0,
        Some(1) => Frame::Att1,
        _ => Frame::World,
    }
}

/// How a constraint's force (or torque) is capped.
#[derive(Debug, Clone, Copy)]
enum Limit {
    None,
    Magnitude(f32),
    /// Per-axis caps along the axes of a frame (ForceLimitMode.PerAxis).
    PerAxis(Vec3, Frame),
}

#[derive(Debug, Clone, Copy)]
enum Law {
    /// BodyForce (world, centre of mass), BodyThrust (part space, at
    /// `at` in part space), VectorForce (frame; at Attachment0 unless
    /// ApplyAtCenterOfMass).
    Force {
        force: Vec3,
        frame: Frame,
        at: Option<Vec3>,
        at_att0: bool,
    },
    Torque {
        torque: Vec3,
        frame: Frame,
    },
    BodyVelocity {
        vel: Vec3,
        max: Vec3,
        p: f32,
    },
    LinearVelocity {
        mode: u32,
        vel: Vec3,
        line: Vec3,
        line_vel: f32,
        plane_vel: [f32; 2],
        t1: Vec3,
        t2: Vec3,
        planar_max: Option<[f32; 2]>,
        frame: Frame,
        limit: Limit,
    },
    BodyPosition {
        pos: Vec3,
        max: Vec3,
        p: f32,
        d: f32,
    },
    /// `goal` None = Attachment1's position (TwoAttachment).
    AlignPosition {
        goal: Option<Vec3>,
        limit: Limit,
        max_vel: f32,
        resp: f32,
        rigid: bool,
    },
    BodyGyro {
        rot: Quat,
        max: Vec3,
        p: f32,
        d: f32,
    },
    /// `goal` None = Attachment1's orientation (TwoAttachment).
    AlignOrientation {
        goal: Option<Quat>,
        primary_only: bool,
        max_torque: f32,
        max_angvel: f32,
        resp: f32,
        rigid: bool,
    },
    BodyAngularVelocity {
        w: Vec3,
        max: Vec3,
        p: f32,
    },
    AngularVelocity {
        w: Vec3,
        frame: Frame,
        max: f32,
    },
    /// RocketPropulsion: idle until Fire() (`live::rocket_fired`), then flies
    /// at MaxSpeed toward Target + TargetOffset (thrust capped by MaxThrust)
    /// and turns its front to it (TurnP / TurnD, MaxTorque); within
    /// TargetRadius it stops and hovers where it is (Studio 0.705: the part
    /// halts, ReachedTarget fires once) until Abort().
    Rocket {
        target: Ref,
        offset: Vec3,
        radius: f32,
        max_speed: f32,
        max_thrust: f32,
        max_torque: Vec3,
        turn_p: f32,
        turn_d: f32,
    },
}

/// An unlimited LinearVelocity is a rigid velocity constraint in Roblox:
/// it holds its velocity exactly whatever the floor's friction, where a
/// force added before rapier's solver loses friction's share every step
/// (a box driven at 10 on a Plastic floor ran at 9.02). Each step the
/// velocity the drive meant to reach (`v_pred`) is compared with what came
/// out of the solver; the loss along the constrained axes that isn't a
/// contact holding the body back (wall / floor normals) is friction, and is
/// added to the next step's push (`make_up`, a velocity), so the body moves
/// at the target speed while touching the floor.
/// The most friction make-up per step, in g·h (Roblox's friction tops out at
/// 2; a load stacked on the body presses harder).
const LV_MAKE_UP_MAX_G: f32 = 4.0;

#[derive(Debug, Clone, Copy, Default)]
struct LvTrack {
    /// Orthonormal constrained axes (world), `n` of them.
    axes: [Vec3; 3],
    n: usize,
    /// The velocity the forces alone would give at the end of the step.
    v_pred: Vec3,
    make_up: Vec3,
    /// Seen in this step's apply_movers.
    live: bool,
}

#[derive(Debug, Clone, Copy)]
struct Mover {
    /// The mover instance itself.
    inst: Ref,
    /// The part it pushes (its assembly's body takes the force).
    part: Ref,
    att0: Option<Ref>,
    att1: Option<Ref>,
    law: Law,
}

fn ref_prop(doc: &Document, r: Ref, name: &str) -> Option<Ref> {
    match doc.prop(r, name)? {
        Variant::Ref(x) if x.is_some() => Some(x),
        _ => None,
    }
}

fn bool_prop(doc: &Document, r: Ref, name: &str, default: bool) -> bool {
    match doc.prop(r, name) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

fn num(doc: &Document, r: Ref, name: &str, default: f32) -> f32 {
    f32_of(doc.prop(r, name))
        .filter(|v| !v.is_nan())
        .unwrap_or(default)
}

fn vec(doc: &Document, r: Ref, name: &str) -> Vec3 {
    vec3_of(doc.prop(r, name))
        .filter(|v| !v.is_nan())
        .unwrap_or(Vec3::ZERO)
}

fn rot_prop_alias(doc: &Document, r: Ref, primary: &str, legacy: &str) -> Quat {
    match doc.prop(r, primary).or_else(|| doc.prop(r, legacy)) {
        Some(Variant::CFrame(cf)) => {
            Quat::from_mat3(&Xform::from_cframe(&cf).orthonormalized().rot).normalize()
        }
        _ => Quat::IDENTITY,
    }
}

fn rot_prop(doc: &Document, r: Ref, name: &str) -> Quat {
    match doc.prop(r, name) {
        Some(Variant::CFrame(cf)) => {
            Quat::from_mat3(&Xform::from_cframe(&cf).orthonormalized().rot).normalize()
        }
        _ => Quat::IDENTITY,
    }
}

/// Reads a mover's settings. None = not a mover, outside Workspace,
/// disabled, or a constraint without Attachment0.
fn read_mover(doc: &Document, ws: Ref, r: Ref) -> Option<Mover> {
    let class = doc.class_of(r)?;
    let class = class.as_str();
    if !is_mover_class(class) || !doc.is_ancestor(ws, r) {
        return None;
    }
    let (part, att0) = if is_legacy_mover(class) {
        (doc.dom.get_by_ref(r)?.parent(), None)
    } else {
        if !bool_prop(doc, r, "Enabled", true) {
            return None;
        }
        let a0 = ref_prop(doc, r, "Attachment0")?;
        (doc.dom.get_by_ref(a0)?.parent(), Some(a0))
    };
    let att1 = if is_legacy_mover(class) {
        None
    } else {
        ref_prop(doc, r, "Attachment1")
    };
    let e = |name: &str| enum_u32(doc.prop(r, name));
    let inf = f32::INFINITY;
    // ForceLimitMode: Magnitude 0, PerAxis 1.
    let limit = |mag: &str, axes: &str, frame: Frame| -> Limit {
        if e("ForceLimitMode") == Some(1) {
            Limit::PerAxis(vec(doc, r, axes).abs(), frame)
        } else {
            Limit::Magnitude(num(doc, r, mag, inf).abs())
        }
    };
    let vec_alias = |primary: &str, legacy: &str| {
        vec3_of(doc.prop(r, primary).or_else(|| doc.prop(r, legacy))).unwrap_or(Vec3::ZERO)
    };
    let law = match class {
        "BodyForce" => Law::Force {
            force: vec_alias("Force", "force"),
            frame: Frame::World,
            at: None,
            at_att0: false,
        },
        "BodyThrust" => Law::Force {
            force: vec_alias("Force", "force"),
            frame: Frame::Part,
            at: Some(vec_alias("Location", "location")),
            at_att0: false,
        },
        "VectorForce" => Law::Force {
            force: vec(doc, r, "Force"),
            frame: actuator_frame(e("RelativeTo")),
            at: None,
            at_att0: !bool_prop(doc, r, "ApplyAtCenterOfMass", false),
        },
        "Torque" => Law::Torque {
            torque: vec(doc, r, "Torque"),
            frame: actuator_frame(e("RelativeTo")),
        },
        "BodyVelocity" => Law::BodyVelocity {
            vel: vec_alias("Velocity", "velocity"),
            max: vec_alias("MaxForce", "maxForce").abs(),
            p: num(doc, r, "P", 1250.0),
        },
        "LinearVelocity" => {
            let frame = actuator_frame(e("RelativeTo"));
            let limited = bool_prop(doc, r, "ForceLimitsEnabled", true);
            let per_axis = e("ForceLimitMode") == Some(1);
            let plane = match doc.prop(r, "PlaneVelocity") {
                Some(Variant::Vector2(v)) => [v.x, v.y],
                _ => [0.0, 0.0],
            };
            let planar_max = match doc.prop(r, "MaxPlanarAxesForce") {
                Some(Variant::Vector2(v)) if limited && per_axis => Some([v.x.abs(), v.y.abs()]),
                _ => None,
            };
            Law::LinearVelocity {
                // VelocityConstraintMode: Line 0, Plane 1, Vector 2.
                mode: e("VelocityConstraintMode").unwrap_or(2),
                vel: vec(doc, r, "VectorVelocity"),
                line: vec(doc, r, "LineDirection"),
                line_vel: num(doc, r, "LineVelocity", 0.0),
                plane_vel: plane,
                t1: vec(doc, r, "PrimaryTangentAxis"),
                t2: vec(doc, r, "SecondaryTangentAxis"),
                planar_max,
                frame,
                limit: if limited {
                    limit("MaxForce", "MaxAxesForce", frame)
                } else {
                    Limit::None
                },
            }
        }
        "BodyPosition" => Law::BodyPosition {
            pos: vec_alias("Position", "position"),
            max: vec_alias("MaxForce", "maxForce").abs(),
            p: num(doc, r, "P", 10000.0),
            d: num(doc, r, "D", 1250.0),
        },
        "AlignPosition" => {
            // PositionAlignmentMode: OneAttachment 0, TwoAttachment 1.
            let one = e("Mode") == Some(0);
            let frame = actuator_frame(e("ForceRelativeTo"));
            Law::AlignPosition {
                goal: one.then(|| vec(doc, r, "Position")),
                limit: limit("MaxForce", "MaxAxesForce", frame),
                max_vel: num(doc, r, "MaxVelocity", inf).abs(),
                resp: num(doc, r, "Responsiveness", 10.0).max(0.0),
                rigid: bool_prop(doc, r, "RigidityEnabled", false),
            }
        }
        "BodyGyro" => Law::BodyGyro {
            rot: rot_prop_alias(doc, r, "CFrame", "cframe"),
            max: vec_alias("MaxTorque", "maxTorque").abs(),
            p: num(doc, r, "P", 3000.0),
            d: num(doc, r, "D", 500.0),
        },
        "AlignOrientation" => {
            // OrientationAlignmentMode: OneAttachment 0, TwoAttachment 1.
            let one = e("Mode") == Some(0);
            Law::AlignOrientation {
                goal: one.then(|| rot_prop(doc, r, "CFrame")),
                // AlignType.PrimaryAxisParallel (2), or the deprecated
                // PrimaryAxisOnly: only Attachment0's X axis is aligned.
                // Perpendicular / LookAt types are treated as AllAxes.
                primary_only: bool_prop(doc, r, "PrimaryAxisOnly", false)
                    || e("AlignType") == Some(2),
                max_torque: num(doc, r, "MaxTorque", inf).abs(),
                max_angvel: num(doc, r, "MaxAngularVelocity", inf).abs(),
                resp: num(doc, r, "Responsiveness", 10.0).max(0.0),
                rigid: bool_prop(doc, r, "RigidityEnabled", false),
            }
        }
        "BodyAngularVelocity" => Law::BodyAngularVelocity {
            w: vec_alias("AngularVelocity", "angularvelocity"),
            max: vec_alias("MaxTorque", "maxTorque").abs(),
            p: num(doc, r, "P", 1250.0),
        },
        "AngularVelocity" => Law::AngularVelocity {
            w: vec(doc, r, "AngularVelocity"),
            frame: actuator_frame(e("RelativeTo")),
            max: num(doc, r, "MaxTorque", inf).abs(),
        },
        "RocketPropulsion" => Law::Rocket {
            target: ref_prop(doc, r, "Target").unwrap_or_else(Ref::none),
            offset: vec(doc, r, "TargetOffset"),
            radius: num(doc, r, "TargetRadius", 4.0).max(0.0),
            max_speed: num(doc, r, "MaxSpeed", 30.0).max(0.0),
            max_thrust: num(doc, r, "MaxThrust", 4000.0).abs(),
            max_torque: vec3_of(doc.prop(r, "MaxTorque"))
                .filter(|v| !v.is_nan())
                .unwrap_or(Vec3::new(4e5, 4e5, 0.0))
                .abs(),
            turn_p: num(doc, r, "TurnP", 3000.0),
            turn_d: num(doc, r, "TurnD", 500.0),
        },
        _ => return None,
    };
    Some(Mover {
        inst: r,
        part,
        att0,
        att1,
        law,
    })
}

/// A dynamic body's state as the movers see it.
struct BodyState {
    mass: f32,
    com: Vec3,
    v: Vec3,
    w: Vec3,
    /// World-space inertia tensor about the centre of mass.
    inertia: Mat3,
}

impl BodyState {
    fn of(b: &rp::RigidBody) -> Option<BodyState> {
        let mp = &b.mass_properties().local_mprops;
        let mass = mp.mass();
        if !(mass > 0.0 && mass.is_finite()) {
            return None;
        }
        let pose = xform(b.position());
        let local = mp.reconstruct_inertia_matrix();
        let col = |c: rp::Vector| Vec3::new(c.x, c.y, c.z);
        let il = Mat3::from_cols(col(local.x_axis), col(local.y_axis), col(local.z_axis));
        let inertia = pose.rot * il * pose.rot.transpose();
        if !inertia.is_finite() {
            return None;
        }
        Some(BodyState {
            mass,
            com: pose.pos + pose.rot * gv(mp.local_com),
            v: gv(b.linvel()),
            w: gv(b.angvel()),
            inertia,
        })
    }

    /// Torque that changes the angular velocity to `w_new` over one step.
    fn torque_for(&self, w_new: Vec3, h: f32) -> Vec3 {
        self.inertia * (w_new - self.w) / h
    }

    /// Implicit (backward Euler) angular servo: torque = p·θ + c·(ω_goal − ω_new) − d·ω_new,
    /// solved for ω_new so stiff gains stay stable at the step rate.
    fn angular_servo(&self, theta: Vec3, p: f32, d: f32, c: f32, w_goal: Vec3, h: f32) -> Vec3 {
        let a = self.inertia / h + Mat3::from_diagonal(Vec3::splat(p * h + d + c));
        let rhs = self.inertia * self.w / h + p * theta + c * w_goal;
        if a.determinant().abs() < 1e-12 {
            return Vec3::ZERO;
        }
        let w_new = a.inverse() * rhs;
        self.torque_for(w_new, h)
    }
}

/// Rotation vector (axis × angle, shortest way) taking `from` to `to`.
fn rot_error(from: Quat, to: Quat) -> Vec3 {
    let mut q = (to * from.inverse()).normalize();
    if q.w < 0.0 {
        q = -q;
    }
    q.to_scaled_axis()
}

/// One step of a critically damped spring of natural frequency `w` toward an
/// error `e` (implicit, so any `w` is stable): the new relative velocity.
fn critical(v_rel: Vec3, e: Vec3, w: f32, h: f32) -> Vec3 {
    (v_rel + h * w * w * e) / (1.0 + 2.0 * mech::ALIGN_DAMPING_RATIO * h * w + h * h * w * w)
}

fn clamp_axes(v: Vec3, max: Vec3) -> Vec3 {
    v.clamp(-max, max)
}

// ------------------------------------------------------------------ events

/// Collects contact start/stop events during a step.
#[derive(Default)]
struct Collector(Mutex<Vec<(rp::ColliderHandle, rp::ColliderHandle, bool)>>);

impl rp::EventHandler for Collector {
    fn handle_collision_event(
        &self,
        _: &rp::RigidBodySet,
        _: &rp::ColliderSet,
        event: rp::CollisionEvent,
        _: Option<&rp::ContactPair>,
    ) {
        let mut v = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            rp::CollisionEvent::Started(a, b, _) => v.push((a, b, true)),
            rp::CollisionEvent::Stopped(a, b, _) => v.push((a, b, false)),
        }
    }

    fn handle_contact_force_event(
        &self,
        _: rp::Real,
        _: &rp::RigidBodySet,
        _: &rp::ColliderSet,
        _: &rp::ContactPair,
        _: rp::Real,
    ) {
    }

    fn handle_soft_body_tear_event(&self, _: &rp::SoftBodySet, _: &rp::SoftBodyTearEvent) {}
}

#[derive(Clone, Copy)]
struct BuoyPart {
    shape: Shape,
    size: Vec3,
    volume: f32,
    active: bool,
    aero: bool,
}

impl BuoyPart {
    const NONE: Self = Self {
        shape: Shape::Block,
        size: Vec3::ZERO,
        volume: 0.0,
        active: false,
        aero: false,
    };
}

struct PartBody {
    /// The dynamic assembly this part rides on (None = fixed collider).
    asm: Option<u32>,
    collider: rp::ColliderHandle,
    /// The part's pose relative to its assembly's body.
    local: rp::Pose,
    /// Cached geometry/volume for terrain water buoyancy (no `&Document` on worker thread).
    buoy: BuoyPart,
}

type PublishedPose = ([u32; 3], [u32; 4], Option<[u32; 9]>);

struct Assembly {
    body: rp::RigidBodyHandle,
    root: Ref,
    parts: Vec<Ref>,
    /// Bit-exact body pose last published to the Document (invalidated on
    /// rebuild, teleport, or concurrent script edit). Avoids re-writing and
    /// re-comparing thousands of stationary parts held by the throttle.
    last_published: Option<PublishedPose>,
}

/// The player's capsule (position = capsule centre).
#[derive(Debug, Clone, Copy, Default)]
pub struct CharBody {
    pub pos: Vec3,
    pub vel_y: f32,
    pub grounded: bool,
    /// The Humanoid controller's velocity (round 22; vel.y is its own).
    pub vel: Vec3,
    /// The floor rays found a floor last step (they reach further then).
    pub had_floor: bool,
    /// Still rising from a jump (the floor doesn't hold it until it falls).
    pub jump_rise: bool,
    /// Seconds since the floor last held it (coyote time: a jump still
    /// takes off this soon after walking off a ledge).
    pub air_time: f32,
    /// It has come down onto its floor (root within HUMANOID_LAND_GAP of
    /// floor + hip): the floor rays reach well below the feet, but a jump
    /// only takes off once it has landed, not while falling into range.
    pub standing: bool,
    /// The next jump takes off whatever the floor (leaving a truss or a
    /// seat); cleared each move_humanoid.
    pub free_jump: bool,
    /// Diagonal impulse on leaving a ladder, consumed by move_humanoid.
    pub climb_jump: Option<Vec3>,
    /// The wall its body box last pushed against (outward normal).
    pub wall: Option<Vec3>,
    /// That wall's friction against the character's Plastic (Roblox's mix).
    pub wall_friction: f32,
    /// It walked into that wall on a floor and bounces off it (the mean
    /// friction), rather than being held flush (round 26).
    pub wall_bounce: bool,
    /// Jumping: the take-off speed is held for this long more against a
    /// wall (Studio's Jumping step re-applies it, round 26).
    pub jump_hold: f32,
    /// … the take-off speed.
    pub jump_speed: f32,
    /// After a jump against a wall: its friction brakes the rise this long.
    pub wall_grip: f32,
    /// The walk is a Plane LinearVelocity's (unlimited force, world): the
    /// root's horizontal velocity is held to it exactly, on slopes, against
    /// walls and in the air, as Roblox's solver does (Place A's pmove reads it
    /// back each frame; a Humanoid walk turned into a ramp's plane came
    /// back slower and with any sideways part grown, and fed back in).
    pub walk_exact: bool,
}

#[derive(Default)]
pub struct StepResult {
    /// Parts that moved (their CFrame is already written to the doc).
    pub moved: Vec<(Ref, Xform)>,
    /// (part, other part, started) contact changes.
    pub touches: Vec<(Ref, Ref, bool)>,
    /// Parts that fell below FallenPartsDestroyHeight.
    pub fallen: Vec<Ref>,
}

/// The world-tick budget prepared from one frame's script and document changes.
pub struct PhysicsFrame {
    doc_id: u64,
    journal_pos: u64,
    h: f32,
    max_steps: usize,
    due: f32,
    stepped: bool,
    /// 60 Hz frames of elapsed time the frame budget dropped.
    owed: u32,
    /// A real-time batch: the environmental throttle adapts to its cost.
    adaptive: bool,
}

type PhysicsJobOutput = (Box<Physics>, PhysicsFrame, Vec<(&'static str, f64, u64)>);

/// One in-flight frame of the server's simulation. The job owns the world
/// and leaves DOM and Lua access to the caller.
pub struct PhysicsJob {
    result: std::sync::mpsc::Receiver<std::thread::Result<PhysicsJobOutput>>,
    hurry: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The frame's own ticks done so far, of `planned`.
    progress: std::sync::Arc<std::sync::atomic::AtomicU32>,
    planned: u32,
    /// Wall ms of a full tick and of a hurried one (moving averages when it started).
    full_ms: f32,
    hurried_ms: f32,
}

impl PhysicsJob {
    /// The next frame wants the world now (play.rs, at the publication boundary): the
    /// job steps only the Humanoid assemblies for the rest of its ticks and leaves the
    /// environment's share owed (`Physics::advance_world`), so it finishes within about
    /// one tick. Studio's client steps its character apart from the server's world;
    /// here both share one world, so the world yields to the character instead.
    pub fn hurry(&self) {
        self.hurry.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Consume a completed job at the publication boundary.
    pub fn try_join(&self) -> Option<(Box<Physics>, PhysicsFrame)> {
        let start = rustudio_core::time::Instant::now();
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("physics worker disconnected"),
        };
        Some(Self::finish_join(start, result))
    }

    /// Whether hurrying the unfinished job gets the frame its world sooner: always once
    /// its own ticks are done (it is catching up the environment); before that, when
    /// the rest of its ticks would take more than RUSTUDIO_PHYSICS_HURRY_MIN_MS (2) longer
    /// in full than hurried. A world whose Humanoid-only ticks cost about what its full
    /// ones do (a test place: ~100 NPCs, little else awake) is waited for as before.
    pub fn should_hurry(&self) -> bool {
        let done = self.progress.load(std::sync::atomic::Ordering::Relaxed);
        if done >= self.planned {
            return true;
        }
        let saving = (self.planned - done) as f32 * (self.full_ms - self.hurried_ms);
        saving > hurry_min_ms()
    }

    /// Wait for the world when stopping or reading a final benchmark snapshot.
    pub fn join(self) -> (Box<Physics>, PhysicsFrame) {
        let start = rustudio_core::time::Instant::now();
        let result = self.result.recv().expect("physics worker disconnected");
        Self::finish_join(start, result)
    }

    fn finish_join(
        start: rustudio_core::time::Instant,
        result: std::thread::Result<PhysicsJobOutput>,
    ) -> (Box<Physics>, PhysicsFrame) {
        rustudio_core::bench::add("physics_join_wall", start.elapsed().as_secs_f64() * 1000.0, 1);
        let (world, frame, sections) = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        for (name, work, calls) in sections {
            rustudio_core::bench::add(name, work, calls);
        }
        (world, frame)
    }
}

#[derive(Clone, Copy)]
enum JournalSource {
    Readers { main: doc::Reader, joints: doc::Reader },
    Cursor { main: Option<u64>, joints: Option<u64> },
}

impl JournalSource {
    fn take_main(&mut self, doc: &mut Document) -> doc::Marks {
        match self {
            JournalSource::Readers { main, .. } => doc.marks_for(*main),
            JournalSource::Cursor { main, .. } => {
                let out = match *main {
                    Some(pos) => doc.marks_since(pos).map_or(doc::Marks::All, |m| doc::Marks::Some(m.to_vec())),
                    None => doc::Marks::All,
                };
                *main = Some(doc.journal_end());
                out
            }
        }
    }

    fn take_joints(&mut self, doc: &mut Document) -> doc::Marks {
        match self {
            JournalSource::Readers { joints, .. } => doc.marks_for(*joints),
            JournalSource::Cursor { joints, .. } => {
                let out = match *joints {
                    Some(pos) => doc.marks_since(pos).map_or(doc::Marks::All, |m| doc::Marks::Some(m.to_vec())),
                    None => doc::Marks::All,
                };
                *joints = Some(doc.journal_end());
                out
            }
        }
    }
}

pub struct Physics {
    world: rp::PhysicsWorld,
    /// Root `WorldRoot` container (`None` = `doc.workspace()`, `Some(r)` = a `WorldModel`).
    root: Option<Ref>,
    /// Change journal reader / cursor so `StepPhysics` never steals Play's `Reader::Physics`.
    journal: JournalSource,
    /// `WorldRoot:StepPhysics(dt, parts)` subset filter: `Some(set)` simulates only
    /// assemblies containing at least one part in `set`, treating all others as anchored.
    step_filter: Option<HashSet<Ref>>,
    parts: rustc_hash::FxHashMap<Ref, PartBody>,
    asms: HashMap<u32, Assembly>,
    next_asm: u32,
    by_collider: rustc_hash::FxHashMap<rp::ColliderHandle, Ref>,
    /// Full rebuilds index the batch together in `prime`.
    query_live: bool,
    /// The parts whose overlaps something hears (play.rs `sync_touch_interest`); None:
    /// every part's (no runtime tells). See `apply_touch_quiet`.
    touch_parts: Option<rustc_hash::FxHashSet<Ref>>,
    touch_refresh: bool,
    /// Newly registered colliders awaiting touch filtering.
    touch_pending: Vec<rp::ColliderHandle>,
    /// Rigid joints: joint → (Part0, Part1), and part → its joints.
    joints: HashMap<Ref, (Ref, Ref)>,
    adj: HashMap<Ref, Vec<Ref>>,
    collector: Collector,
    accum: f32,
    /// Parts the physics leaves alone (the character's own parts).
    pub skip: HashSet<Ref>,
    /// Parts of a dead character (play.rs `kill_character`): loose bodies, their
    /// HumanoidRootPart free to turn like every other part (lane DEATH: Studio's
    /// root tips with the torso it rests on, probe T14srv_parts). A
    /// networked client (`all_external`) simulates its own dead character's
    /// parts, as their network owner, and sends their state to the server
    /// (`owned_assemblies`).
    pub dead_parts: HashSet<Ref>,
    /// Parts another simulation moves (the client's copies of what the
    /// server simulates): fixed colliders here, moved by their CFrame
    /// writes (see physics_client.rs).
    external: HashSet<Ref>,
    /// Every part but `skip`'s is external: a networked client, whose
    /// server simulates the place in another process, simulates only its
    /// own character; the server and the other owners move the rest,
    /// except `owned`.
    pub all_external: bool,
    /// Parts the server gave this client to simulate (network ownership:
    /// `BasePart.NetworkOwnerV3` = its peer id): dynamic here even when
    /// `all_external`, and their state goes back to the server. Each part
    /// the server names brings its whole ownership unit (`owned_given`,
    /// `ownership_unit`).
    owned: HashSet<Ref>,
    /// The parts the server named (`set_owned`).
    owned_given: HashSet<Ref>,
    /// The client's streaming integrity pause (`set_stream_pause`): None, or
    /// whether only the focus (the character's mechanism) is held.
    stream_pause: Option<bool>,
    /// Bumped whenever a dynamic body is added or removed.
    dyn_version: u64,
    /// RUSTUDIO_SOLVER=studio: the connector descriptions of the last frame and what
    /// each was read from (physics_joints.rs `studio_constraints`).
    pub(super) sj_cache: Option<joints::SjCache>,
    /// Constraints' own properties as the per-frame scans read them (physics_joints.rs).
    joint_reads: joints::JointReads,
    /// How far a fixed collider may lag its part's CFrame (studs, rotation):
    /// exact on the server, FOLLOWER_EPS_* in the client world.
    pub(super) follower_eps: (f32, f32),
    /// Parts built since last taken (recorded only when Some: the client).
    fresh: Option<Vec<Ref>>,
    /// Parts whose `Anchored` property (or tree) changed since last taken (recorded only when Some: the client).
    anchored_marks: Option<Vec<Ref>>,
    /// Parts to re-check on the next sync (e.g. after `skip` changed).
    queued: HashSet<Ref>,
    /// Mesh parts colliding with a stand-in until their decomposition is ready.
    mesh_pending: HashMap<Ref, (std::sync::Arc<str>, u32)>,
    /// Off-centre unions' shape offsets (mesh_bvh::union_offset), kept for
    /// teleports.
    union_offsets: HashMap<rp::ColliderHandle, rp::Pose>,
    mesh_checked: Option<rustudio_core::time::Instant>,
    controller: KinematicCharacterController,
    /// The Humanoid's body box mover (no steps, no snapping: the floor
    /// rays and the hip spring do that, as in Studio).
    hum_controller: KinematicCharacterController,
    /// Velocities scripts gave anchored parts (a conveyor's
    /// AssemblyLinearVelocity carries what stands on it).
    anchored_vel: HashMap<Ref, Vec3>,
    /// Velocities scripts gave parts the physics hasn't built yet (made
    /// this frame): applied once their body exists (frames left to wait).
    pending_vel: HashMap<Ref, (Vec3, u8)>,
    /// The same for angular impulses (accumulated spin, frames waited).
    pending_spin: HashMap<Ref, (Vec3, u8)>,
    /// Explosion linear + angular impulses queued after BreakJoints so they
    /// apply once `sync` / `apply_joints` have split broken assemblies into
    /// dynamic bodies (part, linear_impulse, at_world_pos, angular_impulse, frames_left).
    pending_explosion_impulses: Vec<(Ref, Vec3, Vec3, Vec3, u8)>,
    /// Anchored parts whose collider is where (and how big) the client has
    /// them, by server part: the client's pose and Size (follow_client;
    /// build() keeps them through rebuilds).
    client_over: HashMap<Ref, (Xform, Vec3)>,
    /// Parts the last sync moved for the server (their client marks are
    /// the same moves, replicated: follow_client skips them).
    server_moved: HashSet<Ref>,
    pub gravity: f32,
    /// Workspace.FluidForces == Enabled (1).
    pub fluid_forces: bool,
    /// Workspace.AirDensity (default 0.0012).
    pub air_density: f32,
    /// Workspace.GlobalWind (studs/s).
    pub global_wind: Vec3,
    /// Workspace.FallenPartsDestroyHeight (default -500): a moved part below it is reported in
    /// `StepResult::fallen` (both solvers).
    pub fallen_height: f32,
    pub steps: u64,
    /// Assemblies rebuilt by journal syncs (for the perf check).
    pub rebuilt: u64,
    /// Body movers and mover constraints under Workspace, by instance.
    movers: HashMap<Ref, Mover>,
    /// RopeConstraints seen under Workspace (apply_ropes walks only these).
    pub(super) ropes: HashSet<Ref>,
    /// Hinge / BallSocket / Prismatic / … constraints under Workspace and
    /// the joints made for them (physics_joints.rs).
    joint_cons: HashSet<Ref>,
    live_joints: HashMap<Ref, joints::LiveJoint>,
    /// The fixed body anchored constraint ends hang on.
    ground: Option<rp::RigidBodyHandle>,
    /// Bodies that carry mover forces from the last step (reset each step).
    pushed: HashSet<rp::RigidBodyHandle>,
    /// Each pushed body's mover force and torque last step: a push that
    /// changes keeps (or wakes) the body awake, a steady one lets it sleep.
    pushed_last: HashMap<rp::RigidBodyHandle, (Vec3, Vec3)>,
    /// Bodies driven by an unlimited LinearVelocity, for its friction
    /// make-up (see `track_velocity_constraints`).
    lv_track: HashMap<rp::RigidBodyHandle, LvTrack>,
    /// Workspace.Terrain and its streamed fixed triangle-mesh colliders (keyed
    /// by 32^3 voxel chunk coordinate, built on demand around active bodies,
    /// humanoids, and camera focus within a bounded budget).
    terrain: Option<Ref>,
    terrain_chunks: HashMap<[i32; 3], TerrainColliderChunk>,
    /// Chunks already meshed for the current terrain grid that yielded 0 solid tris.
    terrain_empty_chunks: HashSet<[i32; 3]>,
    /// Hash signature of `Terrain.SmoothGrid` bytes + `use2022` last decoded.
    terrain_grid_sig: Option<(usize, u64)>,
    /// The shared grid `voxels` copies (`rustudio_core::terrain_store`) and
    /// the revision the copy is at, when the SmoothGrid stands for one.
    terrain_shared: Option<(std::sync::Arc<rustudio_core::terrain_store::Shared>, u64)>,
    /// Optional world-space focus point (camera / player spawn) for pre-streaming
    /// nearby terrain colliders.
    terrain_focus: Option<Vec3>,
    terrain_stream_tick: u64,
    terrain_max_chunks: usize,
    terrain_max_tris: usize,
    terrain_tris: usize,
    /// The terrain's voxels, kept for water (buoyancy & Humanoid swimming) and
    /// on-demand per-chunk solid collider construction.
    voxels: Option<std::sync::Arc<terrain::Voxels>>,
    /// Coarse world-space bounds of `voxels` for fast buoyancy broadphase rejection.
    terrain_bounds: Option<(Vec3, Vec3)>,
    /// PhysicsService collision groups (shared with the session's runtimes)
    /// and the version last applied to the colliders.
    pub groups: rustudio_core::collision_groups::Shared,
    groups_seen: u64,
    /// The player character's CollisionGroup (its HumanoidRootPart's).
    pub char_group: String,
    /// Humanoid characters as dynamic assemblies (physics_humanoid.rs).
    pub hums: hum_body::Hums,
    /// RUSTUDIO_SOLVER=studio: the player's character and the client's own loose parts
    /// (physics_client_link.rs).
    pub(crate) link: client_link::Link,
    /// The loose bodies the player's client owns besides its character
    /// (SetNetworkOwner(player)), set by Play each frame: their client-side
    /// CFrame writes move them here (`follow_client`).
    pub client_owned: HashSet<rp::RigidBodyHandle>,
    /// RUSTUDIO_SOLVER=studio: the Studio solver port steps the bodies and
    /// rapier only finds the contacts (src/solver). None = rapier's pipeline.
    pub studio: Option<Box<crate::solver::StudioSolver>>,
    /// RUSTUDIO_SOLVER_STATS=1: bodies / contacts / islands counted after
    /// every world step (either solver; checks/humanoid-physics/solver/perf.sh).
    census: Option<Box<crate::solver::Census>>,
    /// Workspace.PhysicsEnvironmentalThrottle and its adaptive level (throttle.rs).
    throttle: crate::throttle::Throttle,
    /// Play steps by wall time (not --fixed-dt): the throttle may adapt.
    realtime: bool,
    /// Fixed simulation (UseFixedSimulation, AuthorityMode Server): each
    /// step is one 1/60 s simulation frame of exactly its whole world ticks,
    /// with nothing carried over or run early (`prepare_frame`).
    fixed_step: bool,
    /// Set by `PhysicsJob::hurry` while this world runs as a job.
    hurry: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The running job's own ticks done (`PhysicsJob::should_hurry`).
    progress: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// Wall ms of a full tick and of a hurried one (moving averages).
    tick_full_ms: f32,
    tick_hurried_ms: f32,
    /// 240 Hz ticks of environment time that hurried frames still owe (`advance_world`).
    env_owed: u32,
    /// The current 60 Hz frame's environment sits out for a hurried frame (owed).
    env_hurried: bool,
    /// 60 Hz frames since the environment last stepped a tick.
    env_starved: u32,
    /// Tracked ControllerManager / ControllerPartSensor / BuoyancySensor / TrussPart / VehicleSeat refs.
    controller_refs: HashSet<Ref>,
    sensor_refs: HashSet<Ref>,
    truss_parts: HashSet<Ref>,
    vehicle_seats: HashSet<Ref>,
    /// Per-frame `VehicleSeat` drive targets `(target_ang_vel, max_torque)` for `Rotate` hinges.
    vehicle_drives: HashMap<Ref, (f32, f32)>,
    /// Per-frame `VehicleSeat` chassis yaw steering targets `(chassis_body, up_axis, target_yaw_rad_s, max_accel, wheel_bodies)`.
    vehicle_yaw: Vec<(rp::RigidBodyHandle, Vec3, f32, f32, Vec<rp::RigidBodyHandle>)>,
    /// Per-frame snapshotted ControllerManagers and Sensors (read on main thread
    /// in `prepare_frame`, stepped on main or worker thread in `advance_world`).
    controllers: Vec<crate::controller::ManagerCfg>,
    sensors: Vec<crate::controller::SensorCfg>,
    sensor_results: HashMap<Ref, crate::controller::SensorRuntime>,
    /// Bodies currently driven by an active `ControllerManager` (skipped by legacy `humanoid_forces`).
    pub(super) controller_bodies: HashSet<rp::RigidBodyHandle>,
}

/// Default maximum resident terrain collider chunks in Play mode.
const DEFAULT_TERRAIN_MAX_CHUNKS: usize = if cfg!(target_arch = "wasm32") { 64 } else { 256 };
/// Default maximum resident terrain collider triangles in Play mode.
const DEFAULT_TERRAIN_MAX_TRIS: usize = if cfg!(target_arch = "wasm32") { 120_000 } else { 500_000 };
/// Maximum cached per-chunk terrain collision shapes across Edit <-> Play switches.
const TERRAIN_SHAPE_CACHE_CAP: usize = if cfg!(target_arch = "wasm32") { 64 } else { 256 };

struct TerrainColliderChunk {
    handle: rp::ColliderHandle,
    tris: usize,
    last_used: u64,
}

/// Converts a world-space stud coordinate to its 32^3 terrain chunk key.
#[inline]
fn terrain_chunk_of_pos(p: Vec3) -> [i32; 3] {
    let chunk_studs = terrain::VOXEL * 32.0;
    [
        (p.x / chunk_studs).floor() as i32,
        (p.y / chunk_studs).floor() as i32,
        (p.z / chunk_studs).floor() as i32,
    ]
}

/// Environment ticks owed at most (Play's 1/15 s game-step cap); older ones are lost, as a
/// throttled frame's are.
const ENV_OWED_MAX: u32 = (mech::MAX_FRAME_DT * mech::PHYSICS_HZ) as u32;
/// Frames the environment may sit out in a row before a hurried job still catches up
/// one frame of it: Studio's highest throttle level steps it one frame in 16
/// (throttle.rs).
const ENV_STARVE_MAX: u32 = 15;

/// The bodies a throttled tick still steps (the throttle's exempt set, throttle.rs):
/// each Humanoid's body and, seated on a loose seat, the seat's body (the SeatWeld makes
/// the vehicle part of the character's assembly in Studio; here they are two bodies
/// joined), with every dynamic body the solver's constraints join to those, through
/// any number of constraints. Studio keeps a Humanoid's assembly at full rate
/// and a joint throttles only when both its assemblies may [verified: matches
/// Roblox]. That the
/// whole constraint-joined mechanism steps with it is an inference: a car's wheel held
/// still on its hinge while the seated driver's chassis drove on pulled the joint apart,
/// and its kept impulses flung the car (thousands of studs a second on a networked
/// session, a test place with the throttle forced to Skip4; the same fling on a streamed-in batch's slow
/// frames unforced).
fn throttle_exempt_bodies(
    hums: &hum_body::Hums,
    controllers: &[crate::controller::ManagerCfg],
    link: &client_link::Link,
    parts: &rustc_hash::FxHashMap<Ref, PartBody>,
    asms: &HashMap<u32, Assembly>,
    joints: &crate::solver::joints::JointList,
    bodies: &rp::RigidBodySet,
) -> HashSet<rp::RigidBodyHandle> {
    let mut out: HashSet<rp::RigidBodyHandle> = hums
        .by_model
        .values()
        .flat_map(|hb| {
            let seat = match hb.seat {
                Some((part, Some(_))) => parts.get(&part).and_then(|pb| pb.asm).and_then(|id| asms.get(&id)).map(|a| a.body),
                _ => None,
            };
            std::iter::once(hb.body).chain(seat)
        })
        .chain(controller_assemblies(controllers, hums, link, parts, asms))
        .collect();
    if out.is_empty() {
        return out;
    }
    let mut adj: HashMap<rp::RigidBodyHandle, Vec<rp::RigidBodyHandle>> = HashMap::default();
    for inst in joints.insts.iter().flatten().filter(|i| i.in_world) {
        if let (Some(a), Some(b)) = (inst.a.body, inst.b.body) {
            if a != b {
                adj.entry(a).or_default().push(b);
                adj.entry(b).or_default().push(a);
            }
        }
    }
    let mut stack: Vec<rp::RigidBodyHandle> = out.iter().copied().collect();
    while let Some(h) = stack.pop() {
        for &n in adj.get(&h).into_iter().flatten() {
            if bodies.get(n).is_some_and(|b| b.is_dynamic()) && out.insert(n) {
                stack.push(n);
            }
        }
    }
    out
}

fn controller_assemblies<'a>(
    controllers: &'a [crate::controller::ManagerCfg],
    hums: &'a hum_body::Hums,
    link: &'a client_link::Link,
    parts: &'a rustc_hash::FxHashMap<Ref, PartBody>,
    asms: &'a HashMap<u32, Assembly>,
) -> impl Iterator<Item = rp::RigidBodyHandle> + 'a {
    controllers.iter().filter_map(move |m| {
        if let Some(pb) = parts.get(&m.root_part) {
            pb.asm.and_then(|id| asms.get(&id)).map(|a| a.body)
        } else {
            link.body_of(m.root_part).or_else(|| {
                hums.of_part.get(&m.root_part).and_then(|model| hums.by_model.get(model)).map(|h| h.body)
            })
        }
    })
}

/// RUSTUDIO_PHYSICS_HURRY=0: a publication waits for the whole world's batch (A/B).
pub fn hurry_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_HURRY").as_deref() != Ok("0"))
}

/// RUSTUDIO_PHYSICS_CATCHUP=0: a hurried frame's environment ticks are lost, as a
/// throttled frame's are, instead of owed (A/B).
fn catch_up_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_CATCHUP").as_deref() != Ok("0"))
}

/// RUSTUDIO_PHYSICS_HURRY_MIN_MS: the least saving a hurry must promise
/// (`PhysicsJob::should_hurry`).
fn hurry_min_ms() -> f32 {
    static M: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_HURRY_MIN_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2.0))
}

fn ema(avg: &mut f32, ms: f32) {
    *avg = if *avg == 0.0 { ms } else { 0.8 * *avg + 0.2 * ms };
}

/// `A/B/C`: find_named one segment at a time.
fn find_path(doc: &Document, from: Ref, path: &str) -> Option<Ref> {
    path.split('/').try_fold(from, |at, seg| doc.find_named(at, seg))
}

fn tick_dump_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_TICK_DUMP").is_some())
}

/// The world step: Studio's 1/240 s. (hz, iterations, max steps a frame)
/// RUSTUDIO_HUM_DEBUG is set (read once: the Humanoid paths asked the
/// environment per character per step).
pub fn hum_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_HUM_DEBUG").is_some())
}

pub fn step_rate() -> (f32, usize, usize) {
    (mech::PHYSICS_HZ, mech::PHYSICS_SUBSTEPS, mech::MAX_PHYSICS_STEPS)
}

fn new_world(gravity: f32) -> rp::PhysicsWorld {
    let mut world = rp::PhysicsWorld::new();
    world.gravity = rp::Vector::new(0.0, -gravity, 0.0);
    let (hz, iters, _) = step_rate();
    world.integration_parameters.dt = 1.0 / hz;
    world.integration_parameters.num_solver_iterations = iters;
    // rapier's tolerances and sleep thresholds assume metre-sized objects;
    // Roblox parts are measured in studs with 20× Earth gravity.
    world.integration_parameters.length_unit = mech::PHYSICS_LENGTH_UNIT;
    // On wasm32, rapier's profiler counters call performance.now() ~30 times
    // per physics substep via JS FFI; leave them disabled there.
    #[cfg(not(target_arch = "wasm32"))]
    world.physics_pipeline.counters.enable();
    world
}

struct GroupSnapshot {
    inner: rustudio_core::collision_groups::CollisionGroups,
    default: rp::InteractionGroups,
}

impl GroupSnapshot {
    #[inline]
    fn of_part(&self, doc: &Document, r: Ref) -> rp::InteractionGroups {
        let props = doc.dom.get_by_ref(r).map(|i| &i.properties);
        let name = match props.and_then(|p| p.get(&rustudio_core::ukey!("CollisionGroup"))) {
            Some(Variant::String(s)) if !s.is_empty() => s.as_str(),
            _ => return self.default,
        };
        if name == rustudio_core::collision_groups::DEFAULT {
            return self.default;
        }
        let (m, f) = self.inner.bits(name);
        rp::InteractionGroups::new(
            rp::Group::from_bits_truncate(m),
            rp::Group::from_bits_truncate(f),
            rp::InteractionTestMode::And,
        )
    }
}

impl Physics {
    pub fn new(doc: &mut Document) -> Self {
        Self::new_skipping(doc, HashSet::default())
    }

    /// A world that leaves `skip` out from the start (the client's: its
    /// replicated parts come in only near its own bodies, physics_client.rs).
    pub fn new_skipping(doc: &mut Document, skip: HashSet<Ref>) -> Self {
        Self::new_skipping_with_terrain(doc, skip, None)
    }

    /// Like [`Self::new_skipping`], optionally pre-seeding decoded terrain
    /// voxels from another [`Physics`] world (the server's) so the client sim
    /// avoids re-decoding identical `SmoothGrid` bytes.
    pub(super) fn new_skipping_with_terrain(
        doc: &mut Document,
        skip: HashSet<Ref>,
        seed_from: Option<&Physics>,
    ) -> Self {
        let gravity = doc
            .workspace()
            .and_then(|w| f32_of(doc.prop(w, "Gravity")))
            .unwrap_or(mech::GRAVITY);
        let controller = KinematicCharacterController {
            up: rp::Vector::Y,
            offset: CharacterLength::Absolute(mech::CHARACTER_HOVER),
            slide: true,
            autostep: Some(CharacterAutostep {
                max_height: CharacterLength::Absolute(mech::CHARACTER_STEP_HEIGHT),
                min_width: CharacterLength::Absolute(0.3),
                include_dynamic_bodies: true,
            }),
            max_slope_climb_angle: mech::MAX_SLOPE_DEG.to_radians(),
            min_slope_slide_angle: mech::MAX_SLOPE_DEG.to_radians(),
            snap_to_ground: Some(CharacterLength::Absolute(0.5)),
            ..Default::default()
        };
        let hum_controller = KinematicCharacterController {
            up: rp::Vector::Y,
            offset: CharacterLength::Absolute(mech::HUMANOID_BOX_SKIN),
            slide: true,
            autostep: None,
            max_slope_climb_angle: mech::HUMANOID_BOX_CLIMB_DEG.to_radians(),
            // (any slope: at 90° a wall counted as one not to slide down, and a
            // body pressed into it hung there — round 23)
            min_slope_slide_angle: 1f32.to_radians(),
            snap_to_ground: None,
            ..Default::default()
        };
        let mut p = Physics {
            world: new_world(gravity),
            root: None,
            journal: JournalSource::Readers { main: doc::Reader::Physics, joints: doc::Reader::SolverJoints },
            step_filter: None,
            hum_controller,
            anchored_vel: HashMap::default(),
            pending_vel: HashMap::default(),
            pending_spin: HashMap::default(),
            pending_explosion_impulses: Vec::new(),
            client_over: HashMap::default(),
            server_moved: HashSet::default(),
            parts: Default::default(),
            asms: HashMap::default(),
            next_asm: 0,
            by_collider: Default::default(),
            query_live: true,
            touch_parts: None,
            touch_refresh: false,
            touch_pending: Vec::new(),
            joints: HashMap::default(),
            adj: HashMap::default(),
            collector: Collector::default(),
            accum: 0.0,
            skip: HashSet::default(),
            dead_parts: HashSet::default(),
            external: HashSet::default(),
            all_external: false,
            owned: HashSet::default(),
            owned_given: HashSet::default(),
            stream_pause: None,
            dyn_version: 0,
            sj_cache: None,
            joint_reads: Default::default(),
            follower_eps: (1e-5, 1e-9),
            fresh: None,
            anchored_marks: None,
            queued: HashSet::default(),
            mesh_pending: HashMap::default(),
            union_offsets: HashMap::default(),
            mesh_checked: None,
            controller,
            gravity,
            fluid_forces: false,
            air_density: mech::AIR_DENSITY_DEFAULT,
            global_wind: Vec3::ZERO,
            fallen_height: mech::FALLEN_PARTS_HEIGHT,
            steps: 0,
            rebuilt: 0,
            movers: HashMap::default(),
            ropes: HashSet::default(),
            joint_cons: HashSet::default(),
            live_joints: HashMap::default(),
            ground: None,
            pushed: HashSet::default(),
            pushed_last: HashMap::default(),
            lv_track: HashMap::default(),
            terrain: None,
            terrain_chunks: HashMap::default(),
            terrain_empty_chunks: HashSet::default(),
            terrain_grid_sig: None,
            terrain_shared: None,
            terrain_focus: None,
            terrain_stream_tick: 0,
            terrain_max_chunks: DEFAULT_TERRAIN_MAX_CHUNKS,
            terrain_max_tris: DEFAULT_TERRAIN_MAX_TRIS,
            terrain_tris: 0,
            voxels: None,
            terrain_bounds: None,
            groups: rustudio_core::collision_groups::shared(),
            groups_seen: 0,
            char_group: rustudio_core::collision_groups::DEFAULT.to_string(),
            hums: Default::default(),
            link: Default::default(),
            client_owned: HashSet::default(),
            studio: (crate::solver::kind() != crate::solver::SolverKind::Rapier).then(|| Box::new(crate::solver::StudioSolver::new(crate::solver::kind()))),
            census: std::env::var_os("RUSTUDIO_SOLVER_STATS").is_some().then(Default::default),
            throttle: Default::default(),
            realtime: false,
            fixed_step: false,
            hurry: Default::default(),
            progress: Default::default(),
            tick_full_ms: 0.0,
            tick_hurried_ms: 0.0,
            env_owed: 0,
            env_hurried: false,
            env_starved: 0,
            controller_refs: Default::default(),
            sensor_refs: Default::default(),
            truss_parts: Default::default(),
            vehicle_seats: Default::default(),
            vehicle_drives: Default::default(),
            vehicle_yaw: Vec::new(),
            controllers: Default::default(),
            sensors: Default::default(),
            sensor_results: Default::default(),
            controller_bodies: Default::default(),
        };
        p.skip = skip;
        if let Some(src) = seed_from {
            if let (Some(sv), Some(sig)) = (src.voxels.as_ref(), src.terrain_grid_sig) {
                if let Some(t) = p.root_of(doc).and_then(|ws| doc.find_child(ws, "Terrain")) {
                    p.terrain = Some(t);
                    p.terrain_grid_sig = Some(sig);
                    p.terrain_shared = src.terrain_shared.clone();
                    p.voxels = Some(sv.clone());
                    p.terrain_bounds = src.terrain_bounds;
                }
            }
        }
        // Start reading the journal from here.
        let _ = p.journal.take_main(doc);
        p.reconcile(doc);
        p
    }

    /// Makes every part but the skipped ones a fixed collider moved by its
    /// CFrame writes (`all_external`), for a networked client.
    pub fn make_all_external(&mut self, doc: &mut Document) {
        self.all_external = true;
        self.reconcile(doc);
    }

    /// The parts the server says this client owns now, each with its
    /// ownership unit (`ownership_unit`); the ones that changed are rebuilt
    /// (dynamic, or back to following their CFrame) on the next sync.
    pub fn set_owned(&mut self, doc: &Document, owned: HashSet<Ref>) {
        self.owned_given = owned;
        let changed = self.update_owned_units(doc);
        self.refresh(changed);
    }

    /// `owned` from `owned_given` again; returns the parts that changed
    /// (to rebuild).
    fn update_owned_units(&mut self, doc: &Document) -> Vec<Ref> {
        let owned = self.ownership_unit(doc, &self.owned_given);
        let changed: Vec<Ref> = self.owned.symmetric_difference(&owned).copied().collect();
        self.owned = owned;
        changed
    }

    /// `given` with the rest of each part's ownership unit: the unanchored
    /// parts its rigid joints and its constraints join (a car's chassis
    /// with its seat and body, the wheels on its hinges, the knuckles its
    /// servos turn), up to anchored parts and this client's own character.
    /// A server names one part of a unit when the unit changes owner: a
    /// seated driver's client got `NetworkOwnerChanged` for the chassis
    /// alone, while the server's `GetNetworkOwner` reported the player
    /// owning the chassis and a knuckle hinged to it [verified: a networked
    /// session on a test place]; Roblox gives a whole network ownership unit
    /// one owner [verified: matches Roblox; the unit's extent, rigid joints
    /// plus constraints, is an inference].
    fn ownership_unit(&self, doc: &Document, given: &HashSet<Ref>) -> HashSet<Ref> {
        if given.is_empty() {
            return HashSet::default();
        }
        // Each part's constraint neighbours (the parts of its constraints'
        // other attachments). A NoCollisionConstraint joins nothing.
        let mut linked: HashMap<Ref, Vec<Ref>> = HashMap::default();
        for &c in self.joint_cons.iter().chain(self.ropes.iter()) {
            if doc.class_of(c).is_some_and(|k| k == "NoCollisionConstraint") {
                continue;
            }
            let ends: Vec<Ref> = ["Attachment0", "Attachment1"]
                .iter()
                .filter_map(|n| match doc.prop(c, n) {
                    Some(Variant::Ref(a)) if !a.is_none() => attachment_part(doc, a),
                    _ => None,
                })
                .collect();
            if let [a, b] = ends[..] {
                if a != b {
                    linked.entry(a).or_default().push(b);
                    linked.entry(b).or_default().push(a);
                }
            }
        }
        let mine = |r: &Ref| self.skip.contains(r) || self.hums.of_part.contains_key(r);
        let anchored = |r: Ref| matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)));
        let mut unit: HashSet<Ref> = HashSet::default();
        let mut stack: Vec<Ref> = given.iter().copied().collect();
        while let Some(r) = stack.pop() {
            if mine(&r) || !unit.insert(r) || anchored(r) {
                continue;
            }
            stack.extend(self.neighbours(r).filter(|n| !unit.contains(n)));
            stack.extend(linked.get(&r).into_iter().flatten().copied().filter(|n| !unit.contains(n)));
        }
        // A named part stays this client's even if anchored; the anchored
        // parts reached through it were only walls of the walk.
        unit.retain(|r| given.contains(r) || !anchored(*r));
        unit
    }

    /// Holds this client's simulation still while streaming integrity pauses
    /// it, `Some(focus_only)`: Workspace.StreamingIntegrityMode
    /// MinimumRadiusPause stops all client physics, PauseOutsideLoadedArea
    /// only the replication focus's assembly [verified: matches Roblox].
    /// Here the focus's is
    /// the character's mechanism (`throttle_exempt_bodies`). The held bodies
    /// keep their velocity and go on with it.
    pub fn set_stream_pause(&mut self, pause: Option<bool>) {
        self.stream_pause = pause;
        if pause.is_none() {
            if let Some(sv) = self.studio.as_mut() {
                sv.paused.clear();
            }
        }
    }

    /// The streaming integrity pause (`set_stream_pause`).
    pub fn stream_pause(&self) -> Option<bool> {
        self.stream_pause
    }

    /// The bodies `stream_pause` holds this frame.
    fn update_stream_paused(&mut self) {
        let Some(focus_only) = self.stream_pause else { return };
        let Some(sv) = self.studio.as_mut() else { return };
        sv.paused = if focus_only {
            throttle_exempt_bodies(&self.hums, &self.controllers, &self.link, &self.parts, &self.asms, &sv.joints, &self.world.bodies)
        } else {
            self.world.bodies.iter().filter(|(_, b)| b.is_dynamic()).map(|(h, _)| h).collect()
        };
    }

    /// The parts the server gave this client to simulate (`set_owned`).
    pub fn owned(&self) -> &HashSet<Ref> {
        &self.owned
    }

    /// Whether this client simulates `r` though `all_external`: a part the
    /// server gave it, or a part of its own dead character (the server
    /// leaves the body's network ownership with the player; with nothing
    /// simulating it, the client's dead character stood frozen).
    fn simulates(&self, r: &Ref) -> bool {
        self.owned.contains(r) || (self.all_external && self.dead_parts.contains(r))
    }

    /// The moving assemblies holding an owned part: (root part, linear
    /// velocity, angular velocity). The root is Studio's within the
    /// assembly's mechanism (`mechanism_roots`). A server moves a remotely
    /// owned assembly by its root's states only, so another part's state (a
    /// car's chassis, where its seat is the root) moves nothing [verified:
    /// matches Roblox, which interpolates assembly roots; on a networked
    /// session, a test place's three VehicleSeat cars: their server
    /// positions stayed at the start while the chassis' states were sent,
    /// and followed the driver once the seat's were]. A car whose wheels
    /// hang from its chassis by constraints is rooted at each wheel's hub:
    /// the states sent for the wheels' collision boxes moved nothing, the
    /// server's wheels stayed where the drive began while the chassis drove
    /// off, and when the driver got out the server's constraints pulled the
    /// two back together, flinging the car [verified: a networked session,
    /// the server's wheel `AssemblyRootPart` and positions logged].
    pub fn owned_assemblies(&self, doc: &Document) -> Vec<(Ref, Vec3, Vec3)> {
        let asms: Vec<&Assembly> = self.asms.values().filter(|a| a.parts.iter().any(|r| self.simulates(r))).collect();
        if asms.is_empty() {
            return Vec::new();
        }
        let groups: Vec<Vec<Ref>> = asms.iter().map(|a| a.parts.clone()).collect();
        let roots = mechanism_roots(doc, &groups, &self.mechanism_links(doc));
        asms.iter()
            .zip(roots)
            .filter_map(|(a, root)| {
                let b = self.world.bodies.get(a.body).filter(|b| b.is_dynamic())?;
                Some((root, gv(b.linvel()), gv(b.angvel())))
            })
            .collect()
    }

    /// The parts each mechanism constraint joins (`mechanism_roots`): its two
    /// attachments' parts. NoCollisionConstraint and LineForce join nothing.
    fn mechanism_links(&self, doc: &Document) -> Vec<(Ref, Ref)> {
        self.joint_cons
            .iter()
            .chain(self.ropes.iter())
            .filter(|c| doc.class_of(**c).is_some_and(|k| k != "NoCollisionConstraint" && k != "LineForce"))
            .filter(|c| !matches!(doc.prop(**c, "Enabled"), Some(Variant::Bool(false))))
            .filter_map(|&c| {
                let part = |n: &str| match doc.prop(c, n) {
                    Some(Variant::Ref(a)) if !a.is_none() => attachment_part(doc, a),
                    _ => None,
                };
                Some((part("Attachment0")?, part("Attachment1")?))
            })
            .collect()
    }

    /// A standalone simulation for `WorldRoot:StepPhysics(dt, parts)` on `root`
    /// (`Workspace` or a `WorldModel`). Uses its own journal reader/cursor so it
    /// never steals marks from Play's main `Physics` world.
    pub fn new_step_physics(
        doc: &mut Document,
        root: Ref,
        groups: rustudio_core::collision_groups::Shared,
        filter: Option<HashSet<Ref>>,
    ) -> Self {
        let is_workspace = doc.workspace() == Some(root);
        let gravity = doc
            .workspace()
            .and_then(|w| f32_of(doc.prop(w, "Gravity")))
            .unwrap_or(mech::GRAVITY);
        let controller = KinematicCharacterController {
            up: rp::Vector::Y,
            offset: CharacterLength::Absolute(mech::CHARACTER_HOVER),
            slide: true,
            autostep: Some(CharacterAutostep {
                max_height: CharacterLength::Absolute(mech::CHARACTER_STEP_HEIGHT),
                min_width: CharacterLength::Absolute(0.3),
                include_dynamic_bodies: true,
            }),
            max_slope_climb_angle: mech::MAX_SLOPE_DEG.to_radians(),
            min_slope_slide_angle: mech::MAX_SLOPE_DEG.to_radians(),
            snap_to_ground: Some(CharacterLength::Absolute(0.5)),
            ..Default::default()
        };
        let hum_controller = KinematicCharacterController {
            up: rp::Vector::Y,
            offset: CharacterLength::Absolute(mech::HUMANOID_BOX_SKIN),
            slide: true,
            autostep: None,
            max_slope_climb_angle: mech::HUMANOID_BOX_CLIMB_DEG.to_radians(),
            min_slope_slide_angle: 1f32.to_radians(),
            snap_to_ground: None,
            ..Default::default()
        };
        let mut p = Physics {
            world: new_world(gravity),
            root: (!is_workspace).then_some(root),
            journal: if is_workspace {
                JournalSource::Readers {
                    main: doc::Reader::StepPhysics,
                    joints: doc::Reader::StepPhysicsJoints,
                }
            } else {
                JournalSource::Cursor { main: None, joints: None }
            },
            step_filter: filter,
            hum_controller,
            anchored_vel: HashMap::default(),
            pending_vel: HashMap::default(),
            pending_spin: HashMap::default(),
            pending_explosion_impulses: Vec::new(),
            client_over: HashMap::default(),
            server_moved: HashSet::default(),
            parts: Default::default(),
            asms: HashMap::default(),
            next_asm: 0,
            by_collider: Default::default(),
            query_live: true,
            touch_parts: None,
            touch_refresh: false,
            touch_pending: Vec::new(),
            joints: HashMap::default(),
            adj: HashMap::default(),
            collector: Collector::default(),
            accum: 0.0,
            skip: HashSet::default(),
            dead_parts: HashSet::default(),
            all_external: false,
            owned: HashSet::default(),
            owned_given: HashSet::default(),
            stream_pause: None,
            external: HashSet::default(),
            dyn_version: 0,
            sj_cache: None,
            joint_reads: Default::default(),
            follower_eps: (1e-5, 1e-9),
            fresh: None,
            anchored_marks: None,
            queued: HashSet::default(),
            mesh_pending: HashMap::default(),
            union_offsets: HashMap::default(),
            mesh_checked: None,
            controller,
            gravity,
            fluid_forces: false,
            air_density: mech::AIR_DENSITY_DEFAULT,
            global_wind: Vec3::ZERO,
            fallen_height: mech::FALLEN_PARTS_HEIGHT,
            steps: 0,
            rebuilt: 0,
            movers: HashMap::default(),
            ropes: HashSet::default(),
            joint_cons: HashSet::default(),
            live_joints: HashMap::default(),
            ground: None,
            pushed: HashSet::default(),
            pushed_last: HashMap::default(),
            lv_track: HashMap::default(),
            terrain: None,
            terrain_chunks: HashMap::default(),
            terrain_empty_chunks: HashSet::default(),
            terrain_grid_sig: None,
            terrain_shared: None,
            terrain_focus: None,
            terrain_stream_tick: 0,
            terrain_max_chunks: DEFAULT_TERRAIN_MAX_CHUNKS,
            terrain_max_tris: DEFAULT_TERRAIN_MAX_TRIS,
            terrain_tris: 0,
            voxels: None,
            terrain_bounds: None,
            groups,
            groups_seen: 0,
            char_group: rustudio_core::collision_groups::DEFAULT.to_string(),
            hums: Default::default(),
            link: Default::default(),
            client_owned: HashSet::default(),
            studio: (crate::solver::kind() != crate::solver::SolverKind::Rapier)
                .then(|| Box::new(crate::solver::StudioSolver::new(crate::solver::kind()))),
            census: std::env::var_os("RUSTUDIO_SOLVER_STATS").is_some().then(Default::default),
            throttle: Default::default(),
            realtime: false,
            fixed_step: false,
            hurry: Default::default(),
            progress: Default::default(),
            tick_full_ms: 0.0,
            tick_hurried_ms: 0.0,
            env_owed: 0,
            env_hurried: false,
            env_starved: 0,
            controller_refs: Default::default(),
            sensor_refs: Default::default(),
            truss_parts: Default::default(),
            vehicle_seats: Default::default(),
            vehicle_drives: Default::default(),
            vehicle_yaw: Vec::new(),
            controllers: Default::default(),
            sensors: Default::default(),
            sensor_results: Default::default(),
            controller_bodies: Default::default(),
        };
        let _ = p.journal.take_main(doc);
        let _ = p.journal.take_joints(doc);
        p.reconcile(doc);
        p
    }

    pub(super) fn root_of(&self, doc: &Document) -> Option<Ref> {
        match self.root {
            Some(r) => doc.dom.get_by_ref(r).map(|_| r),
            None => doc.workspace(),
        }
    }

    fn workspace_of(doc: &Document) -> Option<Ref> {
        doc.workspace()
    }

    /// Updates the `StepPhysics` part subset filter, queuing only the parts whose
    /// dynamic/anchored state may have changed.
    pub fn set_step_filter(&mut self, doc: &Document, filter: Option<HashSet<Ref>>) {
        if self.step_filter == filter {
            return;
        }
        match (&self.step_filter, &filter) {
            (Some(old), Some(new)) => {
                for r in old.symmetric_difference(new) {
                    if self.parts.contains_key(r) || doc.dom.get_by_ref(*r).is_some() {
                        self.queued.insert(*r);
                    }
                }
            }
            _ => {
                for &r in self.parts.keys() {
                    if !matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true))) {
                        self.queued.insert(r);
                    }
                }
            }
        }
        self.step_filter = filter;
    }

    /// Wakes each listed part's assembly (Studio's `StepPhysics` wake behavior).
    pub fn wake_parts(&mut self, parts: impl IntoIterator<Item = Ref>) {
        for r in parts {
            self.wake_part(r);
        }
    }

    /// Advances the simulation by the full requested `dt` for `WorldRoot:StepPhysics`,
    /// splitting large `dt` into chunks so the cyclic executive's per-frame cap does
    /// not truncate explicit manual steps.
    pub fn step_manual(&mut self, doc: &mut Document, dt: f32) -> StepResult {
        let mut remaining = dt.clamp(0.0, 60.0);
        if remaining <= 0.0 {
            return StepResult::default();
        }
        let h = 1.0 / step_rate().0;
        let max_chunk = (self.throttle.max_world_steps() as f32) * h;
        let mut combined = StepResult::default();
        while remaining > 0.0 {
            let chunk = remaining.min(max_chunk);
            remaining -= chunk;
            let res = self.step(doc, chunk);
            combined.moved.extend(res.moved);
            combined.touches.extend(res.touches);
            combined.fallen.extend(res.fallen);
        }
        combined
    }

    /// A part the simulation should hold: a BasePart under Workspace, not skipped.
    fn wanted(&self, doc: &Document, ws: Ref, r: Ref) -> bool {
        !self.skip.contains(&r)
            && doc
                .class_of(r)
                .is_some_and(|c| c != "Terrain" && doc::is_a(&c, "BasePart"))
            && doc.is_ancestor(ws, r)
    }

    /// Full rebuild from the document.
    pub fn reconcile(&mut self, doc: &Document) {
        self.world = new_world(self.gravity);
        // A new world numbers its bodies and colliders from (0, 0) again, so
        // whatever is kept by handle belonged to the old one and starts over:
        // the Studio solver's records (one-part mass records, boxes, sleep and
        // level state, contacts), the characters' and the client link's. Kept,
        // a networked client's character body, the first body of the world
        // `make_all_external` builds, took the old world's first loose part's
        // mass record: a 19.1 character was integrated as 1.68 or 89.7 under
        // a Humanoid force sized for 19.1, and flung (|ω| 4000 rad/s within
        // half a second of spawning). The solver's configuration and
        // clock phase are kept.
        if let Some(solver) = self.studio.as_mut() {
            let mut fresh = crate::solver::StudioSolver::new(solver.path);
            fresh.cfg = solver.cfg.clone();
            fresh.ticks = solver.ticks;
            fresh.throttled = solver.throttled;
            **solver = fresh;
        }
        self.sj_cache = None;
        self.joint_reads.clear();
        self.link.new_world();
        self.client_owned.clear();
        self.touch_pending.clear();
        self.union_offsets.clear();
        self.pushed_last.clear();
        self.lv_track.clear();
        self.parts.clear();
        self.asms.clear();
        self.dyn_version += 1;
        self.by_collider.clear();
        self.joints.clear();
        self.adj.clear();
        self.movers.clear();
        self.ropes.clear();
        self.joint_cons.clear();
        self.live_joints.clear();
        self.ground = None;
        self.pushed.clear();
        self.terrain_chunks.clear();
        self.terrain_empty_chunks.clear();
        self.terrain_grid_sig = None;
        self.terrain_shared = None;
        self.terrain_tris = 0;
        self.terrain = None;
        self.controller_refs.clear();
        self.sensor_refs.clear();
        self.truss_parts.clear();
        self.vehicle_seats.clear();
        self.vehicle_drives.clear();
        self.vehicle_yaw.clear();
        self.controllers.clear();
        self.sensors.clear();
        self.sensor_results.clear();
        // The world is new: characters' bodies are built again by their owner.
        self.hums.new_world();
        let Some(ws) = self.root_of(doc) else {
            return;
        };
        let mut seeds = HashSet::default();
        // Every BasePart in tree order, for the solver's part serials.
        let mut parts: Vec<Ref> = Vec::new();
        for i in doc.dom.descendants_of(ws) {
            let r = i.referent();
            if i.class == "RopeConstraint" || i.class == "RodConstraint" {
                self.ropes.insert(r);
            } else if joints::is_joint_constraint(&i.class) {
                self.joint_cons.insert(r);
            } else if i.class == "ControllerManager" {
                self.controller_refs.insert(r);
            } else if matches!(i.class.as_str(), "ControllerPartSensor" | "BuoyancySensor") {
                self.sensor_refs.insert(r);
            } else if i.class == "TrussPart" {
                self.truss_parts.insert(r);
            } else if i.class == "VehicleSeat" {
                self.vehicle_seats.insert(r);
            }
            if is_rigid_joint(&i.class) {
                self.read_joint(doc, ws, r);
            } else if is_mover_class(&i.class) {
                if let Some(m) = read_mover(doc, ws, r) {
                    self.movers.insert(r, m);
                }
            } else if doc::is_a(&i.class, "BasePart") {
                parts.push(r);
                if i.class != "Terrain" && !self.skip.contains(&r) {
                    seeds.insert(r);
                }
            }
        }
        if let Some(sv) = self.studio.as_mut() {
            // A fat leaf stays valid while the real AABB fits inside it;
            // animated limbs can move without rewriting the map's query tree.
            self.world.broad_phase.adaptive_change_detection_margin = true;
            // Workspace.PhysicsSteppingMethod is authored in Studio. Default
            // and Adaptive keep three assembly rates, Fixed uses only 240 Hz.
            sv.cfg.max_level = if enum_u32(doc.prop(ws, "PhysicsSteppingMethod")) == Some(1) {
                1
            } else {
                crate::solver::Config::default().max_level
            };
            // Part serials for the solver's pair order (narrow.rs `first_is_a`):
            // only parts' are compared, so only parts are numbered, in the
            // same order (numbering every instance under Workspace in a second
            // walk was 31 ms of a large game's client world being made).
            sv.number_parts(parts.into_iter());
        }
        self.query_live = false;
        self.build(doc, ws, seeds, &HashSet::default());
        self.build_terrain(doc);
        self.prime();
        self.query_live = true;
    }

    fn prime(&mut self) {
        if self.studio.is_some() {
            // The Studio solver owns islands and sleep: rapier's pipeline never
            // runs, so its island manager stays empty (crates/rustudio-physics/src/solver/step.rs).
            self.world.detect_collisions(&(), &self.collector);
        } else {
            self.world.integration_parameters.dt = 1e-6;
            self.world.step_with_events(&(), &self.collector);
            self.world.integration_parameters.dt = 1.0 / step_rate().0;
        }
        self.collector
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// (Re)reads a joint's parts; returns the parts it joined before and after.
    fn read_joint(&mut self, doc: &Document, ws: Ref, j: Ref) -> Vec<Ref> {
        let mut touched = Vec::new();
        if let Some((a, b)) = self.joints.remove(&j) {
            for p in [a, b] {
                if let Some(list) = self.adj.get_mut(&p) {
                    list.retain(|x| *x != j);
                }
                touched.push(p);
            }
        }
        let class = doc.class_of(j);
        // Only a kinematic AnimationConstraint (IsKinematic == true; Studio default is false)
        // merges its parts rigidly like a Motor6D; non-kinematic ones run as soft springs.
        let animc = class.is_some_and(|c| c == "AnimationConstraint")
            && matches!(doc.prop(j, "IsKinematic"), Some(Variant::Bool(true)));
        let rigid = if class.is_some_and(|c| c == "AnimationConstraint") {
            animc
        } else {
            class.is_some_and(|c| is_rigid_joint(&c))
        };
        let live = rigid
            && !self.hums.articulated_non_rigid.contains(&j)
            && doc.is_ancestor(ws, j)
            && joint_enabled(doc, j);
        if live {
            let parts = if animc {
                joint_frames(doc, j).map(|(a, b, _, _)| (a, b))
            } else {
                joint_parts(doc, j)
            };
            if let Some((a, b)) = parts
            {
                if a.is_some() && b.is_some() && a != b {
                    self.joints.insert(j, (a, b));
                    self.adj.entry(a).or_default().push(j);
                    self.adj.entry(b).or_default().push(j);
                    touched.extend([a, b]);
                }
            }
        }
        touched
    }

    fn neighbours(&self, r: Ref) -> impl Iterator<Item = Ref> + '_ {
        self.adj.get(&r).into_iter().flatten().filter_map(move |j| {
            self.joints
                .get(j)
                .map(|(a, b)| if *a == r { *b } else { *a })
        })
    }

    /// Removes the colliders of `parts` and the bodies of the assemblies they
    /// were in, each body whole with its colliders. Every part of each of
    /// those assemblies must be in `parts` (`build` closes over them). Part
    /// by part, each removal searched its assembly's part list and its
    /// body's collider list: quadratic in the assembly's size.
    fn drop_parts(&mut self, parts: &[Ref]) {
        let mut asms: Vec<u32> = Vec::new();
        for r in parts {
            let Some(pb) = self.parts.remove(r) else { continue };
            self.by_collider.remove(&pb.collider);
            self.union_offsets.remove(&pb.collider);
            if let Some(sv) = self.studio.as_mut() {
                sv.support_changed(pb.collider);
            }
            match pb.asm {
                Some(id) => asms.push(id),
                None => {
                    self.world.remove_collider(pb.collider);
                }
            }
        }
        asms.sort_unstable();
        asms.dedup();
        for id in asms {
            if let Some(a) = self.asms.remove(&id) {
                debug_assert!(a.parts.iter().all(|p| !self.parts.contains_key(p)), "an assembly dropped in part");
                self.dyn_version += 1;
                self.world.remove_body(a.body);
            }
        }
    }

    /// Whether `r` is the workspace's `Terrain` instance: an immovable BasePart
    /// not stored in `self.parts`, so rigid welds to it ground their assembly
    /// without merging unrelated assemblies through `Terrain`.
    fn is_terrain(doc: &Document, ws: Ref, r: Ref) -> bool {
        doc.class_of(r).is_some_and(|c| c == "Terrain") && doc.is_ancestor(ws, r)
    }

    /// Rebuilds the assemblies around `seeds`: everything welded to them and
    /// everything that shared an assembly with them. `ends`: the seeds that
    /// are only there as ends of a joint that changed.
    fn build(&mut self, doc: &Document, ws: Ref, seeds: HashSet<Ref>, ends: &HashSet<Ref>) {
        // 1. Close over welds and old assemblies.
        let b1 = rustudio_core::bench::scope("pb_close");
        let mut all: HashSet<Ref> = HashSet::default();
        // (Sets are walked in ref order: with RUSTUDIO_DETERMINISTIC refs follow
        // creation order, and rapier's arena indices — the solver's body and contact
        // order — come out the same on every run.)
        let mut stack: Vec<Ref> = seeds.iter().copied().collect();
        stack.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        // Each old assembly's parts go on the stack once, not once per part
        // reached (a 300-part welded model pushed 90 000 refs).
        let mut asms_seen: HashSet<u32> = HashSet::default();
        // The fixed parts reached that hold the rebuilt groups in place. They
        // keep their colliders: nothing about them changed, and a fixed
        // part's collider doesn't depend on what is welded to it.
        let mut support: HashSet<Ref> = HashSet::default();
        while let Some(r) = stack.pop() {
            if !all.insert(r) {
                continue;
            }
            if Self::is_terrain(doc, ws, r) {
                continue;
            }
            if let Some(id) = self.parts.get(&r).and_then(|p| p.asm) {
                if asms_seen.insert(id) {
                    if let Some(a) = self.asms.get(&id) {
                        stack.extend(a.parts.iter().copied());
                    }
                }
            }
            // Keep the existing fixed part as support in the rebuilt group
            // without walking its other welds (a part anchored itself, or one
            // another simulation moves: a networked client's `all_external`
            // parts it doesn't own), also when a joint to it is what changed.
            // A classic place's map is one web of Snaps and Welds through its
            // Baseplate; MakeJoints on a regenerated model joins it to that
            // web, and a streamed model welds itself to the map.
            if (!seeds.contains(&r) || ends.contains(&r))
                && self.parts.get(&r).is_some_and(|p| p.asm.is_none())
                && self.wanted(doc, ws, r)
                && (((self.external.contains(&r) || self.all_external) && !self.simulates(&r))
                    || matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true))))
            {
                support.insert(r);
                continue;
            }
            stack.extend(self.neighbours(r));
        }
        drop(b1);
        rustudio_core::bench::add("pb_parts", 0.0, all.len() as u64);
        let b2 = rustudio_core::bench::scope("pb_drop");
        // 2. Drop what's there now (remembering dynamic bodies' velocity so
        //    rebuilding an assembly, e.g. adding a Weld, preserves motion).
        let mut all: Vec<Ref> = all.into_iter().filter(|r| !support.contains(r)).collect();
        all.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        let mut prev_vel: HashMap<Ref, (Vec3, Vec3)> = HashMap::default();
        for r in &all {
            if let Some(b) = self.body_of(*r).and_then(|h| self.world.bodies.get(h)) {
                if b.is_dynamic() {
                    let v = gv(b.linvel());
                    let w = gv(b.angvel());
                    if v != Vec3::ZERO || w != Vec3::ZERO {
                        prev_vel.insert(*r, (v, w));
                    }
                }
            }
        }
        self.drop_parts(&all);
        drop(b2);
        let b3 = rustudio_core::bench::scope("pb_sig");
        // 3. Group the parts that should exist into assemblies.
        let mut info: HashMap<Ref, (Xform, Sig)> = HashMap::default();
        if all.len() >= 128 {
            info.reserve(all.len());
        }
        for r in &all {
            if self.wanted(doc, ws, *r) {
                if let Some(mut v) = part_sig(doc, *r) {
                    if (self.external.contains(r) || self.all_external) && !self.simulates(r) {
                        v.1.anchored = true;
                    }
                    // A part the client moved or resized collides as the client has it.
                    if let Some((xf, size)) = self.client_over.get(r) {
                        if v.1.anchored {
                            v.0 = *xf;
                            v.1.size = *size;
                        } else {
                            self.client_over.remove(r);
                        }
                    }
                    info.insert(*r, v);
                }
            }
        }
        drop(b3);
        let _b4 = rustudio_core::bench::scope("pb_asm");
        // Pre-build unique mesh/union collider shapes in parallel across CPU cores
        // so the deterministic sequential insertion loop below hits warm caches.
        if info.len() >= 64 {
            if let Some(pool) = par_pool() {
                type WarmKey = (u32, [u32; 3], Option<std::sync::Arc<str>>, u32, [u32; 3], bool, bool);
                let mut seen: HashSet<WarmKey> = HashSet::default();
                let mut unique_sigs: Vec<&Sig> = Vec::new();
                for (_, sig) in info.values() {
                    if sig.mesh.is_none() || sig.fidelity == crate::collision::FIDELITY_BOX {
                        continue;
                    }
                    if cfg!(any(target_os = "ios", target_os = "android")) && !sig.collide {
                        continue;
                    }
                    let key: WarmKey = (
                        sig.pieces,
                        sig.piece_scale.to_array().map(f32::to_bits),
                        sig.mesh.clone(),
                        sig.fidelity,
                        sig.size.to_array().map(f32::to_bits),
                        sig.anchored,
                        sig.collide,
                    );
                    if seen.insert(key) {
                        unique_sigs.push(sig);
                    }
                }
                if unique_sigs.len() >= 4 {
                    use rapier3d::rayon::prelude::*;
                    pool.install(|| {
                        unique_sigs.par_iter().for_each(|sig| {
                            let _ = collider(sig);
                        });
                    });
                }
            }
        }
        let groups_snap = self.snapshot_groups();
        if info.len() >= 128 {
            self.parts.reserve(info.len());
            self.by_collider.reserve(info.len());
        }
        let mut done: HashSet<Ref> = HashSet::default();
        if info.len() >= 128 {
            done.reserve(info.len());
        }
        let mut keys: Vec<Ref> = info.keys().copied().collect();
        keys.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        let mut group = Vec::new();
        let mut stack = Vec::new();
        for start in keys {
            if done.contains(&start) {
                continue;
            }
            // Fast path: isolated part with no rigid joints (the common case for
            // tens of thousands of anchored scenery parts).
            if self.adj.get(&start).is_none_or(|v| v.is_empty()) && !support.contains(&start) {
                done.insert(start);
                self.add_assembly(doc, &[start], &info, &prev_vel, false, &groups_snap);
                self.rebuilt += 1;
                continue;
            }
            group.clear();
            stack.clear();
            let mut held = false;
            stack.push(start);
            while let Some(r) = stack.pop() {
                if support.contains(&r) {
                    held = true;
                    continue;
                }
                if !info.contains_key(&r) || !done.insert(r) {
                    continue;
                }
                group.push(r);
                stack.extend(self.neighbours(r));
            }
            group.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
            // Held by a kept fixed part, or welded to Terrain: fixed. (A
            // neighbour being rebuilt is no Terrain.)
            let held = held
                || group
                    .iter()
                    .any(|&r| self.neighbours(r).any(|n| !info.contains_key(&n) && Self::is_terrain(doc, ws, n)));
            self.add_assembly(doc, &group, &info, &prev_vel, held, &groups_snap);
            self.rebuilt += 1;
        }
    }

    fn add_assembly(
        &mut self,
        doc: &Document,
        group: &[Ref],
        info: &HashMap<Ref, (Xform, Sig)>,
        prev_vel: &HashMap<Ref, (Vec3, Vec3)>,
        held: bool,
        groups: &GroupSnapshot,
    ) {
        let filtered_out = self
            .step_filter
            .as_ref()
            .is_some_and(|allowed| !group.iter().any(|r| allowed.contains(r)));
        let anchored = filtered_out || held || group.iter().any(|r| info[r].1.anchored);
        if anchored {
            // Anchored assembly: plain fixed colliders, never simulated.
            for r in group {
                let (xf, sig) = &info[r];
                let (b, offset, pending) = collider(sig);
                if let (true, Some(m)) = (pending, sig.mesh.clone()) {
                    self.mesh_pending.insert(*r, (m, sig.fidelity));
                }
                let b = b.collision_groups(groups.of_part(doc, *r));
                // Where the client has it (follow_client): only the
                // character's queries see it.
                let b = if self.client_over.contains_key(r) {
                    b.active_collision_types(rp::ActiveCollisionTypes::empty())
                } else {
                    b
                };
                let c = self
                    .world
                    .insert_collider(b.position(pose(xf) * offset), None);
                self.register_collider(c, *r);
                if let (Some(sv), Some(co)) = (self.studio.as_mut(), self.world.colliders.get(c)) {
                    sv.note_collider(c, *r, co.shape());
                }
                if sig.mesh.as_deref().is_some_and(|m| rustudio_core::mesh_bvh::union_offset(m) != Vec3::ZERO) {
                    self.union_offsets.insert(c, offset);
                }
                if let Some(f) = self.fresh.as_mut() {
                    f.push(*r);
                }
                self.parts.insert(
                    *r,
                    PartBody {
                        asm: None,
                        collider: c,
                        local: rp::Pose::IDENTITY,
                        buoy: BuoyPart::NONE,
                    },
                );
            }
            return;
        }
        // Studio assembly root priority: Anchored > non-Massless > RootPriority > `root_weight`.
        let root = *group
            .iter()
            .max_by(|a, b| {
                let sa = &info[*a].1;
                let sb = &info[*b].1;
                (sa.anchored, !sa.massless, sa.root_priority)
                    .cmp(&(sb.anchored, !sb.massless, sb.root_priority))
                    .then_with(|| root_weight(doc, **a).total_cmp(&root_weight(doc, **b)))
            })
            .expect("non-empty assembly");
        let root_pose = pose(&info[&root].0);
        // Humanoid characters stay upright (the rapier path's emulation). Not a dead
        // character's loose parts (both paths: Studio's dead root part turns with the torso
        // it rests on, probe T14srv_parts, lane DEATH), and not on the studio path, where a
        // living Humanoid's body is `add_humanoid`'s and balances by its state's torque
        // (SPEC §2.4); Studio locks no part's rotation.
        let upright = self.studio.is_none()
            && group.iter().any(|r| {
                !self.dead_parts.contains(r)
                    && doc
                        .dom
                        .get_by_ref(*r)
                        .is_some_and(|i| i.name == "HumanoidRootPart")
            });
        // Seed initial velocity: preserve across dynamic rebuilds, carry over
        // velocity assigned while Anchored = true (e.g. anchored projectiles
        // whose Velocity is set before unanchoring), or read saved Velocity.
        let mut init_lin = Vec3::ZERO;
        let mut init_ang = Vec3::ZERO;
        for &r in std::iter::once(&root).chain(group.iter().filter(|r| **r != root)) {
            let anch = self.anchored_vel.remove(&r);
            if init_lin == Vec3::ZERO {
                if let Some((v, w)) = prev_vel.get(&r) {
                    if v.is_finite() {
                        init_lin = *v;
                    }
                    if init_ang == Vec3::ZERO && w.is_finite() {
                        init_ang = *w;
                    }
                } else if let Some(v) = anch.filter(|v| v.is_finite() && *v != Vec3::ZERO) {
                    init_lin = v;
                } else if let Some(v) = vec3_of(doc.prop(r, "AssemblyLinearVelocity"))
                    .or_else(|| vec3_of(doc.prop(r, "Velocity")))
                    .filter(|v| v.is_finite() && *v != Vec3::ZERO)
                {
                    init_lin = v;
                }
            }
            if init_ang == Vec3::ZERO {
                if let Some(w) = vec3_of(doc.prop(r, "AssemblyAngularVelocity"))
                    .or_else(|| vec3_of(doc.prop(r, "RotVelocity")))
                    .filter(|w| w.is_finite() && *w != Vec3::ZERO)
                {
                    init_ang = w;
                }
            }
        }
        // Studio Settings > Physics > Allow Sleep.
        let mut rb = rp::RigidBodyBuilder::dynamic()
            .pose(root_pose)
            .linvel(rv(init_lin))
            .angvel(rv(init_ang))
            .can_sleep(rustudio_core::rustudio_settings::studio_flag("PhysicsSettings", "AllowSleep", true));
        if upright {
            rb = rb.lock_rotations();
        }
        let body = self.world.insert_body(rb.build());
        self.dyn_version += 1;
        let id = self.next_asm;
        self.next_asm += 1;
        let inv = root_pose.inverse();
        // A one-part body's mass record for the Studio solver (STEP §5 [L2]).
        let mut studio_mass: Option<crate::solver::mass::PartMass> = None;
        // An assembly whose parts all weigh nothing still falls: Roblox
        // ignores Massless for an assembly's root, and a body of no mass
        // never moves here (a dead avatar's head, Massless under Avatar
        // Settings' collision, stood in the air with its accessories, whose
        // Handles weigh nothing on a character; test
        // `a_weightless_head_with_its_hat_still_falls`).
        let weightless = group.iter().all(|r| (info[r].1.massless && *r != root) || part_mass(doc, *r).mass <= 0.0);
        for r in group {
            let (xf, sig) = &info[r];
            let local = inv * pose(xf);
            let (b, offset, pending) = collider(sig);
            if let (true, Some(m)) = (pending, sig.mesh.clone()) {
                self.mesh_pending.insert(*r, (m, sig.fidelity));
            }
            // The part's mass, centre and inertia as Lua reads them
            // (part_mass: shape, size and density), whatever it collides as;
            // a Massless part that isn't the assembly's root adds none.
            let own_root = weightless && *r == root;
            let (mp, buoy) = if sig.massless && *r != root {
                let buoy = BuoyPart {
                    shape: Shape::Block,
                    size: sig.size,
                    volume: 0.0,
                    active: false,
                    aero: sig.fluid_forces,
                };
                (rp::MassProperties::default(), buoy)
            } else {
                let pm = if own_root { own_mass(doc, *r) } else { part_mass(doc, *r) };
                let rho = phys_props(doc, *r).density;
                let vol = if rho > 1e-6 { pm.mass / rho } else { 0.0 };
                let sh = match sig.kind {
                    1 => Shape::Ball,
                    2 => Shape::Cylinder,
                    3 => Shape::Wedge,
                    4 => Shape::CornerWedge,
                    _ => Shape::Block,
                };
                let buoy = BuoyPart {
                    shape: sh,
                    size: sig.size,
                    volume: vol,
                    active: vol > 0.0,
                    aero: sig.fluid_forces,
                };
                let mp = if crate::solver::kind() != crate::solver::SolverKind::Rapier {
                    // Studio's own record (STEP §5b [L2]): the full tensor (a wedge's
                    // products of inertia), in the collider frame = the part's turned by
                    // `offset` (a cylinder's runs along Y in rapier, X in Roblox).
                    // (Only under the Studio solver, which leaves rapier's path as it was.)
                    match (!own_root).then(|| studio_part_mass(doc, *r)).flatten() {
                        Some(sm) => {
                            let o = glam::Mat3::from_quat(crate::solver::body::q(offset.rotation));
                            let ic = o.transpose() * sm.inertia() * o;
                            if group.len() == 1 {
                                studio_mass = Some(sm);
                            }
                            rp::MassProperties::with_inertia_matrix(offset.inverse() * rv(sm.com), sm.mass, rapier3d::math::Mat3::from_cols_array(&ic.to_cols_array()))
                        }
                        None => rp::MassProperties::with_principal_inertia_frame(offset.inverse() * rv(pm.com), pm.mass, rv(pm.inertia), offset.rotation.inverse()),
                    }
                } else {
                    rp::MassProperties::new(offset.inverse() * rv(pm.com), pm.mass, rv(pm.inertia))
                };
                (mp, buoy)
            };
            let b = b.mass_properties(mp).collision_groups(groups.of_part(doc, *r));
            let c = self
                .world
                .insert_collider(b.position(local * offset), Some(body));
            self.register_collider(c, *r);
            if let (Some(sv), Some(co)) = (self.studio.as_mut(), self.world.colliders.get(c)) {
                sv.note_collider(c, *r, co.shape());
            }
            if sig.mesh.as_deref().is_some_and(|m| rustudio_core::mesh_bvh::union_offset(m) != Vec3::ZERO) {
                self.union_offsets.insert(c, offset);
            }
            if let Some(f) = self.fresh.as_mut() {
                f.push(*r);
            }
            self.parts.insert(
                *r,
                PartBody {
                    asm: Some(id),
                    collider: c,
                    local,
                    buoy,
                },
            );
        }
        // Movers need the mass before the next step computes it.
        if let Some(b) = self.world.bodies.get_mut(body) {
            b.recompute_mass_properties_from_colliders(&self.world.colliders);
        }
        if let Some(sv) = self.studio.as_mut() {
            sv.note_mass(body, studio_mass);
            // The slot-0 box (STEP §3.4 [S2]: Studio): the
            // union of the parts' boxes ±s/2 (Studio: s = Studio of the clamped
            // Size), each turned into the root part's frame (|R|·e + c), Massless parts
            // included; grown by 0.3 a side in `boxes`. The same union without the margin
            // gives r = body (Studio, SLEEP §2.1 [S2]).
            let (mut lo, mut hi) = (glam::Vec3::splat(f32::INFINITY), glam::Vec3::splat(f32::NEG_INFINITY));
            for r in group {
                let (xf, sig) = &info[r];
                let local = inv * pose(xf);
                let rm = glam::Mat3::from_quat(crate::solver::body::q(local.rotation));
                let t = crate::solver::body::v(local.translation);
                let h = studio_extent(sig) * 0.5;
                let e = glam::Vec3::new(
                    rm.row(0).abs().dot(h),
                    rm.row(1).abs().dot(h),
                    rm.row(2).abs().dot(h),
                );
                lo = lo.min(t - e);
                hi = hi.max(t + e);
            }
            sv.note_box(body, lo, hi);
            // Studio: a one-part assembly r = 0.5·|s| (centre 0), else 0.5·|max − min| of
            // the union (×0.5 = .rdata Studio), stored at Studio.
            let rlen = if group.len() == 1 { 0.5 * studio_extent(&info[&group[0]].1).length() } else { 0.5 * (hi - lo).length() };
            sv.note_char_len(body, rlen);
        }
        self.asms.insert(
            id,
            Assembly {
                body,
                root,
                parts: group.to_vec(),
                last_published: None,
            },
        );
    }

    /// Queues parts to re-check (call after changing `skip`).
    pub fn refresh(&mut self, refs: impl IntoIterator<Item = Ref>) {
        self.queued.extend(refs);
    }

    /// Round 23: anchored parts a LocalScript moved on the client (a
    /// tweened platform) collide where the client has them. The character
    /// is the client's, and Studio's client simulates it against its own
    /// copy of the world; the server's copy stays where it was. Only parts
    /// whose client CFrame or Size differs from the server's: most client
    /// marks are the server's own moves replicated (Place A places whole maps),
    /// and following those put colliders a frame behind the server. A part
    /// is put back when the two agree again. Moving parts (with an
    /// assembly) stay the server's.
    ///
    /// Size counts too (Place B's spawn Teleporter: a LocalScript turns a 1×1×1
    /// part at the spawn into a 2048×1×2048 void catcher under the map). A
    /// journal read that comes back All (the client's start-up flood)
    /// compares every part instead of dropping the batch.
    pub fn follow_client(&mut self, server: &Document, client: &mut Document, c2s: &rustudio_core::RefMap) {
        let _b = rustudio_core::bench::scope("ps_follow_client");
        let cframe = ustr("CFrame");
        let size = ustr("Size");
        let can_collide = ustr("CanCollide");
        let mut trees: Vec<Ref> = Vec::new();
        let mut collide: Vec<Ref> = Vec::new();
        let mut all = false;
        let mut changed: Vec<Ref> = Vec::new();
        if !client.visit_marks_for(doc::Reader::ClientPhysics, |m| match *m {
            doc::Mark::Prop(c, name) if name == cframe || name == size => changed.push(c),
            doc::Mark::Prop(c, name) if name == can_collide => collide.push(c),
            doc::Mark::Tree(c) => trees.push(c),
            _ => {}
        }) {
            all = true;
            changed.extend(c2s.keys().copied());
        }
        // RUSTUDIO_SOLVER=studio: replicated parts the client took out of its Workspace
        // (physics_client_link.rs).
        if self.studio.is_some() && !client_link::off() && (all || !trees.is_empty()) {
            let _l = rustudio_core::bench::scope("ps_link_trees");
            self.link_note_trees(server, client, c2s, &trees, all);
        }
        // RUSTUDIO_SOLVER=studio: CanCollide the client changed on a replicated part
        // (physics_client_link.rs `nocollide`).
        if self.studio.is_some() && !client_link::off() {
            if all {
                self.link.nocollide.clear();
            }
            for c in collide {
                if let Some(&s) = c2s.get(&c) {
                    self.link_note_collide(server, client, c, s);
                }
            }
        }
        rustudio_core::bench::add("count: pfc_changed", changed.len() as f64, 1);
        rustudio_core::bench::add("count: pfc_trees", trees.len() as f64, 1);
        if all {
            rustudio_core::bench::add("count: pfc_all", 1.0, 1);
        }
        let mut seen: HashSet<Ref> = HashSet::default();
        let mut resized: HashSet<Ref> = HashSet::default();
        for c in changed {
            let Some(&s) = c2s.get(&c) else { continue };
            let override_size = self.client_over.get(&s).map(|(_, size)| *size);
            if self.server_moved.contains(&s) && override_size.is_none() {
                continue;
            }
            // A loose assembly this player owns (`client_owned`): the owning client is
            // its simulation in Studio, so a client script's CFrame write moves it for
            // everyone (probe T23_kickcf) — here, its body in the one world.
            // Only follow the assembly's root part (whose local pose in the body is
            // identity, and which `carry_assembly` always moves on any part.CFrame
            // write), so client-local joint offset animations like `WheelWeld.C0`
            // on a non-root wheel do not teleport the entire vehicle body.
            if self.in_bodies(s, &self.client_owned) {
                let is_root = self.parts.get(&s).is_some_and(|pb| {
                    pb.local.translation.length_squared() < 1e-8
                        && pb.local.rotation.w.abs() > 1.0 - 1e-6
                });
                if is_root && seen.insert(c) {
                    if let (Some((cx, _)), Some((sx, _))) = (part_pose_size(client, c, cframe, size), part_pose_size(server, s, cframe, size)) {
                        let near = |a: Vec3, b: Vec3| (a - b).abs().max_element() < 1e-3;
                        if !(near(cx.pos, sx.pos) && cx.rot.abs_diff_eq(sx.rot, 1e-4)) {
                            self.teleport(s, &cx);
                        }
                    }
                }
                continue;
            }
            if !self.parts.get(&s).is_some_and(|pb| pb.asm.is_none()) {
                continue;
            }
            // (each part's instance looked up once, for the comparison in
            // place and the poses: ~600 parts a frame in a large lobby, where
            // the lookups were most of this pass)
            let Some((client_part, server_part)) = client.dom.get_by_ref(c).zip(server.dom.get_by_ref(s)) else {
                continue;
            };
            // Most eligible copies already match: the server's own moves
            // arriving in the client's copy, the same CFrame and Size values bit
            // for bit, compared in place before reading both parts' whole
            // signatures (`part_sig`). An active override still needs the
            // normal transition when the server catches up.
            if override_size.is_none()
                && client_part.properties.get(&cframe) == server_part.properties.get(&cframe)
                && client_part.properties.get(&size) == server_part.properties.get(&size)
            {
                continue;
            }
            if !seen.insert(c) {
                continue;
            }
            let (Some((cx, csize)), Some((sx, ssize))) =
                (pose_size_in(client, c, client_part, cframe, size), pose_size_in(server, s, server_part, cframe, size))
            else {
                continue;
            };
            let near = |a: Vec3, b: Vec3| (a - b).abs().max_element() < 1e-3;
            let same = near(cx.pos, sx.pos) && cx.rot.abs_diff_eq(sx.rot, 1e-4) && near(csize, ssize);
            // The size the collider has now.
            let had = override_size.unwrap_or(ssize);
            if !same {
                self.client_over.insert(s, (cx, csize));
                if near(had, csize) {
                    self.set_followed(s, true);
                    self.teleport(s, &cx);
                } else {
                    resized.insert(s);
                }
            } else if self.client_over.remove(&s).is_some() {
                if near(had, ssize) {
                    self.set_followed(s, false);
                    self.teleport(s, &sx);
                } else {
                    resized.insert(s);
                }
            }
        }
        if !resized.is_empty() {
            if let Some(ws) = Self::workspace_of(server) {
                self.build(server, ws, resized, &HashSet::default());
            }
        }
    }

    /// A collider placed where the client has its part stays out of the
    /// server's contacts: in Roblox the server never sees a client-side
    /// move, so its bodies can't react to one. The character (simulated
    /// here with queries, which still see it) stands on it as the client's
    /// would. Without this, a replicated part a LocalScript moves through
    /// the server's resting bodies shoves them awake (Place E fixture: its spawn
    /// lantern moved on the client woke the server's ~580 book parts every
    /// frame, ≈1250 contact pairs, 50–90 ms steps).
    fn set_followed(&mut self, r: Ref, on: bool) {
        let Some(pb) = self.parts.get(&r) else { return };
        if let Some(c) = self.world.colliders.get_mut(pb.collider) {
            let want = if on { rp::ActiveCollisionTypes::empty() } else { rp::ActiveCollisionTypes::default() };
            if c.active_collision_types() != want {
                c.set_active_collision_types(want);
            }
        }
    }

    /// Applies what changed in the document since the last sync: moved
    /// parts are teleported, anything else rebuilds just their assemblies.
    pub fn sync(&mut self, doc: &mut Document) {
        self.server_moved.clear();
        self.reapply_groups(doc);
        let marks = self.journal.take_main(doc);
        let Some(ws) = self.root_of(doc) else {
            return;
        };
        let marks = match marks {
            doc::Marks::All => {
                let _p = rustudio_core::bench::scope("ps_reconcile");
                // A WorldModel's cursor can fall behind when other readers drain
                // the journal between frames; preserve dynamic velocities across
                // the rebuild so repeated StepPhysics calls keep momentum.
                let saved_vel: Vec<(Ref, Vec3, Vec3)> = if self.root.is_some() {
                    self.asms
                        .values()
                        .filter_map(|a| {
                            let b = self.world.bodies.get(a.body)?;
                            let p = *a.parts.first()?;
                            Some((p, gv(b.linvel()), gv(b.angvel())))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                self.queued.clear();
                self.reconcile(doc);
                if let Some(am) = self.anchored_marks.as_mut() {
                    am.extend(
                        doc.dom
                            .descendants_of(ws)
                            .filter(|i| i.class != "Terrain" && doc::is_a(&i.class, "BasePart"))
                            .map(|i| i.referent()),
                    );
                }
                for (r, v, w) in saved_vel {
                    if let Some(body) = self.body_of(r) {
                        if let Some(b) = self.world.bodies.get_mut(body) {
                            if b.is_dynamic() {
                                b.set_linvel(rv(v), true);
                                b.set_angvel(rv(w), true);
                            }
                        }
                    }
                }
                return;
            }
            doc::Marks::Some(m) => m,
        };
        // Decompositions that finished since: rebuild those parts with them.
        if !self.mesh_pending.is_empty()
            && self
                .mesh_checked
                .is_none_or(|t| t.elapsed().as_secs_f32() > 0.25)
        {
            self.mesh_checked = Some(rustudio_core::time::Instant::now());
            let done: Vec<Ref> = self
                .mesh_pending
                .iter()
                .filter(|(_, (id, fid))| !crate::collision::is_pending(id, *fid))
                .map(|(r, _)| *r)
                .collect();
            for r in done {
                self.mesh_pending.remove(&r);
                self.queued.insert(r);
            }
        }
        let mut seeds: HashSet<Ref> = std::mem::take(&mut self.queued);
        let mut ends: HashSet<Ref> = HashSet::default();
        let mut moved: Vec<Ref> = Vec::new();
        let cframe = ustr("CFrame");
        let structural = |n: &str| {
            matches!(
                n,
                "Anchored"
                    | "CanCollide"
                    | "Size"
                    | "Shape"
                    | "MeshId"
                    | "CollisionFidelity"
                    | "SolidMeshHolder"
                    | "MeshData2"
                    | "MeshData"
                    | "Part0"
                    | "Part1"
                    | "Attachment0"
                    | "Attachment1"
                    | "IsKinematic"
                    | "Enabled"
                    | "CollisionGroup"
                    | "CollisionGroupId"
                    | "Material"
                    | "CustomPhysicalProperties"
                    | "Massless"
                    | "RootPriority"
            )
        };
        // Movers to re-read, attachments that moved between parts, terrain.
        let mut movers: HashSet<Ref> = HashSet::default();
        let mut attachments: HashSet<Ref> = HashSet::default();
        let mut joint_moved: HashSet<Ref> = HashSet::default();
        let mut terrain = false;
        // Queued refs lost their property names: re-check them all ways.
        for r in &seeds {
            self.note_other(doc, *r, &mut movers, &mut attachments, &mut terrain);
        }
        let marks_scope = rustudio_core::bench::scope("ps_marks");
        rustudio_core::bench::add("ps_mark_count", 0.0, marks.len() as u64);
        for m in marks {
            match m {
                doc::Mark::Prop(r, name) => {
                    if name == cframe {
                        if self.parts.contains_key(&r) {
                            moved.push(r);
                        }
                        continue;
                    }
                    if matches!(name.as_str(), "C0" | "C1" | "Transform" | "CurrentAngle")
                        && self.joints.contains_key(&r)
                    {
                        joint_moved.insert(r);
                    }
                    if self.movers.contains_key(&r)
                        || doc.class_of(r).is_some_and(|c| is_mover_class(&c))
                    {
                        movers.insert(r);
                    } else if name == "SmoothGrid"
                        && (Some(r) == self.terrain
                            || doc.class_of(r).is_some_and(|c| c == "Terrain"))
                    {
                        terrain = true;
                    }
                    if structural(name.as_str()) {
                        if name == "Anchored" {
                            if let Some(am) = self.anchored_marks.as_mut() {
                                am.push(r);
                            }
                        }
                        if self.joints.contains_key(&r)
                            || doc.class_of(r).is_some_and(|c| is_rigid_joint(&c))
                        {
                            ends.extend(self.read_joint(doc, ws, r));
                        } else {
                            seeds.insert(r);
                        }
                    }
                }
                doc::Mark::Tree(r) => {
                    for d in doc.subtree(r) {
                        self.note_other(doc, d, &mut movers, &mut attachments, &mut terrain);
                        if self.anchored_marks.is_some()
                            && doc.class_of(d).is_some_and(|c| c != "Terrain" && doc::is_a(&c, "BasePart"))
                        {
                            if let Some(am) = self.anchored_marks.as_mut() {
                                am.push(d);
                            }
                        }
                        if self.joints.contains_key(&d)
                            || doc.class_of(d).is_some_and(|c| is_rigid_joint(&c))
                        {
                            ends.extend(self.read_joint(doc, ws, d));
                        } else {
                            seeds.insert(d);
                        }
                    }
                }
            }
        }
        drop(marks_scope);
        // The parts reached only as ends of a joint that changed: a fixed one
        // among them keeps its collider (`build`).
        let ends_only: HashSet<Ref> = ends.iter().filter(|r| !seeds.contains(r)).copied().collect();
        seeds.extend(ends);
        if !attachments.is_empty() {
            for (r, m) in &self.movers {
                if m.att0.is_some_and(|a| attachments.contains(&a))
                    || m.att1.is_some_and(|a| attachments.contains(&a))
                {
                    movers.insert(*r);
                }
            }
        }
        for r in movers {
            // A mover that changed (or appeared, or went) wakes the body it
            // pushes: apply_movers no longer wakes bodies every step, so a
            // sleeping assembly would otherwise ignore e.g. a script's new
            // BodyPosition.Position.
            let old_part = self.movers.get(&r).map(|m| m.part);
            match read_mover(doc, ws, r) {
                Some(m) => {
                    let part = m.part;
                    self.movers.insert(r, m);
                    self.wake_part(part);
                }
                None => {
                    self.movers.remove(&r);
                }
            }
            if let Some(p) = old_part {
                self.wake_part(p);
            }
        }
        if terrain {
            let _p = rustudio_core::bench::scope("ps_terrain");
            self.build_terrain(doc);
        }
        // A part joining or leaving an owned unit (a wheel streamed in after
        // its car changed owner, a joint made or broken) goes with the unit.
        if !self.owned_given.is_empty() && !seeds.is_empty() {
            let changed = self.update_owned_units(doc);
            seeds.extend(changed);
        }
        seeds.retain(|r| {
            self.parts.contains_key(r)
                || doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart"))
        });
        if !seeds.is_empty() {
            let _p = rustudio_core::bench::scope("ps_build");
            rustudio_core::bench::add("ps_seeds", 0.0, seeds.len() as u64);
            self.build(doc, ws, seeds.clone(), &ends_only);
        }
        let mut reposed_asms: HashSet<u32> = HashSet::default();
        if !joint_moved.is_empty() {
            for &j in &joint_moved {
                let Some(&(p0, p1)) = self.joints.get(&j) else { continue };
                if seeds.contains(&p0) || seeds.contains(&p1) {
                    continue;
                }
                if let (Some(a0), Some(a1)) = (
                    self.parts.get(&p0).and_then(|p| p.asm),
                    self.parts.get(&p1).and_then(|p| p.asm),
                ) {
                    if a0 == a1 {
                        reposed_asms.insert(a0);
                    }
                }
            }
            for &asm_id in &reposed_asms {
                self.repose_assembly(doc, asm_id, &joint_moved);
            }
        }
        for r in moved {
            self.server_moved.insert(r);
            if seeds.contains(&r) {
                continue;
            }
            // Non-root parts whose CFrame moved due to a rigid joint C0/C1/Transform edit
            // already had their local pose updated inside the assembly; teleporting the
            // assembly body to them would yank the whole vehicle/rig instead of the part.
            if let Some(id) = self.parts.get(&r).and_then(|p| p.asm) {
                if reposed_asms.contains(&id)
                    && self.asms.get(&id).is_some_and(|a| a.root != r)
                {
                    continue;
                }
            }
            let Some(xf) = xform_of(doc, r) else { continue };
            self.teleport(r, &xf);
        }
        self.sync_terrain_colliders();
    }

    /// Updates the local poses and collider offsets inside a dynamic assembly when
    /// one or more of its rigid joints changed `C0`, `C1`, `Transform`, or `CurrentAngle`,
    /// preserving the rigid body and its velocity without rebuilding or teleporting it.
    fn repose_assembly(&mut self, doc: &Document, asm_id: u32, edited: &HashSet<Ref>) {
        self.repose_assembly_with(doc, asm_id, edited, &HashMap::default());
    }

    /// `repose_assembly` with some joints' Part0 → Part1 edges given (`edges`,
    /// the client's values for an assembly it simulates: `owned_joint_edits`).
    fn repose_assembly_with(&mut self, doc: &Document, asm_id: u32, edited: &HashSet<Ref>, edges: &HashMap<Ref, rp::Pose>) {
        let Some((body, root, parts)) = self
            .asms
            .get(&asm_id)
            .map(|a| (a.body, a.root, a.parts.clone()))
        else {
            return;
        };
        let mut new_local: HashMap<Ref, rp::Pose> = HashMap::default();
        new_local.insert(root, rp::Pose::IDENTITY);
        let mut queue: std::collections::VecDeque<Ref> = std::collections::VecDeque::from([root]);
        while let Some(u) = queue.pop_front() {
            let u_new = new_local[&u];
            let Some(u_old) = self.parts.get(&u).map(|p| p.local) else {
                continue;
            };
            let Some(joints) = self.adj.get(&u) else {
                continue;
            };
            for &j in joints {
                let Some(&(p0, p1)) = self.joints.get(&j) else {
                    continue;
                };
                let forward = u == p0;
                let v = if forward { p1 } else { p0 };
                if new_local.contains_key(&v) {
                    continue;
                }
                let Some(v_old) = self
                    .parts
                    .get(&v)
                    .filter(|p| p.asm == Some(asm_id))
                    .map(|p| p.local)
                else {
                    continue;
                };
                let rel = if let Some(edge) = edges.get(&j) {
                    if forward { *edge } else { edge.inverse() }
                } else if edited.contains(&j) {
                    if let Some((jp0, jp1, c0, c1)) = joint_frames(doc, j) {
                        if jp0 == p0 && jp1 == p1 {
                            let tf = joint_transform_pose(doc, j);
                            let edge = pose(&c0) * tf * pose(&c1).inverse();
                            if forward { edge } else { edge.inverse() }
                        } else {
                            u_old.inverse() * v_old
                        }
                    } else {
                        u_old.inverse() * v_old
                    }
                } else {
                    u_old.inverse() * v_old
                };
                new_local.insert(v, u_new * rel);
                queue.push_back(v);
            }
        }
        let mut changed_any = false;
        for &r in &parts {
            let Some(&nl) = new_local.get(&r) else {
                continue;
            };
            let Some(pb) = self.parts.get(&r) else {
                continue;
            };
            let old = pb.local;
            let same = (old.translation - nl.translation).length_squared() < 1e-10
                && old.rotation.dot(nl.rotation).abs() > 1.0 - 1e-7;
            if same {
                continue;
            }
            let col = pb.collider;
            let shape_offset = self.shape_offset(col);
            if let Some(pb_mut) = self.parts.get_mut(&r) {
                pb_mut.local = nl;
            }
            if let Some(c) = self.world.colliders.get_mut(col) {
                c.set_position_wrt_parent(nl * shape_offset);
            }
            changed_any = true;
        }
        if !changed_any {
            return;
        }
        if let Some(b) = self.world.bodies.get_mut(body) {
            b.recompute_mass_properties_from_colliders(&self.world.colliders);
            b.wake_up(true);
        }
        if let Some(sv) = self.studio.as_mut() {
            let (mut lo, mut hi) = (
                glam::Vec3::splat(f32::INFINITY),
                glam::Vec3::splat(f32::NEG_INFINITY),
            );
            for &r in &parts {
                let Some(pb) = self.parts.get(&r) else {
                    continue;
                };
                let Some((_, sig)) = part_sig(doc, r) else {
                    continue;
                };
                let rm = glam::Mat3::from_quat(crate::solver::body::q(pb.local.rotation));
                let t = crate::solver::body::v(pb.local.translation);
                let h = studio_extent(&sig) * 0.5;
                let e = glam::Vec3::new(
                    rm.row(0).abs().dot(h),
                    rm.row(1).abs().dot(h),
                    rm.row(2).abs().dot(h),
                );
                lo = lo.min(t - e);
                hi = hi.max(t + e);
            }
            if lo.x.is_finite() {
                sv.note_box(body, lo, hi);
                let rlen = if parts.len() == 1 {
                    part_sig(doc, parts[0])
                        .map_or(0.5 * (hi - lo).length(), |(_, s)| 0.5 * studio_extent(&s).length())
                } else {
                    0.5 * (hi - lo).length()
                };
                sv.note_char_len(body, rlen);
            }
        }
    }

    /// Sorts an instance from a Tree mark (or a queued ref) into the mover,
    /// attachment and terrain work lists.
    fn note_other(
        &mut self,
        doc: &Document,
        r: Ref,
        movers: &mut HashSet<Ref>,
        attachments: &mut HashSet<Ref>,
        terrain: &mut bool,
    ) {
        let class = doc.class_of(r);
        if class.is_some_and(|c| c == "RopeConstraint" || c == "RodConstraint") {
            self.ropes.insert(r);
        } else if class.is_some_and(|c| joints::is_joint_constraint(&c)) {
            self.joint_cons.insert(r);
        } else if class.is_some_and(|c| c == "ControllerManager") {
            self.controller_refs.insert(r);
        } else if class.is_some_and(|c| matches!(c.as_str(), "ControllerPartSensor" | "BuoyancySensor")) {
            self.sensor_refs.insert(r);
        } else if class.is_some_and(|c| c == "TrussPart") {
            self.truss_parts.insert(r);
        } else if class.is_some_and(|c| c == "VehicleSeat") {
            self.vehicle_seats.insert(r);
        }
        if self.movers.contains_key(&r) || class.is_some_and(|c| is_mover_class(&c)) {
            movers.insert(r);
        }
        // Removed instances have no class any more: they may be attachments.
        if class.is_none_or(|c| c == "Attachment" || c == "Bone") {
            attachments.insert(r);
        }
        if Some(r) == self.terrain || class.is_some_and(|c| c == "Terrain") {
            *terrain = true;
        }
    }

    /// How many body movers / mover constraints are tracked.
    pub fn mover_count(&self) -> usize {
        self.movers.len()
    }

    /// Triangles in the currently resident streamed terrain colliders.
    pub fn terrain_triangles(&self) -> usize {
        self.terrain_tris
    }

    /// Number of currently resident streamed terrain collider chunks.
    pub fn terrain_collider_chunks(&self) -> usize {
        self.terrain_chunks.len()
    }

    /// Overrides the maximum resident terrain collider chunks and triangles.
    pub fn set_terrain_collider_budget(&mut self, max_chunks: usize, max_tris: usize) {
        self.terrain_max_chunks = max_chunks.max(1);
        self.terrain_max_tris = max_tris.max(1);
        self.sync_terrain_colliders();
    }

    /// Updates the camera / player focus point used to pre-stream nearby
    /// terrain colliders in Play mode.
    pub fn set_terrain_focus(&mut self, focus: Option<Vec3>) {
        let prev_chunk = self.terrain_focus.map(terrain_chunk_of_pos);
        let next_chunk = focus.map(terrain_chunk_of_pos);
        self.terrain_focus = focus;
        if self.voxels.is_some()
            && self.terrain.is_some()
            && (prev_chunk != next_chunk || self.terrain_chunks.is_empty())
        {
            self.sync_terrain_colliders();
        }
    }

    /// (Re)loads Workspace.Terrain's voxels and streams its fixed triangle-mesh
    /// colliders on demand around active bodies, humanoids, and camera focus
    /// instead of meshing the entire map up front.
    fn build_terrain(&mut self, doc: &Document) {
        let terrain = if self.root.is_some() {
            None
        } else {
            self.root_of(doc).and_then(|ws| doc.find_child(ws, "Terrain"))
        };
        let grid_sig: Option<(usize, u64)> = terrain.and_then(|_| {
            terrain::Voxels::smooth_grid_bytes(&doc.dom)
                .and_then(Result::ok)
                .map(|bytes| {
                    use std::hash::{Hash, Hasher};
                    let mut h = rustc_hash::FxHasher::default();
                    bytes.len().hash(&mut h);
                    bytes.hash(&mut h);
                    terrain::use2022().hash(&mut h);
                    (bytes.len(), h.finish())
                })
        });
        // Fast path: identical Terrain instance and SmoothGrid bytes -> skip decoding
        // and keep all already-streamed colliders.
        if terrain == self.terrain
            && terrain.is_some()
            && grid_sig.is_some()
            && self.terrain_grid_sig == grid_sig
            && self.voxels.is_some()
        {
            self.sync_terrain_colliders();
            return;
        }
        // A shared grid's stand-in (rustudio_core::terrain_store): the copy
        // here takes only the chunks that changed since it last looked, and
        // only their colliders are built again.
        let shared = terrain
            .and_then(|_| terrain::Voxels::smooth_grid_bytes(&doc.dom))
            .and_then(Result::ok)
            .and_then(rustudio_core::terrain_store::resolve)
            .and_then(Result::ok);
        let followed = match (&shared, self.terrain_shared.as_mut(), self.voxels.as_mut()) {
            (Some(shared), Some((held, synced)), Some(voxels)) if terrain == self.terrain && held.id() == shared.id() => {
                let _s = rustudio_core::bench::scope("pt_chunks");
                Some(shared.update(std::sync::Arc::make_mut(voxels), synced))
            }
            _ => None,
        };
        match followed {
            Some(rustudio_core::terrain_store::Update::Whole) => {
                // (too far behind to list the changes: everything is built
                // again below)
                self.voxels = None;
            }
            Some(update) => {
                if let rustudio_core::terrain_store::Update::Chunks(changes) = update {
                    self.drop_terrain_chunks(&changes.solid);
                    self.terrain_bounds = self
                        .voxels
                        .as_ref()
                        .and_then(|v| v.chunk_world_bounds())
                        .map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
                }
                self.terrain_grid_sig = grid_sig;
                self.sync_terrain_colliders();
                return;
            }
            None => {}
        }
        let (voxels, synced) = {
            let _dec = rustudio_core::bench::scope("pt_decode");
            match &shared {
                Some(shared) => {
                    let (voxels, rev) = shared.snapshot();
                    (Some(voxels), Some(rev))
                }
                None => (
                    terrain
                        .and_then(|_| terrain::Voxels::from_dom(&doc.dom))
                        .and_then(|result| result.map_err(|e| eprintln!("physics: terrain not loaded: {e}")).ok()),
                    None,
                ),
            }
        };
        self.terrain_shared = shared.zip(synced);
        // Incremental path when editing the same Terrain instance: diff only the
        // changed solid chunks so edits never discard or remesh the whole map.
        if terrain == self.terrain {
            if let (Some(old), Some(new)) = (self.voxels.as_deref(), voxels.as_ref()) {
                if new.count() > 0 {
                    let dirty_solid = terrain::dirty_solid_chunks(old, new);
                    let new_bounds = new
                        .chunk_world_bounds()
                        .map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
                    if dirty_solid.is_empty() {
                        self.terrain_bounds = new_bounds;
                        if let (Some((lo, hi)), Some(sv)) = (self.terrain_bounds, self.studio.as_mut()) {
                            sv.region_changed(lo, hi);
                        }
                        self.voxels = voxels.map(std::sync::Arc::new);
                        self.terrain_grid_sig = grid_sig;
                        self.sync_terrain_colliders();
                        return;
                    }
                    self.drop_terrain_chunks(&dirty_solid);
                    self.voxels = voxels.map(std::sync::Arc::new);
                    self.terrain_grid_sig = grid_sig;
                    self.terrain_bounds = new_bounds;
                    self.sync_terrain_colliders();
                    return;
                }
            }
        }
        // Full clear / terrain replacement: wake bodies in the old terrain bounds
        // and drop all resident terrain colliders.
        if let (Some((lo, hi)), Some(sv)) = (self.terrain_bounds, self.studio.as_mut()) {
            sv.region_changed(lo, hi);
        }
        for (_, chunk) in self.terrain_chunks.drain() {
            if let Some(sv) = self.studio.as_mut() {
                sv.contacts.terrain_mats.remove(&chunk.handle.into_raw_parts().0);
            }
            self.by_collider.remove(&chunk.handle);
            self.world.remove_collider(chunk.handle);
        }
        self.terrain_empty_chunks.clear();
        self.terrain_tris = 0;
        self.voxels = None;
        self.terrain_bounds = None;
        self.terrain_grid_sig = grid_sig;
        self.terrain = terrain;
        let (Some(_t), Some(voxels)) = (terrain, voxels) else { return };
        if voxels.count() == 0 {
            return;
        }
        self.terrain_bounds = voxels
            .chunk_world_bounds()
            .map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
        self.voxels = Some(std::sync::Arc::new(voxels));
        self.sync_terrain_colliders();
    }

    /// Drops the colliders of terrain chunks whose solid surface changed
    /// (built again on demand), waking what rests in them.
    fn drop_terrain_chunks(&mut self, dirty_solid: &[[i32; 3]]) {
        if let Some(sv) = self.studio.as_mut() {
            let chunk_studs = terrain::VOXEL * 32.0;
            let mut lo = Vec3::splat(f32::MAX);
            let mut hi = Vec3::splat(f32::MIN);
            for k in dirty_solid {
                let c_lo = Vec3::new(k[0] as f32, k[1] as f32, k[2] as f32) * chunk_studs;
                lo = lo.min(c_lo);
                hi = hi.max(c_lo + Vec3::splat(chunk_studs));
            }
            if lo.x <= hi.x {
                sv.region_changed(lo, hi);
            }
        }
        for k in dirty_solid {
            self.terrain_empty_chunks.remove(k);
            if let Some(chunk) = self.terrain_chunks.remove(k) {
                self.terrain_tris = self.terrain_tris.saturating_sub(chunk.tris);
                if let Some(sv) = self.studio.as_mut() {
                    sv.contacts.terrain_mats.remove(&chunk.handle.into_raw_parts().0);
                }
                self.by_collider.remove(&chunk.handle);
                self.world.remove_collider(chunk.handle);
            }
        }
    }

    /// Streams fixed terrain triangle-mesh colliders on demand for the 32^3
    /// voxel chunks surrounding active humanoids, dynamic physics bodies, and
    /// the camera/player focus, evicting distant unused chunks when over budget.
    pub(crate) fn sync_terrain_colliders(&mut self) {
        let (Some(terrain_ref), Some(voxels)) = (self.terrain, self.voxels.as_ref()) else {
            return;
        };
        if voxels.count() == 0 {
            return;
        }
        let max_chunks = self.terrain_max_chunks.max(1);
        let max_tris = self.terrain_max_tris.max(1);
        self.terrain_stream_tick = self.terrain_stream_tick.wrapping_add(1);
        let tick = self.terrain_stream_tick;
        let chunk_studs = terrain::VOXEL * 32.0;

        // Reference position used to prioritize nearby dynamic bodies and break
        // eviction ties (prefer first humanoid, else camera focus, else first awake body).
        let focus_ref = self
            .hums
            .by_model
            .values()
            .find_map(|hb| self.world.bodies.get(hb.body).map(|b| gv(b.translation())))
            .or(self.terrain_focus)
            .or_else(|| {
                self.asms.values().find_map(|asm| {
                    let b = self.world.bodies.get(asm.body)?;
                    (b.is_dynamic() && !b.is_sleeping()).then(|| gv(b.translation()))
                })
            })
            .unwrap_or(Vec3::ZERO);

        let mut needed: Vec<[i32; 3]> = Vec::new();
        let mut needed_set: HashSet<[i32; 3]> = HashSet::default();
        let add_box = |needed: &mut Vec<[i32; 3]>,
                       needed_set: &mut HashSet<[i32; 3]>,
                       lo: Vec3,
                       hi: Vec3| {
            if needed.len() >= max_chunks {
                return;
            }
            let c0 = terrain_chunk_of_pos(lo);
            let c1 = terrain_chunk_of_pos(hi);
            // Cap per-box span so a pathological gigantic unanchored part cannot
            // sweep thousands of chunks.
            let x0 = c0[0];
            let x1 = c1[0].min(x0 + 4);
            let y0 = c0[1];
            let y1 = c1[1].min(y0 + 4);
            let z0 = c0[2];
            let z1 = c1[2].min(z0 + 4);
            for cz in z0..=z1 {
                for cy in y0..=y1 {
                    for cx in x0..=x1 {
                        if needed.len() >= max_chunks {
                            return;
                        }
                        let key = [cx, cy, cz];
                        if voxels.has_solid_near(key) && needed_set.insert(key) {
                            needed.push(key);
                        }
                    }
                }
            }
        };

        // Tier 0: Humanoid characters (+/-1 chunk around position + velocity lookahead).
        for hb in self.hums.by_model.values() {
            let Some(b) = self.world.bodies.get(hb.body) else { continue };
            let p = gv(b.translation());
            let pred = (gv(b.linvel()) * 0.25).clamp(Vec3::splat(-chunk_studs), Vec3::splat(chunk_studs));
            let lo = p.min(p + pred) - Vec3::splat(chunk_studs);
            let hi = p.max(p + pred) + Vec3::splat(chunk_studs);
            add_box(&mut needed, &mut needed_set, lo, hi);
        }

        // Tier 1: Camera / spawn focus (+/-1 chunk).
        if let Some(fp) = self.terrain_focus {
            let pad = Vec3::splat(chunk_studs);
            add_box(&mut needed, &mut needed_set, fp - pad, fp + pad);
        }

        // Tier 2: Dynamic assemblies (awake before sleeping, nearest to focus first).
        if !self.asms.is_empty() && needed.len() < max_chunks {
            let mut dyn_boxes: Vec<(bool, f32, Vec3, Vec3)> = Vec::new();
            for asm in self.asms.values() {
                let Some(b) = self.world.bodies.get(asm.body) else { continue };
                if !b.is_dynamic() {
                    continue;
                }
                let p = gv(b.translation());
                let pred = (gv(b.linvel()) * 0.25).clamp(Vec3::splat(-chunk_studs), Vec3::splat(chunk_studs));
                let mut a_lo = p;
                let mut a_hi = p;
                for &part_ref in &asm.parts {
                    if let Some(pb) = self.parts.get(&part_ref) {
                        if let Some(col) = self.world.colliders.get(pb.collider) {
                            let aabb = col.compute_aabb();
                            a_lo = a_lo.min(Vec3::new(aabb.mins.x, aabb.mins.y, aabb.mins.z));
                            a_hi = a_hi.max(Vec3::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z));
                        }
                    }
                }
                let center = (a_lo + a_hi) * 0.5;
                let half = ((a_hi - a_lo) * 0.5).min(Vec3::splat(256.0));
                let pad = Vec3::new(32.0, 48.0, 32.0);
                let lo = (center - half).min(center - half + pred) - pad;
                let hi = (center + half).max(center + half + pred) + pad;
                dyn_boxes.push((b.is_sleeping(), p.distance_squared(focus_ref), lo, hi));
            }
            dyn_boxes.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            for (_, _, lo, hi) in dyn_boxes {
                if needed.len() >= max_chunks {
                    break;
                }
                add_box(&mut needed, &mut needed_set, lo, hi);
            }
        }

        // Small-terrain fallback: when a small place (<= 32 chunks) has no dynamic
        // bodies or focus yet (e.g. direct query tests), build its solid chunks now.
        if needed.is_empty()
            && self.asms.is_empty()
            && self.hums.by_model.is_empty()
            && self.terrain_focus.is_none()
            && voxels.chunk_count() <= 32
        {
            for key in voxels.solid_surface_chunks().into_iter().take(max_chunks) {
                if needed_set.insert(key) {
                    needed.push(key);
                }
            }
        }

        // Touch already-resident chunks and collect unbuilt keys.
        let mut to_build: Vec<[i32; 3]> = Vec::new();
        for &key in &needed {
            if let Some(entry) = self.terrain_chunks.get_mut(&key) {
                entry.last_used = tick;
            } else if !self.terrain_empty_chunks.contains(&key) {
                to_build.push(key);
            }
        }

        if !to_build.is_empty() {
            let _col_scope = rustudio_core::bench::scope("pt_stream_colliders");
            type CachedTerrainChunk = Option<(rp::SharedShape, usize, std::sync::Arc<Vec<u8>>)>;
            static TERRAIN_CHUNK_SHAPE_CACHE: Mutex<
                Option<((usize, u64), HashMap<[i32; 3], CachedTerrainChunk>)>,
            > = Mutex::new(None);

            let mut ready: Vec<([i32; 3], CachedTerrainChunk)> =
                Vec::with_capacity(to_build.len());
            let mut uncached: Vec<[i32; 3]> = Vec::new();
            if let Some(sig) = self.terrain_grid_sig {
                if let Ok(g) = TERRAIN_CHUNK_SHAPE_CACHE.lock() {
                    if let Some((cached_sig, map)) = g.as_ref().filter(|(s, _)| *s == sig) {
                        let _ = cached_sig;
                        for &k in &to_build {
                            if let Some(hit) = map.get(&k) {
                                ready.push((k, hit.clone()));
                            } else {
                                uncached.push(k);
                            }
                        }
                    } else {
                        uncached = to_build;
                    }
                } else {
                    uncached = to_build;
                }
            } else {
                uncached = to_build;
            }

            if !uncached.is_empty() {
                let meshes = {
                    let _ms = rustudio_core::bench::scope("pt_mesh");
                    terrain::chunk_solid_collision_meshes_with_mats_many(voxels, &uncached)
                };
                use rapier3d::rayon::prelude::*;
                let build = || -> Vec<([i32; 3], CachedTerrainChunk)> {
                    uncached
                        .par_iter()
                        .zip(meshes.par_iter())
                        .map(|(&key, (pos, idx, mats))| {
                            if idx.len() < 3 {
                                return (key, None);
                            }
                            let verts: Vec<rp::Vector> =
                                pos.iter().map(|&p| rv(Vec3::from(p))).collect();
                            let faces: Vec<[u32; 3]> =
                                idx.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect();
                            let n = faces.len();
                            // Degenerates were pre-filtered in lockstep with `mats`, so
                            // `FIX_INTERNAL_EDGES` alone preserves 1:1 subshape -> material order.
                            let flags = rapier3d::parry::shape::TriMeshFlags::FIX_INTERNAL_EDGES;
                            let shape =
                                rp::SharedShape::trimesh_with_flags(verts.clone(), faces.clone(), flags)
                                    .or_else(|_| rp::SharedShape::trimesh(verts, faces))
                                    .ok();
                            let mats = std::sync::Arc::new(mats.clone());
                            (key, shape.map(|s| {
                                debug_assert_eq!(s.as_trimesh().map(|t| t.num_triangles()), Some(mats.len()));
                                (s, n, mats)
                            }))
                        })
                        .collect()
                };
                let newly_built = match par_pool() {
                    Some(pool) => pool.install(build),
                    None => build(),
                };
                if let Some(sig) = self.terrain_grid_sig {
                    if let Ok(mut g) = TERRAIN_CHUNK_SHAPE_CACHE.lock() {
                        let cache = match g.as_mut() {
                            Some((s, map)) if *s == sig => map,
                            _ => {
                                *g = Some((sig, HashMap::default()));
                                &mut g.as_mut().unwrap().1
                            }
                        };
                        for (k, v) in &newly_built {
                            if cache.len() >= TERRAIN_SHAPE_CACHE_CAP && !cache.contains_key(k) {
                                break;
                            }
                            cache.insert(*k, v.clone());
                        }
                    }
                }
                ready.extend(newly_built);
            }

            for (key, shape_opt) in ready {
                match shape_opt {
                    None => {
                        self.terrain_empty_chunks.insert(key);
                    }
                    Some((shape, n, mats)) => {
                        let b = rp::ColliderBuilder::new(shape)
                            .friction(mech::TERRAIN_FRICTION)
                            .restitution(mech::TERRAIN_ELASTICITY)
                            .user_data(crate::solver::contact::TERRAIN_MAT_FLAG)
                            .active_events(rp::ActiveEvents::COLLISION_EVENTS);
                        let c = self.world.insert_collider(b, None);
                        if let Some(sv) = self.studio.as_mut() {
                            sv.contacts.terrain_mats.insert(c.into_raw_parts().0, mats);
                        }
                        self.register_collider(c, terrain_ref);
                        self.terrain_chunks.insert(
                            key,
                            TerrainColliderChunk {
                                handle: c,
                                tris: n,
                                last_used: tick,
                            },
                        );
                        self.terrain_tris += n;
                    }
                }
            }
        }

        // Evict distant / least-recently-used chunks whenever over budget.
        while (self.terrain_chunks.len() > max_chunks || self.terrain_tris > max_tris)
            && self.terrain_chunks.len() > 1
        {
            let chunk_dist_sq = |k: [i32; 3]| -> f32 {
                let lo = Vec3::new(k[0] as f32, k[1] as f32, k[2] as f32) * chunk_studs;
                let hi = lo + Vec3::splat(chunk_studs);
                (focus_ref - focus_ref.clamp(lo, hi)).length_squared()
            };
            let victim = self
                .terrain_chunks
                .iter()
                .map(|(&k, c)| {
                    let active = c.last_used == tick;
                    (active, c.last_used, chunk_dist_sq(k), k)
                })
                .min_by(|a, b| {
                    // Prefer inactive chunks first, then oldest `last_used`, then farthest from focus.
                    a.0.cmp(&b.0)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| b.2.total_cmp(&a.2))
                        .then_with(|| b.3.cmp(&a.3))
                })
                .map(|(_, _, _, k)| k);
            let Some(vk) = victim else { break };
            if let Some(chunk) = self.terrain_chunks.remove(&vk) {
                self.terrain_tris = self.terrain_tris.saturating_sub(chunk.tris);
                if let Some(sv) = self.studio.as_mut() {
                    sv.contacts.terrain_mats.remove(&chunk.handle.into_raw_parts().0);
                }
                self.by_collider.remove(&chunk.handle);
                self.world.remove_collider(chunk.handle);
            }
        }

        if self.terrain_empty_chunks.len() > 8192 {
            self.terrain_empty_chunks.clear();
        }
    }

    /// A part's pose: its body's for simulated parts, else the document's.
    fn part_xform(&self, doc: &Document, r: Ref) -> Option<Xform> {
        if let Some(xf) = self.humanoid_part_xform(r) {
            return Some(xf);
        }
        if let Some(pb) = self.parts.get(&r) {
            if let Some(b) = pb
                .asm
                .and_then(|id| self.asms.get(&id))
                .and_then(|a| self.world.bodies.get(a.body))
            {
                return Some(xform(&(*b.position() * pb.local)));
            }
        }
        xform_of(doc, r)
    }

    /// An attachment's world frame (its parent part's pose times its CFrame).
    fn attachment_xform(&self, doc: &Document, a: Ref) -> Option<Xform> {
        // A client-only attachment on a character part (set_client_movers).
        if let Some((part, local)) = self.hums.foreign_att.get(&a) {
            let pxf = self.part_xform(doc, *part)?;
            return Some(Xform { pos: pxf.pos + pxf.rot * local.pos, rot: pxf.rot * local.rot });
        }
        let part = doc.dom.get_by_ref(a)?.parent();
        let pxf = self.part_xform(doc, part)?;
        let local = match doc.prop(a, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).orthonormalized(),
            _ => Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            },
        };
        Some(Xform {
            pos: pxf.pos + pxf.rot * local.pos,
            rot: pxf.rot * local.rot,
        })
    }

    /// Linear and angular velocity of the body an attachment's part rides on.
    fn attachment_motion(&self, doc: &Document, a: Ref) -> (Vec3, Vec3) {
        let part = match self.hums.foreign_att.get(&a) {
            Some((p, _)) => *p,
            None => doc
                .dom
                .get_by_ref(a)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none),
        };
        match self.body_of(part).and_then(|h| self.world.bodies.get(h)) {
            Some(b) => (gv(b.linvel()), gv(b.angvel())),
            None => (Vec3::ZERO, Vec3::ZERO),
        }
    }

    fn frame_rot(&self, doc: &Document, m: &Mover, part: &Xform, frame: Frame) -> Option<Mat3> {
        Some(match frame {
            Frame::World => Mat3::IDENTITY,
            Frame::Part => part.rot,
            Frame::Att0 => self.attachment_xform(doc, m.att0?)?.rot,
            Frame::Att1 => self.attachment_xform(doc, m.att1?)?.rot,
        })
    }

    fn limit(&self, doc: &Document, m: &Mover, part: &Xform, f: Vec3, limit: Limit) -> Vec3 {
        match limit {
            Limit::None => f,
            Limit::Magnitude(max) => f.clamp_length_max(max),
            Limit::PerAxis(max, frame) => {
                let rot = self
                    .frame_rot(doc, m, part, frame)
                    .unwrap_or(Mat3::IDENTITY);
                rot * clamp_axes(rot.transpose() * f, max)
            }
        }
    }

    /// The world axes an unlimited LinearVelocity (ForceLimitsEnabled off, or
    /// infinite MaxForce) holds rigidly; None for limited ones and others.
    fn unlimited_velocity_axes(&self, doc: &Document, m: &Mover, part: &Xform) -> Option<Vec<Vec3>> {
        let Law::LinearVelocity {
            mode,
            line,
            t1,
            t2,
            planar_max,
            frame,
            limit,
            ..
        } = m.law
        else {
            return None;
        };
        let unlimited = match limit {
            Limit::None => true,
            Limit::Magnitude(x) => x.is_infinite(),
            Limit::PerAxis(v, _) => v.min_element().is_infinite(),
        } && planar_max.is_none_or(|p| p[0].is_infinite() && p[1].is_infinite());
        if !unlimited {
            return None;
        }
        let rot = self.frame_rot(doc, m, part, frame)?;
        Some(match mode {
            0 => vec![rot * line],
            1 => vec![rot * t1, rot * t2],
            _ => vec![Vec3::X, Vec3::Y, Vec3::Z],
        })
    }

    /// After a solver step: each unlimited LinearVelocity body's velocity
    /// lost along its axes to friction becomes next step's make-up (LvTrack).
    fn track_velocity_constraints(&mut self) {
        if self.lv_track.is_empty() {
            return;
        }
        let h = self.world.integration_parameters.dt;
        let cap = gv(self.world.gravity).length().max(1.0) * h * LV_MAKE_UP_MAX_G;
        let bodies: Vec<rp::RigidBodyHandle> = self.lv_track.keys().copied().collect();
        for body in bodies {
            let Some(b) = self.world.bodies.get(body) else {
                self.lv_track.remove(&body);
                continue;
            };
            let v = gv(b.linvel());
            // Contact normals: what holds the body back along them is the
            // contact (walls, slopes), not friction.
            let mut normals: Vec<Vec3> = Vec::new();
            for &c in b.colliders() {
                for pair in self.world.narrow_phase.contact_pairs_with(c) {
                    // Pairs the Studio solver's narrow.rs makes alone: its points (no parry manifolds).
                    if let Some(sv) = self.studio.as_ref() {
                        let mut ns: Vec<Vec3> = Vec::new();
                        if sv.external_points(pair.collider1, pair.collider2, |_, n, _| {
                            if ns.is_empty() {
                                ns.push(n);
                            }
                        }) {
                            for n in ns {
                                let mut n = if pair.collider1 == c { n } else { -n };
                                for o in &normals {
                                    n -= *o * o.dot(n);
                                }
                                if n.length_squared() > 1e-4 {
                                    normals.push(n.normalize());
                                }
                            }
                            continue;
                        }
                    }
                    if !pair.has_any_active_contact() {
                        continue;
                    }
                    for mf in pair.manifolds() {
                        if mf.data.solver_contacts.is_empty() {
                            continue;
                        }
                        let mut n = gv(mf.data.normal);
                        for o in &normals {
                            n -= *o * o.dot(n);
                        }
                        if n.length_squared() > 1e-4 {
                            normals.push(n.normalize());
                        }
                    }
                }
            }
            let Some(t) = self.lv_track.get_mut(&body) else { continue };
            if normals.is_empty() {
                t.make_up = Vec3::ZERO;
                continue;
            }
            let loss = t.v_pred - v;
            let mut l: Vec3 = t.axes[..t.n].iter().map(|a| *a * a.dot(loss)).sum();
            for n in &normals {
                l -= *n * n.dot(l);
            }
            // (What's left may have tilted off the axes: keep it on them.)
            let l: Vec3 = t.axes[..t.n].iter().map(|a| *a * a.dot(l)).sum();
            t.make_up = if l.is_finite() { l.clamp_length_max(cap) } else { Vec3::ZERO };
        }
    }

    /// The (force, torque) a mover puts on its body this step. Forces act at
    /// the centre of mass unless the law names a point; `g` is gravity.
    fn mover_effort(
        &self,
        doc: &Document,
        m: &Mover,
        st: &BodyState,
        part: &Xform,
        g: Vec3,
        h: f32,
    ) -> Option<(Vec3, Vec3)> {
        let mass = st.mass;
        // Force that brings the body to `v_new` in one step, gravity included.
        let force_for = |v_new: Vec3| mass * (v_new - st.v) / h - mass * g;
        Some(match m.law {
            Law::Force {
                force,
                frame,
                at,
                at_att0,
            } => {
                let f = self.frame_rot(doc, m, part, frame)? * force;
                let point = match (at, at_att0) {
                    (Some(loc), _) => part.pos + part.rot * loc,
                    (None, true) => self.attachment_xform(doc, m.att0?)?.pos,
                    (None, false) => st.com,
                };
                (f, (point - st.com).cross(f))
            }
            Law::Torque { torque, frame } => {
                (Vec3::ZERO, self.frame_rot(doc, m, part, frame)? * torque)
            }
            Law::BodyVelocity { vel, max, p } => {
                // Velocity servo: force P·(goal − v) (P scaled by
                // BODY_MOVER_P_SCALE) solved implicitly, plus the weight it
                // holds up; capped per world axis by MaxForce.
                let p = p * mech::BODY_MOVER_P_SCALE;
                if p <= 0.0 {
                    return None;
                }
                let v_new = (mass * st.v / h + p * vel) / (mass / h + p);
                (clamp_axes(force_for(v_new), max), Vec3::ZERO)
            }
            Law::LinearVelocity {
                mode,
                vel,
                line,
                line_vel,
                plane_vel,
                t1,
                t2,
                planar_max,
                frame,
                limit,
            } => {
                // A velocity constraint: closes CONSTRAINT_RIGID_FRACTION of
                // the velocity error each step along its constrained axes.
                let rot = self.frame_rot(doc, m, part, frame)?;
                let k = mech::CONSTRAINT_RIGID_FRACTION;
                let along = |axis: Vec3, goal: f32| {
                    axis * (mass * k * (goal - st.v.dot(axis)) / h - mass * g.dot(axis))
                };
                let f = match mode {
                    0 => {
                        let d = (rot * line).normalize_or_zero();
                        if d == Vec3::ZERO {
                            return None;
                        }
                        self.limit(doc, m, part, along(d, line_vel), limit)
                    }
                    1 => {
                        let a = (rot * t1).normalize_or_zero();
                        let b = rot * t2;
                        let b = (b - a * a.dot(b)).normalize_or_zero();
                        if a == Vec3::ZERO || b == Vec3::ZERO {
                            return None;
                        }
                        let (fa, fb) = (along(a, plane_vel[0]), along(b, plane_vel[1]));
                        match (planar_max, limit) {
                            (Some(pm), _) => {
                                fa.clamp_length_max(pm[0]) + fb.clamp_length_max(pm[1])
                            }
                            (None, Limit::Magnitude(x)) => (fa + fb).clamp_length_max(x),
                            _ => fa + fb,
                        }
                    }
                    _ => {
                        let goal = rot * vel;
                        let f = mass * k * (goal - st.v) / h - mass * g;
                        self.limit(doc, m, part, f, limit)
                    }
                };
                (f, Vec3::ZERO)
            }
            Law::BodyPosition { pos, max, p, d } => {
                // Studio's BodyPosition closes the gap at a first-order
                // rate independent of mass, λ = 386·P / max(D, 196)²
                // (fitted to Studio 0.744: P 1e4 D 1250 → 2.47/s, P 4e4 →
                // 9.88, D 5000 → 0.154, P 1e3 D 100 → ≈10), holding the
                // part's weight; the force is capped per world axis by
                // MaxForce (a 4-stud cube at the default 4000 falls, as in
                // Studio). ReachedTarget: within 0.1 stud (
                // compares the squared gap with 0.01).
                let dd = d.max(196.0);
                let lambda = (386.0 * p.max(0.0) / (dd * dd)).min(0.9 / h);
                let e = pos - part.pos;
                (clamp_axes(force_for(e * lambda), max), Vec3::ZERO)
            }
            Law::AlignPosition {
                goal,
                limit,
                max_vel,
                resp,
                rigid,
            } => {
                // Critically damped spring with natural frequency
                // Responsiveness (1/s) on Attachment0's position, holding its
                // weight, speed capped by MaxVelocity, force by MaxForce.
                // RigidityEnabled: reach the goal in one step, no limits.
                let p0 = self.attachment_xform(doc, m.att0?)?.pos;
                let (target, vt) = match goal {
                    Some(p) => (p, Vec3::ZERO),
                    None => {
                        let a1 = m.att1?;
                        (
                            self.attachment_xform(doc, a1)?.pos,
                            self.attachment_motion(doc, a1).0,
                        )
                    }
                };
                let e = target - p0;
                if rigid {
                    (
                        force_for(vt + mech::CONSTRAINT_RIGID_FRACTION * e / h),
                        Vec3::ZERO,
                    )
                } else {
                    let vr = critical(st.v - vt, e, resp, h).clamp_length_max(max_vel);
                    (
                        self.limit(doc, m, part, force_for(vt + vr), limit),
                        Vec3::ZERO,
                    )
                }
            }
            Law::Rocket {
                target,
                offset,
                max_speed,
                max_thrust,
                max_torque,
                turn_p,
                turn_d,
                ..
            } => {
                let Some(state) = live::rocket(m.inst) else {
                    return None;
                };
                let goal = if target.is_some() {
                    self.part_xform(doc, target)?.apply(offset)
                } else {
                    offset
                };
                let f = match state {
                    // Hovering where it reached the target.
                    Some(hold) => force_for((hold - part.pos) * 0.5 / h),
                    None => {
                        let dir = (goal - part.pos).normalize_or_zero();
                        force_for(dir * max_speed)
                    }
                };
                let f = f.clamp_length_max(max_thrust + mass * g.length());
                // Turn the front (−Z) toward the goal.
                let look = (goal - part.pos).normalize_or_zero();
                let t = if look != Vec3::ZERO {
                    let q = Quat::from_mat3(&part.rot).normalize();
                    let want = Quat::from_rotation_arc(q * Vec3::NEG_Z, look) * q;
                    let p = (turn_p * mech::BODY_MOVER_P_SCALE).max(0.0);
                    let d = (turn_d * mech::BODY_MOVER_P_SCALE).max(0.0);
                    clamp_axes(st.angular_servo(rot_error(q, want), p, d, 0.0, Vec3::ZERO, h), max_torque)
                } else {
                    Vec3::ZERO
                };
                (f, t)
            }
            Law::BodyGyro { rot, max, p, d } => {
                // Angular spring-damper: torque P·θ − D·ω (scaled by
                // BODY_MOVER_P_SCALE), solved implicitly with the world
                // inertia; capped per world axis by MaxTorque.
                let q = Quat::from_mat3(&part.rot).normalize();
                let theta = rot_error(q, rot);
                let p = (p * mech::BODY_MOVER_P_SCALE).max(0.0);
                let d = (d * mech::BODY_MOVER_P_SCALE).max(0.0);
                (
                    Vec3::ZERO,
                    clamp_axes(st.angular_servo(theta, p, d, 0.0, Vec3::ZERO, h), max),
                )
            }
            Law::AlignOrientation {
                goal,
                primary_only,
                max_torque,
                max_angvel,
                resp,
                rigid,
            } => {
                let q0 = Quat::from_mat3(&self.attachment_xform(doc, m.att0?)?.rot).normalize();
                let (qt, wt) = match goal {
                    Some(q) => (q, Vec3::ZERO),
                    None => {
                        let a1 = m.att1?;
                        (
                            Quat::from_mat3(&self.attachment_xform(doc, a1)?.rot).normalize(),
                            self.attachment_motion(doc, a1).1,
                        )
                    }
                };
                let theta = if primary_only {
                    let arc = Quat::from_rotation_arc(q0 * Vec3::X, qt * Vec3::X);
                    rot_error(Quat::IDENTITY, arc)
                } else {
                    rot_error(q0, qt)
                };
                if rigid {
                    (
                        Vec3::ZERO,
                        st.torque_for(wt + mech::CONSTRAINT_RIGID_FRACTION * theta / h, h),
                    )
                } else {
                    let wr = critical(st.w - wt, theta, resp, h).clamp_length_max(max_angvel);
                    (
                        Vec3::ZERO,
                        st.torque_for(wt + wr, h).clamp_length_max(max_torque),
                    )
                }
            }
            Law::BodyAngularVelocity { w, max, p } => {
                // Angular velocity servo: torque P·(goal − ω), implicit.
                let p = (p * mech::BODY_MOVER_P_SCALE).max(0.0);
                (
                    Vec3::ZERO,
                    clamp_axes(st.angular_servo(Vec3::ZERO, 0.0, 0.0, p, w, h), max),
                )
            }
            Law::AngularVelocity { w, frame, max } => {
                let goal = self.frame_rot(doc, m, part, frame)? * w;
                let wn = st.w + mech::CONSTRAINT_RIGID_FRACTION * (goal - st.w);
                (Vec3::ZERO, st.torque_for(wn, h).clamp_length_max(max))
            }
        })
    }

    /// Puts every mover's force and torque on its body for the next step.
    /// Forces from the previous step are cleared first; bodies that get a
    /// non-zero push are woken.
    fn apply_movers(&mut self, doc: Option<&Document>) {
        for h in self.pushed.drain() {
            if let Some(b) = self.world.bodies.get_mut(h) {
                b.reset_forces(false);
                b.reset_torques(false);
            }
        }
        for t in self.lv_track.values_mut() {
            t.live = false;
        }
        let Some(doc) = doc.filter(|_| !self.movers.is_empty() || !self.hums.foreign.is_empty()) else {
            self.lv_track.clear();
            return;
        };
        let h = self.world.integration_parameters.dt;
        let g = gv(self.world.gravity);
        let mut out: Vec<(rp::RigidBodyHandle, Vec3, Vec3)> = Vec::new();
        let mut states: HashMap<rp::RigidBodyHandle, BodyState> = HashMap::default();
        let mut lv_axes: HashMap<rp::RigidBodyHandle, Vec<Vec3>> = HashMap::default();
        // RUSTUDIO_SOLVER=studio: every mover class is the solver's (rows, a Solver::Force
        // item, or a JOINT Open hook): studio_constraints. Still accumulate Force/Torque
        // movers on Humanoid bodies into `hums.fext` so the Humanoid controller sees
        // server-created BodyForce/VectorForce (e.g. Gravity Coil) without double-applying
        // them to `out`.
        let studio = self.studio.is_some();
        for (m, apply_to_out) in self
            .movers
            .values()
            .filter(|m| !studio || matches!(m.law, Law::Force { .. } | Law::Torque { .. }))
            .map(|m| (m, !studio))
            .chain(self.hums.foreign.values().map(|m| (m, true)))
        {
            // A character's part rides on its Humanoid body (physics_humanoid.rs).
            let (body, part, is_hum) = match self.parts.get(&m.part) {
                Some(pb) => {
                    let Some(body) = pb.asm.and_then(|id| self.asms.get(&id)).map(|a| a.body) else {
                        continue;
                    };
                    let Some(b) = self.world.bodies.get(body) else {
                        continue;
                    };
                    (body, xform(&(*b.position() * pb.local)), false)
                }
                None => {
                    let (Some(body), Some(xf)) = (self.humanoid_body_of(m.part), self.humanoid_part_xform(m.part)) else {
                        continue;
                    };
                    (body, xf, true)
                }
            };
            if !apply_to_out && !is_hum {
                continue;
            }
            let Some(b) = self.world.bodies.get(body) else {
                continue;
            };
            if !states.contains_key(&body) {
                let Some(st) = BodyState::of(b) else { continue };
                states.insert(body, st);
            }
            let st = &states[&body];
            if let Some((f, t)) = self.mover_effort(doc, m, st, &part, g, h) {
                if f.is_finite() && t.is_finite() {
                    // Studio's force accumulator holds the
                    // force-type movers, not the solver constraints.
                    if matches!(m.law, Law::Force { .. } | Law::Torque { .. }) {
                        let e = self.hums.fext.entry(body).or_default();
                        e.0 += f;
                        e.1 += t;
                    }
                    if apply_to_out {
                        out.push((body, f, t));
                        if let Some(axes) = self.unlimited_velocity_axes(doc, m, &part) {
                            lv_axes.entry(body).or_default().extend(axes);
                        }
                    }
                }
            }
        }
        // Unlimited LinearVelocity: last step's friction loss made up, and
        // the velocity the push should give recorded for after the step.
        let mut totals: HashMap<rp::RigidBodyHandle, Vec3> = HashMap::default();
        for (body, f, _) in &out {
            *totals.entry(*body).or_default() += *f;
        }
        for (body, list) in lv_axes {
            let Some(st) = states.get(&body) else { continue };
            let mut axes = [Vec3::ZERO; 3];
            let mut n = 0;
            for a in list {
                let mut a = a;
                for b in &axes[..n] {
                    a -= *b * b.dot(a);
                }
                if n < 3 && a.length_squared() > 1e-6 {
                    axes[n] = a.normalize();
                    n += 1;
                }
            }
            let t = self.lv_track.entry(body).or_default();
            let make_up = if t.n == n { t.make_up } else { Vec3::ZERO };
            let f_make_up = st.mass * make_up / h;
            out.push((body, f_make_up, Vec3::ZERO));
            let total = totals.get(&body).copied().unwrap_or(Vec3::ZERO) + f_make_up;
            *t = LvTrack {
                axes,
                n,
                v_pred: st.v + (total / st.mass + g) * h,
                make_up,
                live: true,
            };
        }
        self.lv_track.retain(|_, t| t.live);
        // Each body's total push this step.
        let mut push: HashMap<rp::RigidBodyHandle, (Vec3, Vec3)> = HashMap::default();
        for (body, f, t) in &out {
            let e = push.entry(*body).or_default();
            e.0 += *f;
            e.1 += *t;
        }
        // (Changed: by more than 1 % of itself plus 0.1 % of the body's
        // weight, per stud for torques: resting contact jitter stays below.)
        let changed = |now: Vec3, was: Vec3, floor: f32| (now - was).length() > 0.01 * now.length().max(was.length()) + floor;
        let gravity = self.gravity;
        let last = std::mem::take(&mut self.pushed_last);
        for (body, (f, t)) in push {
            if let Some(b) = self.world.bodies.get_mut(body) {
                let floor = 1e-3 * b.mass() * gravity + 1e-3;
                // A steady push doesn't keep its assembly awake: Studio lets a
                // resting part with a BodyForce or BodyGyro sleep
                // (checks/Place B-perf/sleep_probe.server.luau: 0 awake parts in
                // Vinegar), while a push that is still changing (a
                // BodyPosition closing on its goal, a gyro fighting a jiggle)
                // keeps it awake. Waking on every push reset rapier's sleep
                // timer each step, so no mover-held body ever slept. Mover
                // property changes wake the body in `sync`.
                let wake = last.get(&body).is_none_or(|(lf, lt)| changed(f, *lf, floor) || changed(t, *lt, floor));
                b.add_force(rv(f), wake);
                b.add_torque(rv(t), wake);
                self.pushed_last.insert(body, (f, t));
                self.pushed.insert(body);
            }
        }
    }

    /// Terrain water buoyancy and fluid drag for every dynamic assembly.
    /// Runs without `&Document` (safe on the worker thread) using each part's
    /// cached `BuoyPart` geometry/volume, matching Roblox's `WATER_DENSITY = 1.0`.
    fn apply_buoyancy(&mut self, h: f32) {
        let (Some(voxels), Some((t_lo, t_hi))) = (&self.voxels, self.terrain_bounds) else {
            return;
        };
        if self.asms.is_empty() || self.gravity.abs() < 1e-6 {
            return;
        }
        let g = self.gravity;
        let rho_w = mech::WATER_DENSITY;
        // StudioSolver adaptive level 4 steps at 4 * h (60 Hz); cap drag over
        // dt_max so light/thin floating parts stay unconditionally stable.
        let dt_max = (if self.studio.is_some() { 4.0 * h } else { h }).max(1.0 / 60.0);
        // Viscous linear drag (1/s at neutral buoyancy) + quadratic form drag.
        const WATER_DRAG_LIN: f32 = 3.0;
        const WATER_DRAG_QUAD: f32 = 0.25;

        let mut pushes: Vec<(rp::RigidBodyHandle, Vec3, Vec3)> = Vec::new();
        for asm in self.asms.values() {
            let Some(b) = self.world.bodies.get(asm.body) else { continue };
            if !b.is_dynamic() || b.is_sleeping() {
                continue;
            }
            let g_scale = b.gravity_scale();
            if g_scale == 0.0 {
                continue;
            }
            let Some(st) = BodyState::of(b) else { continue };
            let body_pose = *b.position();
            let mut f_buoy = Vec3::ZERO;
            let mut t_buoy = Vec3::ZERO;
            let mut f_drag = Vec3::ZERO;
            let mut t_drag = Vec3::ZERO;
            let mut any_sub = false;

            for &part_ref in &asm.parts {
                let Some(pb) = self.parts.get(&part_ref) else { continue };
                if !pb.buoy.active || pb.buoy.volume <= 0.0 {
                    continue;
                }
                let p_xf = xform(&(body_pose * pb.local));
                let half = pb.buoy.size * 0.5;
                let rot = p_xf.rot;
                let ext = Vec3::new(
                    rot.x_axis.x.abs() * half.x + rot.y_axis.x.abs() * half.y + rot.z_axis.x.abs() * half.z,
                    rot.x_axis.y.abs() * half.x + rot.y_axis.y.abs() * half.y + rot.z_axis.y.abs() * half.z,
                    rot.x_axis.z.abs() * half.x + rot.y_axis.z.abs() * half.y + rot.z_axis.z.abs() * half.z,
                );
                let lo = p_xf.pos - ext;
                let hi = p_xf.pos + ext;
                if hi.x < t_lo.x || lo.x > t_hi.x || hi.y < t_lo.y || lo.y > t_hi.y || hi.z < t_lo.z || lo.z > t_hi.z {
                    continue;
                }

                // Subdivide the part's local box into ~2-stud sub-cells (capped
                // so huge parts stay fast while keeping smooth waterline & torque).
                let mut nx = (pb.buoy.size.x / 2.0).ceil().clamp(1.0, 8.0) as usize;
                let mut ny = (pb.buoy.size.y / 2.0).ceil().clamp(1.0, 8.0) as usize;
                let mut nz = (pb.buoy.size.z / 2.0).ceil().clamp(1.0, 8.0) as usize;
                while nx * ny * nz > 128 {
                    if nx >= ny && nx >= nz && nx > 1 {
                        nx -= 1;
                    } else if nz >= ny && nz > 1 {
                        nz -= 1;
                    } else if ny > 1 {
                        ny -= 1;
                    } else {
                        break;
                    }
                }
                let shape_inside = |u: f32, v: f32, w: f32| -> bool {
                    match pb.buoy.shape {
                        Shape::Block => true,
                        Shape::Ball => (2.0 * u) * (2.0 * u) + (2.0 * v) * (2.0 * v) + (2.0 * w) * (2.0 * w) <= 1.0,
                        Shape::Cylinder => (2.0 * v) * (2.0 * v) + (2.0 * w) * (2.0 * w) <= 1.0,
                        Shape::Wedge => v <= w,
                        Shape::CornerWedge => v <= u && v <= -w,
                    }
                };
                let mut inside_count = 0usize;
                if matches!(pb.buoy.shape, Shape::Block) {
                    inside_count = nx * ny * nz;
                } else {
                    for iy in 0..ny {
                        let v = (iy as f32 + 0.5) / ny as f32 - 0.5;
                        for iz in 0..nz {
                            let w = (iz as f32 + 0.5) / nz as f32 - 0.5;
                            for ix in 0..nx {
                                let u = (ix as f32 + 0.5) / nx as f32 - 0.5;
                                if shape_inside(u, v, w) {
                                    inside_count += 1;
                                }
                            }
                        }
                    }
                }
                let fallback_center = inside_count == 0;
                let cell_vol = if fallback_center {
                    pb.buoy.volume
                } else {
                    pb.buoy.volume / inside_count as f32
                };
                let dx = pb.buoy.size.x / nx as f32;
                let dy = pb.buoy.size.y / ny as f32;
                let dz = pb.buoy.size.z / nz as f32;
                let cell_half_h = if fallback_center {
                    ext.y
                } else {
                    0.5 * (rot.x_axis.y.abs() * dx + rot.y_axis.y.abs() * dy + rot.z_axis.y.abs() * dz)
                };
                let cell_area = (dx * dy + dy * dz + dz * dx) / 3.0;

                let mut sample_cell = |p_w: Vec3, vol: f32, half_h: f32, area: f32| {
                    let vx = (p_w.x / terrain::VOXEL).floor() as i32;
                    let vz = (p_w.z / terrain::VOXEL).floor() as i32;
                    let y0 = p_w.y - half_h;
                    let y1 = p_w.y + half_h;
                    let vy0 = (y0 / terrain::VOXEL).floor() as i32;
                    let vy1 = (y1 / terrain::VOXEL).floor() as i32;
                    let mut sub_h = 0.0f32;
                    for vy in vy0..=vy1 {
                        let occ = voxels.water(vx, vy, vz);
                        if occ > 0.0 {
                            let w_lo = vy as f32 * terrain::VOXEL;
                            let w_hi = if voxels.water(vx, vy + 1, vz) > 0.0 {
                                (vy + 1) as f32 * terrain::VOXEL
                            } else {
                                w_lo + occ * terrain::VOXEL
                            };
                            sub_h += (y1.min(w_hi) - y0.max(w_lo)).max(0.0);
                        }
                    }
                    if sub_h <= 0.0 {
                        return;
                    }
                    let sub_frac = if half_h > 1e-5 { (sub_h / (2.0 * half_h)).clamp(0.0, 1.0) } else { 1.0 };
                    let v_sub = vol * sub_frac;
                    if v_sub <= 0.0 {
                        return;
                    }
                    any_sub = true;
                    let r = p_w - st.com;
                    let fb = Vec3::Y * (rho_w * v_sub * g * g_scale);
                    f_buoy += fb;
                    t_buoy += r.cross(fb);

                    let v_pt = st.v + st.w.cross(r);
                    let speed = v_pt.length();
                    if speed > 1e-4 {
                        let fd = -v_pt * (rho_w * (WATER_DRAG_LIN * v_sub + WATER_DRAG_QUAD * area * sub_frac * speed));
                        f_drag += fd;
                        t_drag += r.cross(fd);
                    }
                };

                if fallback_center {
                    sample_cell(p_xf.pos, cell_vol, cell_half_h, (pb.buoy.size.x * pb.buoy.size.y + pb.buoy.size.y * pb.buoy.size.z + pb.buoy.size.z * pb.buoy.size.x) / 3.0);
                } else {
                    for iy in 0..ny {
                        let v = (iy as f32 + 0.5) / ny as f32 - 0.5;
                        for iz in 0..nz {
                            let w = (iz as f32 + 0.5) / nz as f32 - 0.5;
                            for ix in 0..nx {
                                let u = (ix as f32 + 0.5) / nx as f32 - 0.5;
                                if !shape_inside(u, v, w) {
                                    continue;
                                }
                                let p_w = p_xf.pos + rot * Vec3::new(u * pb.buoy.size.x, v * pb.buoy.size.y, w * pb.buoy.size.z);
                                sample_cell(p_w, cell_vol, cell_half_h, cell_area);
                            }
                        }
                    }
                }
            }

            if !any_sub {
                continue;
            }
            // Clamp explicit drag force/torque against momentum over dt_max so
            // thin planks or fast splashes cannot reverse velocity or oscillate.
            let p_lin = st.mass * st.v.length();
            let max_f_drag = 0.85 * p_lin / dt_max;
            let f_drag_len = f_drag.length();
            if f_drag_len > max_f_drag && f_drag_len > 1e-6 {
                f_drag *= max_f_drag / f_drag_len;
            }
            let l_ang = (st.inertia * st.w).length();
            let max_t_drag = 0.85 * l_ang / dt_max;
            let t_drag_len = t_drag.length();
            if t_drag_len > max_t_drag && t_drag_len > 1e-6 {
                t_drag *= max_t_drag / t_drag_len;
            }
            let f_total = f_buoy + f_drag;
            let t_total = t_buoy + t_drag;
            if f_total.is_finite() && t_total.is_finite() {
                pushes.push((asm.body, f_total, t_total));
            }
        }

        for (body, f, t) in pushes {
            if let Some(b) = self.world.bodies.get_mut(body) {
                b.add_force(rv(f), false);
                b.add_torque(rv(t), false);
                self.pushed.insert(body);
            }
        }
    }

    /// Aerodynamic drag & wind pressure forces (`Workspace.FluidForces == Enabled`,
    /// `Workspace.AirDensity`, `Workspace.GlobalWind`, `BasePart.EnableFluidForces`).
    /// Single-branch no-op when `FluidForces` is off.
    fn apply_aerodynamics(&mut self, h: f32) {
        if !self.fluid_forces || self.air_density <= 0.0 || self.asms.is_empty() {
            return;
        }
        let base_rho = self.air_density;
        let wind = self.global_wind;
        let has_wind = wind.length_squared() > 1e-8;
        let dt_max = (if self.studio.is_some() { 4.0 * h } else { h }).max(1.0 / 60.0);

        let mut pushes: Vec<(rp::RigidBodyHandle, Vec3, Vec3, bool)> = Vec::new();
        for asm in self.asms.values() {
            let Some(b) = self.world.bodies.get(asm.body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            if b.is_sleeping() && !has_wind {
                continue;
            }
            let Some(st) = BodyState::of(b) else { continue };
            if !has_wind && st.v.length_squared() < 1e-6 && st.w.length_squared() < 1e-6 {
                continue;
            }
            let body_pose = *b.position();
            let mut f_total = Vec3::ZERO;
            let mut t_total = Vec3::ZERO;
            let mut max_v_rel_sq = 0.0f32;
            for &part_ref in &asm.parts {
                let Some(pb) = self.parts.get(&part_ref) else { continue };
                if !pb.buoy.aero || pb.buoy.size == Vec3::ZERO {
                    continue;
                }
                let p_xf = xform(&(body_pose * pb.local));
                let rho = mech::air_density_at(base_rho, p_xf.pos.y);
                if rho <= 0.0 {
                    continue;
                }
                let r = p_xf.pos - st.com;
                let v_part = st.v + st.w.cross(r);
                let v_wind = if has_wind { wind * mech::wind_scale_at(p_xf.pos.y) } else { Vec3::ZERO };
                let v_rel = v_part - v_wind;
                let vr2 = v_rel.length_squared();
                if vr2 < 1e-8 && st.w.length_squared() < 1e-8 {
                    continue;
                }
                max_v_rel_sq = max_v_rel_sq.max(vr2);
                let (fp, tp) = mech::fluid_box_force(pb.buoy.size, p_xf.rot, v_rel, st.w, rho);
                f_total += fp;
                t_total += tp + r.cross(fp);
            }
            let f_len = f_total.length();
            let t_len = t_total.length();
            if f_len <= 1e-6 && t_len <= 1e-6 {
                continue;
            }
            // Stability clamp against relative-velocity momentum over dt_max so light panels
            // cannot reverse or oscillate under explicit integration.
            if max_v_rel_sq > 0.0 && st.mass > 0.0 {
                let max_f = 0.5 * st.mass * max_v_rel_sq.sqrt() / dt_max;
                if f_len > max_f {
                    let s = max_f / f_len;
                    f_total *= s;
                    t_total *= s;
                }
            }
            let wake = b.is_sleeping() && f_total.length() > st.mass * 0.05;
            if f_total.is_finite() && t_total.is_finite() && (!b.is_sleeping() || wake) {
                pushes.push((asm.body, f_total, t_total, wake));
            }
        }
        for (body, f, t, wake) in pushes {
            if let Some(b) = self.world.bodies.get_mut(body) {
                b.add_force(rv(f), wake);
                b.add_torque(rv(t), wake);
                self.pushed.insert(body);
            }
            if wake {
                if let Some(sv) = self.studio.as_mut() {
                    let (idx, gen) = body.into_raw_parts();
                    if let Some(p) = sv.bodies.persist.get_mut(idx as usize).filter(|p| p.live && p.generation == gen) {
                        p.sleep.poked = true;
                    }
                }
            }
        }
    }

    /// A script set a part's CFrame: move its collider, or its whole assembly.
    fn teleport(&mut self, r: Ref, xf: &Xform) {
        let Some(pb) = self.parts.get(&r) else { return };
        let target = pose(xf);
        match pb.asm.and_then(|id| self.asms.get(&id)) {
            None => {
                // Fixed collider: keep the shape's own turn (cylinders).
                // A pose within `follower_eps` of where the collider is isn't
                // set again: setting it flags the collider modified (a
                // broad-phase leaf update every step). Place B's client moves
                // ~850 far-off NPC limbs by 0.0001–0.03 studs every frame.
                // Compared against the collider itself, so a slow real move
                // still lands once it passes the tolerance.
                let shape_offset = self.shape_offset(pb.collider);
                let (ep, er) = self.follower_eps;
                if let Some(c) = self.world.colliders.get(pb.collider) {
                    let want = target * shape_offset;
                    let cur = *c.position();
                    let same = cur == want
                        || ((cur.translation - want.translation).length_squared() < ep * ep
                            && cur.rotation.dot(want.rotation).abs() > 1.0 - er);
                    if !same {
                        self.world.colliders.get_mut(pb.collider).unwrap().set_position(want);
                        if let Some(sv) = self.studio.as_mut() {
                            sv.support_changed(pb.collider);
                        }
                    }
                }
            }
            Some(a) => {
                let body_pose = target * pb.local.inverse();
                let body = a.body;
                let asm_id = pb.asm;
                if let Some(b) = self.world.bodies.get(body) {
                    let cur = xform(b.position());
                    let want = xform(&body_pose);
                    if (cur.pos - want.pos).length() > 1e-4 || !cur.rot.abs_diff_eq(want.rot, 1e-4)
                    {
                        self.world.bodies.get_mut(body).unwrap().set_position(body_pose, true);
                        if let Some(a) = asm_id.and_then(|id| self.asms.get_mut(&id)) {
                            a.last_published = None;
                        }
                    }
                }
            }
        }
    }

    /// The cylinder's turn inside its part (identity for other shapes).
    fn shape_offset(&self, c: rp::ColliderHandle) -> rp::Pose {
        let Some(col) = self.world.colliders.get(c) else {
            return rp::Pose::IDENTITY;
        };
        if let Some(o) = self.union_offsets.get(&c) {
            *o
        } else if col.shape().as_cylinder().is_some() || col.shape().as_round_cylinder().is_some() {
            rp::Pose::from_parts(
                rp::Vector::ZERO,
                rp::Rotation::from_rotation_z(-std::f32::consts::FRAC_PI_2),
            )
        } else {
            rp::Pose::IDENTITY
        }
    }

    fn body_of(&self, r: Ref) -> Option<rp::RigidBodyHandle> {
        let Some(pb) = self.parts.get(&r) else {
            return self.link.body_of(r).or_else(|| self.humanoid_body_of(r));
        };
        let id = pb.asm?;
        self.asms.get(&id).map(|a| a.body)
    }

    /// Harness (--solver-ticks RUSTUDIO_SOLVER_REPLAY): puts a part's body exactly at
    /// a recorded pose and velocity (no teleport tolerance).
    pub fn harness_set_state(&mut self, r: Ref, xf: &Xform, v: Vec3, w: Vec3) {
        let Some(pb) = self.parts.get(&r) else { return };
        let Some(a) = pb.asm.and_then(|id| self.asms.get(&id)) else { return };
        let body_pose = pose(xf) * pb.local.inverse();
        if let Some(b) = self.world.bodies.get_mut(a.body) {
            b.set_position(body_pose, true);
            b.set_linvel(rv(v), true);
            b.set_angvel(rv(w), true);
        }
    }

    pub fn set_velocity(&mut self, r: Ref, v: Vec3) {
        // A part made this frame has no body until the next sync.
        if !self.parts.contains_key(&r) && !self.hums.of_part.contains_key(&r) {
            self.pending_vel.insert(r, (v, 30));
            return;
        }
        if let Some(body) = self.body_of(r) {
            if let Some(b) = self.world.bodies.get_mut(body) {
                if b.is_dynamic() {
                    b.set_linvel(rv(v), true);
                    return;
                }
            }
        }
        // Anchored: kept for what stands on it (a conveyor).
        self.anchored_vel.insert(r, v);
    }

    /// The loose bodies the given assembly roots are in (the parts a player owns:
    /// SetNetworkOwner(player) on their roots).
    pub fn owned_bodies(&self, roots: &[Ref]) -> HashSet<rp::RigidBodyHandle> {
        roots
            .iter()
            .filter_map(|r| self.body_of(*r))
            .filter(|b| self.world.bodies.get(*b).is_some_and(|b| b.is_dynamic()))
            .collect()
    }

    /// Whether part `r` moves with one of `bodies`.
    pub fn in_bodies(&self, r: Ref, bodies: &HashSet<rp::RigidBodyHandle>) -> bool {
        !bodies.is_empty() && self.parts.contains_key(&r) && self.body_of(r).is_some_and(|b| bodies.contains(&b))
    }

    /// AssemblyAngularVelocity written (`add` = false) or changed by `w` (an angular
    /// impulse's share, `add` = true) on a loose part's assembly.
    pub fn set_spin(&mut self, r: Ref, w: Vec3, add: bool) {
        if !w.is_finite() {
            return;
        }
        if let Some(b) = self.body_of(r).and_then(|body| self.world.bodies.get_mut(body)) {
            if b.is_dynamic() {
                let w = if add { gv(b.angvel()) + w } else { w };
                b.set_angvel(rv(w), true);
            }
        }
    }

    /// Queue an Explosion linear impulse (applied at `at`) plus angular torque
    /// impulse on `r`, applied right after `apply_joints` so parts just freed
    /// by `BreakJoints` already have dynamic bodies.
    pub fn queue_explosion_impulse(&mut self, r: Ref, linear: Vec3, at: Vec3, angular: Vec3) {
        if !linear.is_finite() || !at.is_finite() || !angular.is_finite() {
            return;
        }
        self.pending_explosion_impulses.push((r, linear, at, angular, 30));
    }

    /// RUSTUDIO_TICK_DUMP=FILE (checks/humanoid-physics/ticks/solver, character
    /// scenes in Play): once Workspace.StepLab holds a child named "Tick0", every
    /// world tick appends `tick name` + the 18 columns of --solver-ticks for the
    /// parts named in RUSTUDIO_TICK_TRACK (comma-separated, searched under
    /// StepLab), positions relative to RUSTUDIO_TICK_ORIGIN (default 3000,500,3000).
    /// Only the world that first sees Tick0 with a moving tracked part dumps.
    fn dump_tick(&self, doc: &Document) {
        use std::io::Write;
        struct Dump {
            out: std::io::BufWriter<std::fs::File>,
            owner: usize,
            start: u64,
            names: Vec<String>,
            origin: [f64; 3],
        }
        static DUMP: Mutex<Option<Dump>> = Mutex::new(None);
        // (The server's world: the client's records `fresh` and holds only what
        // is near its own bodies.)
        if self.fresh.is_some() {
            return;
        }
        let me = self as *const Self as usize;
        let mut g = DUMP.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|d| d.owner != me) {
            return;
        }
        let Some(ws) = doc.workspace() else { return };
        let Some(lab) = doc.find_named(ws, "StepLab") else { return };
        if g.is_none() {
            if doc.find_named(lab, "Tick0").is_none() {
                return;
            }
            let names: Vec<String> = std::env::var("RUSTUDIO_TICK_TRACK").unwrap_or_default().split(',').filter(|n| !n.is_empty()).map(String::from).collect();
            let moving = names.iter().filter_map(|n| find_path(doc, lab, n)).any(|r| self.part_motion(r).is_some());
            let Ok(f) = std::fs::File::create(std::env::var("RUSTUDIO_TICK_DUMP").unwrap_or_default()) else { return };
            if !moving {
                return;
            }
            let o: Vec<f64> = std::env::var("RUSTUDIO_TICK_ORIGIN").unwrap_or_else(|_| "3000,500,3000".into()).split(',').filter_map(|x| x.parse().ok()).collect();
            let mut out = std::io::BufWriter::new(f);
            writeln!(out, "# engine rustudio-play solver {} start step {}", crate::solver::kind().name(), self.steps).ok();
            *g = Some(Dump { out, owner: me, start: self.steps, names, origin: [o[0], o[1], o[2]] });
        }
        let Some(d) = g.as_mut() else { return };
        let t = self.steps - d.start;
        for n in &d.names {
            let Some(r) = find_path(doc, lab, n) else { continue };
            let xf = match self.humanoid_part_xform(r) {
                Some(x) => x,
                None => {
                    let Some(pb) = self.parts.get(&r) else { continue };
                    let Some(b) = pb.asm.and_then(|a| self.asms.get(&a)).and_then(|a| self.world.bodies.get(a.body)) else { continue };
                    xform(&(*b.position() * pb.local))
                }
            };
            let (v, w) = self.part_motion(r).unwrap_or((Vec3::ZERO, Vec3::ZERO));
            let m = xf.rot;
            writeln!(
                d.out,
                "{t} {n} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e}",
                xf.pos.x as f64 - d.origin[0], xf.pos.y as f64 - d.origin[1], xf.pos.z as f64 - d.origin[2],
                m.x_axis.x, m.y_axis.x, m.z_axis.x, m.x_axis.y, m.y_axis.y, m.z_axis.y, m.x_axis.z, m.y_axis.z, m.z_axis.z,
                v.x, v.y, v.z, w.x, w.y, w.z
            )
            .ok();
        }
        d.out.flush().ok();
    }

    /// The velocities of the body a part rides on: (centre-of-mass linear,
    /// angular), as Studio's AssemblyLinearVelocity / AssemblyAngularVelocity.
    /// None for a fixed part. (checks/humanoid-physics/ticks/solver)
    pub fn part_motion(&self, r: Ref) -> Option<(Vec3, Vec3)> {
        let b = self.world.bodies.get(self.body_of(r)?)?;
        b.is_dynamic_or_kinematic().then(|| (gv(b.linvel()), gv(b.angvel())))
    }

    /// Sets the angular velocity of the body a part rides on.
    pub fn set_angular_velocity(&mut self, r: Ref, w: Vec3) {
        if let Some(body) = self.body_of(r) {
            if let Some(b) = self.world.bodies.get_mut(body) {
                if b.is_dynamic() {
                    b.set_angvel(rv(w), true);
                }
            }
        }
    }

    /// Linear velocities of the parts on moving assemblies.
    pub fn velocities(&self) -> rustc_hash::FxHashMap<Ref, Vec3> {
        let mut out = HashMap::default();
        for a in self.asms.values() {
            let Some(b) = self.world.bodies.get(a.body) else {
                continue;
            };
            if b.is_sleeping() {
                continue;
            }
            let v = gv(b.linvel());
            if v == Vec3::ZERO {
                continue;
            }
            for r in &a.parts {
                out.insert(*r, v);
            }
        }
        for h in self.hums.by_model.values() {
            let Some(b) = self.world.bodies.get(h.body) else {
                continue;
            };
            let v = gv(b.linvel());
            if v == Vec3::ZERO {
                continue;
            }
            for p in &h.parts {
                out.insert(p.part, v);
            }
        }
        out
    }

    /// rapier's own per-stage timings of the last step (ms), plus how many
    /// movers and terrain triangles the world holds.
    pub fn stage_times(&self) -> String {
        let c = &self.world.physics_pipeline.counters;
        format!(
            "collision {:.2} islands {:.2} solver {:.2} ccd {:.2} total {:.2} movers {} terrain_tris {}",
            c.collision_detection_time_ms(),
            c.island_construction_time_ms(),
            c.solver_time_ms(),
            c.ccd_time_ms(),
            c.step_time_ms(),
            self.mover_count(),
            self.terrain_triangles()
        )
    }

    /// Dynamic assemblies that are awake right now.
    pub fn awake(&self) -> usize {
        self.asms
            .values()
            .filter(|a| {
                self.world
                    .bodies
                    .get(a.body)
                    .is_some_and(|b| !b.is_sleeping())
            })
            .count()
    }

    /// A few awake assemblies: (first part, position, velocity, part count).
    pub fn awake_sample(&self, n: usize) -> Vec<(Ref, Vec3, Vec3, usize)> {
        self.asms
            .values()
            .filter_map(|a| {
                let b = self.world.bodies.get(a.body)?;
                (!b.is_sleeping()).then(|| {
                    (
                        a.parts[0],
                        gv(b.translation()),
                        gv(b.linvel()),
                        a.parts.len(),
                    )
                })
            })
            .take(n)
            .collect()
    }

    /// How many dynamic assemblies and fixed colliders exist.
    pub fn counts(&self) -> (usize, usize) {
        (
            self.asms.len(),
            self.parts.values().filter(|p| p.asm.is_none()).count(),
        )
    }

    /// Workspace.Gravity as it is now. Roblox applies a script's change at
    /// once (Place A sets 64 = the source game's 800 units/s² from Server/Main after Play has
    /// started); read only at `new`, the change never reached the solver or
    /// the Humanoid, which then fell at the place's 196.2.
    /// Whether frames carry wall time (Play) rather than a fixed step: only then does the
    /// environmental throttle adapt its level to the cost (throttle.rs).
    pub fn set_realtime(&mut self, on: bool) {
        self.realtime = on;
    }

    /// Fixed simulation: every `step` / `start_frame` is a whole simulation
    /// frame of exactly dt × PHYSICS_HZ world ticks (4 at 1/60 s).
    pub fn set_fixed_step(&mut self, on: bool) {
        self.fixed_step = on;
    }

    pub fn sync_gravity(&mut self, doc: &Document) {
        let ws = doc.workspace();
        let g = ws
            .and_then(|w| f32_of(doc.prop(w, "Gravity")))
            .unwrap_or(mech::GRAVITY);
        if g.is_finite() && g != self.gravity {
            self.gravity = g;
            self.world.gravity = rp::Vector::new(0.0, -g, 0.0);
        }
        let h = ws.and_then(|w| f32_of(doc.prop(w, "FallenPartsDestroyHeight"))).unwrap_or(mech::FALLEN_PARTS_HEIGHT);
        // Studio clamps the property to -50 000 (it cannot be set lower).
        self.fallen_height = if h.is_finite() { h.max(-50_000.0) } else { mech::FALLEN_PARTS_HEIGHT };
        self.fluid_forces = ws
            .and_then(|w| enum_u32(doc.prop(w, "FluidForces")))
            == Some(1);
        let rho = ws
            .and_then(|w| f32_of(doc.prop(w, "AirDensity")))
            .unwrap_or(mech::AIR_DENSITY_DEFAULT);
        self.air_density = if rho.is_finite() { rho.max(0.0) } else { mech::AIR_DENSITY_DEFAULT };
        self.global_wind = ws
            .and_then(|w| match doc.prop(w, "GlobalWind") {
                Some(Variant::Vector3(v)) if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() => {
                    Some(Vec3::new(v.x, v.y, v.z))
                }
                _ => None,
            })
            .unwrap_or(Vec3::ZERO);
    }

    /// Advances the simulation in fixed steps and writes moved parts' CFrames
    /// back into the document.
    /// The parts something hears touches of (a Touched / TouchEnded / … connection on
    /// the part, or Humanoid.Touched on its character): the others' colliders go quiet.
    pub fn set_touch_interest(&mut self, parts: rustc_hash::FxHashSet<Ref>) {
        if self.touch_parts.as_ref() != Some(&parts) {
            self.touch_parts = Some(parts);
            self.touch_refresh = true;
        }
    }

    fn register_collider(&mut self, handle: rp::ColliderHandle, part: Ref) {
        self.by_collider.insert(handle, part);
        // Insert into the query broad phase immediately so floor raycasts see
        // newly added ground before the next world step (a map regen's fresh
        // ground unseen for a frame let the character fall).
        if self.query_live {
            let world = &mut self.world;
            if let Some(collider) = world.colliders.get(handle) {
                let aabb = collider.compute_broad_phase_aabb(&world.integration_parameters, &world.bodies);
                world.broad_phase.set_aabb(&world.integration_parameters, handle, aabb);
            }
        }
        if self.touch_parts.is_some() && !self.touch_refresh {
            self.touch_pending.push(handle);
        }
    }

    /// Studio tests a part's overlaps only when it has a TouchTransmitter (a script
    /// connected to its touch events): an NPC's 1271 CanCollide=false limbs and
    /// accessories in the NPC test place have none (204 weapon Handles do), and overlap tests
    /// of such pairs were most of rustudio's collision step. A sensor pair between two
    /// parts nobody hears is never made (rapier `touch_quiet`); it would only have
    /// fired events with no listener. Contact pairs are unaffected.
    fn apply_touch_quiet(&mut self) {
        let Some(set) = &self.touch_parts else { return };
        let colliders = &mut self.world.colliders;
        let mut update = |c, r| {
            let quiet = !set.contains(&r);
            if colliders.get(c).is_some_and(|co| co.touch_quiet() != quiet) {
                colliders.get_mut(c).unwrap().set_touch_quiet(quiet);
            }
        };
        if std::mem::take(&mut self.touch_refresh) {
            rustudio_core::bench::add("ph_touch_refresh", 0.0, self.by_collider.len() as u64);
            for (&c, &r) in &self.by_collider {
                update(c, r);
            }
            self.touch_pending.clear();
        } else {
            for c in self.touch_pending.drain(..) {
                if let Some(&r) = self.by_collider.get(&c) {
                    update(c, r);
                }
            }
        }
    }

    pub fn step(&mut self, doc: &mut Document, dt: f32) -> StepResult {
        let solve = rustudio_core::bench::scope("physics_solve");
        let frame = self.prepare_frame(doc, dt);
        if frame.stepped {
            if let Some(pool) = self.step_pool() {
                let start = rustudio_core::time::Instant::now();
                let sections = pool.install(|| self.measure_batch(Some(doc), &frame));
                rustudio_core::bench::add("physics_join_wall", start.elapsed().as_secs_f64() * 1000.0, 1);
                for (name, work, calls) in sections {
                    rustudio_core::bench::add(name, work, calls);
                }
            } else {
                with_inline_pool(|pool| match pool {
                    Some(pool) => pool.install(|| self.advance_world(Some(doc), &frame)),
                    None => self.advance_world(Some(doc), &frame),
                });
            }
        }
        drop(solve);
        self.finish_frame(doc, frame)
    }

    /// Start a worker-owned step when all per-tick inputs are already held
    /// by the solver. Legacy movers and tick dumps can read the live DOM.
    pub fn start_frame(
        mut self: Box<Self>,
        doc: &mut Document,
        dt: f32,
    ) -> Result<PhysicsJob, Box<Self>> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (doc, dt);
            return Err(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
        static PIPELINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *PIPELINE.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_PIPELINE").as_deref() != Ok("0"));
        if !enabled || self.studio.is_none() || !self.hums.foreign.is_empty() || tick_dump_on() {
            return Err(self);
        }
        // A networked client (`all_external`: it simulates its character and what
        // the server gave it) steps every frame's world as a job, small or not, so a
        // long batch (a building's falling parts, a map regen) runs beside the
        // gameplay thread's scripts, replication and RenderStepped instead of in
        // their way. Studio's PhysicsJob is one of the DataModel's jobs, here it is
        // one frame behind (docs/MECHANICS.md "Frame budgets").
        let pool = self.step_pool().or_else(|| if self.all_external { step_thread() } else { None });
        let Some(pool) = pool else { return Err(self) };
        let _solve = rustudio_core::bench::scope("physics_solve");
        let frame = self.prepare_frame(doc, dt);
        self.hurry.store(false, std::sync::atomic::Ordering::Relaxed);
        let hurry = self.hurry.clone();
        self.progress.store(0, std::sync::atomic::Ordering::Relaxed);
        let progress = self.progress.clone();
        let mut planned = 0;
        if frame.stepped {
            let mut a = self.accum;
            while planned < frame.max_steps && a > frame.due {
                a -= frame.h;
                planned += 1;
            }
        }
        let (full_ms, hurried_ms) = (self.tick_full_ms, self.tick_hurried_ms);
        let (send, result) = std::sync::mpsc::sync_channel(1);
        pool.spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let sections = self.measure_batch(None, &frame);
                (self, frame, sections)
            }));
            let _ = send.send(result);
        });
        Ok(PhysicsJob { result, hurry, progress, planned: planned as u32, full_ms, hurried_ms })
        }
    }

    fn measure_batch(&mut self, doc: Option<&Document>, frame: &PhysicsFrame) -> Vec<(&'static str, f64, u64)> {
        let start = rustudio_core::time::Instant::now();
        let before = self.steps;
        {
            let _worker = rustudio_core::bench::scope("physics_solve_worker");
            if frame.stepped {
                self.advance_world(doc, frame);
            }
        }
        let ticks = self.steps - before;
        if doc.is_none() {
            rustudio_core::bench::add("physics_batch_ticks", 0.0, ticks);
            if ticks >= frame.max_steps as u64 {
                rustudio_core::bench::add("physics_batch_tick_cap", 0.0, 1);
            }
            if let Some(solver) = &self.studio {
                rustudio_core::bench::add("physics_batch_awake", 0.0, u64::from(solver.stats.awake));
                rustudio_core::bench::add("physics_batch_largest_island", 0.0, u64::from(solver.stats.largest_island));
            }
        }
        rustudio_core::bench::add("physics_batch_wall", start.elapsed().as_secs_f64() * 1000.0, 1);
        rustudio_core::bench::take_sections()
    }

    fn prepare_frame(&mut self, doc: &mut Document, dt: f32) -> PhysicsFrame {
        self.sync_terrain_colliders();
        self.apply_touch_quiet();
        self.sync_gravity(doc);
        self.take_script_impulses(doc.id);
        for (r, (v, left)) in std::mem::take(&mut self.pending_vel) {
            if self.parts.contains_key(&r) {
                self.set_velocity(r, v);
            } else if left > 0 {
                self.pending_vel.insert(r, (v, left - 1));
            }
        }
        self.throttle.mode = doc
            .workspace()
            .and_then(|w| match doc.prop(w, "PhysicsEnvironmentalThrottle") {
                Some(Variant::Enum(e)) => Some(crate::throttle::Mode::from_value(e.to_u32())),
                _ => None,
            })
            .unwrap_or_default();
        // Harness: RUSTUDIO_PHYSICS_ENV_THROTTLE=<enum value> overrides the property
        // (it is not scriptable; 2 = Always measures Humanoid-only ticks).
        static FORCE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        if let Some(v) = *FORCE.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_ENV_THROTTLE").ok().and_then(|v| v.parse().ok())) {
            self.throttle.mode = crate::throttle::Mode::from_value(v);
        }
        let h = 1.0 / step_rate().0;
        // Studio's cyclic executive caps this frame and remembers less
        // than four steps for the next. The worker and inline paths use
        // the same frame budget, including the opening fractional tick.
        let mut max_steps = self.throttle.max_world_steps();
        let wanted = self.accum + dt.max(0.0);
        self.accum = wanted.min(h * (max_steps as f32 + mech::PHYSICS_CARRY_MAX_STEPS));
        let mut owed = ((wanted - self.accum) * 60.0) as u32;
        if self.fixed_step {
            // A simulation frame is its whole ticks, no more and no fewer:
            // nothing carried in from the last frame, no partly covered
            // tick run early (fixed simulation; Rustudio keeps 240 Hz ticks,
            // so a 1/60 s frame is four).
            let ticks = (dt.max(0.0) / h).round() as usize;
            self.accum = ticks as f32 * h;
            max_steps = max_steps.max(ticks);
            owed = 0;
        }
        let jsc = rustudio_core::bench::scope("ph_joints");
        // (Taken before apply_joints: what they name drops its kept reads.)
        let joint_marks = self.studio.is_some().then(|| self.journal.take_joints(doc));
        if let Some(marks) = &joint_marks {
            self.joint_reads.forget(marks);
        }
        {
            let _a = rustudio_core::bench::scope("pj_apply_joints");
            self.apply_joints(doc);
        }
        if !self.pending_explosion_impulses.is_empty() {
            let queued = std::mem::take(&mut self.pending_explosion_impulses);
            for (r, linear, at, angular, left) in queued {
                if !self.parts.contains_key(&r) && !self.hums.of_part.contains_key(&r) {
                    if left > 0 {
                        self.pending_explosion_impulses.push((r, linear, at, angular, left - 1));
                    }
                    continue;
                }
                if let Some(b) = self.body_of(r).and_then(|body| self.world.bodies.get_mut(body)) {
                    if b.is_dynamic() {
                        if linear != Vec3::ZERO {
                            b.apply_impulse_at_point(rv(linear), rv(at), true);
                        }
                        if angular != Vec3::ZERO {
                            b.apply_torque_impulse(rv(angular), true);
                        }
                    }
                }
            }
        }
        {
            let _r = rustudio_core::bench::scope("pj_prune_ropes");
            self.prune_ropes(doc);
        }
        {
            let _c = rustudio_core::bench::scope("pj_studio_constraints");
            if let Some(marks) = joint_marks {
                self.studio_constraints(doc, marks);
            }
        }
        drop(jsc);
        // The world steps until it has caught up with the frame's time: a
        // tick that only part of the frame's time covers still runs now (the
        // next frame then owes less). Studio 0.747 at 60 fps: a frame a
        // little long runs 5 ticks (PostSimulation dt 0.0208) and the next
        // 3 (0.0125), never the short one first
        // (checks/humanoid-physics/feel/traces/studio.log). Waiting for whole
        // ticks instead ran 3 then 5, and a character walking at the
        // arbiter's level 2 then showed 1 and 3 solves where Studio shows 2
        // and 2.
        let due = h * 1e-3;
        let stepped = self.accum > due;
        self.snapshot_controllers_and_sensors(doc);
        self.hums.frame_start = true;
        PhysicsFrame { doc_id: doc.id, journal_pos: doc.journal_end(), h, max_steps, due, stepped, owed, adaptive: self.realtime }
    }

    /// Publish the completed step on the main thread before post-simulation scripts.
    pub fn finish_frame(&mut self, doc: &mut Document, frame: PhysicsFrame) -> StepResult {
        debug_assert_eq!(doc.id, frame.doc_id);
        let mut out = StepResult::default();
        if frame.stepped {
            // Stats.ContactsCount: collider pairs touching after the frame's
            // last step (read between frames; counting after every world
            // step only overwrote it).
            let external = self.studio.as_ref().map_or(0, |sv| sv.external_touching());
            rustudio_core::bench::perf::set_contacts(doc.id, self.world.narrow_phase.contact_pairs().filter(|p| p.has_any_active_contact()).count() + external);
        }
        self.mover_events(doc);
        self.publish_live(doc.id);
        let events: Vec<_> =
            std::mem::take(&mut *self.collector.0.lock().unwrap_or_else(|e| e.into_inner()));
        for (a, b, started) in events {
            if let (Some(ra), Some(rb)) = (self.by_collider.get(&a), self.by_collider.get(&b)) {
                out.touches.push((*ra, *rb, started));
            }
        }
        let cframe = ustr("CFrame");
        // UI and plugin edits can arrive while a step is running. Keep them
        // for the next sync and give them precedence over that step's poses.
        let edits = doc.marks_since(frame.journal_pos).map(<[_]>::to_vec);
        let Some(edits) = edits else { return out };
        // (Sets, not a scan of every edit for every part of every assembly:
        // A large test place has ~700 awake assemblies against a frame's edits.)
        let mut edited: rustc_hash::FxHashSet<Ref> = Default::default();
        let mut edited_trees: rustc_hash::FxHashSet<Ref> = Default::default();
        for mark in &edits {
            match *mark {
                doc::Mark::Prop(part, _) => edited.insert(part),
                doc::Mark::Tree(root) => edited_trees.insert(root),
            };
        }
        let touched = |r: Ref| {
            if edited.contains(&r) || edited_trees.contains(&r) {
                return true;
            }
            if edited_trees.is_empty() {
                return false;
            }
            let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
            while let Some(p) = cur.filter(|p| p.is_some()) {
                if edited_trees.contains(&p) {
                    return true;
                }
                cur = doc.dom.get_by_ref(p).map(|i| i.parent());
            }
            false
        };
        let skip: rustc_hash::FxHashSet<rp::RigidBodyHandle> = if edits.is_empty() {
            Default::default()
        } else {
            self.asms
                .values()
                .filter(|a| self.world.bodies.get(a.body).is_some_and(|b| !b.is_sleeping()))
                .filter(|a| a.parts.iter().any(|r| touched(*r)))
                .map(|a| a.body)
                .collect()
        };
        drop(touched);
        let mut same = 0u64;
        for a in self.asms.values_mut() {
            let Some(b) = self.world.bodies.get(a.body) else {
                continue;
            };
            if b.is_sleeping() {
                continue;
            }
            if skip.contains(&a.body) {
                a.last_published = None;
                continue;
            }
            let body_pose = *b.position();
            let body_rot = Quat::from_xyzw(body_pose.rotation.x, body_pose.rotation.y, body_pose.rotation.z, body_pose.rotation.w);
            // Between two solves of its level the assembly shows the pose that
            // far along its last solve (Roblox's interpolateAfterPhysics,
            // solver `shown_pose`); the world steps on from the body's own.
            let shown = self.studio.as_ref().and_then(|sv| sv.shown_pose(a.body, gv(body_pose.translation), body_rot));
            // Studio solver with the kept matrix: the part CFrame is the body's own R
            // (Studio copies it), not rapier's quaternion.
            let kept = match shown {
                Some((pos, rot)) => Some((Mat3::from_quat(rot), pos)),
                None => self.studio.as_ref().and_then(|sv| sv.body_matrix(a.body, gv(body_pose.translation), body_rot)).map(|m| (m, gv(body_pose.translation))),
            };
            let (pub_t, pub_r, pub_m) = match kept {
                Some((m, origin)) => (
                    [origin.x.to_bits(), origin.y.to_bits(), origin.z.to_bits()],
                    [0u32; 4],
                    Some(m.to_cols_array().map(f32::to_bits)),
                ),
                None => (
                    [
                        body_pose.translation.x.to_bits(),
                        body_pose.translation.y.to_bits(),
                        body_pose.translation.z.to_bits(),
                    ],
                    [
                        body_pose.rotation.x.to_bits(),
                        body_pose.rotation.y.to_bits(),
                        body_pose.rotation.z.to_bits(),
                        body_pose.rotation.w.to_bits(),
                    ],
                    None,
                ),
            };
            let pose_key: PublishedPose = (pub_t, pub_r, pub_m);
            if a.last_published == Some(pose_key) {
                same += a.parts.len() as u64;
                continue;
            }
            let mut any_fallen = false;
            for r in &a.parts {
                let Some(pb) = self.parts.get(r) else {
                    continue;
                };
                let xf = match kept {
                    Some((m, origin)) => {
                        let lr = Mat3::from_quat(Quat::from_xyzw(pb.local.rotation.x, pb.local.rotation.y, pb.local.rotation.z, pb.local.rotation.w));
                        Xform { pos: m * gv(pb.local.translation) + origin, rot: if pb.local.rotation == rp::Rotation::IDENTITY { m } else { m * lr } }
                    }
                    None => xform(&(body_pose * pb.local)),
                };
                if xf.pos.y < self.fallen_height {
                    out.fallen.push(*r);
                    any_fallen = true;
                }
                // An awake assembly between its solve ticks (or held by the
                // throttle) publishes the CFrame its parts already have: the
                // value, the journal, and replication stay as they are.
                let changed = match doc.dom.get_by_ref_mut(*r) {
                    Some(inst) => {
                        let cf = xf.to_cframe();
                        if matches!(inst.properties.get(&cframe), Some(Variant::CFrame(old)) if same_bits(old, &cf)) {
                            false
                        } else {
                            inst.properties.insert(cframe, Variant::CFrame(cf));
                            true
                        }
                    }
                    None => true,
                };
                if changed {
                    doc.mark_prop(*r, cframe);
                    out.moved.push((*r, xf));
                } else {
                    same += 1;
                }
            }
            if !any_fallen {
                a.last_published = Some(pose_key);
            }
        }
        rustudio_core::bench::add("ph_publish_unchanged", 0.0, same);
        // Our own CFrame writes aren't news to us (even when concurrent edits
        // landed during the async job: otherwise an adaptive body's
        // interpolated shown_pose would be read back as a script teleport on
        // the next sync).
        if !out.moved.is_empty() {
            if let doc::Marks::Some(rest) = self.journal.take_main(doc) {
                let published: Option<rustc_hash::FxHashSet<Ref>> = (!edits.is_empty())
                    .then(|| out.moved.iter().map(|(r, _)| *r).collect());
                for m in rest {
                    if matches!(m, doc::Mark::Prop(r, n) if n == cframe && published.as_ref().is_none_or(|p| p.contains(&r))) {
                        continue;
                    }
                    // Keep anything else for the next sync.
                    match m {
                        doc::Mark::Prop(r, _) | doc::Mark::Tree(r) => {
                            self.queued.insert(r);
                        }
                    }
                }
            }
        }
        out
    }

    /// Wakes the assembly a part belongs to (if it has one).
    fn wake_part(&mut self, r: Ref) {
        if let Some(body) = self.body_of(r) {
            if let Some(b) = self.world.bodies.get_mut(body) {
                b.wake_up(true);
            }
            if let Some(sv) = self.studio.as_mut() {
                sv.property_wake(body);
            }
        }
    }

    fn advance_world(&mut self, doc: Option<&Document>, frame: &PhysicsFrame) {
        let PhysicsFrame { doc_id, h, max_steps, due, .. } = *frame;
        let studio = self.studio.is_some();
        // A hurried job (`PhysicsJob::hurry`, real-time Play only) runs its remaining
        // ticks as throttled ones: the Humanoid assemblies step against the environment
        // held still. Unlike the throttle's frames the environment's ticks are owed, not
        // lost: `catch_up_environment` steps them while no frame is waiting.
        let can_hurry = studio && frame.adaptive && doc.is_none() && hurry_enabled();
        if let Some(sv) = self.studio.as_mut().filter(|sv| sv.throttled && sv.throttle_exempt.is_empty()) {
            sv.throttle_exempt = throttle_exempt_bodies(&self.hums, &self.controllers, &self.link, &self.parts, &self.asms, &sv.joints, &self.world.bodies);
        }
        let mut hurried_frames = 0u64;
        // The environmental throttle decides per 60 Hz frame (a group of
        // maxLevel ticks); an unthrottled frame's wall time feeds its level
        // (its ticks may span two batches).
        let ticks_before = self.steps;
        self.update_stream_paused();
        for _ in 0..max_steps {
            if self.accum <= due {
                break;
            }
            let tick_start = rustudio_core::time::Instant::now();
            if let Some(sv) = self.studio.as_mut() {
                let hurried = can_hurry && self.hurry.load(std::sync::atomic::Ordering::Relaxed);
                let was_throttled = sv.throttled;
                if sv.ticks % 4 == 0 {
                    let throttled = self.throttle.begin_frame();
                    // The environment joins a frame only at its own phase 0 (no partial
                    // frame owed) and sits out a hurried one.
                    self.env_hurried = !throttled && (self.env_owed % 4 != 0 || hurried);
                    if throttled || self.env_hurried {
                        self.env_starved += 1;
                    } else {
                        self.env_starved = 0;
                    }
                    if self.env_hurried {
                        self.throttle.cut();
                        hurried_frames += 1;
                    }
                    sv.throttled = throttled || self.env_hurried;
                } else if hurried && !sv.throttled {
                    self.env_hurried = true;
                    self.throttle.cut();
                    sv.throttled = true;
                    hurried_frames += 1;
                }
                if sv.throttled && (sv.ticks % 4 == 0 || !was_throttled) {
                    sv.throttle_exempt = throttle_exempt_bodies(&self.hums, &self.controllers, &self.link, &self.parts, &self.asms, &sv.joints, &self.world.bodies);
                }
                if self.env_hurried {
                    self.env_owed += 1;
                    if self.env_owed > ENV_OWED_MAX {
                        self.env_owed -= 4;
                        rustudio_core::bench::add("physics_env_lost_ticks", 0.0, 4);
                    }
                }
            }
            let msc = rustudio_core::bench::scope("ph_movers");
            self.apply_movers(doc);
            self.apply_drags(doc_id);
            drop(msc);
            let rsc = rustudio_core::bench::scope("ph_ropes_springs");
            if let Some(doc) = doc {
                self.apply_ropes(doc, h);
                self.apply_springs(doc, h);
            }
            drop(rsc);
            {
                let _hum = rustudio_core::bench::scope("ph_humanoid_forces");
                self.humanoid_forces(h);
            }
            self.controller_forces(h);
            self.link_forces(h);
            self.apply_buoyancy(h);
            self.apply_aerodynamics(h);
            self.apply_vehicle_steering(h);
            let wsc = rustudio_core::bench::scope("ph_world_step");
            self.world_step();
            drop(wsc);
            self.track_velocity_constraints();
            self.accum -= h;
            self.steps += 1;
            rustudio_core::profiler::frame(rustudio_core::profiler::FrameKind::Physics);
            // simulated seconds per real second (1.0 = real time)
            rustudio_core::profiler::rate("physics sim rate", rustudio_core::profiler::Cat::Physics, rustudio_core::profiler::Unit::Ratio, h as f64);
            if studio {
                self.throttle.record_tick(tick_start.elapsed().as_secs_f32() * 1000.0);
                let ms = tick_start.elapsed().as_secs_f64() * 1000.0;
                if self.env_hurried {
                    rustudio_core::bench::add("physics_hurried_tick", ms, 1);
                    ema(&mut self.tick_hurried_ms, ms as f32);
                } else if self.studio.as_ref().is_some_and(|sv| !sv.throttled) {
                    ema(&mut self.tick_full_ms, ms as f32);
                }
                self.progress.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if !studio {
                self.humanoid_solved();
            }
            if let Some(doc) = doc.filter(|_| tick_dump_on()) {
                self.dump_tick(doc);
            }
        }
        if self.controllers.is_empty() && !self.sensors.is_empty() {
            self.update_sensors();
        }
        rustudio_core::bench::add("count: ph_ticks", (self.steps - ticks_before) as f64, 1);
        if studio {
            // Studio publishes moved poses after the frame's world steps.
            self.humanoid_solved();
            if frame.adaptive {
                self.throttle.adapt(1000.0 / 60.0, frame.owed);
            }
            rustudio_core::bench::add("physics_throttle_pct", self.throttle.percent(), 1);
            if hurried_frames > 0 {
                rustudio_core::bench::add("physics_hurried_frames", 0.0, hurried_frames);
            }
            self.catch_up_environment(doc, doc_id, h);
        }
    }

    /// The environment's owed ticks (hurried frames, `advance_world`), oldest first, until
    /// a frame wants the world (`PhysicsJob::hurry`). Each runs at the phase the
    /// environment left off at, with the Humanoid assemblies and the client's stand-ins
    /// held still: they are already at the newer time.
    fn catch_up_environment(&mut self, doc: Option<&Document>, doc_id: u64, h: f32) {
        if self.env_owed == 0 {
            return;
        }
        if !catch_up_enabled() {
            rustudio_core::bench::add("physics_env_lost_ticks", 0.0, u64::from(self.env_owed));
            self.env_owed = 0;
            return;
        }
        let Some(sv) = self.studio.as_mut() else { return };
        let saved = std::mem::take(&mut sv.throttle_exempt);
        let was_throttled = std::mem::replace(&mut sv.throttled, false);
        sv.throttle_exempt = throttle_exempt_bodies(&self.hums, &self.controllers, &self.link, &self.parts, &self.asms, &sv.joints, &self.world.bodies);
        sv.throttle_exempt.extend(self.link.proxy_bodies());
        let mut ticks = 0u64;
        let mut catchup_ms = 0.0f32;
        // The floor: after ENV_STARVE_MAX frames without a tick the environment takes one
        // frame's worth even when hurried.
        let floor = if self.env_starved >= ENV_STARVE_MAX { 4 } else { 0 };
        while self.env_owed > 0 && (ticks < floor || !self.hurry.load(std::sync::atomic::Ordering::Relaxed)) {
            let tick_start = rustudio_core::time::Instant::now();
            let phase = ((4 - self.env_owed % 4) % 4) as u8;
            if let Some(sv) = self.studio.as_mut() {
                sv.env_phase = Some(phase);
            }
            {
                let _m = rustudio_core::bench::scope("ph_movers");
                self.apply_movers(doc);
                self.apply_drags(doc_id);
            }
            if let Some(doc) = doc {
                let _r = rustudio_core::bench::scope("ph_ropes_springs");
                self.apply_ropes(doc, h);
                self.apply_springs(doc, h);
            }
            self.apply_buoyancy(h);
            self.apply_aerodynamics(h);
            self.apply_vehicle_steering(h);
            let wsc = rustudio_core::bench::scope("ph_world_step");
            self.world_step();
            drop(wsc);
            self.track_velocity_constraints();
            let tick_ms = tick_start.elapsed().as_secs_f32() * 1000.0;
            catchup_ms += tick_ms;
            ema(&mut self.tick_full_ms, tick_ms + self.tick_hurried_ms);
            self.env_owed -= 1;
            ticks += 1;
        }
        if let Some(sv) = self.studio.as_mut() {
            sv.env_phase = None;
            sv.throttled = was_throttled;
            sv.throttle_exempt = saved;
        }
        if ticks > 0 {
            self.env_starved = 0;
            let frame_est = (catchup_ms / ticks as f32 + self.tick_hurried_ms) * 4.0;
            let frames = ((ticks + 3) / 4).max(1);
            for _ in 0..frames {
                self.throttle.record_full_frame(frame_est);
            }
            rustudio_core::bench::add("physics_env_catchup_ticks", 0.0, ticks);
        }
    }

    /// Parallelize a frame when its previous tick had enough independent
    /// islands or contact pairs to keep more than one worker busy.
    fn step_pool(&self) -> Option<&'static rapier3d::rayon::ThreadPool> {
        static ALL_SERIAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ALL_SERIAL.get_or_init(|| std::env::var_os("RUSTUDIO_SOLVER_SERIAL").is_some()) {
            return None;
        }
        let parallel = match &self.studio {
            Some(solver) => (solver.full_stats.awake >= 64 && solver.full_stats.islands >= 64)
                || solver.full_stats.contact_pairs >= 256,
            None => self.world.islands.active_bodies().count() > mech::PHYSICS_SERIAL_MAX_AWAKE,
        };
        parallel.then(par_pool).flatten().filter(|pool| pool.current_num_threads() > 1)
    }

    fn world_step(&mut self) {
        let step = rustudio_core::bench::scope("ph_step_thread");
        let (world, collector) = (&mut self.world, &self.collector);
        // (Contacts across the network-ownership boundary: physics_humanoid.rs.)
        let owner_hooks = hum_body::OwnerHooks(&self.hums.roles, self.gravity, &self.hums.mid, &self.link, &self.by_collider);
        let hooks: &dyn rp::PhysicsHooks = if self.hums.by_model.is_empty() && self.link.is_empty() { &() } else { &owner_hooks };
        if let Some(sv) = self.studio.as_mut() {
            // RUSTUDIO_SOLVER=studio: rapier's collision detection, then
            // src/solver for islands, rows, the solve and integration.
            sv.joint_instances.clear();
            for (r, l) in &self.live_joints {
                sv.joint_instances.insert(l.handle(), *r);
            }
            // Anchored parts' script velocities (conveyors): the non-sim record of
            // their contacts (solver/step.rs, STEP §7a).
            sv.anchored_vel.clear();
            for (r, v) in &self.anchored_vel {
                if let Some(c) = self.parts.get(r).map(|p| p.collider) {
                    if let Some(co) = world.colliders.get(c) {
                        sv.anchored_vel.insert(c, (*v, Vec3::ZERO, gv(co.position().translation)));
                    }
                }
            }
            let g = gv(world.gravity);
            let ((), work) = rustudio_core::bench::measure(|| sv.step(world, g, hooks, collector));
            if let Some(c) = self.census.as_ref() {
                rustudio_core::bench::add(c.section(), work, 1);
            }
            for (name, cost) in sv.take_costs() {
                rustudio_core::bench::add(name, cost, 1);
            }
        } else {
            let ((), work) = rustudio_core::bench::measure(|| world.step_with_events(hooks, collector));
            if let Some(c) = self.census.as_ref() {
                rustudio_core::bench::add(c.section(), work, 1);
            }
        }
        drop(step);
        if let Some(c) = self.census.as_mut() {
            // Under the Studio solver, awake = in that solver's last tick (sleep.rs state).
            c.observe(&self.world, self.studio.as_ref().map(|sv| &sv.bodies));
        }
    }

    /// The Studio solver's counts from its last tick (None under rapier).
    pub fn studio_stats(&self) -> Option<crate::solver::StepStats> {
        self.studio.as_ref().map(|s| s.stats)
    }

    fn snapshot_groups(&self) -> GroupSnapshot {
        let inner = self.groups.lock().map(|g| g.clone()).unwrap_or_default();
        let (m, f) = inner.bits(rustudio_core::collision_groups::DEFAULT);
        let default = rp::InteractionGroups::new(
            rp::Group::from_bits_truncate(m),
            rp::Group::from_bits_truncate(f),
            rp::InteractionTestMode::And,
        );
        GroupSnapshot { inner, default }
    }

    /// A part's interaction groups from its CollisionGroup.
    fn part_groups(&self, doc: &Document, r: Ref) -> rp::InteractionGroups {
        // (read in place: a copy of the name for every collider made was a
        // tenth of a streamed batch's collider building)
        let props = doc.dom.get_by_ref(r).map(|i| &i.properties);
        let name = match props.and_then(|p| p.get(&rustudio_core::ukey!("CollisionGroup"))) {
            Some(Variant::String(s)) if !s.is_empty() => s.as_str(),
            _ => rustudio_core::collision_groups::DEFAULT,
        };
        self.interaction(name)
    }

    fn interaction(&self, group: &str) -> rp::InteractionGroups {
        let (m, f) = self.groups.lock().map(|g| g.bits(group)).unwrap_or((1, u32::MAX));
        rp::InteractionGroups::new(
            rp::Group::from_bits_truncate(m),
            rp::Group::from_bits_truncate(f),
            rp::InteractionTestMode::And,
        )
    }

    /// Scripts changed the collision groups: every collider takes its
    /// group's new bits.
    fn reapply_groups(&mut self, doc: &Document) {
        let v = self.groups.lock().map(|g| g.version).unwrap_or(0);
        if v == self.groups_seen {
            return;
        }
        self.groups_seen = v;
        let all: Vec<(Ref, rp::ColliderHandle)> =
            self.parts.iter().map(|(r, p)| (*r, p.collider)).collect();
        for (r, c) in all {
            let g = self.part_groups(doc, r);
            if let Some(col) = self.world.colliders.get_mut(c) {
                if col.collision_groups() != g {
                    col.set_collision_groups(g);
                    if let Some(sv) = self.studio.as_mut() {
                        sv.support_changed(c);
                    }
                }
            }
        }
    }

    /// The solid terrain material under a point (the first solid voxel at
    /// most three voxels down), as Humanoid.FloorMaterial reports it.
    pub fn terrain_material_under(&self, p: Vec3) -> Option<u8> {
        let v = self.voxels.as_ref()?;
        let q = (p / terrain::VOXEL).floor();
        (0..=3).find_map(|dy| match v.get(q.x as i32, q.y as i32 - dy, q.z as i32) {
            (m, o) if m != 0 && m != terrain::WATER && o > 0.0 => Some(m),
            _ => None,
        })
    }

    /// Terrain water (0..1) at a point: the occupancy of the Water voxel
    /// holding it, shoreline water included; 0 without terrain.
    pub fn water_at(&self, p: Vec3) -> f32 {
        let Some(v) = &self.voxels else { return 0.0 };
        let q = (p / terrain::VOXEL).floor();
        v.water(q.x as i32, q.y as i32, q.z as i32)
    }

    /// The height of the water's surface above a point in water: the top of
    /// its column of water voxels, a part-filled top voxel's share of it.
    pub fn water_top(&self, p: Vec3) -> Option<f32> {
        let v = self.voxels.as_ref()?;
        let q = (p / terrain::VOXEL).floor();
        let (x, z) = (q.x as i32, q.z as i32);
        let mut y = q.y as i32;
        if v.water(x, y, z) <= mech::SWIM_ENTER_WATER {
            return None;
        }
        for _ in 0..64 {
            let o = v.water(x, y, z);
            if o < 0.999 {
                let bottom = y as f32 * terrain::VOXEL;
                return Some(if o > mech::SWIM_ENTER_WATER { bottom + o * terrain::VOXEL } else { bottom });
            }
            y += 1;
        }
        Some((y as f32) * terrain::VOXEL)
    }

    /// Studio's point-under-water test: returns the water surface Y for `p`'s
    /// voxel column if `p` is submerged (handling full water voxels, partial
    /// surface voxels, shoreline water, solid-below-water, and water-above-air).
    pub fn is_point_underwater(&self, p: Vec3) -> Option<f32> {
        let v = self.voxels.as_ref()?;
        let vp = p / terrain::VOXEL;
        let vx = vp.x.floor() as i32;
        let vy = vp.y.floor() as i32;
        let vz = vp.z.floor() as i32;
        let (m0, _) = v.get(vx, vy, vz);
        let (m1, _) = v.get(vx, vy + 1, vz);
        let w0 = v.water(vx, vy, vz);
        let w1 = v.water(vx, vy + 1, vz);
        if w0 > 0.0 {
            if m1 != 0 || w1 > 0.0 {
                return Some((vy + 1) as f32 * terrain::VOXEL);
            }
            let top_v = vy as f32 + w0;
            if vp.y < top_v {
                return Some(top_v * terrain::VOXEL);
            }
        } else if w1 > 0.0 {
            if m0 != 0 {
                return Some((vy + 2) as f32 * terrain::VOXEL);
            }
            let bot_v = (vy + 1) as f32 - w1;
            if vp.y > bot_v {
                return Some((vy + 1) as f32 * terrain::VOXEL);
            }
        }
        None
    }

    /// Humanoid water sensors: returns `(in_water, submerged)`.
    /// - `submerged`: voxel directly above the torso center (`vy + 1`) has water
    ///   (blocks Swimming → Jumping while deep underwater).
    /// - `in_water`: torso world AABB center or any of its 8 corners is under
    ///   water, OR `submerged` is true (events 16 / 17).
    pub fn humanoid_water_state(&self, torso_pos: Vec3, torso_rot: Mat3, torso_size: Vec3) -> (bool, bool) {
        let Some(v) = self.voxels.as_ref() else { return (false, false) };
        let vp = torso_pos / terrain::VOXEL;
        let (vx, vy, vz) = (vp.x.floor() as i32, vp.y.floor() as i32, vp.z.floor() as i32);
        let submerged = v.water(vx, vy + 1, vz) > 0.0;
        if submerged {
            return (true, true);
        }
        if self.is_point_underwater(torso_pos).is_some() {
            return (true, false);
        }
        let half = torso_size.max(Vec3::splat(0.05)) * 0.5;
        let ext = Vec3::new(
            torso_rot.x_axis.x.abs() * half.x + torso_rot.y_axis.x.abs() * half.y + torso_rot.z_axis.x.abs() * half.z,
            torso_rot.x_axis.y.abs() * half.x + torso_rot.y_axis.y.abs() * half.y + torso_rot.z_axis.y.abs() * half.z,
            torso_rot.x_axis.z.abs() * half.x + torso_rot.y_axis.z.abs() * half.y + torso_rot.z_axis.z.abs() * half.z,
        );
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                for sz in [-1.0f32, 1.0] {
                    let corner = torso_pos + Vec3::new(sx * ext.x, sy * ext.y, sz * ext.z);
                    if self.is_point_underwater(corner).is_some() {
                        return (true, false);
                    }
                }
            }
        }
        (false, false)
    }

    /// Fraction [0, 1] of an octant's vertical span `[p_w.y - half_h, p_w.y + half_h]`
    /// that is submerged in terrain water.
    pub(super) fn octant_water_submerge(&self, p_w: Vec3, half_h: f32) -> f32 {
        let Some(v) = self.voxels.as_ref() else { return 0.0 };
        let vx = (p_w.x / terrain::VOXEL).floor() as i32;
        let vz = (p_w.z / terrain::VOXEL).floor() as i32;
        let y0 = p_w.y - half_h;
        let y1 = p_w.y + half_h;
        let vy0 = (y0 / terrain::VOXEL).floor() as i32;
        let vy1 = (y1 / terrain::VOXEL).floor() as i32;
        let mut sub_h = 0.0f32;
        for vy in vy0..=vy1 {
            let w = v.water(vx, vy, vz);
            if w > 0.0 {
                let w_lo = vy as f32 * terrain::VOXEL;
                let (m_above, _) = v.get(vx, vy + 1, vz);
                let w_hi = if m_above != 0 || v.water(vx, vy + 1, vz) > 0.0 {
                    (vy + 1) as f32 * terrain::VOXEL
                } else {
                    w_lo + w * terrain::VOXEL
                };
                sub_h += (y1.min(w_hi) - y0.max(w_lo)).max(0.0);
            }
        }
        if half_h > 1e-5 {
            (sub_h / (2.0 * half_h)).clamp(0.0, 1.0)
        } else if sub_h > 0.0 {
            1.0
        } else {
            0.0
        }
    }

    /// Classic FindLadder (Studio): upward horizontal samples,
    /// a hit followed by a gap, then another hit or a sufficiently high first rung.
    #[cfg(test)]
    pub fn ladder_ahead(&self, doc: &Document, root: Vec3, dir: Vec3, own: &std::collections::HashSet<Ref>) -> bool {
        const CLIMB_SCAN_HEIGHT: f32 = 3.0; // Default R6 hip plus half root height.
        self.ladder_ahead_scaled(doc, root, dir, CLIMB_SCAN_HEIGHT, mech::CLIMB_REACH, own)
    }

    #[cfg(test)]
    pub fn ladder_ahead_scaled(&self, doc: &Document, root: Vec3, dir: Vec3, height: f32, reach: f32, own: &std::collections::HashSet<Ref>) -> bool {
        self.ladder_normal_scaled(doc, root, dir, height, reach, own).is_some()
    }

    /// FindLadder's contact normal is retained for the climbing velocity basis.
    pub fn ladder_normal_scaled<S: std::hash::BuildHasher>(&self, doc: &Document, root: Vec3, dir: Vec3, height: f32, reach: f32, own: &std::collections::HashSet<Ref, S>) -> Option<Vec3> {
        self.ladder_hit_scaled(doc, root, dir, height, reach, own).map(|(_, _, n)| n)
    }

    /// Ladder scan returning `(hit_part, hit_point, hit_normal)` for both the
    /// legacy Humanoid ladder sensor and `ControllerPartSensor` (`SensorMode.Ladder`).
    pub fn ladder_hit_scaled<S: std::hash::BuildHasher>(&self, doc: &Document, root: Vec3, dir: Vec3, height: f32, reach: f32, own: &std::collections::HashSet<Ref, S>) -> Option<(Ref, Vec3, Vec3)> {
        if height <= mech::CLIMB_BOTTOM_MARGIN || reach <= 0.0 { return None; }
        let max_drop = height - mech::CLIMB_BOTTOM_MARGIN;
        let by_collider = &self.by_collider;
        let look = dir.normalize_or_zero();
        // Studio broad query: a world box reach × 0.75 (Studio)
        // ahead of the root, as wide and deep, from root.y − (height − 0.3)
        // up to root.y + 1 (Studio). Its parts form the include list
        // of the floor ray and every sample ray (FUN_Studio's list), so
        // a part reaching above root + 1 only, or a floor outside the box,
        // is never seen. Studio, own hidden pid 6184: a 2-stud truss whose
        // bottom is 0.9 above the root climbs, 1.1 above does not.
        let r = reach * mech::CLIMB_QUERY_DEPTH_FACTOR;
        let centre = root + look * r;
        let lo = Vec3::new(centre.x - r, root.y - max_drop, centre.z - r);
        let hi = Vec3::new(centre.x + r, root.y + mech::CLIMB_QUERY_TOP, centre.z + r);
        let candidates: HashSet<rp::ColliderHandle> = {
            let not_own = |h: rp::ColliderHandle, _: &rp::Collider| by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !self.link.hides_from(h, by_collider, own);
            let qp = self.world.query_pipeline_with_filter(rp::QueryFilter::default().exclude_sensors().predicate(&not_own));
            qp.intersect_aabb_conservative(rp::Aabb::new(rv(lo), rv(hi)))
                .filter(|(_, co)| {
                    let b = co.compute_aabb();
                    b.mins.x < hi.x && b.maxs.x > lo.x && b.mins.y < hi.y && b.maxs.y > lo.y
                        && b.mins.z < hi.z && b.maxs.z > lo.z
                })
                .map(|(h, _)| h)
                .collect()
        };
        if candidates.is_empty() { return None; }
        let listed = |h: rp::ColliderHandle, _: &rp::Collider| candidates.contains(&h);
        let qp = self.world.query_pipeline_with_filter(rp::QueryFilter::default().exclude_sensors().predicate(&listed));
        // Studio: clamp the downward offset to the floor hit distance.
        let drop = qp.cast_ray(&rp::Ray::new(rv(root), rv(-Vec3::Y)), max_drop, true)
            .map_or(max_drop, |(_, toi)| toi);

        let step = height / mech::CLIMB_SCAN_DIVISOR * mech::CLIMB_SCAN_STEP_FACTOR;
        let limit = height / mech::CLIMB_SCAN_DIVISOR * mech::CLIMB_GAP_FACTOR;
        let mut first = None;
        let mut normal = -dir.normalize_or_zero();
        let mut hit_part: Option<Ref> = None;
        let mut hit_point = root;
        let mut gap = None;
        let mut gap_size = 0.0;
        let mut second = false;
        let samples = (max_drop / step) as usize + mech::CLIMB_SCAN_EXTRA_SAMPLES;
        for sample in 1..samples {
            let y = sample as f32 * step;
            let orig = root + Vec3::Y * (y - drop);
            let ray = rp::Ray::new(rv(orig), rv(look));
            let contact = qp.cast_ray_and_get_normal(&ray, reach * 2.0 * mech::CLIMB_QUERY_DEPTH_FACTOR, true);
            let hit = contact.and_then(|(h, _)| self.by_collider.get(&h).copied());
            if let Some((_, h)) = contact {
                normal = gv(h.normal);
                if let Some(pr) = hit {
                    hit_part = Some(pr);
                    hit_point = orig + look * h.time_of_impact;
                }
            }
            if let Some(pr) = hit.filter(|r| doc.class_of(*r).is_some_and(|c| c == "TrussPart")) {
                return Some((pr, hit_point, normal));
            }
            if hit.is_some() {
                if first.is_none() { first = Some(y); }
                if gap.is_some() { second = true; }
            } else if first.is_some() && gap.is_none() {
                gap = Some(y);
                gap_size = y - first.unwrap();
            }
        }
        first.filter(|f| *f < limit && gap_size > 0.0 && gap_size < limit
            && (second || *f > limit / mech::CLIMB_SINGLE_RUNG_DIVISOR))
            .and_then(|_| hit_part.map(|pr| (pr, hit_point, normal)))
    }

}

/// What Studio's Humanoid controller needs to know about its character
/// (round 22): HipHeight (R6's legs count as its hip), the root part's
/// size, the box its colliding parts fill (root frame, root at the origin;
/// its bottom is the root's, so anything lower than the hip passes under
/// it and the floor rays lift the character over it), and how
/// far the root sits above `CharBody::pos`.
impl Physics {
    /// Angular impulses scripts asked for (BasePart:ApplyAngularImpulse,
    /// ApplyImpulseAtPosition's turning part): added to the bodies' spin.
    fn take_script_impulses(&mut self, doc_id: u64) {
        let raw_spins = if self.root.is_some() {
            let parts = &self.parts;
            live::take_spins_of(doc_id, |r| parts.contains_key(&r))
        } else {
            live::take_spins(doc_id)
        };
        let mut items: Vec<(Ref, Vec3, u8)> = raw_spins.into_iter().map(|(r, dw)| (r, dw, 0)).collect();
        items.extend(std::mem::take(&mut self.pending_spin).into_iter().map(|(r, (dw, n))| (r, dw, n)));
        for (r, dw, n) in items {
            // A part made this frame has no body yet: keep it a while.
            if !self.parts.contains_key(&r) {
                if n < 30 {
                    let e = self.pending_spin.entry(r).or_insert((Vec3::ZERO, n + 1));
                    e.0 += dw;
                }
                continue;
            }
            if let Some(body) = self.body_of(r) {
                if let Some(b) = self.world.bodies.get_mut(body) {
                    if b.is_dynamic() && dw.is_finite() {
                        let w = gv(b.angvel()) + dw;
                        b.set_angvel(rv(w), true);
                    }
                }
            }
        }
        // AssemblyAngularVelocity writes replace the spin (a part made
        // this frame starts still, so the whole value waits as a delta).
        let raw_sets = if self.root.is_some() {
            let parts = &self.parts;
            live::take_spin_sets_of(doc_id, |r| parts.contains_key(&r))
        } else {
            live::take_spin_sets(doc_id)
        };
        for (r, w) in raw_sets {
            if !w.is_finite() {
                continue;
            }
            if !self.parts.contains_key(&r) {
                self.pending_spin.insert(r, (w, 1));
                continue;
            }
            if let Some(b) = self.body_of(r).and_then(|body| self.world.bodies.get_mut(body)) {
                if b.is_dynamic() {
                    b.set_angvel(rv(w), true);
                }
            }
        }
    }

    /// BodyPosition / RocketPropulsion ReachedTarget (Studio 0.705): a
    /// BodyPosition fires once its part comes within 0.1 stud of Position,
    /// again after Position changes; a fired RocketPropulsion fires once
    /// inside TargetRadius of its target, then hovers there.
    fn mover_events(&mut self, doc: &Document) {
        let mut reached = Vec::new();
        let studio_reached: Vec<Ref> = self
            .studio
            .as_mut()
            .map(|sv| sv.joints.reached_rockets.drain(..).collect())
            .unwrap_or_default();
        for r in studio_reached {
            if matches!(live::rocket(r), Some(None)) {
                let at = self
                    .movers
                    .get(&r)
                    .and_then(|m| self.part_xform(doc, m.part))
                    .map(|x| x.pos)
                    .unwrap_or(Vec3::ZERO);
                live::rocket_hold(r, at);
                reached.push(r);
            }
        }
        for m in self.movers.values() {
            match m.law {
                Law::BodyPosition { pos, .. } => {
                    let Some(at) = self.part_xform(doc, m.part).map(|x| x.pos) else { continue };
                    if live::bp_check(m.inst, pos, (at - pos).length() < 0.1) {
                        reached.push(m.inst);
                    }
                }
                Law::Rocket { target, offset, radius, .. } => {
                    let Some(Some(None)) = Some(live::rocket(m.inst)) else { continue };
                    let Some(at) = self.part_xform(doc, m.part).map(|x| x.pos) else { continue };
                    let goal = if target.is_some() {
                        let Some(txf) = self.part_xform(doc, target) else { continue };
                        txf.apply(offset)
                    } else {
                        offset
                    };
                    if (goal - at).length() <= radius {
                        live::rocket_hold(m.inst, at);
                        reached.push(m.inst);
                    }
                }
                _ => {}
            }
        }
        live::push_reached(doc.id, reached);
    }

    /// DragDetector Physical drags (domains/world_drag.rs): each dragged
    /// part's grab point is pulled toward its goal as a critically damped
    /// spring of rate Responsiveness (not holding its weight), the force capped by
    /// MaxForce (at the centre of mass with ApplyAtCenterOfMass, else at the
    /// grab point); rotation styles also turn the part toward its goal
    /// orientation at that rate, the torque capped by MaxTorque.
    fn apply_drags(&mut self, doc_id: u64) {
        let drags = live::drags(doc_id);
        if drags.is_empty() {
            return;
        }
        let h = self.world.integration_parameters.dt;
        for (part, goal) in drags {
            let Some(pb) = self.parts.get(&part) else { continue };
            let local = pb.local;
            let Some(body) = self.body_of(part) else { continue };
            let Some(b) = self.world.bodies.get(body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            let Some(st) = BodyState::of(b) else { continue };
            let px = xform(&(*b.position() * local));
            let grab = px.apply(goal.grab_local);
            let at = if goal.at_com { st.com } else { grab };
            let v_at = st.v + st.w.cross(at - st.com);
            let w = goal.responsiveness.max(0.0);
            let v_new = critical(v_at, goal.goal - grab, w, h);
            // (The floor carries the weight: Studio's dragged box stays on
            // the ground and only turns about its up axis.)
            let mut f = st.mass * (v_new - v_at) / h;
            if f.length() > goal.max_force {
                f = f.normalize_or_zero() * goal.max_force;
            }
            let mut t = (at - st.com).cross(f);
            if let Some(q) = goal.goal_rot {
                let cur = Quat::from_mat3(&px.rot).normalize();
                let theta = rot_error(cur, q);
                let tw = st.torque_for(theta * w, h);
                t += tw.clamp_length_max(goal.max_torque);
            }
            if f.is_finite() && t.is_finite() {
                if let Some(b) = self.world.bodies.get_mut(body) {
                    b.add_force(rv(f), true);
                    b.add_torque(rv(t), true);
                    self.pushed.insert(body);
                }
            }
        }
    }

    /// What scripts read off the simulation (live::Stats) for this document.
    fn publish_live(&self, doc_id: u64) {
        let mut st = live::Stats { throttle_pct: Some(self.throttle.percent()), ..Default::default() };
        for a in self.asms.values() {
            let Some(b) = self.world.bodies.get(a.body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            if !b.is_sleeping() {
                st.awake_assemblies += 1;
                st.awake_parts += a.parts.len();
                let w = gv(b.angvel());
                if w != Vec3::ZERO {
                    let com = gv(b.center_of_mass());
                    for r in &a.parts {
                        st.spin.insert(*r, (w, com));
                    }
                }
            }
        }
        // A character's assembly (physics_humanoid.rs): every part reads
        // its angular velocity (AssemblyAngularVelocity was 0 while turning).
        for h in self.hums.by_model.values() {
            let Some(b) = self.world.bodies.get(h.body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            st.awake_assemblies += 1;
            st.awake_parts += h.parts.len();
            let w = gv(b.angvel());
            if w != Vec3::ZERO {
                let com = gv(b.center_of_mass());
                for p in &h.parts {
                    st.spin.insert(p.part, (w, com));
                }
            }
        }
        st.sensors = self
            .sensor_results
            .iter()
            .map(|(r, s)| (*r, s.to_live()))
            .collect();
        if self.root.is_some() {
            live::overlay_spins(doc_id, st.spin);
        } else {
            live::publish(doc_id, st);
        }
    }

    /// Snapshots all live `ControllerManager`, `ControllerPartSensor`, and
    /// `BuoyancySensor` instances from `doc` so `advance_world` can run without
    /// `&Document` (including on the async physics worker thread).
    fn snapshot_controllers_and_sensors(&mut self, doc: &mut Document) {
        self.controllers.clear();
        self.sensors.clear();
        self.controller_bodies.clear();
        if self.controller_refs.is_empty() && self.sensor_refs.is_empty() {
            self.sensor_results.clear();
            return;
        }
        let Some(ws) = self.root_of(doc) else {
            self.sensor_results.clear();
            return;
        };
        self.controller_refs.retain(|r| {
            doc.exists(*r)
                && doc.is_ancestor(ws, *r)
                && doc.class_of(*r).as_deref() == Some("ControllerManager")
        });
        self.sensor_refs.retain(|r| {
            doc.exists(*r)
                && doc.is_ancestor(ws, *r)
                && doc.class_of(*r).is_some_and(|c| {
                    matches!(c.as_str(), "ControllerPartSensor" | "BuoyancySensor")
                })
        });
        self.truss_parts
            .retain(|r| doc.exists(*r) && doc.is_ancestor(ws, *r));

        let air_impulses: HashMap<Ref, Vec3> = {
            let mut m: HashMap<Ref, Vec3> = HashMap::default();
            for (c, imp) in live::take_air_impulses(doc.id) {
                *m.entry(c).or_default() += imp;
            }
            m
        };

        let sensor_host = |doc: &Document, s: Ref| -> Option<Ref> {
            let p = doc.dom.get_by_ref(s)?.parent();
            if doc.class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart")) {
                return Some(p);
            }
            if doc.class_of(p).as_deref() == Some("ControllerManager") {
                return ref_prop(doc, p, "RootPart")
                    .filter(|rp| doc.class_of(*rp).is_some_and(|c| doc::is_a(&c, "BasePart")));
            }
            None
        };

        let exclude_for = |physics: &Physics, doc: &Document, host: Ref| -> Vec<Ref> {
            if let Some(&model) = physics.hums.of_part.get(&host) {
                if let Some(hb) = physics.hums.by_model.get(&model) {
                    return hb.parts.iter().map(|p| p.part).collect();
                }
            }
            if let Some(asm_id) = physics.parts.get(&host).and_then(|pb| pb.asm) {
                if let Some(a) = physics.asms.get(&asm_id) {
                    return a.parts.clone();
                }
            }
            let mut cur = doc.dom.get_by_ref(host).map(|i| i.parent());
            while let Some(p) = cur.filter(|p| p.is_some() && *p != ws) {
                if doc.class_of(p).as_deref() == Some("Model")
                    && doc.dom.get_by_ref(p).is_some_and(|m| {
                        m.children()
                            .iter()
                            .any(|c| doc.class_of(*c).as_deref() == Some("Humanoid"))
                    })
                {
                    return doc
                        .dom
                        .descendants_of(p)
                        .filter(|i| doc::is_a(&i.class, "BasePart"))
                        .map(|i| i.referent())
                        .collect();
                }
                cur = doc.dom.get_by_ref(p).map(|i| i.parent());
            }
            vec![host]
        };

        let mut clear_impulse: Vec<Ref> = Vec::new();
        let mut sensor_up: HashMap<Ref, Vec3> = HashMap::default();
        for &cm in &self.controller_refs {
            let Some(root_part) = ref_prop(doc, cm, "RootPart") else { continue };
            if !doc.exists(root_part) || !doc.is_ancestor(ws, root_part) {
                continue;
            }
            let Some(active) = ref_prop(doc, cm, "ActiveController") else { continue };
            if !doc.exists(active) || doc.dom.get_by_ref(active).map(|i| i.parent()) != Some(cm) {
                continue;
            }
            let up = vec3_of(doc.prop(cm, "UpDirection"))
                .and_then(|v| v.try_normalize())
                .unwrap_or(Vec3::Y);
            let ground_sensor = ref_prop(doc, cm, "GroundSensor").filter(|r| doc.exists(*r));
            let climb_sensor = ref_prop(doc, cm, "ClimbSensor").filter(|r| doc.exists(*r));
            if let Some(gs) = ground_sensor {
                sensor_up.insert(gs, up);
            }
            if let Some(cs) = climb_sensor {
                sensor_up.insert(cs, up);
            }
            let class = doc.class_of(active).map(|c| c.to_string()).unwrap_or_default();
            let kind = match class.as_str() {
                "GroundController" => crate::controller::ActiveKind::Ground(crate::controller::GroundCfg {
                    ground_offset: num(doc, active, "GroundOffset", 2.0),
                    acceleration_time: num(doc, active, "AccelerationTime", 0.0).max(0.0),
                    deceleration_time: num(doc, active, "DecelerationTime", 0.0).max(0.0),
                    balance_max_torque: num(doc, active, "BalanceMaxTorque", 10_000.0).max(0.0),
                    balance_speed: num(doc, active, "BalanceSpeed", 100.0).max(0.0),
                    friction: num(doc, active, "Friction", 2.0).max(0.0),
                    friction_weight: num(doc, active, "FrictionWeight", 1.0).max(0.0),
                    move_speed_factor: num(doc, active, "MoveSpeedFactor", 1.0),
                    turn_speed_factor: num(doc, active, "TurnSpeedFactor", 1.0),
                    stand_force: num(doc, active, "StandForce", 10_000.0).max(0.0),
                    stand_speed: num(doc, active, "StandSpeed", 100.0).max(0.0),
                    rigidity_enabled: bool_prop(doc, active, "RigidityEnabled", false),
                    balance_rigidity_enabled: bool_prop(doc, active, "BalanceRigidityEnabled", false),
                }),
                "AirController" => {
                    let stored_imp = vec(doc, active, "LinearImpulse");
                    let imp = air_impulses.get(&active).copied().unwrap_or(stored_imp);
                    if stored_imp != Vec3::ZERO {
                        clear_impulse.push(active);
                    }
                    crate::controller::ActiveKind::Air(crate::controller::AirCfg {
                        balance_max_torque: num(doc, active, "BalanceMaxTorque", 10_000.0).max(0.0),
                        balance_speed: num(doc, active, "BalanceSpeed", 100.0).max(0.0),
                        linear_impulse: imp,
                        vector_force: vec(doc, active, "VectorForce"),
                        maintain_angular_momentum: bool_prop(doc, active, "MaintainAngularMomentum", true),
                        maintain_linear_momentum: bool_prop(doc, active, "MaintainLinearMomentum", true),
                        move_max_force: num(doc, active, "MoveMaxForce", 1_000.0).max(0.0),
                        turn_max_torque: num(doc, active, "TurnMaxTorque", 10_000.0).max(0.0),
                        move_speed_factor: num(doc, active, "MoveSpeedFactor", 1.0),
                        turn_speed_factor: num(doc, active, "TurnSpeedFactor", 1.0),
                        rigidity_enabled: bool_prop(doc, active, "RigidityEnabled", false),
                        balance_rigidity_enabled: bool_prop(doc, active, "BalanceRigidityEnabled", false),
                    })
                }
                "SwimController" => crate::controller::ActiveKind::Swim(crate::controller::SwimCfg {
                    acceleration_time: num(doc, active, "AccelerationTime", 0.0).max(0.0),
                    move_speed_factor: num(doc, active, "MoveSpeedFactor", 1.0),
                    turn_speed_factor: num(doc, active, "TurnSpeedFactor", 1.0),
                    pitch_max_torque: num(doc, active, "PitchMaxTorque", 10_000.0).max(0.0),
                    pitch_speed_factor: num(doc, active, "PitchSpeedFactor", 1.0),
                    roll_max_torque: num(doc, active, "RollMaxTorque", 10_000.0).max(0.0),
                    roll_speed_factor: num(doc, active, "RollSpeedFactor", 1.0),
                    rigidity_enabled: bool_prop(doc, active, "RigidityEnabled", false),
                }),
                "ClimbController" => crate::controller::ActiveKind::Climb(crate::controller::ClimbCfg {
                    acceleration_time: num(doc, active, "AccelerationTime", 0.0).max(0.0),
                    balance_max_torque: num(doc, active, "BalanceMaxTorque", 10_000.0).max(0.0),
                    balance_speed: num(doc, active, "BalanceSpeed", 100.0).max(0.0),
                    move_max_force: num(doc, active, "MoveMaxForce", 10_000.0).max(0.0),
                    move_speed_factor: num(doc, active, "MoveSpeedFactor", 1.0),
                    turn_speed_factor: num(doc, active, "TurnSpeedFactor", 1.0),
                    rigidity_enabled: bool_prop(doc, active, "RigidityEnabled", false),
                }),
                _ => continue,
            };
            self.controllers.push(crate::controller::ManagerCfg {
                inst: cm,
                root_part,
                active_controller: active,
                ground_sensor,
                climb_sensor,
                base_move_speed: num(doc, cm, "BaseMoveSpeed", 16.0).max(0.0),
                base_turn_speed: num(doc, cm, "BaseTurnSpeed", 8.0).max(0.0),
                moving_direction: vec(doc, cm, "MovingDirection"),
                facing_direction: vec3_of(doc.prop(cm, "FacingDirection")).unwrap_or(Vec3::NEG_Z),
                up_direction: up,
                kind,
                impulse_applied: false,
            });
        }
        for ac in clear_impulse {
            if let Some(inst) = doc.dom.get_by_ref_mut(ac) {
                inst.properties.insert(
                    ustr("LinearImpulse"),
                    Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0)),
                );
            }
        }

        for &s in &self.sensor_refs {
            let Some(host_part) = sensor_host(doc, s) else { continue };
            let class = doc.class_of(s).map(|c| c.to_string()).unwrap_or_default();
            let kind = match class.as_str() {
                "ControllerPartSensor" => crate::controller::SensorKind::Part {
                    search_distance: num(doc, s, "SearchDistance", 2.0).max(0.0),
                    ladder: matches!(enum_u32(doc.prop(s, "SensorMode")), Some(1 | 3)),
                },
                "BuoyancySensor" => crate::controller::SensorKind::Buoyancy,
                _ => continue,
            };
            let manual = enum_u32(doc.prop(s, "UpdateType")) == Some(1);
            if manual && class == "ControllerPartSensor" {
                let sensed_part = ref_prop(doc, s, "SensedPart").filter(|r| doc.exists(*r));
                let hit_frame = match doc.prop(s, "HitFrame") {
                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                    _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                };
                let hit_normal = vec(doc, s, "HitNormal");
                let floor_material = enum_u32(doc.prop(s, "SensedMaterial")).unwrap_or(rustudio_core::mech::MATERIAL_AIR);
                self.sensor_results.insert(
                    s,
                    crate::controller::SensorRuntime::Part(crate::controller::SensorHit {
                        sensed_part,
                        hit_frame,
                        hit_normal,
                        floor_material,
                        ..Default::default()
                    }),
                );
            }
            let group = match doc.prop(host_part, "CollisionGroup") {
                Some(Variant::String(g)) if !g.is_empty() => g,
                _ => rustudio_core::collision_groups::DEFAULT.to_string(),
            };
            self.sensors.push(crate::controller::SensorCfg {
                inst: s,
                host_part,
                part_size: part_size(doc, host_part)
                    .unwrap_or(Vec3::new(2.0, 2.0, 1.0))
                    .max(Vec3::splat(0.05)),
                up_direction: sensor_up.get(&s).copied().unwrap_or(Vec3::Y),
                kind,
                collision_group: group,
                exclude_parts: exclude_for(self, doc, host_part),
                manual,
            });
        }
        for c in &self.controllers {
            if let Some(bh) = self.body_of(c.root_part) {
                self.controller_bodies.insert(bh);
            }
        }
        self.sensor_results.retain(|r, _| self.sensor_refs.contains(r));
        if !self.sensors.is_empty() {
            self.update_sensors();
        }
    }

    /// Live world pose of a dynamic or static part without `&Document`.
    fn live_part_xform(&self, part: Ref) -> Option<Xform> {
        if let Some(xf) = self.humanoid_part_xform(part) {
            return Some(xf);
        }
        let pb = self.parts.get(&part)?;
        if let Some(body) = pb.asm.and_then(|id| self.asms.get(&id)).map(|a| a.body) {
            let b = self.world.bodies.get(body)?;
            return Some(xform(&(*b.position() * pb.local)));
        }
        let c = self.world.colliders.get(pb.collider)?;
        Some(xform(c.position()))
    }

    /// Evaluates all snapshotted `ControllerPartSensor` and `BuoyancySensor` instances
    /// against the live Rapier query pipeline and terrain water voxels.
    fn update_sensors(&mut self) {
        for i in 0..self.sensors.len() {
            let s = &self.sensors[i];
            if s.manual {
                continue;
            }
            let Some(pxf) = self.live_part_xform(s.host_part) else {
                let empty = match s.kind {
                    crate::controller::SensorKind::Part { .. } => {
                        crate::controller::SensorRuntime::Part(Default::default())
                    }
                    crate::controller::SensorKind::Buoyancy => {
                        crate::controller::SensorRuntime::Buoyancy {
                            touching_surface: false,
                            fully_submerged: false,
                        }
                    }
                };
                self.sensor_results.insert(s.inst, empty);
                continue;
            };
            let res = match s.kind {
                crate::controller::SensorKind::Buoyancy => {
                    let half = s.part_size * 0.5;
                    let mut under = 0u8;
                    for sx in [-1.0f32, 1.0] {
                        for sy in [-1.0f32, 1.0] {
                            for sz in [-1.0f32, 1.0] {
                                let corner = pxf.pos + pxf.rot * Vec3::new(sx * half.x, sy * half.y, sz * half.z);
                                if self.is_point_underwater(corner).is_some() {
                                    under += 1;
                                }
                            }
                        }
                    }
                    let center_under = self.is_point_underwater(pxf.pos).is_some();
                    let fully_submerged = under == 8;
                    let touching_surface = !fully_submerged && (under > 0 || center_under);
                    crate::controller::SensorRuntime::Buoyancy {
                        touching_surface,
                        fully_submerged,
                    }
                }
                crate::controller::SensorKind::Part { search_distance, ladder } => {
                    let mut hit_out = crate::controller::SensorHit::default();
                    if search_distance > 1e-5 {
                        let groups = self.interaction(&s.collision_group);
                        let by_collider = &self.by_collider;
                        let excl = &s.exclude_parts;
                        let keep = |h: rp::ColliderHandle, _: &rp::Collider| {
                            by_collider.get(&h).is_none_or(|r| !excl.contains(r))
                        };
                        let qp = self.world.query_pipeline_with_filter(
                            rp::QueryFilter::default()
                                .exclude_sensors()
                                .groups(groups)
                                .predicate(&keep),
                        );
                        let dir = if ladder {
                            let f = -pxf.rot.z_axis;
                            (f - s.up_direction * f.dot(s.up_direction)).normalize_or(Vec3::NEG_Z)
                        } else {
                            -s.up_direction
                        };
                        let cast = |origin: Vec3| -> Option<(f32, Vec3, rp::ColliderHandle)> {
                            let ray = rp::Ray::new(rv(origin), rv(dir));
                            let (h0, hit0) = qp.cast_ray_and_get_normal(&ray, search_distance, true)?;
                            if hit0.time_of_impact > 1e-5 {
                                return Some((hit0.time_of_impact, gv(hit0.normal), h0));
                            }
                            None
                        };
                        let best = if ladder {
                            let mut found = None;
                            for dy in [0.0f32, -s.part_size.y * 0.35, s.part_size.y * 0.35] {
                                let o = pxf.pos + s.up_direction * dy;
                                if let Some((toi, nrm, ch)) = cast(o) {
                                    let part = self.by_collider.get(&ch).copied();
                                    let climbable = part.is_some_and(|p| self.truss_parts.contains(&p));
                                    if climbable || found.is_none() {
                                        found = Some((o, toi, nrm, ch, part));
                                        if climbable {
                                            break;
                                        }
                                    }
                                }
                            }
                            found.map(|(o, toi, nrm, ch, part)| (o + dir * toi, nrm, ch, part))
                        } else {
                            let sx = s.part_size.x * 0.35;
                            let sz = s.part_size.z * 0.35;
                            let mut hit_opt = cast(pxf.pos).map(|(t, n, c)| (pxf.pos + dir * t, n, c));
                            if hit_opt.is_none() {
                                let mut best_t = f32::INFINITY;
                                for (cx, cz) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
                                    let o = pxf.pos + pxf.rot * Vec3::new(cx * sx, 0.0, cz * sz);
                                    if let Some((t, n, c)) = cast(o) {
                                        if t < best_t {
                                            best_t = t;
                                            hit_opt = Some((o + dir * t, n, c));
                                        }
                                    }
                                }
                            }
                            hit_opt.map(|(p, n, c)| (p, n, c, self.by_collider.get(&c).copied()))
                        };
                        if let Some((hit_pos, hit_normal, ch, part)) = best {
                            let (floor_vel, floor_dynamic) = if let Some(p) = part {
                                if let Some(fb) = self.body_of(p) {
                                    if let Some(b) = self.world.bodies.get(fb) {
                                        if b.is_dynamic() {
                                            let w = gv(b.angvel());
                                            let c = gv(b.center_of_mass());
                                            (gv(b.linvel()) + w.cross(hit_pos - c), true)
                                        } else {
                                            (self.anchored_vel.get(&p).copied().unwrap_or(Vec3::ZERO), false)
                                        }
                                    } else {
                                        (Vec3::ZERO, false)
                                    }
                                } else {
                                    (self.anchored_vel.get(&p).copied().unwrap_or(Vec3::ZERO), false)
                                }
                            } else {
                                (Vec3::ZERO, false)
                            };
                            let (floor_friction, floor_friction_weight, floor_material) =
                                if part.is_some() && part == self.terrain {
                                    if let Some(m) = self.terrain_material_under(hit_pos + Vec3::Y * 0.1) {
                                        let (fr, _, fw, _) = mech::terrain_material_phys(m);
                                        (fr, fw, 256)
                                    } else {
                                        (mech::TERRAIN_FRICTION, 1.0, 256)
                                    }
                                } else {
                                    (
                                        self.world.colliders.get(ch).map(|c| c.friction()).unwrap_or(0.3),
                                        1.0,
                                        256,
                                    )
                                };
                            hit_out = crate::controller::SensorHit {
                                sensed_part: part,
                                hit_frame: crate::controller::hit_frame_from_normal(
                                    hit_pos, hit_normal, pxf.rot,
                                ),
                                hit_normal: hit_normal.normalize_or(s.up_direction),
                                floor_vel,
                                floor_friction,
                                floor_friction_weight,
                                floor_dynamic,
                                floor_material,
                            };
                        }
                    }
                    crate::controller::SensorRuntime::Part(hit_out)
                }
            };
            self.sensor_results.insert(s.inst, res);
        }
    }

    /// Before each world step: updates sensors and applies `ControllerManager`
    /// forces/torques/impulses on every active `RootPart` assembly (both `HumBody`
    /// and standard dynamic `Assembly` bodies, under both `StudioSolver` and Rapier).
    fn controller_forces(&mut self, h: f32) {
        if self.controllers.is_empty() {
            return;
        }
        self.update_sensors();
        for idx in 0..self.controllers.len() {
            let root_part = self.controllers[idx].root_part;
            let Some(body_handle) = self.body_of(root_part) else { continue };
            let dt_step = if let Some(sv) = self.studio.as_mut() {
                sv.set_level_request(body_handle, 3, 1);
                let (lvl, own) = sv.next_solve(body_handle);
                if !own {
                    continue;
                }
                h * lvl as f32
            } else {
                h
            };
            let Some(root_xf) = self.live_part_xform(root_part) else { continue };
            let Some(st) = self
                .world
                .bodies
                .get(body_handle)
                .filter(|b| b.is_dynamic())
                .and_then(BodyState::of)
            else {
                continue;
            };
            let submerged = matches!(self.controllers[idx].kind, crate::controller::ActiveKind::Swim(_))
                && (self.sensors.iter().any(|s| {
                    s.host_part == root_part
                        && matches!(s.kind, crate::controller::SensorKind::Buoyancy)
                        && matches!(
                            self.sensor_results.get(&s.inst),
                            Some(crate::controller::SensorRuntime::Buoyancy { touching_surface, fully_submerged })
                            if *touching_surface || *fully_submerged
                        )
                }) || self.is_point_underwater(root_xf.pos).is_some());
            let body_in = crate::controller::BodyIn {
                pos: root_xf.pos,
                rot: root_xf.rot,
                v: st.v,
                w: st.w,
                mass: st.mass,
                inertia: st.inertia,
                gravity: self.gravity,
                submerged,
            };
            let ground = self.controllers[idx]
                .ground_sensor
                .and_then(|r| self.sensor_results.get(&r))
                .and_then(|s| s.as_part())
                .copied();
            let climb = self.controllers[idx]
                .climb_sensor
                .and_then(|r| self.sensor_results.get(&r))
                .and_then(|s| s.as_part())
                .copied();
            let cf = crate::controller::compute_force(
                &self.controllers[idx],
                &body_in,
                ground.as_ref(),
                climb.as_ref(),
                dt_step,
            );
            if cf.dv != Vec3::ZERO {
                self.controllers[idx].impulse_applied = true;
            }
            if let Some(b) = self.world.bodies.get_mut(body_handle) {
                if cf.dv != Vec3::ZERO {
                    let v = gv(b.linvel()) + cf.dv;
                    b.set_linvel(rv(v), true);
                }
                if cf.force != Vec3::ZERO {
                    b.add_force(rv(cf.force), true);
                }
                if cf.torque != Vec3::ZERO {
                    b.add_torque(rv(cf.torque), true);
                }
                if b.gravity_scale() != 1.0 {
                    b.set_gravity_scale(1.0, true);
                }
                self.pushed.insert(body_handle);
            }
            if let (Some((f_react, at)), Some(fp)) =
                (cf.floor_reaction, ground.and_then(|g| g.sensed_part))
            {
                if let Some(fb) = self.body_of(fp).filter(|fb| *fb != body_handle) {
                    let due = self.studio.as_ref().is_none_or(|sv| sv.next_solve(fb).1);
                    if let Some(b) = self
                        .world
                        .bodies
                        .get_mut(fb)
                        .filter(|b| b.is_dynamic() && due)
                    {
                        b.add_force_at_point(rv(f_react), rv(at), true);
                        self.pushed.insert(fb);
                    }
                }
            }
        }
    }
}

/// Simulation facts shared with the runtimes (crates/rustudio-engine/src/domains/world.rs) and
/// script requests going the other way, keyed by the simulated document's
/// id (the server's DataModel in Play).
pub mod live {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum SensorOut {
        Part {
            sensed_part: Option<Ref>,
            hit_frame: Xform,
            hit_normal: Vec3,
        },
        Buoyancy {
            touching_surface: bool,
            fully_submerged: bool,
        },
    }

    #[derive(Default, Clone)]
    pub struct Stats {
        pub awake_assemblies: usize,
        pub awake_parts: usize,
        /// workspace:GetPhysicsThrottling() (throttle.rs), 100 when unthrottled.
        pub throttle_pct: Option<f64>,
        /// Part → (assembly angular velocity, assembly centre of mass).
        pub spin: HashMap<Ref, (Vec3, Vec3)>,
        /// ControllerPartSensor / BuoyancySensor → last physics reading.
        pub sensors: HashMap<Ref, SensorOut>,
    }

    /// A DragDetector Physical drag's goal for one part.
    #[derive(Clone, Copy, Debug)]
    pub struct DragGoal {
        /// The grab point in the part's frame.
        pub grab_local: Vec3,
        /// Where the grab point should be (world).
        pub goal: Vec3,
        /// The part's goal orientation (rotation styles).
        pub goal_rot: Option<Quat>,
        pub max_force: f32,
        pub max_torque: f32,
        pub responsiveness: f32,
        pub at_com: bool,
    }

    #[derive(Default)]
    struct Shared {
        stats: HashMap<u64, Stats>,
        spins: HashMap<u64, Vec<(Ref, Vec3)>>,
        /// AssemblyAngularVelocity writes: the assembly's spin becomes this.
        spin_sets: HashMap<u64, Vec<(Ref, Vec3)>>,
        reached: HashMap<u64, Vec<Ref>>,
        /// RocketPropulsion fired: None flying, Some(point) hovering.
        rockets: HashMap<Ref, Option<Vec3>>,
        /// BodyPosition: the goal it last reached (no repeat until it changes).
        bp_done: HashMap<Ref, Vec3>,
        /// DragDetector Physical drags per document.
        drags: HashMap<u64, HashMap<Ref, DragGoal>>,
        /// One-shot AirController.LinearImpulse writes per document.
        air_impulses: HashMap<u64, Vec<(Ref, Vec3)>>,
    }

    pub fn queue_air_impulse(doc: u64, controller: Ref, impulse: Vec3) {
        if impulse.is_finite() && impulse != Vec3::ZERO {
            shared().air_impulses.entry(doc).or_default().push((controller, impulse));
        }
    }

    pub(super) fn take_air_impulses(doc: u64) -> Vec<(Ref, Vec3)> {
        shared().air_impulses.remove(&doc).unwrap_or_default()
    }

    pub fn set_drag(doc: u64, part: Ref, goal: Option<DragGoal>) {
        let mut s = shared();
        match goal {
            Some(g) => {
                s.drags.entry(doc).or_default().insert(part, g);
            }
            None => {
                if let Some(m) = s.drags.get_mut(&doc) {
                    m.remove(&part);
                }
            }
        }
    }

    pub(super) fn drags(doc: u64) -> Vec<(Ref, DragGoal)> {
        shared().drags.get(&doc).map(|m| m.iter().map(|(k, v)| (*k, *v)).collect()).unwrap_or_default()
    }

    fn shared() -> std::sync::MutexGuard<'static, Shared> {
        static S: std::sync::OnceLock<Mutex<Shared>> = std::sync::OnceLock::new();
        S.get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn publish(doc: u64, st: Stats) {
        shared().stats.insert(doc, st);
    }

    /// The client's copy of the server's stats (Play): parts mapped to the
    /// client's refs, so its scripts read angular velocities and awake counts.
    pub fn mirror(from: u64, to: u64, s2c: &rustudio_core::RefMap) {
        let mut sh = shared();
        let Some(st) = sh.stats.get(&from) else { return };
        let sensors = st
            .sensors
            .iter()
            .filter_map(|(k, v)| {
                let ck = *s2c.get(k)?;
                let cv = match *v {
                    SensorOut::Part { sensed_part, hit_frame, hit_normal } => SensorOut::Part {
                        sensed_part: sensed_part.and_then(|p| s2c.get(&p).copied()),
                        hit_frame,
                        hit_normal,
                    },
                    SensorOut::Buoyancy { touching_surface, fully_submerged } => {
                        SensorOut::Buoyancy { touching_surface, fully_submerged }
                    }
                };
                Some((ck, cv))
            })
            .collect();
        let copy = Stats {
            awake_assemblies: st.awake_assemblies,
            awake_parts: st.awake_parts,
            throttle_pct: st.throttle_pct,
            spin: st.spin.iter().filter_map(|(k, v)| s2c.get(k).map(|c| (*c, *v))).collect(),
            sensors,
        };
        sh.stats.insert(to, copy);
    }

    /// The client's own simulation on top of the mirror (Play): its
    /// parts' angular velocities and centres of mass (physics_client.rs).
    pub fn overlay_spins(doc: u64, spins: impl IntoIterator<Item = (Ref, (Vec3, Vec3))>) {
        let mut sh = shared();
        let st = sh.stats.entry(doc).or_default();
        st.spin.extend(spins);
    }

    pub fn with_stats<R>(doc: u64, f: impl FnOnce(&Stats) -> R) -> Option<R> {
        shared().stats.get(&doc).map(f)
    }

    pub fn queue_spin(doc: u64, r: Ref, dw: Vec3) {
        shared().spins.entry(doc).or_default().push((r, dw));
    }

    pub(super) fn take_spins(doc: u64) -> Vec<(Ref, Vec3)> {
        shared().spins.remove(&doc).unwrap_or_default()
    }

    /// The queued angular impulses (`queue_spin`) of `doc` on the parts `mine` picks.
    pub fn take_spins_of(doc: u64, mine: impl Fn(Ref) -> bool) -> Vec<(Ref, Vec3)> {
        let mut sh = shared();
        let Some(list) = sh.spins.get_mut(&doc) else { return Vec::new() };
        let (out, rest): (Vec<_>, Vec<_>) = std::mem::take(list).into_iter().partition(|(r, _)| mine(*r));
        *list = rest;
        out
    }

    /// A script set a part's AssemblyAngularVelocity (its assembly spins at
    /// `w` from the next step; an anchored part keeps the property instead).
    pub fn queue_spin_set(doc: u64, r: Ref, w: Vec3) {
        shared().spin_sets.entry(doc).or_default().push((r, w));
    }

    pub(super) fn take_spin_sets(doc: u64) -> Vec<(Ref, Vec3)> {
        shared().spin_sets.remove(&doc).unwrap_or_default()
    }

    /// The queued AssemblyAngularVelocity writes of `doc` on the parts `mine`
    /// picks (the owning client's writes on its own character).
    pub fn take_spin_sets_of(doc: u64, mine: impl Fn(Ref) -> bool) -> Vec<(Ref, Vec3)> {
        let mut sh = shared();
        let Some(list) = sh.spin_sets.get_mut(&doc) else { return Vec::new() };
        let (out, rest): (Vec<_>, Vec<_>) = std::mem::take(list).into_iter().partition(|(r, _)| mine(*r));
        *list = rest;
        out
    }

    pub(super) fn push_reached(doc: u64, v: Vec<Ref>) {
        if !v.is_empty() {
            shared().reached.entry(doc).or_default().extend(v);
        }
    }

    /// Movers that reached their target since the last call.
    pub fn take_reached(doc: u64) -> Vec<Ref> {
        shared().reached.remove(&doc).unwrap_or_default()
    }

    pub fn rocket_fire(r: Ref) {
        shared().rockets.insert(r, None);
    }

    pub fn rocket_abort(r: Ref) {
        shared().rockets.remove(&r);
    }

    /// None = not fired; Some(None) flying; Some(Some(p)) hovering at p.
    pub fn rocket(r: Ref) -> Option<Option<Vec3>> {
        shared().rockets.get(&r).copied()
    }

    pub(super) fn rocket_hold(r: Ref, at: Vec3) {
        shared().rockets.insert(r, Some(at));
    }

    /// True once per goal when `near`.
    pub(super) fn bp_check(r: Ref, goal: Vec3, near: bool) -> bool {
        let mut s = shared();
        if s.bp_done.get(&r).is_some_and(|g| *g != goal) {
            s.bp_done.remove(&r);
        }
        if near && !s.bp_done.contains_key(&r) {
            s.bp_done.insert(r, goal);
            return true;
        }
        false
    }

    /// A BodyPosition's Position was set: it may fire again (Studio fires
    /// even for a goal it already sits at).
    pub fn bp_rearm(r: Ref) {
        shared().bp_done.remove(&r);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HumShape {
    pub hip: f32,
    pub root_size: Vec3,
    pub box_lo: Vec3,
    pub box_hi: Vec3,
    pub root_lift: f32,
    /// The character's mass and how many parts it has (water drag).
    pub mass: f32,
    pub parts: u32,
    /// An R6 rig (Torso, no UpperTorso): its wall contact differs (round 26).
    pub r6: bool,
}

/// The floor the rays found: mean hit height, normal and point, and the
/// part of the first hit.
#[derive(Debug, Clone, Copy)]
pub struct HumFloor {
    pub y: f32,
    pub normal: Vec3,
    pub point: Vec3,
    pub part: Option<Ref>,
}

/// One frame of `move_humanoid`.
#[derive(Debug, Default)]
pub struct HumMove {
    pub touched: Vec<Ref>,
    /// Standing on a floor (rays) or resting on the body box.
    pub grounded: bool,
    pub jumped: bool,
    /// Still Jumping: holding the take-off speed against a wall.
    pub jumping: bool,
    pub floor: Option<Ref>,
    /// The root's velocity (what it really moved, per second).
    pub velocity: Vec3,
    /// A wall it walked into (horizontal normal, pointing out of the wall).
    pub wall: Option<Vec3>,
}

impl Physics {
    /// Studio's floor finder (, called by
    ///): straight down from the root's local
    /// (0, −0.4·size.y, k·0.4·size.z), k = 0, 1, −1, 2, −2 (
    ///); if none hits, from the corners (±0.4·size.x,
    /// ±0.4·size.z). Length 0.3 × (HipHeight + size.y)
    /// (FInt ExtraFloorRaycastDistanceHipHeightPercent = 30) + HipHeight ×
    /// 1.5 with a floor already, 1.1 without.
    /// Sizes count at least 0.05. The hits are averaged. A ray that starts
    /// inside a part doesn't hit that part (Roblox raycasts).
    /// Jumping's ceiling check: rays straight up from the root
    /// part, first from (0, −0.4·size.y, 0) and, if that one is clear, from
    /// the four corners (±0.4·size.x, −0.4·size.y, ±0.4·size.z) (.rdata
    /// Studio = 0.4), each 1.5 × the root's height (.rdata Studio)
    /// plus the Head's height long, sizes not under 0.05; anything that is
    /// not the character ends the take-off.
    pub fn jump_ceiling<S: std::hash::BuildHasher>(&self, root: Vec3, rot: Quat, root_size: Vec3, head_height: Option<f32>, own: &std::collections::HashSet<Ref, S>) -> bool {
        let size = root_size.max(Vec3::splat(mech::FLOOR_RAY_MIN_SIZE));
        let len = 1.5 * size.y + head_height.map_or(0.0, |h| h.max(mech::FLOOR_RAY_MIN_SIZE));
        let groups = self.interaction(&self.char_group);
        let by_collider = &self.by_collider;
        let link = &self.link;
        let keep = |h: rp::ColliderHandle, _: &rp::Collider| by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !link.hides_from(h, by_collider, own);
        let qp = self.world.query_pipeline_with_filter(rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&keep));
        let hit = |local: Vec3| {
            let ray = rp::Ray::new(rv(root + rot * local), rp::Vector::new(0.0, 1.0, 0.0));
            qp.cast_ray(&ray, len, true).is_some()
        };
        let s = size * 0.4;
        hit(Vec3::new(0.0, -s.y, 0.0))
            || [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)].iter().any(|(i, j)| hit(Vec3::new(i * s.x, -s.y, j * s.z)))
    }

    /// Casts a fast BVH ray from `from` (audio listener) to `to` (3D sound emitter)
    /// ignoring `ignore_part` and sensors, returning acoustic occlusion in `0.0..=1.0`
    /// weighted by the obstructing part's `PhysicalProperties.AcousticAbsorption`.
    pub fn acoustic_occlusion(&self, doc: &Document, from: Vec3, to: Vec3, ignore_part: Ref) -> f32 {
        let delta = to - from;
        let len = delta.length();
        if len <= 1.5 {
            return 0.0;
        }
        let dir = delta / len;
        let by_collider = &self.by_collider;
        let keep = |h: rp::ColliderHandle, _: &rp::Collider| {
            by_collider.get(&h).is_none_or(|&r| r != ignore_part)
        };
        let qp = self.world.query_pipeline_with_filter(
            rp::QueryFilter::default().exclude_sensors().predicate(&keep),
        );
        // Stop 0.25 studs short of emitter center so we don't hit the emitter's own surface.
        let ray = rp::Ray::new(rv(from + dir * 0.25), rv(dir));
        let Some((hit_h, _toi)) = qp.cast_ray(&ray, (len - 0.5).max(0.0), true) else {
            return 0.0;
        };
        let Some(&hit_part) = self.by_collider.get(&hit_h) else {
            return 0.5;
        };
        let absorption = phys_props(doc, hit_part).acoustic_absorption;
        (0.35 + 0.65 * absorption.clamp(0.0, 1.0)).clamp(0.25, 1.0)
    }

    pub fn find_floor<S: std::hash::BuildHasher>(&self, root: Vec3, rot: Quat, sh: &HumShape, had_floor: bool, own: &std::collections::HashSet<Ref, S>) -> Option<HumFloor> {
        let size = sh.root_size.max(Vec3::splat(mech::FLOOR_RAY_MIN_SIZE));
        let len = mech::FLOOR_RAY_EXTRA * (sh.hip + size.y)
            + sh.hip * if had_floor { mech::FLOOR_RAY_HIP_HELD } else { mech::FLOOR_RAY_HIP_FREE };
        self.find_floor_len(root, rot, size, len, had_floor, own)
    }

    /// Floor ray fan with an explicit ray length (`ControllerPartSensor.SearchDistance`).
    pub fn find_floor_len<S: std::hash::BuildHasher>(&self, root: Vec3, rot: Quat, size: Vec3, len: f32, had_floor: bool, own: &std::collections::HashSet<Ref, S>) -> Option<HumFloor> {
        let size = size.max(Vec3::splat(mech::FLOOR_RAY_MIN_SIZE));
        let s = size * mech::FLOOR_RAY_SPREAD;
        if len <= 0.0 {
            return None;
        }
        let groups = self.interaction(&self.char_group);
        let by_collider = &self.by_collider;
        let base_keep = |h: rp::ColliderHandle, _: &rp::Collider| {
            by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !self.link.hides_from(h, by_collider, own)
        };
        let base_qp = self.world.query_pipeline_with_filter(
            rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&base_keep),
        );
        let cast = |o: Vec3| -> Option<(f32, Vec3, rp::ColliderHandle)> {
            let ray = rp::Ray::new(rv(o), rp::Vector::new(0.0, -1.0, 0.0));
            let (h0, hit0) = base_qp.cast_ray_and_get_normal(&ray, len, true)?;
            if hit0.time_of_impact > 1e-5 {
                return Some((hit0.time_of_impact, gv(hit0.normal), h0));
            }
            let mut inside = [h0; 4];
            let mut inside_len = 1usize;
            for _ in 1..4 {
                let slice = &inside[..inside_len];
                let keep = |h: rp::ColliderHandle, _: &rp::Collider| {
                    by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !slice.contains(&h) && !self.link.hides_from(h, by_collider, own)
                };
                let qp = self.world.query_pipeline_with_filter(
                    rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&keep),
                );
                let (h, hit) = qp.cast_ray_and_get_normal(&ray, len, true)?;
                if hit.time_of_impact <= 1e-5 {
                    inside[inside_len] = h;
                    inside_len += 1;
                    continue;
                }
                return Some((hit.time_of_impact, gv(hit.normal), h));
            }
            None
        };
        // The two outer rays (k = ±2) only add to a floor one of the three
        // inner rays found. Measured in Studio 0.747 over 0.2-stud strips: a
        // strip under k = 0, +1 or −1 alone holds the character; strips under
        // +2, −2 or both don't (it falls at once); with an inner hit the
        // outer hits are in the average (standing height across a 0.5 step
        // changes 0.1 at each of ±0.8, ±0.4, 0 × size.z).
        let mut hits: [(Vec3, (f32, Vec3, rp::ColliderHandle)); 5] =
            [(Vec3::ZERO, (0.0, Vec3::ZERO, rp::ColliderHandle::invalid())); 5];
        let mut hits_len = 0usize;
        for k in mech::FLOOR_RAYS_ALONG {
            if k.abs() > 1.0 && hits_len == 0 {
                break;
            }
            let o = root + rot * Vec3::new(0.0, -s.y, k * s.z);
            if let Some(h) = cast(o) {
                hits[hits_len] = (o, h);
                hits_len += 1;
            }
        }
        if hits_len == 0 {
            for (cx, cz) in mech::FLOOR_RAYS_CORNERS {
                let o = root + rot * Vec3::new(cx * s.x, -s.y, cz * s.z);
                if let Some(h) = cast(o) {
                    hits[hits_len] = (o, h);
                    hits_len += 1;
                }
            }
        }
        let hits = &hits[..hits_len];
        if crate::physics::hum_debug() {
            eprintln!(
                "HUMFLOOR root={:.3},{:.3},{:.3} len={len:.3} held={had_floor} s={:?} hits {:?}",
                root.x,
                root.y,
                root.z,
                s,
                hits.iter().map(|(o, (t, _, h))| (o.z, o.y - t, self.by_collider.get(h).copied())).collect::<Vec<_>>()
            );
        }
        let first = hits.first()?.1 .2;
        let n = hits.len() as f32;
        let mut y = 0.0;
        let mut normal = Vec3::ZERO;
        let mut point = Vec3::ZERO;
        for (o, (t, nrm, _)) in hits {
            y += o.y - t;
            normal += *nrm;
            point += *o - Vec3::Y * *t;
        }
        let normal = normal.normalize_or(Vec3::Y);
        Some(HumFloor { y: y / n, normal, point: point / n, part: self.by_collider.get(&first).copied() })
    }

    /// A floor part's velocity at a point: its body's if it moves, else what
    /// a script gave the anchored part (AssemblyLinearVelocity / Velocity,
    /// AssemblyAngularVelocity: a conveyor or a turntable).
    fn floor_velocity(&self, doc: &Document, part: Ref, at: Vec3) -> (Vec3, Vec3) {
        if let Some(b) = self.body_of(part).and_then(|b| self.world.bodies.get(b)) {
            if b.is_dynamic() {
                let w = gv(b.angvel());
                let c = gv(b.center_of_mass());
                return (gv(b.linvel()) + w.cross(at - c), w);
            }
        }
        let inst = doc.dom.get_by_ref(part);
        let get_v3 = |key: rbx_dom_weak::Ustr| -> Option<Vec3> {
            vec3_of(inst.and_then(|i| i.properties.get(&key)).cloned())
        };
        let lin = self
            .anchored_vel
            .get(&part)
            .copied()
            .or_else(|| get_v3(rustudio_core::ukey!("AssemblyLinearVelocity")))
            .or_else(|| get_v3(rustudio_core::ukey!("Velocity")))
            .unwrap_or(Vec3::ZERO);
        let ang = get_v3(rustudio_core::ukey!("AssemblyAngularVelocity"))
            .or_else(|| get_v3(rustudio_core::ukey!("RotVelocity")))
            .unwrap_or(Vec3::ZERO);
        if ang == Vec3::ZERO {
            return (lin, Vec3::ZERO);
        }
        let c = xform_of(doc, part).map(|x| x.pos).unwrap_or(at);
        (lin + ang.cross(at - c), ang)
    }

    /// The friction between a character and its floor: Roblox's weighted
    /// mix (f₁w₁ + f₂w₂) / (w₁ + w₂), the character's parts being Plastic
    /// (0.3, weight 1).
    fn floor_friction(&self, doc: &Document, part: Ref, at: Vec3) -> f32 {
        if doc.class_of(part).is_some_and(|c| c == "Terrain") {
            if let Some(m) = self.terrain_material_under(at + Vec3::Y * 0.1) {
                let (f, _, w, _) = mech::terrain_material_phys(m);
                return (f * w + mech::PART_FRICTION) / (w + 1.0);
            }
            return (mech::TERRAIN_FRICTION + mech::PART_FRICTION) * 0.5;
        }
        if let Some((f, w)) = self.link.friction_of(part) {
            return (f * w + mech::PART_FRICTION) / (w + 1.0);
        }
        let (f, w) = match doc.prop(part, "CustomPhysicalProperties") {
            Some(Variant::PhysicalProperties(rbx_dom_weak::types::PhysicalProperties::Custom(c))) => {
                (c.friction(), c.friction_weight())
            }
            _ => (mech::PART_FRICTION, 1.0),
        };
        (f * w + mech::PART_FRICTION) / (w + 1.0)
    }

    /// Studio's Humanoid on its feet or in the air (round 22): the floor
    /// rays each 1/240 s step (Studio's rate), a spring lifting the root to
    /// floor + HipHeight + half the root (v = 39 × the gap, fitted to
    /// Studio's step-ups and landings) while gravity alone brings it down,
    /// the walk turned into the floor's plane at full WalkSpeed, the floor's
    /// own velocity carried (and its spin), braking limited by friction,
    /// and the body box (yaw-turned) colliding and pushing loose parts.
    #[allow(clippy::too_many_arguments)]
    pub fn move_humanoid(
        &mut self,
        doc: &Document,
        c: &mut CharBody,
        yaw: &mut f32,
        sh: &HumShape,
        walk: Vec3,
        jump_velocity: Option<f32>,
        support: bool,
        dt: f32,
        own: &std::collections::HashSet<Ref>,
    ) -> HumMove {
        let n = ((dt * mech::STUDIO_PHYSICS_HZ).ceil() as usize).clamp(1, 12);
        let h = dt / n as f32;
        let mid = (sh.box_hi + sh.box_lo) * 0.5;
        let shape = hum_body_shape(sh);
        let groups = self.interaction(&self.char_group);
        let mut out = HumMove::default();
        let start = c.pos;
        let mut touched: HashSet<Ref> = HashSet::default();
        let mut pushes: Vec<(rp::ColliderHandle, Vec3)> = Vec::new();
        let rest = sh.hip + sh.root_size.y * 0.5;
        for _ in 0..n {
            let root = c.pos + Vec3::Y * sh.root_lift;
            let rot = Quat::from_rotation_y(*yaw);
            // PlatformStand: no hip support, the body drops onto its box.
            let floor = support.then(|| self.find_floor(root, rot, sh, c.had_floor, own)).flatten();
            let target = floor.map(|f| f.y + rest);
            // Rising from a jump: the floor no longer holds it.
            if c.jump_rise && c.vel.y <= 0.0 {
                c.jump_rise = false;
            }
            let mut on_floor = target.is_some() && !c.jump_rise;
            if !on_floor {
                c.standing = false;
            } else if target.is_some_and(|t| root.y - t <= mech::HUMANOID_LAND_GAP) {
                c.standing = true;
            }
            if on_floor && c.standing {
                c.air_time = 0.0;
            } else {
                c.air_time += h;
            }
            // Coyote time: just off a ledge (falling, not from a jump) a jump
            // still takes off.
            let coyote = !on_floor
                && !c.jump_rise
                && c.vel.y <= 0.0
                && c.air_time <= mech::HUMANOID_COYOTE_S;
            if let (Some(v), true, false) = (jump_velocity, (on_floor && c.standing) || coyote || c.free_jump, out.jumped) {
                if let Some(direction) = c.climb_jump.take() {
                    c.vel += direction * (v - c.vel.dot(direction)).max(0.0);
                } else {
                    c.vel.y = v;
                }
                c.jump_rise = true;
                c.free_jump = false;
                out.jumped = true;
                on_floor = false;
                // Against a wall (walking into it) the wall's friction keeps
                // Studio's Jumping step from reaching the take-off speed, so
                // it re-applies it each step (: until 1.06 ×
                // GetJumpVelocity − v·up ≤ 1e-6), and brakes the rise after.
                c.jump_speed = v;
                c.jump_hold = 0.0;
                c.wall_grip = 0.0;
                // Straight in Studio's Jumping still lasts one step (the body
                // bounces straight off), only the brake: wall_jump 0.013 s.
                if let Some(wn) = c.wall {
                    let flat = Vec3::new(walk.x, 0.0, walk.z);
                    let into = -flat.dot(wn);
                    if into > 0.0 {
                        let slide = (flat + wn * into).length();
                        if slide > mech::HUMANOID_JUMP_WALL_SLIDE_MIN * flat.length() {
                            c.jump_hold = mech::HUMANOID_JUMP_WALL_HOLD_S;
                        }
                        c.wall_grip = mech::HUMANOID_WALL_AIR_GRIP_S;
                    }
                }
            }
            if on_floor {
                c.jump_hold = 0.0;
                c.wall_grip = 0.0;
            }
            // Walking: on a floor, in its plane at the same speed; into a
            // wall, its friction slows the slide along it on a floor (Studio:
            // 8.62 instead of 11.31 studs/s at 45° into Plastic) and in the
            // air the push into it speeds the slide up (round 25).
            let mut want = Vec3::new(walk.x, 0.0, walk.z);
            let mut pressed = false;
            if let Some(wn) = c.wall.filter(|_| !c.walk_exact) {
                let into = -want.dot(wn);
                pressed = into > 0.0;
                if into > 0.0 {
                    let tangent = want + wn * into;
                    let t_len = tangent.length();
                    if t_len > 1e-4 {
                        let dir = tangent / t_len;
                        // Held flush the slide loses the wall's Coulomb
                        // friction (Plastic 0.3: corner 7.92, R6 wall_jump_diag
                        // after landing 2.87); walked into, the body bounces
                        // off it and loses less on average (round 25's 0.24).
                        let f = if c.wall_friction > 0.0 { c.wall_friction } else { mech::PART_FRICTION };
                        let mu = if c.wall_bounce { f * mech::HUMANOID_WALL_BOUNCE_FRICTION } else { f };
                        let goal = if on_floor {
                            (t_len - mu * into).max(0.0)
                        } else {
                            let push = if sh.r6 { mech::HUMANOID_WALL_AIR_PUSH_R6 } else { mech::HUMANOID_WALL_AIR_PUSH };
                            t_len + push * into
                        };
                        // The air's faster slide builds up at a limited rate,
                        // and wears off after landing. Right after a jump
                        // into the wall it waits: held Jumping it keeps the
                        // floor's slide, then the wall's grip slows it (Studio
                        // R6 2.89 for 0.04 s, ~20 studs/s² for 0.1 s, then
                        // up to 10.6 at ~75; round 26).
                        let have = Vec3::new(c.vel.x, 0.0, c.vel.z).dot(dir);
                        let rate = if on_floor {
                            mech::HUMANOID_WALL_LAND_DECEL
                        } else if c.jump_hold > 0.0 {
                            0.0
                        } else if c.wall_grip > 0.0 {
                            mech::HUMANOID_WALL_GRIP_SLIDE_ACCEL
                        } else {
                            mech::HUMANOID_WALL_AIR_ACCEL
                        };
                        let step = rate * h;
                        let along = if on_floor { goal.max(have - step) } else { goal.min(have.max(0.0) + step) };
                        want = dir * along - wn * into;
                    }
                }
            }
            let mut spin = 0.0;
            if let (true, Some(f), false) = (on_floor, floor, c.walk_exact) {
                let nrm = f.normal;
                if nrm.y > 1e-3 && want.length_squared() > 1e-8 {
                    let p = want - nrm * nrm.dot(want);
                    if p.length_squared() > 1e-8 {
                        let p = p.normalize() * want.length();
                        want = Vec3::new(p.x, 0.0, p.z);
                    }
                }
                if let Some(part) = f.part {
                    let (fv, w) = self.floor_velocity(doc, part, f.point);
                    want += Vec3::new(fv.x, 0.0, fv.z);
                    spin = w.y;
                }
            }
            let cur = Vec3::new(c.vel.x, 0.0, c.vel.z);
            let next = match (on_floor, floor) {
                _ if c.walk_exact => want,
                // On a floor the velocity changes at most as fast as friction
                // allows, speeding up and braking alike (Studio: 0 → 16 in
                // 0.13 s and back on Friction 0.05; at once on Plastic).
                (true, Some(f)) => {
                    let mu = f.part.map(|p| self.floor_friction(doc, p, Vec3::new(c.pos.x, f.y, c.pos.z))).unwrap_or(mech::PART_FRICTION);
                    let a = mech::HUMANOID_BRAKE_BASE + mech::HUMANOID_BRAKE_PER_FRICTION * mu;
                    let d = want - cur;
                    let step = a * h;
                    if d.length() <= step { want } else { cur + d.normalize() * step }
                }
                // Wall slide above already limits acceleration, including
                // the Jumping hold/grip phases. Do not limit it a second time.
                _ if pressed => want,
                // Freefall applies a bounded force to close velocity error,
                // rather than replacing horizontal velocity each substep.
                // gain getter = 150, cap = 143.
                _ => {
                    let acceleration = ((want - cur) * mech::HUMANOID_VELOCITY_GAIN)
                        .clamp_length_max(mech::HUMANOID_AIR_ACCEL);
                    cur + acceleration * h
                },
            };
            c.vel.x = next.x;
            c.vel.z = next.z;
            *yaw += spin * h;
            // Up: the spring to the floor; down: gravity (moved by the
            // velocity before gravity, as Studio's 240 Hz step).
            let spring = matches!((on_floor, target), (true, Some(t)) if root.y < t);
            if spring {
                c.vel.y = mech::HUMANOID_ALTITUDE_GAIN * (target.unwrap_or(root.y) - root.y);
            }
            // Jumping into a wall: the take-off speed held (Jumping), then the
            // wall's friction braking the rise for a moment (round 26).
            let mut held = false;
            if !on_floor && c.jump_hold > 0.0 {
                if pressed {
                    c.vel.y = c.jump_speed;
                    held = true;
                    out.jumping = true;
                    c.jump_hold -= h;
                } else {
                    c.jump_hold = 0.0;
                }
            } else if !on_floor && c.wall_grip > 0.0 {
                if pressed && c.vel.y > 0.0 {
                    c.vel.y = (c.vel.y - mech::HUMANOID_WALL_AIR_GRIP * h).max(0.0);
                }
                c.wall_grip -= h;
            }
            let desired = c.vel * h;
            if !spring && !held {
                c.vel.y -= self.gravity * h;
            }
            // The body box.
            let center = root + rot * mid;
            let at = rp::Pose::from_parts(rv(center), yaw_rot(*yaw));
            let by_collider = &self.by_collider;
            let not_own = |hd: rp::ColliderHandle, _: &rp::Collider| by_collider.get(&hd).is_none_or(|r| !own.contains(r)) && !self.link.hides_from(hd, by_collider, own);
            let qp = self.world.query_pipeline_with_filter(
                rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&not_own),
            );
            // Of the walls it pushes into, the one it already faces most (in
            // an inside corner Studio's body stays flush to the wall it slid
            // along; the last contact rapier reports changes from step to
            // step and turned it to the other one: round 25, corner lane).
            let facing = rot * Vec3::NEG_Z;
            let walk_flat = Vec3::new(walk.x, 0.0, walk.z);
            let mut wall_now: Option<(Vec3, f32, rp::ColliderHandle)> = None;
            let colliders = &self.world.colliders;
            let mv = self.hum_controller.move_shape(h, &qp, &*shape, &at, rv(desired), |hit| {
                let nrm = -gv(hit.hit.normal1);
                pushes.push((hit.handle, nrm));
                // A box wall counts by the face it was met on: the cut edges
                // meeting a wall's end edge give slanted contact normals, which
                // would turn the body (two walls' ends either side of a gap).
                let nrm = match colliders.get(hit.handle).filter(|c| c.shape().as_cuboid().is_some()) {
                    Some(col) => {
                        let x = xform(col.position());
                        let l = x.rot.transpose() * nrm;
                        let a = l.abs();
                        let axis = if a.x >= a.y && a.x >= a.z {
                            Vec3::X * l.x.signum()
                        } else if a.y >= a.z {
                            Vec3::Y * l.y.signum()
                        } else {
                            Vec3::Z * l.z.signum()
                        };
                        x.rot * axis
                    }
                    None => nrm,
                };
                if nrm.y.abs() < mech::HUMANOID_WALL_NORMAL_Y {
                    let wn = Vec3::new(-nrm.x, 0.0, -nrm.z).normalize_or_zero();
                    let faced = -facing.dot(wn);
                    if walk_flat.dot(wn) < 0.0 && wall_now.is_none_or(|(_, f, _)| faced > f + 1e-3) {
                        wall_now = Some((wn, faced, hit.handle));
                    }
                }
            });
            let moved = gv(mv.translation);
            c.pos += moved;
            // A wall met on a floor is walked into (the body bounces off it);
            // one it already pressed into in the air it lands against flush.
            match wall_now {
                None => c.wall_bounce = false,
                Some((_, _, hd)) => {
                    if c.wall.is_none() {
                        c.wall_bounce = on_floor;
                        c.wall_friction = self
                            .by_collider
                            .get(&hd)
                            .map(|p| self.floor_friction(doc, *p, c.pos))
                            .unwrap_or(mech::PART_FRICTION);
                    } else if !on_floor {
                        c.wall_bounce = false;
                    }
                }
            }
            c.wall = wall_now.map(|(wn, _, _)| wn);
            if c.wall.is_some() {
                out.wall = c.wall;
            }
            if desired.y > 1e-5 && moved.y < desired.y * 0.5 {
                // Head against a ceiling: bounces back down.
                c.vel.y = -mech::HUMANOID_CEILING_BOUNCE * c.vel.y.max(0.0);
            } else if desired.y < -1e-5 && moved.y > desired.y * 0.5 {
                // The body box rests on something.
                c.vel.y = c.vel.y.max(0.0);
                if !on_floor {
                    out.grounded = true;
                }
            }
            c.had_floor = on_floor;
            if on_floor {
                out.grounded = true;
                out.floor = floor.and_then(|f| f.part);
            } else if !out.grounded {
                out.floor = None;
            }
            let _ = &qp;
        }
        // The last step decides.
        let root = c.pos + Vec3::Y * sh.root_lift;
        let floor = c.had_floor.then(|| self.find_floor(root, Quat::from_rotation_y(*yaw), sh, true, own)).flatten();
        c.free_jump = false;
        out.grounded = c.had_floor || out.grounded && c.vel.y.abs() < 1e-3;
        out.floor = floor.and_then(|f| f.part).or(if out.grounded { out.floor } else { None });
        out.velocity = (c.pos - start) / dt.max(1e-6);
        c.grounded = out.grounded;
        // Loose parts it walked into are pushed along at its speed.
        let push_v = Vec3::new(c.vel.x, 0.0, c.vel.z);
        for (hd, dir) in pushes {
            let Some(body) = self.world.colliders.get(hd).and_then(|col| col.parent()) else { continue };
            let Some(b) = self.world.bodies.get_mut(body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            let d = Vec3::new(dir.x, 0.0, dir.z).normalize_or_zero();
            let along = push_v.dot(d);
            if along <= 0.0 {
                continue;
            }
            let v = gv(b.linvel());
            let have = v.dot(d);
            if have < along {
                b.set_linvel(rv(v + d * (along - have)), true);
            }
        }
        // Touches include sensors (CanCollide = false parts), and reach down
        // to the feet: the legs touch what they don't collide with (a lava
        // pad on the floor fires Touched in Studio).
        let lo = Vec3::new(sh.box_lo.x, sh.box_lo.y - sh.hip, sh.box_lo.z);
        let t_half = (sh.box_hi - lo) * 0.5;
        let t_mid = (sh.box_hi + lo) * 0.5;
        let probe = rp::Cuboid::new(rv(t_half + Vec3::splat(0.1)));
        let qp = self.world.query_pipeline();
        let at = rp::Pose::from_parts(rv(root + Quat::from_rotation_y(*yaw) * t_mid), yaw_rot(*yaw));
        touched.extend(qp.intersect_shape(at, &probe).filter_map(|(hd, _)| self.by_collider.get(&hd).copied()));
        // Its floor too (the box floats above it).
        if let Some(f) = out.floor {
            touched.insert(f);
        }
        out.touched = touched.into_iter().collect();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // (the module's maps hash with FxHash; the functions under test take std's sets)
    use std::collections::HashSet;
    use rbx_dom_weak::types::{CFrame, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    /// Terrain water is found by point (what starts Humanoid Swimming).
    #[test]
    fn water_by_point() {
        let mut doc = Document::new_place();
        let mut p = Physics::new(&mut doc);
        let mut v = terrain::Voxels::empty();
        for x in 0..4 {
            for y in 0..3 {
                for z in 0..4 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
            }
        }
        p.voxels = Some(std::sync::Arc::new(v));
        assert!(p.water_at(Vec3::new(6.0, 6.0, 6.0)) > 0.99);
        assert_eq!(p.water_at(Vec3::new(6.0, 13.0, 6.0)), 0.0);
        assert_eq!(p.water_at(Vec3::new(-1.0, 6.0, 6.0)), 0.0);
        // The surface over a point: the column's top (three voxels: 12).
        assert_eq!(p.water_top(Vec3::new(6.0, 1.0, 6.0)), Some(12.0));
        assert_eq!(p.water_top(Vec3::new(6.0, 13.0, 6.0)), None);
    }

    #[test]
    fn humanoid_part_ladder_sensor() {
        for spacing in [0.4, 0.7, 1.2] {
            let rungs = (0..40).map(|i| part("Rung", Vec3::new(0.0, i as f32 * spacing, -1.0), true)
                .with_property("Size", Vector3::new(4.0, 0.2, 0.5))).collect();
            let (doc, p) = hum_world(rungs);
            assert!(p.ladder_ahead(&doc, Vec3::new(0.0, 10.0, 0.0), -Vec3::Z, &HashSet::default()), "spacing {spacing}");
        }
        for spacing in [4.0, 6.0] {
            let (doc, p) = hum_world((0..20).map(|i| part("Rung", Vec3::new(0.0, i as f32 * spacing, -1.0), true)
                .with_property("Size", Vector3::new(4.0, 0.2, 0.5))).collect());
            assert!(!p.ladder_ahead(&doc, Vec3::new(0.0, 10.6, 0.0), -Vec3::Z, &HashSet::default()));
        }
        let (doc, p) = hum_world(vec![part("Wall", Vec3::new(0.0, 10.0, -1.0), true)
            .with_property("Size", Vector3::new(4.0, 30.0, 0.5))]);
        assert!(!p.ladder_ahead(&doc, Vec3::new(0.0, 10.0, 0.0), -Vec3::Z, &HashSet::default()));
    }

    fn sensor_truss(y: f32) -> InstanceBuilder {
        InstanceBuilder::new("TrussPart").with_name("SensorTruss")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(2.0, 0.1, 0.2))
            .with_property("CFrame", CFrame::new(Vector3::new(0.0, y, -0.8), CFrame::identity().orientation))
    }

    #[test]
    fn ladder_scan_uses_rig_height() {
        let (doc, p) = hum_world(vec![sensor_truss(6.0)]);
        let own = HashSet::default();
        assert!(!p.ladder_ahead_scaled(&doc, Vec3::Y * 10.0, -Vec3::Z, 3.0, 0.7, &own));
        assert!(p.ladder_ahead_scaled(&doc, Vec3::Y * 10.0, -Vec3::Z, 6.0, 0.7, &own));
    }

    fn truss_box(centre: Vec3, size: Vec3, tilt_deg: f32) -> InstanceBuilder {
        let (sn, cs) = tilt_deg.to_radians().sin_cos();
        let rot = rbx_dom_weak::types::Matrix3::new(Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(0.0, cs, -sn), Vector3::new(0.0, sn, cs));
        InstanceBuilder::new("TrussPart").with_name("T")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(size.x, size.y, size.z))
            .with_property("CFrame", CFrame::new(Vector3::new(centre.x, centre.y, centre.z), rot))
    }

    fn slab(z0: f32) -> InstanceBuilder {
        part("Slab", Vec3::new(0.0, 8.5, (3.0 + z0) / 2.0), true)
            .with_property("Size", Vector3::new(4.0, 1.0, 3.0 - z0))
    }

    /// Own hidden Studio pid 6184, R6, gravity 0, root near Y 10.3 walking
    /// at a 2-stud truss spanning Y 6.9..8.9 (face 0.5 ahead): with no slab,
    /// or a slab (top 9) under the root reaching only Z 0.1..3, it climbed
    /// (Climbing at root 10.378); the same slab reaching Z −1..3 — into the
    /// broad query box — stopped it: its floor hit lifted the samples above
    /// the truss.
    #[test]
    fn ladder_floor_adjusts_scan_origin() {
        let own = HashSet::default();
        let root = Vec3::new(0.0, 10.3, 0.0);
        let truss = || truss_box(Vec3::new(0.0, 7.9, -1.5), Vec3::splat(2.0), 0.0);
        let (doc, p) = hum_world(vec![truss()]);
        assert!(p.ladder_ahead_scaled(&doc, root, -Vec3::Z, 3.0, 0.7, &own), "no slab");
        let (doc, p) = hum_world(vec![truss(), slab(0.1)]);
        assert!(p.ladder_ahead_scaled(&doc, root, -Vec3::Z, 3.0, 0.7, &own), "slab outside the box");
        let (doc, p) = hum_world(vec![truss(), slab(-1.0)]);
        assert!(!p.ladder_ahead_scaled(&doc, root, -Vec3::Z, 3.0, 0.7, &own), "slab inside the box");
    }

    /// The broad query box ends at root.Y + 1 (Studio):
    /// Studio pid 6184, root Y 10, 2-stud truss bottom at 10.9 climbed,
    /// at 11.1 did not (the samples alone would reach root + 1.157).
    #[test]
    fn ladder_query_box_ends_above_root() {
        let own = HashSet::default();
        for (bottom, found) in [(10.5, true), (10.9, true), (11.1, false), (11.5, false)] {
            let (doc, p) = hum_world(vec![truss_box(Vec3::new(0.0, bottom + 1.0, -1.5), Vec3::splat(2.0), 0.0)]);
            assert_eq!(p.ladder_ahead_scaled(&doc, Vec3::Y * 10.0, -Vec3::Z, 3.0, 0.7, &own), found, "bottom {bottom}");
        }
    }

    /// The ledge probe place's lanes (own hidden Studio, ledge-r6.rbxlx and
    /// ledge-r15.rbxlx, 2026-11-11): the character starts at the origin
    /// facing −Z and walks at 16; every face is at z = −6. `block<h>`: an
    /// 8 × h × 6 block on the floor; `shelf<a>to<b>` / `table2to3`: the same
    /// with nothing under it from the floor to a; `rung2.6`: one 2 × 0.4 × 1
    /// bar at 2.6–3.0; `truss` a 2 × 12 × 2 TrussPart; `rungs` 12 bars
    /// 2 × 0.4 × 1 every stud (top 12); `+platform`: a 10 × 12 × 10 block
    /// right behind it.
    fn ledge_lane(kind: &str) -> Vec<InstanceBuilder> {
        let slab = |bottom: f32, top: f32| vec![part("S", Vec3::new(0.0, (bottom + top) / 2.0, -9.0), true)
            .with_property("Size", Vector3::new(8.0, top - bottom, 6.0))];
        let rungs = || (0..12).map(|i| part("R", Vec3::new(0.0, 0.8 + i as f32, -6.5), true)
            .with_property("Size", Vector3::new(2.0, 0.4, 1.0))).collect::<Vec<_>>();
        let platform = |z: f32| part("P", Vec3::new(0.0, 6.0, z - 5.0), true).with_property("Size", Vector3::new(10.0, 12.0, 10.0));
        let truss = || truss_box(Vec3::new(0.0, 6.0, -7.0), Vec3::new(2.0, 12.0, 2.0), 0.0);
        match kind {
            "truss" => vec![truss()],
            "truss+platform" => vec![truss(), platform(-8.0)],
            "rungs" => rungs(),
            "rungs+platform" => { let mut v = rungs(); v.push(platform(-7.0)); v }
            "rung2.6" => vec![part("S", Vec3::new(0.0, 2.8, -6.5), true).with_property("Size", Vector3::new(2.0, 0.4, 1.0))],
            "table2to3" => slab(2.0, 3.0),
            "shelf1to3" => slab(1.0, 3.0),
            "shelf1.5to3.5" => slab(1.5, 3.5),
            k => slab(0.0, k.strip_prefix("block").and_then(|h| h.parse().ok()).expect("lane")),
        }
    }

    /// The top of a rung ladder (rungs 0.4 every stud, top rung 11.6–12):
    /// FindLadder keeps it while the top rung alone starts more than 0.49
    /// up the scan, i.e. up to root 13.871 (R6). Studio's first Running
    /// frame there was at root 13.942 (column) and 13.992 (platform): one
    /// frame of climbing (≤ 11.2 / 60) past the last root that still found it.
    #[test]
    fn rung_ladder_top_release_matches_studio() {
        let (doc, p) = hum_world(ledge_lane("rungs"));
        let own = HashSet::default();
        let found = |y: f32| p.ladder_ahead_scaled(&doc, Vec3::new(0.0, y, -5.48), -Vec3::Z, 3.0, mech::CLIMB_REACH, &own);
        let last = (0..200).map(|k| 13.0 + k as f32 * 0.005).take_while(|y| found(*y)).last().expect("found below the top");
        for studio in [13.942_f32, 13.992] {
            assert!(last < studio && studio - last < 11.2 / 60.0 + 0.01, "kept up to {last}, Studio let go at {studio}");
        }
    }

    #[test]
    fn ladder_top_releases_when_lowest_sample_clears() {
        let (doc, p) = hum_world(vec![sensor_truss(10.0)]);
        let own = HashSet::default();
        assert!(p.ladder_ahead_scaled(&doc, Vec3::Y * 12.55, -Vec3::Z, 3.0, 0.7, &own));
        assert!(!p.ladder_ahead_scaled(&doc, Vec3::Y * 13.0, -Vec3::Z, 3.0, 0.7, &own));
    }

    fn hum_shape_r15() -> HumShape {
        HumShape {
            hip: 2.19,
            root_size: Vec3::new(2.0, 2.0, 1.0),
            box_lo: Vec3::new(-1.0, -1.0, -0.58),
            box_hi: Vec3::new(1.0, 2.27, 0.58),
            root_lift: 0.0,
            mass: 14.0,
            parts: 16,
            r6: false,
        }
    }

    #[test]
    fn floor_reach_clamps_small_root_height() {
        let (_, p) = hum_world(vec![]);
        let mut sh = hum_shape_r15();
        sh.root_size = Vec3::splat(0.01);
        sh.hip = 0.0;
        // Origin is .02 below the root, reach is .3 * .05 = .015.
        assert!(p.find_floor(Vec3::new(60.0, 0.03, 60.0), Quat::IDENTITY, &sh, false, &std::collections::HashSet::<Ref>::new()).is_some());
        assert!(p.find_floor(Vec3::new(60.0, 0.04, 60.0), Quat::IDENTITY, &sh, false, &std::collections::HashSet::<Ref>::new()).is_none());
    }

    #[test]
    fn prepared_studio_step_publishes_only_at_completion() {
        let fixture = || hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        let (mut doc, mut physics) = fixture();
        let (mut sync_doc, mut sync) = fixture();
        let block = doc.find_named(doc.workspace().unwrap(), "Block").unwrap();
        let sync_block = sync_doc.find_named(sync_doc.workspace().unwrap(), "Block").unwrap();
        let before = doc.prop(block, "CFrame");
        let dt = 1.0 / 60.0;

        let frame = physics.prepare_frame(&mut doc, dt);
        physics.advance_world(None, &frame);
        assert_eq!(doc.prop(block, "CFrame"), before);
        physics.finish_frame(&mut doc, frame);
        sync.step(&mut sync_doc, dt);
        assert_ne!(doc.prop(block, "CFrame"), before);
        assert_eq!(doc.prop(block, "CFrame"), sync_doc.prop(sync_block, "CFrame"));
    }

    #[test]
    fn completed_frame_preserves_a_later_cframe_edit() {
        let (mut doc, mut physics) = hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        let block = doc.find_named(doc.workspace().unwrap(), "Block").unwrap();
        let dt = 1.0 / 60.0;
        let frame = physics.prepare_frame(&mut doc, dt);
        physics.advance_world(None, &frame);

        let edited = Variant::CFrame(Xform { pos: Vec3::Y * 200.0, rot: Mat3::IDENTITY }.to_cframe());
        doc.dom.get_by_ref_mut(block).unwrap().properties.insert(ustr("CFrame"), edited.clone());
        doc.mark_prop(block, ustr("CFrame"));
        let result = physics.finish_frame(&mut doc, frame);

        assert_eq!(doc.prop(block, "CFrame"), Some(edited));
        assert!(!result.moved.iter().any(|(r, _)| *r == block));
        physics.sync(&mut doc);
        physics.step(&mut doc, dt);
        let Some(Variant::CFrame(cf)) = doc.prop(block, "CFrame") else { panic!("missing block pose") };
        let pos = Xform::from_cframe(&cf).pos;
        assert!((199.0..200.0).contains(&pos.y), "next frame continued from the edit: {pos}");
    }

    /// Workspace.PhysicsEnvironmentalThrottle: a throttled 60 Hz frame holds every
    /// assembly without a Humanoid still (Studio: plain parts gain 0.25 g per game
    /// second at 25 %), a resting one stays at rest, and Disabled steps every frame.
    #[test]
    fn environmental_throttle_steps_one_frame_in_n() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return; // the legacy solver steps everything (no throttle)
        }
        let fall = |mode: u32| {
            let (mut doc, mut physics) = hum_world(vec![
                part("Block", Vec3::Y * 100.0, false),
                part("Rest", Vec3::new(20.0, 1.0, 0.0), false),
            ]);
            let ws = doc.workspace().unwrap();
            doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
                ustr("PhysicsEnvironmentalThrottle"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mode)),
            );
            let block = doc.find_named(ws, "Block").unwrap();
            let rest = doc.find_named(ws, "Rest").unwrap();
            for _ in 0..60 {
                physics.sync(&mut doc);
                physics.step(&mut doc, 1.0 / 60.0);
            }
            let y = |r| xform_of(&doc, r).unwrap().pos.y;
            (100.0 - y(block), y(rest), physics.throttle.percent())
        };
        let (free, rest, pct) = fall(1);
        assert_eq!(pct, 100.0);
        // Skip4: frames 0, 4, 8 … step: a quarter of the second's motion.
        let (skip4, rest4, pct4) = fall(4);
        assert_eq!(pct4, 25.0);
        let ratio = skip4 / free;
        assert!((0.04..0.1).contains(&ratio), "Skip4 fell {skip4} vs {free} ({ratio})");
        assert!((rest - 1.0).abs() < 0.05 && (rest4 - 1.0).abs() < 0.05, "resting block held: {rest} {rest4}");
        let (always, _, _) = fall(2);
        assert_eq!(always, 0.0, "Always: the environment never steps");
    }

    /// Fixed simulation: a 1/60 s step is exactly four 240 Hz ticks, whatever
    /// the frames before it left over (a plain frame runs a partly covered
    /// tick early and the next one fewer).
    #[test]
    fn fixed_step_runs_whole_simulation_frames() {
        let (mut doc, mut physics) = hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        physics.step(&mut doc, 0.007); // leaves a part of a tick behind
        physics.set_fixed_step(true);
        for _ in 0..10 {
            let before = physics.steps;
            physics.step(&mut doc, 1.0 / 60.0);
            assert_eq!(physics.steps - before, 4);
        }
    }

    /// A hurried job (`PhysicsJob::hurry`) holds the environment still for the rest of its
    /// frames and owes their ticks; the next unhurried job steps them after its own. Once
    /// caught up, a falling block is where it is in a world that was never hurried.
    #[test]
    fn hurried_environment_is_caught_up_not_lost() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let world = || {
            let (doc, mut physics) = hum_world(vec![
                part("Block", Vec3::Y * 100.0, false),
                part("Rest", Vec3::new(20.0, 1.0, 0.0), false),
            ]);
            physics.set_realtime(true);
            (doc, physics)
        };
        let batch_dt = |doc: &mut Document, physics: &mut Physics, hurry: bool, dt: f32| {
            physics.hurry.store(hurry, std::sync::atomic::Ordering::Relaxed);
            let frame = physics.prepare_frame(doc, dt);
            physics.advance_world(None, &frame);
            physics.finish_frame(doc, frame);
        };
        let batch = |doc: &mut Document, physics: &mut Physics, hurry: bool| batch_dt(doc, physics, hurry, 1.0 / 60.0);
        let y = |doc: &Document, name: &str| xform_of(doc, doc.find_named(doc.workspace().unwrap(), name).unwrap()).unwrap().pos.y;
        let (mut plain_doc, mut plain) = world();
        let (mut doc, mut hurried) = world();
        // Frame 1: hurried from its start, the block stays where it was.
        batch(&mut plain_doc, &mut plain, false);
        batch(&mut doc, &mut hurried, true);
        assert_eq!(y(&doc, "Block"), 100.0, "a hurried frame holds the environment");
        assert_eq!(hurried.env_owed, 4);
        // Frame 2 unhurried: its own four ticks, then the four owed.
        batch(&mut plain_doc, &mut plain, false);
        batch(&mut doc, &mut hurried, false);
        assert_eq!(hurried.env_owed, 0);
        assert_eq!(hurried.steps, plain.steps, "the frames' own ticks");
        let (a, b) = (y(&plain_doc, "Block"), y(&doc, "Block"));
        assert!(a < 99.95 && a == b, "caught up: {b} vs never hurried {a}");
        assert!((y(&doc, "Rest") - 1.0).abs() < 0.05);
        // A hurry in the middle of a frame owes the rest of that frame.
        let (mut doc, mut p) = world();
        batch_dt(&mut doc, &mut p, false, 1.0 / 120.0);
        assert_eq!(p.env_owed, 0);
        batch_dt(&mut doc, &mut p, true, 1.0 / 120.0);
        assert_eq!(p.env_owed, 2, "the frame's last two ticks");
        // The next frame can't take the environment at phase 2: it sits out too, then
        // all six are caught up.
        batch(&mut doc, &mut p, false);
        assert_eq!(p.env_owed, 0);
        // Owed time is kept up to 1/15 s; older is lost.
        let (mut doc, mut p) = world();
        for _ in 0..10 {
            batch(&mut doc, &mut p, true);
        }
        assert_eq!(p.env_owed, ENV_OWED_MAX);
    }

    /// A model welded to an anchored map (a regen's MakeJoints)
    /// rebuilds the new parts and the anchored part they join, not the
    /// whole web of anchored parts welded to it; a loose part welded to the
    /// map stays fixed and one welded to the new part is fixed by it.
    #[test]
    fn welding_to_an_anchored_web_rebuilds_only_its_edge() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let chain: Vec<Ref> = (0..20)
            .map(|i| doc.dom.insert(ws, part(&format!("M{i}"), Vec3::new(2.0 * i as f32, 30.0, 0.0), true)))
            .collect();
        for w in chain.windows(2) {
            doc.dom.insert(w[0], InstanceBuilder::new("WeldConstraint").with_property("Part0", w[0]).with_property("Part1", w[1]));
        }
        let loose = doc.dom.insert(ws, part("Loose", Vec3::new(40.0, 30.0, 0.0), false));
        doc.dom.insert(loose, InstanceBuilder::new("WeldConstraint").with_property("Part0", chain[19]).with_property("Part1", loose));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 2);
        let collider = |p: &Physics, r: Ref| p.parts[&r].collider;
        let far = collider(&p, chain[10]);
        let loose_before = collider(&p, loose);
        // The regenerated model: a part welded to the map's first part, and
        // an unanchored one welded to it.
        let new = doc.dom.insert(ws, part("New", Vec3::new(-2.0, 30.0, 0.0), true));
        let hang = doc.dom.insert(ws, part("Hang", Vec3::new(-4.0, 30.0, 0.0), false));
        let j1 = doc.dom.insert(new, InstanceBuilder::new("WeldConstraint").with_property("Part0", new).with_property("Part1", chain[0]));
        let j2 = doc.dom.insert(new, InstanceBuilder::new("WeldConstraint").with_property("Part0", new).with_property("Part1", hang));
        for r in [new, hang, j1, j2] {
            doc.mark_tree(r);
        }
        p.sync(&mut doc);
        assert_eq!(collider(&p, chain[10]), far, "the rest of the map keeps its colliders");
        assert_eq!(collider(&p, loose), loose_before, "so does what hangs off it");
        assert!(p.parts[&new].asm.is_none() && p.parts[&hang].asm.is_none(), "the new parts are fixed");
        assert_eq!(p.counts().0, 0, "nothing simulated");
        // Unanchoring the new part: Hang still hangs off the map through it.
        doc.set_prop_live(new, ustr("Anchored"), Variant::Bool(false));
        p.sync(&mut doc);
        assert!(p.parts[&new].asm.is_none() && p.parts[&hang].asm.is_none(), "held by the map");
        // The weld to the map gone: New and Hang fall together.
        doc.dom.transfer_within(j1, Ref::none());
        doc.mark_tree(j1);
        p.sync(&mut doc);
        assert_eq!(p.counts().0, 1, "New and Hang are one loose assembly");
        assert_eq!(collider(&p, chain[10]), far, "the map still untouched");
    }

    /// A streamed batch costs the same per part whatever its size, and
    /// leaves alone what was there, as Studio inserts each primitive on its
    /// own. 2,000 welded
    /// models of five parts (10,000 parts), every other one welded to the
    /// map's anchored baseplate, against 400 of them; then a 2,000-part
    /// welded assembly rebuilt against a 400-part one.
    #[test]
    fn building_costs_the_same_per_part_at_any_batch_size() {
        fn model(doc: &mut Document, ws: Ref, i: usize, base: Option<Ref>) -> Ref {
            let m = doc.dom.insert(ws, InstanceBuilder::new("Model"));
            let x = (i % 100) as f32 * 12.0;
            let z = (i / 100) as f32 * 12.0;
            let parts: Vec<Ref> = (0..5)
                .map(|k| doc.dom.insert(m, part(&format!("P{k}"), Vec3::new(x, 3.0 + 2.0 * k as f32, z), false)))
                .collect();
            for w in parts.windows(2) {
                doc.dom.insert(m, InstanceBuilder::new("WeldConstraint").with_property("Part0", w[0]).with_property("Part1", w[1]));
            }
            if let Some(b) = base.filter(|_| i % 2 == 0) {
                doc.dom.insert(m, InstanceBuilder::new("WeldConstraint").with_property("Part0", b).with_property("Part1", parts[0]));
            }
            m
        }
        let per_part_us = |n: usize| -> f64 {
            (0..3)
                .map(|_| {
                    let mut doc = Document::new_place();
                    let ws = doc.workspace().unwrap();
                    let base = doc.dom.insert(
                        ws,
                        part("Baseplate", Vec3::ZERO, true).with_property("Size", Vector3::new(2048.0, 1.0, 2048.0)),
                    );
                    let old: Vec<Ref> = (0..50).map(|i| model(&mut doc, ws, 5000 + i, Some(base))).collect();
                    let mut p = Physics::new(&mut doc);
                    p.sync(&mut doc);
                    let base_collider = p.parts[&base].collider;
                    let old_part = doc.dom.get_by_ref(old[1]).unwrap().children()[0];
                    let old_collider = p.parts[&old_part].collider;
                    let rebuilt = p.rebuilt;
                    let batch: Vec<Ref> = (0..n).map(|i| model(&mut doc, ws, i, Some(base))).collect();
                    for m in &batch {
                        doc.mark_tree(*m);
                    }
                    let t = std::time::Instant::now();
                    p.sync(&mut doc);
                    let us = t.elapsed().as_secs_f64() * 1e6 / (n * 5) as f64;
                    assert_eq!(p.rebuilt - rebuilt, n as u64, "one assembly a model, nothing else rebuilt");
                    assert_eq!(p.parts[&base].collider, base_collider, "the baseplate holding them is untouched");
                    assert_eq!(p.parts[&old_part].collider, old_collider, "so is what was there");
                    us
                })
                .fold(f64::INFINITY, f64::min)
        };
        let (small, big) = (per_part_us(400), per_part_us(2000));
        assert!(big < 2.0 * small, "a 10,000-part batch: {big:.1} µs a part, 2,000 parts: {small:.1}");
        // One welded assembly rebuilt whole (a part welded on).
        let rebuild_us = |n: usize| -> f64 {
            (0..3)
                .map(|_| {
                    let mut doc = Document::new_place();
                    let ws = doc.workspace().unwrap();
                    let chain: Vec<Ref> = (0..n).map(|i| doc.dom.insert(ws, part(&format!("C{i}"), Vec3::new(2.0 * i as f32, 30.0, 0.0), false))).collect();
                    for w in chain.windows(2) {
                        doc.dom.insert(w[0], InstanceBuilder::new("WeldConstraint").with_property("Part0", w[0]).with_property("Part1", w[1]));
                    }
                    let mut p = Physics::new(&mut doc);
                    p.sync(&mut doc);
                    let extra = doc.dom.insert(ws, part("Extra", Vec3::new(-2.0, 30.0, 0.0), false));
                    let w = doc.dom.insert(extra, InstanceBuilder::new("WeldConstraint").with_property("Part0", extra).with_property("Part1", chain[0]));
                    doc.mark_tree(extra);
                    doc.mark_tree(w);
                    let t = std::time::Instant::now();
                    p.sync(&mut doc);
                    let us = t.elapsed().as_secs_f64() * 1e6 / (n + 1) as f64;
                    assert_eq!(p.counts().0, 1, "one assembly");
                    us
                })
                .fold(f64::INFINITY, f64::min)
        };
        let (small, big) = (rebuild_us(400), rebuild_us(2000));
        assert!(big < 2.0 * small, "a 2,000-part assembly: {big:.1} µs a part, 400 parts: {small:.1}");
    }

    #[test]
    fn part_added_under_a_standing_humanoid_holds_it_at_once() {
        // A map regen parents fresh ground under the character.
        // Roblox's spatial queries see a part the frame it is parented, so the
        // floor rays find it before the world steps again. (A new collider's
        // slot is not in rapier's query tree until a step: the rays looked
        // through it to whatever was below, or at nothing, and the character
        // fell for a frame.)
        for steps in [0, 3] {
            let (mut doc, mut p) = hum_world(vec![]);
            run(&mut p, &mut doc, steps);
            let ws = doc.workspace().unwrap();
            let slab = doc.dom.insert(
                ws,
                part("Slab", Vec3::new(0.0, 0.25, 0.0), true).with_property("Size", Vector3::new(20.0, 0.5, 20.0)),
            );
            doc.mark_tree(slab);
            p.sync(&mut doc);
            let sh = hum_shape_r15();
            let root = Vec3::Y * (0.5 + sh.hip + sh.root_size.y * 0.5);
            let floor = p.find_floor(root, Quat::IDENTITY, &sh, true, &HashSet::<Ref>::default()).expect("a floor");
            assert_eq!(floor.part, Some(slab), "the floor rays find the part parented this frame");
            assert!((floor.y - 0.5).abs() < 1e-3, "on the slab's top, not the floor below: {}", floor.y);
        }
    }

    #[test]
    fn character_in_a_rebuilt_world_stands_still() {
        use crate::humanoid::{Humanoid, StepIn};
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        for name in ["SpawnLocation", "Baseplate"] {
            if let Some(r) = doc.find_named(ws, name) {
                doc.dom.destroy(r);
            }
        }
        // The old world: one loose 2×1.2×1 part, body (0, 0), mass record 1.68.
        let crate_part = doc.dom.insert(ws, part("Crate", Vec3::new(40.0, 20.0, 40.0), false).with_property("Size", Vector3::new(2.0, 1.2, 1.0)));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 1);
        doc.dom.destroy(crate_part);
        doc.dom.insert(ws, part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)));
        let sh = hum_shape_r15();
        let full_hip = sh.root_size.y * 0.5 + sh.hip;
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let at = |x: f32, y: f32| Vec3::new(x, y, 0.0);
        // 2×2×1 at density 3.5: the whole character's 14.
        let heavy = rbx_dom_weak::types::PhysicalProperties::Custom(rbx_dom_weak::types::CustomPhysicalProperties::new(3.5, 0.3, 0.5, 1.0, 1.0, 1.0));
        let root = doc.dom.insert(
            model,
            part("HumanoidRootPart", at(0.0, full_hip), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)).with_property("CustomPhysicalProperties", heavy),
        );
        let limb = |name: &str, pos: Vec3, size: Vector3, collide: bool| {
            part(name, pos, false).with_property("Size", size).with_property("Massless", true).with_property("CanCollide", collide)
        };
        for (name, pos, size, collide) in [
            ("LowerTorso", at(0.0, full_hip - 0.8), Vector3::new(2.0, 0.4, 1.0), true),
            ("UpperTorso", at(0.0, full_hip + 0.2), Vector3::new(2.0, 1.6, 1.0), true),
            ("Head", at(0.0, full_hip + 1.6), Vector3::new(1.2, 1.2, 1.2), true),
            ("LeftUpperLeg", at(-0.5, 1.0), Vector3::new(1.0, 2.0, 1.0), false),
            ("RightUpperLeg", at(0.5, 1.0), Vector3::new(1.0, 2.0, 1.0), false),
        ] {
            doc.dom.insert(model, limb(name, pos, size, collide));
        }
        let parts_of = |doc: &Document| -> Vec<(Ref, Xform)> {
            doc.dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .filter_map(|i| Some((i.referent(), xform_of(doc, i.referent())?)))
                .collect()
        };
        // The character's parts are the Humanoid's; the world is rebuilt
        // without the crate, so the character's body is its first.
        p.skip.extend(parts_of(&doc).iter().map(|(r, _)| *r));
        p.reconcile(&doc);
        p.add_humanoid(&doc, model, root, &parts_of(&doc));
        let root_at = xform_of(&doc, root).unwrap();
        let mut hum = Humanoid::default();
        let (mut worst_v, mut worst_w, mut lowest_up) = (0.0f32, 0.0f32, 1.0f32);
        for frame in 0..180 {
            if frame == 30 {
                // The server's accessories arrive after the character was taken.
                for (name, y) in [("Hat", full_hip + 2.4), ("Hair", full_hip + 1.8)] {
                    let acc = doc.dom.insert(model, InstanceBuilder::new("Accessory").with_name(name));
                    let handle = doc.dom.insert(acc, limb("Handle", at(0.0, y), Vector3::new(2.0, 1.0, 2.0), false));
                    doc.mark_tree(acc);
                    p.skip.insert(handle);
                }
                let parts = parts_of(&doc);
                p.refresh_humanoid(&doc, model, root, &parts);
                for (part, _) in parts {
                    assert_eq!(p.hums.of_part.get(&part), Some(&model));
                }
            }
            // Each part where the rig holds it, relative to the root (no animation).
            let local: std::collections::HashMap<Ref, Xform> =
                parts_of(&doc).into_iter().map(|(r, xf)| (r, Xform { pos: xf.pos - root_at.pos, rot: Mat3::IDENTITY })).collect();
            p.set_humanoid_pose(model, &local, &local);
            let (xf, _, _) = p.humanoid_root(model).unwrap();
            let own: HashSet<Ref> = local.keys().copied().collect();
            let floor = p.humanoid_floor(&doc, model, xf.pos, Quat::from_mat3(&xf.rot), &sh, true, &own);
            hum.floor_target_y = floor.map_or(f32::INFINITY, |f| f.0.y + full_hip);
            let step = StepIn {
                floor: floor.map(|f| f.0),
                full_hip,
                cos_max_slope: 89f32.to_radians().cos(),
                ladder: false,
                jump_velocity: 50.0,
                accel_scale: 1.0,
                ceiling: false,
            };
            let ctl = hum_body::HumCtl { hum: hum.clone(), step, floor_part: floor.and_then(|f| f.1), hrp: root, last: Default::default(), level: 1 };
            p.set_humanoid_ctl(model, Some(ctl));
            p.sync(&mut doc);
            p.step(&mut doc, DT);
            hum = p.humanoid_ctl(model).unwrap().hum.clone();
            let (xf, v, w) = p.humanoid_root(model).unwrap();
            worst_v = worst_v.max(v.length());
            worst_w = worst_w.max(w.length());
            lowest_up = lowest_up.min(xf.rot.y_axis.y);
        }
        let (xf, _, _) = p.humanoid_root(model).unwrap();
        assert!(worst_v < 1.0 && worst_w < 0.5 && lowest_up > 0.99, "standing: |v| up to {worst_v}, |ω| up to {worst_w}, up.y down to {lowest_up}");
        assert!((xf.pos - root_at.pos).length() < 0.2, "stays where it stood: {:?} from {:?}", xf.pos, root_at.pos);
    }

    #[test]
    fn matching_client_copy_clears_a_live_size_override() {
        let (mut server, mut physics) = hum_world(vec![part("Followed", Vec3::Y * 50.0, true)]);
        let r = server.find_named(server.workspace().unwrap(), "Followed").unwrap();
        let mut client = server.clone_for_play("Client".to_string());
        let c = client.find_named(client.workspace().unwrap(), "Followed").unwrap();
        let mut refs = rustudio_core::RefMap::default();
        refs.insert(c, r);
        let size = ustr("Size");
        let changed = Variant::Vector3(Vector3::new(5.0, 2.0, 3.0));
        client.set_prop_live(c, size, changed.clone());
        physics.follow_client(&server, &mut client, &refs);
        assert!(physics.client_over.contains_key(&r));
        server.set_prop_live(r, size, changed.clone());
        physics.sync(&mut server);
        client.set_prop_live(c, size, changed);
        // A replication mark may repeat the value already set by the client.
        client.mark_prop(c, size);
        physics.follow_client(&server, &mut client, &refs);
        assert!(!physics.client_over.contains_key(&r));
    }

    /// A hitch runs at most MAX_PHYSICS_STEPS and keeps at most
    /// PHYSICS_CARRY_MAX_STEPS of the rest for the next frame (Studio 0.746
    /// `World::updateStepsRequiredForCyclicExecutive`); the rest is dropped.
    #[test]
    fn physics_hitch_caps_ticks_and_retains_only_four_steps_of_debt() {
        for (mode, cap) in [(1, 12), (4, 4)] {
            let (mut doc, mut physics) = hum_world(vec![]);
            let ws = doc.workspace().unwrap();
            doc.set_prop_live(ws, ustr("PhysicsEnvironmentalThrottle"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mode)));
            let h = 1.0 / step_rate().0;
            physics.step(&mut doc, 1.0);
            assert_eq!(physics.steps, cap);
            assert!(physics.accum < 4.0 * h);
            physics.step(&mut doc, 1.0);
            assert_eq!(physics.steps, 2 * cap);
            physics.step(&mut doc, h);
            assert_eq!(physics.steps, 2 * cap + cap.min(5));
            physics.step(&mut doc, h);
            assert_eq!(physics.steps, 2 * cap + 6);
        }
    }

    #[test]
    fn fixed_workspace_keeps_awake_assemblies_at_240_hz() {
        let (mut doc, mut physics) = hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        let ws = doc.workspace().unwrap();
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
            ustr("PhysicsSteppingMethod"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
        );
        physics.reconcile(&mut doc);
        let block = doc.find_named(ws, "Block").unwrap();
        let body = physics.body_of(block).unwrap();
        for frame in 1..=30 {
            physics.step(&mut doc, 1.0 / 60.0);
            assert_eq!(physics.steps, frame * 4);
            if let Some(solver) = &physics.studio {
                assert_eq!(solver.next_solve(body), (1, true));
            }
        }
    }

    /// A body the timestep arbiter solves every 2nd or 4th tick, moving at a
    /// constant velocity, is drawn on a 144 Hz frame cadence (1.67 ticks a
    /// frame) where the world's ticks put it, not where its last solve ended
    /// (Roblox's `World::interpolateAfterPhysics`): evenly spaced in time.
    #[test]
    fn adaptive_body_is_drawn_between_its_solves() {
        let (mut doc, mut physics) = hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        if physics.studio.is_none() {
            return;
        }
        let ws = doc.workspace().unwrap();
        doc.set_prop_live(ws, ustr("Gravity"), Variant::Float32(0.0));
        let block = doc.find_named(ws, "Block").unwrap();
        let body = physics.body_of(block).unwrap();
        let v = Vec3::new(8.0, 0.0, 0.0);
        physics.set_velocity(block, v);
        let h = 1.0 / step_rate().0;
        let x = |doc: &Document| match doc.prop(block, "CFrame") {
            Some(Variant::CFrame(cf)) => cf.position.x,
            _ => panic!("no CFrame"),
        };
        // (half a second for the velocity to take and the arbiter to settle
        // the level: a rise moves the body a tick ahead once)
        for _ in 0..72 {
            physics.step(&mut doc, 1.0 / 144.0);
        }
        let (x0, ticks0) = (x(&doc), physics.steps);
        let mut between = 0;
        for frame in 0..288 {
            physics.step(&mut doc, 1.0 / 144.0);
            let level = physics.studio.as_ref().unwrap().next_solve(body).0;
            let ticks = physics.steps - ticks0;
            between += usize::from(level > 1 && ticks % u64::from(level) != 0);
            let want = x0 + v.x * h * ticks as f32;
            assert!((x(&doc) - want).abs() < 2e-3, "frame {frame}: drawn at {} for tick {ticks} ({want}), level {level}", x(&doc));
        }
        assert!(between > 50, "the body was between two solves of a level above 1 on {between} frames");
    }

    /// A world with one big floor part (top at y = 0) and what else is given.
    fn hum_world(extra: Vec<InstanceBuilder>) -> (Document, Physics) {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // The fixture promises one floor at Y=0; the default spawn's box
        // otherwise occludes both floor and low ladder rays at the origin.
        if let Some(spawn) = doc.find_named(ws, "SpawnLocation") {
            doc.dom.destroy(spawn);
        }
        if let Some(bp) = doc.find_named(ws, "Baseplate") {
            doc.dom.destroy(bp);
        }
        doc.dom.insert(
            ws,
            part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)),
        );
        for b in extra {
            doc.dom.insert(ws, b);
        }
        let mut p = Physics::new(&mut doc);
        p.sync(&mut doc);
        (doc, p)
    }

    fn run_hum(doc: &Document, p: &mut Physics, c: &mut CharBody, yaw: &mut f32, walk: Vec3, secs: f32) -> HumMove {
        let sh = hum_shape_r15();
        let mut last = HumMove::default();
        for _ in 0..(secs * 60.0) as usize {
            last = p.move_humanoid(doc, c, yaw, &sh, walk, None, true, 1.0 / 60.0, &HashSet::default());
        }
        last
    }

    /// Studio's rest height (HipHeight + half the root) on a flat floor,
    /// steps up to the hip climbed, higher ones stop it (round 22).
    #[test]
    fn humanoid_stands_and_steps_like_studio() {
        let step = |h: f32| {
            part("Step", Vec3::new(60.0, h / 2.0, 44.0), true).with_property("Size", Vector3::new(16.0, h, 20.0))
        };
        let (doc, mut p) = hum_world(vec![]);
        let mut c = CharBody { pos: Vec3::new(60.0, 4.0, 60.0), ..Default::default() };
        let mut yaw = 0.0;
        let m = run_hum(&doc, &mut p, &mut c, &mut yaw, Vec3::ZERO, 1.0);
        assert!((c.pos.y - 3.19).abs() < 0.02 && m.grounded, "rests at {:?}", c.pos);
        for (h, climbs) in [(1.0, true), (2.0, true), (2.5, false)] {
            let (doc, mut p) = hum_world(vec![step(h)]);
            let mut c = CharBody { pos: Vec3::new(60.0, 3.2, 60.0), ..Default::default() };
            let mut yaw = 0.0;
            run_hum(&doc, &mut p, &mut c, &mut yaw, Vec3::new(0.0, 0.0, -16.0), 1.5);
            assert_eq!(c.pos.y > 3.19 + h - 0.1, climbs, "step {h}: {:?}", c.pos);
        }
    }

    /// A rebuilt world (`reconcile`; a networked client's `make_all_external`)
    /// hands out body handles from (0, 0) again, and the Studio solver's records
    /// by handle start over with it. Before, the character's body, the first of
    /// its new world, took the old world's first loose part's one-part mass record
    /// (the solver integrated 1.68 or 89.7 where rapier and the Humanoid had 19.1),
    /// and the Humanoid's force, sized for 19.1, swung it further every tick (vx
    /// ±3.4 alternating, |ω| 4000 rad/s) until it fell through the floor. Here
    /// an R15 build with Massless limbs on a heavy HumanoidRootPart stands,
    /// with accessory Handles (Massless, CanCollide false) joined after its body
    /// was built: its root stays put and upright.
    #[test]
    fn networked_character_in_its_rebuilt_world_stands_still() {
        use crate::humanoid::{Humanoid, StepIn};
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        for name in ["SpawnLocation", "Baseplate"] {
            if let Some(r) = doc.find_named(ws, name) {
                doc.dom.destroy(r);
            }
        }
        // The old world: one loose 2×1.2×1 part, body (0, 0), mass record 1.68.
        doc.dom.insert(ws, part("Crate", Vec3::new(40.0, 20.0, 40.0), false).with_property("Size", Vector3::new(2.0, 1.2, 1.0)));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 1);
        doc.dom.insert(ws, part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)));
        let sh = hum_shape_r15();
        let full_hip = sh.root_size.y * 0.5 + sh.hip;
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let at = |x: f32, y: f32| Vec3::new(x, y, 0.0);
        // 2×2×1 at density 3.5: the whole character's 14.
        let heavy = rbx_dom_weak::types::PhysicalProperties::Custom(rbx_dom_weak::types::CustomPhysicalProperties::new(3.5, 0.3, 0.5, 1.0, 1.0, 1.0));
        let root = doc.dom.insert(
            model,
            part("HumanoidRootPart", at(0.0, full_hip), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)).with_property("CustomPhysicalProperties", heavy),
        );
        let limb = |name: &str, pos: Vec3, size: Vector3, collide: bool| {
            part(name, pos, false).with_property("Size", size).with_property("Massless", true).with_property("CanCollide", collide)
        };
        for (name, pos, size, collide) in [
            ("LowerTorso", at(0.0, full_hip - 0.8), Vector3::new(2.0, 0.4, 1.0), true),
            ("UpperTorso", at(0.0, full_hip + 0.2), Vector3::new(2.0, 1.6, 1.0), true),
            ("Head", at(0.0, full_hip + 1.6), Vector3::new(1.2, 1.2, 1.2), true),
            ("LeftUpperLeg", at(-0.5, 1.0), Vector3::new(1.0, 2.0, 1.0), false),
            ("RightUpperLeg", at(0.5, 1.0), Vector3::new(1.0, 2.0, 1.0), false),
        ] {
            doc.dom.insert(model, limb(name, pos, size, collide));
        }
        let parts_of = |doc: &Document| -> Vec<(Ref, Xform)> {
            doc.dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .filter_map(|i| Some((i.referent(), xform_of(doc, i.referent())?)))
                .collect()
        };
        // A networked client's character: its parts are the Humanoid's, the rest of the
        // world follows the server (`make_all_external` rebuilds the world).
        p.skip.extend(parts_of(&doc).iter().map(|(r, _)| *r));
        p.make_all_external(&mut doc);
        p.add_humanoid(&doc, model, root, &parts_of(&doc));
        let root_at = xform_of(&doc, root).unwrap();
        let mut hum = Humanoid::default();
        let (mut worst_v, mut worst_w, mut lowest_up) = (0.0f32, 0.0f32, 1.0f32);
        for frame in 0..180 {
            if frame == 30 {
                // The server's accessories arrive after the character was taken.
                for (name, y) in [("Hat", full_hip + 2.4), ("Hair", full_hip + 1.8)] {
                    let acc = doc.dom.insert(model, InstanceBuilder::new("Accessory").with_name(name));
                    let handle = doc.dom.insert(acc, limb("Handle", at(0.0, y), Vector3::new(2.0, 1.0, 2.0), false));
                    doc.mark_tree(acc);
                    p.skip.insert(handle);
                }
                p.refresh_humanoid(&doc, model, root, &parts_of(&doc));
            }
            // Each part where the rig holds it, relative to the root (no animation).
            let local: std::collections::HashMap<Ref, Xform> =
                parts_of(&doc).into_iter().map(|(r, xf)| (r, Xform { pos: xf.pos - root_at.pos, rot: Mat3::IDENTITY })).collect();
            p.set_humanoid_pose(model, &local, &local);
            let (xf, _, _) = p.humanoid_root(model).unwrap();
            let own: HashSet<Ref> = local.keys().copied().collect();
            let floor = p.humanoid_floor(&doc, model, xf.pos, Quat::from_mat3(&xf.rot), &sh, true, &own);
            hum.floor_target_y = floor.map_or(f32::INFINITY, |f| f.0.y + full_hip);
            let step = StepIn {
                floor: floor.map(|f| f.0),
                full_hip,
                cos_max_slope: 89f32.to_radians().cos(),
                ladder: false,
                jump_velocity: 50.0,
                accel_scale: 1.0,
                ceiling: false,
            };
            let ctl = hum_body::HumCtl { hum: hum.clone(), step, floor_part: floor.and_then(|f| f.1), hrp: root, last: Default::default(), level: 1 };
            p.set_humanoid_ctl(model, Some(ctl));
            p.sync(&mut doc);
            p.step(&mut doc, DT);
            hum = p.humanoid_ctl(model).unwrap().hum.clone();
            let (xf, v, w) = p.humanoid_root(model).unwrap();
            worst_v = worst_v.max(v.length());
            worst_w = worst_w.max(w.length());
            lowest_up = lowest_up.min(xf.rot.y_axis.y);
        }
        let (xf, _, _) = p.humanoid_root(model).unwrap();
        assert!(worst_v < 1.0 && worst_w < 0.5 && lowest_up > 0.99, "standing: |v| up to {worst_v}, |ω| up to {worst_w}, up.y down to {lowest_up}");
        assert!((xf.pos - root_at.pos).length() < 0.2, "stays where it stood: {:?} from {:?}", xf.pos, root_at.pos);
    }

    /// A networked client's dead character (play.rs `kill_character`): its parts
    /// fall loose on this client, their owner, though every other part
    /// follows the server, and their states are the ones it sends back.
    /// Before, they stayed anchored where the character stood.
    #[test]
    fn owned_dead_character_falls_loose() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = doc.dom.insert(model, part("HumanoidRootPart", Vec3::new(0.0, 20.0, 0.0), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)));
        let head = doc.dom.insert(model, part("Head", Vec3::new(0.0, 22.0, 0.0), false).with_property("Size", Vector3::new(1.2, 1.2, 1.2)));
        let arm = doc.dom.insert(model, part("LeftUpperArm", Vec3::new(-1.5, 20.5, 0.0), false).with_property("Size", Vector3::new(1.0, 1.0, 1.0)));
        let parts: Vec<(Ref, Xform)> = [root, head, arm].iter().map(|r| (*r, xform_of(&doc, *r).unwrap())).collect();
        let mut p = Physics::new(&mut doc);
        p.skip.extend(parts.iter().map(|(r, _)| *r));
        p.make_all_external(&mut doc);
        p.add_humanoid(&doc, model, root, &parts);
        // Death, as kill_character does it on a networked client.
        p.remove_humanoid(model);
        p.skip.retain(|r| !parts.iter().any(|(x, _)| x == r));
        p.dead_parts.extend(parts.iter().map(|(r, _)| *r));
        p.refresh(parts.iter().map(|(r, _)| *r));
        run(&mut p, &mut doc, 30);
        for (r, start) in &parts {
            let y = xform_of(&doc, *r).unwrap().pos.y;
            assert!(y < start.pos.y - 2.0, "{r:?} fell from {} to {y}", start.pos.y);
        }
        let sent: HashSet<Ref> = p.owned_assemblies(&doc).into_iter().map(|(r, _, _)| r).collect();
        assert!(parts.iter().all(|(r, _)| sent.contains(r)), "each loose part's state goes to the server: {sent:?}");
    }

    /// A networked client the server names as the owner of one part of a
    /// car (`NetworkOwnerChanged` for the chassis alone) simulates the
    /// car's whole ownership unit: the seat welded to the chassis and the
    /// wheel on its hinge fall with it, and each assembly's root state goes
    /// back to the server; a loose part nothing joins to the car, and an
    /// anchored part a constraint joins it to, stay the server's. Before, only the
    /// chassis was this client's: its welded seat kept the assembly fixed and
    /// the wheel stayed a fixed collider, so nothing moved or was sent.
    #[test]
    fn owned_part_brings_its_ownership_unit() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let chassis = doc.dom.insert(ws, part("Chassis", Vec3::new(0.0, 20.0, 0.0), false).with_property("Size", Vector3::new(6.0, 1.0, 10.0)));
        let seat = doc.dom.insert(ws, part("Seat", Vec3::new(0.0, 21.5, 0.0), false));
        doc.dom.insert(seat, InstanceBuilder::new("WeldConstraint").with_property("Part0", seat).with_property("Part1", chassis));
        let wheel = doc.dom.insert(ws, part("Wheel", Vec3::new(4.0, 20.0, 0.0), false));
        let at = |x: f32| CFrame::new(Vector3::new(x, 0.0, 0.0), CFrame::identity().orientation);
        let axle = doc.dom.insert(chassis, InstanceBuilder::new("Attachment").with_property("CFrame", at(4.0)));
        let hub = doc.dom.insert(wheel, InstanceBuilder::new("Attachment"));
        doc.dom.insert(chassis, InstanceBuilder::new("HingeConstraint").with_property("Attachment0", axle).with_property("Attachment1", hub));
        // An anchored post a (disabled) spring joins to the wheel: the walk
        // stops there.
        let post = doc.dom.insert(ws, part("Post", Vec3::new(30.0, 20.0, 0.0), true));
        let post_att = doc.dom.insert(post, InstanceBuilder::new("Attachment"));
        let wheel_att = doc.dom.insert(wheel, InstanceBuilder::new("Attachment"));
        doc.dom.insert(post, InstanceBuilder::new("SpringConstraint").with_property("Attachment0", post_att).with_property("Attachment1", wheel_att).with_property("Enabled", false));
        let crate_part = doc.dom.insert(ws, part("Crate", Vec3::new(-30.0, 20.0, 0.0), false));
        let start: Vec<(Ref, f32)> = [chassis, seat, wheel, crate_part].iter().map(|r| (*r, xform_of(&doc, *r).unwrap().pos.y)).collect();
        let mut p = Physics::new(&mut doc);
        p.make_all_external(&mut doc);
        p.set_owned(&doc, [chassis].into_iter().collect());
        assert!(p.owned().contains(&seat) && p.owned().contains(&wheel), "the unit: {:?}", p.owned());
        assert!(!p.owned().contains(&post) && !p.owned().contains(&crate_part), "not the unit: {:?}", p.owned());
        run(&mut p, &mut doc, 30);
        for (r, y0) in &start {
            let y = xform_of(&doc, *r).unwrap().pos.y;
            assert_eq!(y < y0 - 1.0, *r != crate_part, "{r:?} from {y0} to {y}");
        }
        let sent: HashSet<Ref> = p.owned_assemblies(&doc).into_iter().map(|(r, _, _)| r).collect();
        assert_eq!(sent, [chassis, wheel].into_iter().collect(), "the unit's roots go to the server");
    }

    /// The root a client sends a car's state for is the one its server
    /// applies states to: the VehicleSeat (2 × 2 face × 20) over the
    /// 6 × 10 chassis (× 1). Before, the client picked the chassis by its
    /// volume, and the server never moved the car (on a networked session
    /// the demo cars' server positions stayed where they started).
    #[test]
    fn a_vehicle_seat_roots_its_car_like_studio() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let chassis = doc.dom.insert(ws, part("Chassis", Vec3::new(0.0, 20.0, 0.0), false).with_property("Size", Vector3::new(6.0, 1.0, 10.0)));
        let seat = doc.dom.insert(
            ws,
            InstanceBuilder::new("VehicleSeat")
                .with_name("VehicleSeat")
                .with_property("Size", Vector3::new(2.0, 1.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 21.0, 1.0), CFrame::identity().orientation)),
        );
        doc.dom.insert(seat, InstanceBuilder::new("WeldConstraint").with_property("Part0", seat).with_property("Part1", chassis));
        let mut p = Physics::new(&mut doc);
        p.make_all_external(&mut doc);
        p.set_owned(&doc, [chassis].into_iter().collect());
        run(&mut p, &mut doc, 2);
        let sent: Vec<Ref> = p.owned_assemblies(&doc).into_iter().map(|(r, _, _)| r).collect();
        assert_eq!(sent, vec![seat], "the seat roots the car");
    }

    /// A wheel hung from a chassis by a CylindricalConstraint and a
    /// SpringConstraint on its hub: a massless 0.5 × 0.9 × 0.9 hub welded to
    /// a 3 × 3 × 3 collision box. Roblox roots the chassis at its
    /// RootPriority 127 part and the wheel at the hub the constraints hold,
    /// though alone the box would root it; the server takes the wheel's
    /// states only for the hub. Sending the box's left the server's wheels
    /// where the drive began, and the car flew apart when the driver got
    /// out (a networked session).
    #[test]
    fn a_constraint_hung_wheel_is_rooted_at_its_hub_like_studio() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let sized = |name: &str, at: Vec3, s: Vec3| part(name, at, false).with_property("Size", Vector3::new(s.x, s.y, s.z));
        let center = doc.dom.insert(ws, sized("Chassis", Vec3::new(0.0, 20.0, 0.0), Vec3::ONE).with_property("RootPriority", 127i32));
        let body = doc.dom.insert(ws, sized("Body", Vec3::new(0.0, 20.0, 0.0), Vec3::new(10.0, 4.0, 20.0)));
        doc.dom.insert(center, InstanceBuilder::new("WeldConstraint").with_property("Part0", center).with_property("Part1", body));
        let mount = doc.dom.insert(ws, sized("FL", Vec3::new(4.0, 19.0, -6.0), Vec3::new(0.6, 0.2, 0.6)));
        doc.dom.insert(mount, InstanceBuilder::new("WeldConstraint").with_property("Part0", center).with_property("Part1", mount));
        let hub = doc.dom.insert(ws, sized("Hub", Vec3::new(4.0, 17.0, -6.0), Vec3::new(0.5, 0.9, 0.9)).with_property("Massless", true));
        let boxp = doc.dom.insert(ws, sized("Tire", Vec3::new(4.0, 17.0, -6.0), Vec3::splat(3.0)));
        doc.dom.insert(hub, InstanceBuilder::new("WeldConstraint").with_property("Part0", hub).with_property("Part1", boxp));
        let a0 = doc.dom.insert(mount, InstanceBuilder::new("Attachment"));
        let a1 = doc.dom.insert(hub, InstanceBuilder::new("Attachment"));
        for class in ["CylindricalConstraint", "SpringConstraint"] {
            doc.dom.insert(mount, InstanceBuilder::new(class).with_property("Attachment0", a0).with_property("Attachment1", a1));
        }
        let mut p = Physics::new(&mut doc);
        p.make_all_external(&mut doc);
        p.set_owned(&doc, [center, boxp].into_iter().collect());
        run(&mut p, &mut doc, 2);
        let sent: HashSet<Ref> = p.owned_assemblies(&doc).into_iter().map(|(r, _, _)| r).collect();
        let want: HashSet<Ref> = [center, hub].into_iter().collect();
        assert_eq!(sent, want, "the chassis by its RootPriority part, the wheel by its hub");
    }

    /// Which side of a constraint keeps its own root: the mechanism is
    /// rooted at its strongest-claimed part, and the other assembly at the
    /// part holding the constraint. A 3 × 3 × 3 wheel box on a 2 × 1 × 2
    /// base (whose 0.5-stud attachment block is welded to it) roots the
    /// wheel at its box and the base at the block; on a 4 × 1 × 4 base, or
    /// a RootPriority 1 one, the base keeps its own root and the wheel is
    /// rooted at its hub; an anchored base roots the wheel at its hub
    /// [verified: matches Roblox, `AssemblyRootPart` read by a server script].
    #[test]
    fn mechanism_roots_follow_the_strongest_claim() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let roots = |doc: &mut Document, base: Vec3, priority: i32, anchored: bool| {
            let sized = |name: &str, s: Vec3| part(name, Vec3::ZERO, anchored && name == "B1").with_property("Size", Vector3::new(s.x, s.y, s.z));
            let b1 = doc.dom.insert(ws, sized("B1", base).with_property("RootPriority", priority));
            let b2 = doc.dom.insert(ws, sized("B2", Vec3::splat(0.5)));
            let hub = doc.dom.insert(ws, sized("Hub", Vec3::new(0.5, 0.9, 0.9)).with_property("Massless", true));
            let boxp = doc.dom.insert(ws, sized("Tire", Vec3::splat(3.0)));
            let groups = if anchored { vec![vec![hub, boxp]] } else { vec![vec![b1, b2], vec![hub, boxp]] };
            let links = if anchored { vec![(b1, hub)] } else { vec![(b2, hub)] };
            let names = mechanism_roots(doc, &groups, &links).into_iter().map(|r| doc.dom.get_by_ref(r).unwrap().name.clone()).collect::<Vec<_>>();
            names.join(",")
        };
        assert_eq!(roots(&mut doc, Vec3::new(2.0, 1.0, 2.0), 0, false), "B2,Tire");
        assert_eq!(roots(&mut doc, Vec3::new(4.0, 1.0, 4.0), 0, false), "B1,Hub");
        assert_eq!(roots(&mut doc, Vec3::new(2.0, 1.0, 2.0), 1, false), "B1,Hub");
        assert_eq!(roots(&mut doc, Vec3::new(4.0, 1.0, 4.0), 0, true), "Hub");
    }

    /// `root_weight`'s multipliers: a HumanoidRootPart outweighs a Torso of
    /// the same size, and a plain part needs ten times its face to match it.
    #[test]
    fn root_weight_follows_studio_multipliers() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let sized = |name: &str, x: f32, y: f32, z: f32| part(name, Vec3::ZERO, false).with_property("Size", Vector3::new(x, y, z));
        let hrp = doc.dom.insert(ws, sized("HumanoidRootPart", 2.0, 2.0, 1.0));
        let torso = doc.dom.insert(ws, sized("Torso", 2.0, 2.0, 1.0));
        let plate = doc.dom.insert(ws, sized("Plate", 8.0, 0.01, 5.0));
        let seat = doc.dom.insert(ws, InstanceBuilder::new("Seat").with_property("Size", Vector3::new(2.0, 1.0, 2.0)));
        assert_eq!(root_weight(&doc, hrp), 40.0);
        assert_eq!(root_weight(&doc, torso), 20.0);
        assert_eq!(root_weight(&doc, plate), 40.0, "largest face 8 × 5, thickness ignored");
        assert_eq!(root_weight(&doc, seat), 80.0);
    }

    /// A networked client's character holding a balloon gear: the server's
    /// BodyForce in the Tool's Handle (the server
    /// sizes it from the character's mass) lifts the whole character, whose
    /// body the equipped Handle is part of, in a world where every other part
    /// follows the server (`make_all_external`). 0.8 of the weight leaves it
    /// falling at 0.2 g.
    #[test]
    fn owned_character_holding_a_balloon_falls_slowly() {
        // The vertical speed after 0.5 s, with `lift` of the weight on the
        // Handle, and g × 0.5 s.
        let fall = |lift: f32| {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            for name in ["SpawnLocation", "Baseplate"] {
                if let Some(r) = doc.find_named(ws, name) {
                    doc.dom.destroy(r);
                }
            }
            let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
            doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
            let root = doc.dom.insert(model, part("HumanoidRootPart", Vec3::new(0.0, 200.0, 0.0), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)));
            doc.dom.insert(model, part("UpperTorso", Vec3::new(0.0, 201.0, 0.0), false).with_property("Size", Vector3::new(2.0, 1.6, 1.0)));
            let tool = doc.dom.insert(model, InstanceBuilder::new("Tool").with_name("GreenBalloon"));
            let handle = doc.dom.insert(tool, part("Handle", Vec3::new(1.5, 203.0, 0.0), false).with_property("Size", Vector3::new(1.0, 3.0, 1.0)));
            let force = doc.dom.insert(handle, InstanceBuilder::new("BodyForce"));
            let parts: Vec<(Ref, Xform)> =
                doc.dom.descendants_of(model).filter(|i| doc::is_a(&i.class, "BasePart")).filter_map(|i| Some((i.referent(), xform_of(&doc, i.referent())?))).collect();
            let mut p = Physics::new(&mut doc);
            p.skip.extend(parts.iter().map(|(r, _)| *r));
            p.make_all_external(&mut doc);
            p.add_humanoid(&doc, model, root, &parts);
            let mass = p.world.bodies.get(p.humanoid_body_handle(model).unwrap()).unwrap().mass();
            let g = p.gravity;
            doc.dom.get_by_ref_mut(force).unwrap().properties.insert(ustr("Force"), Variant::Vector3(Vector3::new(0.0, lift * mass * g, 0.0)));
            doc.mark_prop(force, ustr("Force"));
            run(&mut p, &mut doc, 30);
            (p.humanoid_root(model).unwrap().1.y, g * 0.5)
        };
        let (free, g_t) = fall(0.0);
        let (held, _) = fall(0.8);
        assert!((free + g_t).abs() < 0.05 * g_t, "falls freely without lift: {free} vs {}", -g_t);
        assert!((held + 0.2 * g_t).abs() < 0.05 * g_t, "the balloon holds 0.8 of the weight: {held} vs {}", -0.2 * g_t);
    }

    /// A throttled tick (Workspace.PhysicsEnvironmentalThrottle Always: the environment
    /// never steps) still steps what a Humanoid's assembly is constrained to: a wheel on
    /// a hinge to the falling character falls with it, its hinge holding, while a loose
    /// block stays. Before, the wheel was held still with the environment while the
    /// character fell away from it, and the stretched joint's kept impulses flung the
    /// pair when it next stepped (a networked session: a seated driver's car, flung on a streamed
    /// batch's slow frames).
    #[test]
    fn throttled_ticks_step_what_a_humanoid_is_constrained_to() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return; // the legacy solver steps everything (no throttle)
        }
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        for name in ["SpawnLocation", "Baseplate"] {
            if let Some(r) = doc.find_named(ws, name) {
                doc.dom.destroy(r);
            }
        }
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
            ustr("PhysicsEnvironmentalThrottle"),
            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)),
        );
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = doc.dom.insert(model, part("HumanoidRootPart", Vec3::new(0.0, 200.0, 0.0), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)));
        doc.dom.insert(model, part("UpperTorso", Vec3::new(0.0, 201.0, 0.0), false).with_property("Size", Vector3::new(2.0, 1.6, 1.0)));
        let wheel = doc.dom.insert(ws, part("Wheel", Vec3::new(4.0, 200.0, 0.0), false));
        let at = |x: f32| CFrame::new(Vector3::new(x, 0.0, 0.0), CFrame::identity().orientation);
        let axle = doc.dom.insert(root, InstanceBuilder::new("Attachment").with_property("CFrame", at(4.0)));
        let hub = doc.dom.insert(wheel, InstanceBuilder::new("Attachment"));
        doc.dom.insert(root, InstanceBuilder::new("HingeConstraint").with_property("Attachment0", axle).with_property("Attachment1", hub));
        let block = doc.dom.insert(ws, part("Block", Vec3::new(40.0, 200.0, 0.0), false));
        let parts: Vec<(Ref, Xform)> =
            doc.dom.descendants_of(model).filter(|i| doc::is_a(&i.class, "BasePart")).filter_map(|i| Some((i.referent(), xform_of(&doc, i.referent())?))).collect();
        let mut p = Physics::new(&mut doc);
        p.skip.extend(parts.iter().map(|(r, _)| *r));
        p.reconcile(&doc);
        p.add_humanoid(&doc, model, root, &parts);
        run(&mut p, &mut doc, 30);
        let fell = 200.0 - p.humanoid_root(model).unwrap().0.pos.y;
        let g_t = p.gravity * 0.5;
        assert!(fell > 0.25 * g_t * 0.5, "the character falls: {fell}");
        let wheel_at = pos_of(&doc, wheel);
        let axle_at = p.humanoid_root(model).unwrap().0.pos + Vec3::new(4.0, 0.0, 0.0);
        assert!(wheel_at.distance(axle_at) < 0.5, "the hinge holds the wheel at the axle: {wheel_at} vs {axle_at}");
        assert!(vel_of(&p, wheel).length() < 1.5 * g_t, "no fling: {}", vel_of(&p, wheel));
        assert_eq!(pos_of(&doc, block).y, 200.0, "the environment is held");
    }

    /// A Plane LinearVelocity's walk (Place A's pmove) goes up a ramp at exactly
    /// its horizontal velocity, sideways part included: turned into the
    /// ramp's plane it came back slower with the sideways part grown, which
    /// Place A fed back in (Map 3's spawn stairs: 15 → 9 studs/s, into the
    /// side wall).
    #[test]
    fn plane_velocity_walk_climbs_a_ramp_exactly() {
        let wedge = InstanceBuilder::new("WedgePart")
            .with_name("Ramp")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(16.0, 8.0, 12.0))
            .with_property("CFrame", CFrame::new(Vector3::new(60.0, 4.0, 40.0), CFrame::identity().orientation));
        let top = part("Top", Vec3::new(60.0, 4.0, 56.0), true).with_property("Size", Vector3::new(16.0, 8.0, 20.0));
        let (doc, mut p) = hum_world(vec![wedge, top]);
        let mut c = CharBody { pos: Vec3::new(60.0, 3.2, 28.0), walk_exact: true, ..Default::default() };
        let mut yaw = std::f32::consts::PI;
        let walk = Vec3::new(0.6, 0.0, 15.0);
        let sh = hum_shape_r15();
        let mut on_ramp = 0;
        for _ in 0..90 {
            let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, walk, None, true, 1.0 / 60.0, &HashSet::default());
            if c.pos.z > 35.0 && c.pos.z < 45.0 {
                on_ramp += 1;
                let flat = Vec3::new(m.velocity.x, 0.0, m.velocity.z);
                assert!((flat - walk).length() < 0.05, "held to the walk on the ramp: {m:?} at {:?}", c.pos);
            }
        }
        assert!(on_ramp > 20, "crossed the ramp ({on_ramp} frames)");
        assert!(c.pos.y > 8.0 + 3.0, "up on top: {:?}", c.pos);
    }

    /// Holding Space while falling: the next jump takes off on landing, not
    /// as soon as the floor rays (which reach 1–2 studs below the feet)
    /// find the floor.
    #[test]
    fn humanoid_held_jump_waits_for_landing() {
        let (doc, mut p) = hum_world(vec![]);
        let mut c = CharBody { pos: Vec3::new(60.0, 12.0, 60.0), air_time: f32::MAX, ..Default::default() };
        let mut yaw = 0.0;
        let sh = hum_shape_r15();
        let mut took_off = None;
        for _ in 0..120 {
            let y = c.pos.y;
            let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, Vec3::ZERO, Some(50.0), true, 1.0 / 60.0, &HashSet::default());
            if m.jumped {
                took_off = Some(y);
                break;
            }
        }
        let y = took_off.expect("jumped on landing");
        assert!(y < 3.19 + 0.5, "jumped {:.2} studs above rest", y - 3.19);
    }

    /// Jumping off a truss mid-climb (free_jump): it takes off with no
    /// floor under it.
    #[test]
    fn humanoid_free_jump_leaves_midair() {
        let (doc, mut p) = hum_world(vec![]);
        let mut c = CharBody { pos: Vec3::new(60.0, 20.0, 60.0), vel: Vec3::new(0.0, 11.0, 0.0), air_time: f32::MAX, ..Default::default() };
        let mut yaw = 0.0;
        let sh = hum_shape_r15();
        let none = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, Vec3::ZERO, Some(50.0), true, 1.0 / 60.0, &HashSet::default());
        assert!(!none.jumped, "no jump mid-air without it");
        c.free_jump = true;
        let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, Vec3::ZERO, Some(50.0), true, 1.0 / 60.0, &HashSet::default());
        assert!(m.jumped && c.vel.y > 40.0 && !c.free_jump, "{m:?} {:?}", c.vel);
    }

    /// Jumping into a wall while holding forward: the body slides down it
    /// and lands (round 23: it hung on the wall).
    #[test]
    fn humanoid_falls_down_walls() {
        let wall = part("Wall", Vec3::new(63.5, 15.0, 60.0), true).with_property("Size", Vector3::new(1.0, 30.0, 40.0));
        let (doc, mut p) = hum_world(vec![wall]);
        // Mid-air against the wall, facing it, holding forward (+X).
        let mut c = CharBody { pos: Vec3::new(62.0, 12.0, 60.0), vel: Vec3::new(0.0, 10.0, 0.0), ..Default::default() };
        let mut yaw = -std::f32::consts::FRAC_PI_2;
        let walk = Vec3::new(16.0, 0.0, 0.0);
        let m = run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 2.0);
        assert!(c.pos.y < 3.5 && m.grounded, "still on the wall: {:?} {:?}", c.pos, m);
    }

    /// Jumping while walking into a wall at an angle stays Jumping for a
    /// moment and peaks higher than a free jump; straight in, one step and
    /// lower (Studio: wall_jump_diag 8.0–8.4 (R6) / 8.7–9.1 (R15), wall_jump
    /// 6.55–6.76, free 7.27; round 26).
    #[test]
    fn humanoid_jumps_at_walls() {
        // walk: 0 = none (free), 1 = straight in, 2 = 26.6° off the normal.
        let peak = |walk_kind: u8| {
            let wall = part("Wall", Vec3::new(63.5, 15.0, 60.0), true).with_property("Size", Vector3::new(1.0, 30.0, 80.0));
            let (doc, mut p) = hum_world(if walk_kind > 0 { vec![wall] } else { vec![] });
            let mut c = CharBody { pos: Vec3::new(61.5, 3.2, 60.0), ..Default::default() };
            let mut yaw = -std::f32::consts::FRAC_PI_2;
            let walk = match walk_kind {
                0 => Vec3::ZERO,
                1 => Vec3::new(16.0, 0.0, 0.0),
                _ => Vec3::new(16.0, 0.0, 8.0).normalize() * 16.0,
            };
            run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 0.5);
            let y0 = c.pos.y;
            let sh = hum_shape_r15();
            let mut top = y0;
            let mut held = 0;
            for i in 0..60 {
                let jump = (i == 0).then_some(53.0);
                let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, walk, jump, true, 1.0 / 60.0, &HashSet::default());
                held += m.jumping as i32;
                top = top.max(c.pos.y);
            }
            (top - y0, held)
        };
        let (free, free_held) = peak(0);
        let (straight, straight_held) = peak(1);
        let (diag, diag_held) = peak(2);
        assert!(free_held == 0 && straight_held == 0 && diag_held >= 1, "Jumping held {free_held} / {straight_held} / {diag_held} frames");
        assert!((free - 7.27).abs() < 0.2, "free peak {free}");
        assert!(straight < free - 0.4 && straight > 6.2, "straight-in peak {straight}");
        assert!(diag > free + 0.6 && diag < 9.0, "diagonal peak {diag}");
    }

    /// Walking at 45° into a wall: flush to it, sliding at Studio's mean 8.62 (wall_slide).
    #[test]
    fn humanoid_slides_along_walls() {
        let wall = part("Wall", Vec3::new(63.5, 5.0, 22.0), true).with_property("Size", Vector3::new(1.0, 10.0, 80.0));
        let (doc, mut p) = hum_world(vec![wall]);
        let mut c = CharBody { pos: Vec3::new(60.0, 3.2, 60.0), ..Default::default() };
        let mut yaw = -std::f32::consts::FRAC_PI_2; // facing the wall, as AutoRotate leaves it
        let walk = Vec3::new(1.0, 0.0, -1.0).normalize() * 16.0;
        run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 0.5);
        let z0 = c.pos.z;
        let m = run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 1.0);
        let speed = z0 - c.pos.z;
        assert!(m.wall.is_some(), "wall seen");
        assert!((c.pos.x - 62.5).abs() < 0.1, "flush: {:?}", c.pos);
        assert!((speed - 8.62).abs() < 0.3, "slides at {speed}");
    }

    fn part(name: &str, pos: Vec3, anchored: bool) -> InstanceBuilder {
        InstanceBuilder::new("Part")
            .with_name(name)
            .with_property("Anchored", anchored)
            .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
            .with_property(
                "CFrame",
                CFrame::new(
                    Vector3::new(pos.x, pos.y, pos.z),
                    CFrame::identity().orientation,
                ),
            )
    }

    const DT: f32 = 1.0 / 60.0;

    fn run(p: &mut Physics, doc: &mut Document, steps: usize) {
        for _ in 0..steps {
            p.sync(doc);
            p.step(doc, DT);
        }
    }

    fn pos_of(doc: &Document, r: Ref) -> Vec3 {
        xform_of(doc, r).unwrap().pos
    }

    fn vel_of(p: &Physics, r: Ref) -> Vec3 {
        p.velocities().get(&r).copied().unwrap_or(Vec3::ZERO)
    }

    fn v3(v: Vec3) -> Vector3 {
        Vector3::new(v.x, v.y, v.z)
    }

    /// `humanoid_touching` asks the probe box (`intersect_shape`'s exact
    /// test) only of what is within reach by distance: the same pairs as
    /// asking the box first, among blocks turned every way, balls, wedges
    /// and limbs that don't collide, frame after frame as the character falls
    /// through them.
    #[test]
    fn humanoid_touching_matches_the_probe_box_query() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let mut seed = 11u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = doc.dom.insert(model, part("HumanoidRootPart", Vec3::new(0.0, 6.0, 0.0), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)));
        for (name, pos, size, collide) in [
            ("Torso", Vec3::new(0.0, 6.0, 0.0), Vector3::new(2.0, 2.0, 1.0), true),
            ("Head", Vec3::new(0.0, 7.5, 0.0), Vector3::new(2.0, 1.0, 1.0), true),
            ("Left Arm", Vec3::new(-1.5, 6.0, 0.0), Vector3::new(1.0, 2.0, 1.0), false),
            ("Right Arm", Vec3::new(1.5, 6.0, 0.0), Vector3::new(1.0, 2.0, 1.0), false),
            ("Left Leg", Vec3::new(-0.5, 4.0, 0.0), Vector3::new(1.0, 2.0, 1.0), false),
            ("Right Leg", Vec3::new(0.5, 4.0, 0.0), Vector3::new(1.0, 2.0, 1.0), true),
        ] {
            doc.dom.insert(model, part(name, pos, false).with_property("Size", size).with_property("CanCollide", collide).with_property("Massless", true));
        }
        for i in 0..400 {
            let pos = Vec3::new(rnd() * 8.0 - 4.0, rnd() * 8.0, rnd() * 6.0 - 3.0);
            let rot = Mat3::from_euler(glam::EulerRot::XYZ, rnd() * 6.3, rnd() * 6.3, rnd() * 6.3);
            let size = Vector3::new(0.2 + rnd() * 1.5, 0.2 + rnd() * 1.5, 0.2 + rnd() * 1.5);
            let mut b = InstanceBuilder::new(if i % 7 == 0 { "WedgePart" } else { "Part" })
                .with_name("Bit")
                .with_property("Anchored", true)
                .with_property("Size", size)
                .with_property("CFrame", Xform { pos, rot }.to_cframe());
            if i % 5 == 0 {
                b = b.with_property("Shape", rbx_dom_weak::types::Enum::from_u32(0));
            }
            doc.dom.insert(ws, b);
        }
        let parts_of = |doc: &Document| -> Vec<(Ref, Xform)> {
            doc.dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .filter_map(|i| Some((i.referent(), xform_of(doc, i.referent())?)))
                .collect()
        };
        let mut p = Physics::new(&mut doc);
        p.skip.extend(parts_of(&doc).iter().map(|(r, _)| *r));
        p.reconcile(&doc);
        p.add_humanoid(&doc, model, root, &parts_of(&doc));
        // What `humanoid_touching` answered when it asked the box first.
        let reference = |p: &Physics| -> HashSet<(Ref, Ref)> {
            let h = &p.hums.by_model[&model];
            let own: HashSet<rp::ColliderHandle> = h.parts.iter().map(|q| q.collider).collect();
            let qp = p.world.query_pipeline();
            let mut out = HashSet::new();
            for q in &h.parts {
                let c = &p.world.colliders[q.collider];
                let aabb = rapier3d::parry::bounding_volume::BoundingVolume::loosened(&c.compute_aabb(), 0.1);
                let probe = rp::Cuboid::new((aabb.maxs - aabb.mins) * 0.5);
                for (hd, _) in qp.intersect_shape(rp::Pose::from_translation((aabb.maxs + aabb.mins) * 0.5), &probe) {
                    if own.contains(&hd) {
                        continue;
                    }
                    let other = &p.world.colliders[hd];
                    let slack = if c.is_sensor() { 0.0 } else { 0.1 };
                    let close = rapier3d::parry::query::distance(c.position(), c.shape(), other.position(), other.shape()).map(|d| d.distance <= slack).unwrap_or(true);
                    if let Some(r) = p.by_collider.get(&hd).filter(|r| close && **r != q.part) {
                        out.insert((q.part, *r));
                    }
                }
            }
            out
        };
        let mut seen = 0;
        for _ in 0..40 {
            run(&mut p, &mut doc, 1);
            let got: HashSet<(Ref, Ref)> = p.humanoid_touching(model).into_iter().collect();
            assert_eq!(got, reference(&p));
            seen += got.len();
            // (asked again with nothing moved: the kept answers)
            let again: HashSet<(Ref, Ref)> = p.humanoid_touching(model).into_iter().collect();
            assert_eq!(again, got);
        }
        assert!(seen > 100, "{seen} pairs");
    }

    /// Place B's spawn Teleporter: a LocalScript turns a 1×1×1 part at the
    /// spawn into a 2048×1×2048 plate under the map. The collider follows
    /// the client's Size and pose, also from an All journal read, and comes
    /// back when the client agrees with the server again.
    #[test]
    fn client_resized_anchored_part_collides_where_the_client_has_it() {
        let mut server = Document::new_place();
        let sws = server.workspace().unwrap();
        let s = server.dom.insert(sws, part("Teleporter", Vec3::new(0.0, 150.0, 0.0), true));
        let mut client = Document::new_place();
        let cws = client.workspace().unwrap();
        let c = client.dom.insert(cws, part("Teleporter", Vec3::new(0.0, 150.0, 0.0), true));
        let c2s: rustudio_core::RefMap = [(c, s)].into_iter().collect();
        let mut p = Physics::new(&mut server);
        let aabb = |p: &Physics| {
            let col = &p.world.colliders[p.parts[&s].collider];
            let a = col.compute_aabb();
            (gv(a.mins), gv(a.maxs))
        };
        let size = ustr("Size");
        let cf = ustr("CFrame");
        client.set_prop_live(c, size, Variant::Vector3(Vector3::new(2048.0, 1.0, 2048.0)));
        client.set_prop_live(
            c,
            cf,
            Variant::CFrame(CFrame::new(Vector3::new(65.0, -3.5, 336.0), CFrame::identity().orientation)),
        );
        // First read of the client journal is All.
        p.follow_client(&server, &mut client, &c2s);
        let (lo, hi) = aabb(&p);
        assert!((hi.x - lo.x - 2048.0).abs() < 0.5 && (hi.y + lo.y) * 0.5 < 0.0, "{lo:?} {hi:?}");
        // A rebuild from the server's copy keeps the client's collider.
        p.refresh([s]);
        p.sync(&mut server);
        let (lo, hi) = aabb(&p);
        assert!((hi.x - lo.x - 2048.0).abs() < 0.5, "after rebuild {lo:?} {hi:?}");
        // Back to the server's size and pose: the collider follows.
        client.set_prop_live(c, size, Variant::Vector3(Vector3::new(2.0, 2.0, 2.0)));
        client.set_prop_live(
            c,
            cf,
            Variant::CFrame(CFrame::new(Vector3::new(0.0, 150.0, 0.0), CFrame::identity().orientation)),
        );
        p.follow_client(&server, &mut client, &c2s);
        let (lo, hi) = aabb(&p);
        assert!((hi.x - lo.x - 2.0).abs() < 0.1 && (lo.y - 149.0).abs() < 0.1, "restored {lo:?} {hi:?}");
    }

    #[test]
    fn mesh_part_collides_by_its_decomposition() {
        use rbx_dom_weak::types::{ContentId, Enum};
        let id = "rbxtemp://rustudio/test/physics-l.obj";
        rustudio_core::assets::register_generated(id, crate::collision::l_prism_obj().into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-physics-mesh-test"),
        );
        let _ = crate::collision::wait_ready(
            id,
            crate::collision::FIDELITY_PRECISE,
            std::time::Duration::from_secs(60),
        );
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("L")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(8.0, 8.0, 8.0))
                .with_property(
                    "CFrame",
                    CFrame::new(
                        Vector3::new(10.0, 4.01, 0.0),
                        CFrame::identity().orientation,
                    ),
                )
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(3)),
        );
        // A box let go just above the bar in the L's empty corner rests on
        // the corner's floor (the bar's top at the part's middle), not on
        // the part's box top (y 9). (A 4.5-stud drop landed edge-first on
        // the hull's 1.8° tilted top and tumbled off at 240 Hz.)
        let ball = floating(&mut doc, Vec3::new(12.0, 5.5, 0.0));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 240);
        let at = pos_of(&doc, ball);
        assert!(
            (at.y - 5.0).abs() < 0.6,
            "the box should rest on the bar of the L at y≈5, got {at:?}"
        );
    }

    #[test]
    fn anchored_mesh_part_uses_stored_physical_config_data_even_when_mesh_loaded() {
        use rbx_dom_weak::types::ContentId;
        let id = "rbxtemp://rustudio/test/physics-anchored-pcd-l.obj";
        let obj = crate::collision::l_prism_obj();
        rustudio_core::assets::register_generated(id, obj.clone().into_bytes());
        let (positions, _, _, _, _) = rustudio_core::assets::load_mesh(obj.as_bytes()).unwrap();
        let cfg = crate::physics_mesh::build_physical_config(
            &positions,
            Vec3::splat(8.0),
            crate::collision::FIDELITY_PRECISE,
        );
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let mut builder = InstanceBuilder::new("MeshPart")
            .with_name("AnchoredBakedL")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(8.0, 8.0, 8.0))
            .with_property("InitialSize", Vector3::new(8.0, 8.0, 8.0))
            .with_property(
                "CFrame",
                CFrame::new(
                    Vector3::new(10.0, 4.01, 0.0),
                    CFrame::identity().orientation,
                ),
            )
            .with_property("MeshId", ContentId::from(id));
        for (k, v) in cfg.dom_properties() {
            builder = builder.with_property(k, v);
        }
        // Notice: no CollisionFidelity DOM property (just like .rbxl place files).
        let part = doc.dom.insert(ws, builder);
        let (_, sig) = part_sig(&doc, part).unwrap();
        assert_eq!(sig.fidelity, crate::collision::FIDELITY_PRECISE);
        assert_ne!(sig.pieces, 0, "anchored MeshPart must use stored PhysicalConfigData pieces");
        let ball = floating(&mut doc, Vec3::new(12.0, 5.5, 0.0));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 240);
        let at = pos_of(&doc, ball);
        assert!(
            (at.y - 5.0).abs() < 0.6,
            "the box should rest inside the L's empty corner at y≈5, got {at:?}"
        );
    }

    #[test]
    fn trimesh_physical_config_tris_collide_regardless_of_winding() {
        use rbx_dom_weak::types::{ContentId, SharedString};
        // Two 3-vertex Edgebreaker hulls forming a flat floor at y = 0, with
        // downward winding (normal = -Y), matching Studio's double-sided 3-vert
        // terrain sheet hulls.
        let tris = [
            [Vec3::new(-4.0, 0.0, -4.0), Vec3::new(4.0, 0.0, -4.0), Vec3::new(4.0, 0.0, 4.0)],
            [Vec3::new(-4.0, 0.0, -4.0), Vec3::new(4.0, 0.0, 4.0), Vec3::new(-4.0, 0.0, 4.0)],
        ];
        // Note: (-4,-4)->(4,-4)->(4,4) has cross (+8,0,0) x (+8,0,+8) = (0,-64,0) => -Y!
        let mut raw = Vec::new();
        for v in [2u32, 6, 4, 3, 2, 0, 6, 4, 72] {
            raw.extend(v.to_le_bytes());
        }
        for v in [-4.0f32, 0.0, -4.0, 4.0, 0.0, 4.0] {
            raw.extend(v.to_bits().to_le_bytes());
        }
        // Two CLERS `E` symbols (111, 111) = 0b111_111 = 63.
        raw.extend(63u32.to_le_bytes());
        for t in tris {
            for p in t {
                for c in p.to_array() {
                    raw.extend(c.to_bits().to_le_bytes());
                }
            }
        }
        let mut blob = b"CSGPHS".to_vec();
        blob.extend(8u32.to_le_bytes());
        blob.extend([3u8, 0]);
        blob.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("ThinSheetFloor")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(8.0, 0.2, 8.0))
                .with_property("InitialSize", Vector3::new(8.0, 0.2, 8.0))
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(20.0, 10.0, 0.0), CFrame::identity().orientation),
                )
                .with_property("MeshId", ContentId::from("rbxtemp://rustudio/test/thin-sheet"))
                .with_property("PhysicalConfigData", Variant::SharedString(SharedString::new(blob))),
        );
        let box_part = floating(&mut doc, Vec3::new(20.0, 13.0, 0.0));
        let mut p = Physics::new(&mut doc);
        // Check Humanoid find_floor ray from above y=10 too.
        let floor = p.find_floor(
            Vec3::new(20.0, 12.0, 0.0),
            Quat::IDENTITY,
            &HumShape {
                hip: 2.0,
                root_size: Vec3::new(2.0, 2.0, 1.0),
                box_lo: Vec3::new(-1.0, -3.0, -0.5),
                box_hi: Vec3::new(1.0, 2.0, 0.5),
                root_lift: 0.0,
                mass: 10.0,
                parts: 6,
                r6: true,
            },
            false,
            &std::collections::HashSet::new(),
        );
        assert!(floor.is_some_and(|f| (f.y - 10.0).abs() < 0.1), "find_floor missed downward-wound trimesh: {floor:?}");
        run(&mut p, &mut doc, 240);
        let at = pos_of(&doc, box_part);
        assert!(
            (at.y - 11.0).abs() < 0.3,
            "falling box must land on thin sheet floor at y≈11, got {at:?}"
        );
    }

    #[test]
    fn union_collision_fidelity_preserves_empty_corner() {
        use rbx_dom_weak::types::{BinaryString, Enum};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let union = doc.dom.insert(ws, InstanceBuilder::new("UnionOperation")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(8.0, 8.0, 8.0))
            .with_property("CFrame", CFrame::new(Vector3::new(10.0, 4.01, 0.0), CFrame::identity().orientation))
            .with_property("MeshData", BinaryString::from(crate::collision::l_prism_obj().into_bytes()))
            .with_property("CollisionFidelity", Enum::from_u32(3)));
        let (_, sig) = part_sig(&doc, union).unwrap();
        let id = sig.mesh.as_deref().expect("union must supply collision geometry");
        assert!(matches!(crate::collision::wait_ready(id, 3, std::time::Duration::from_secs(60)), crate::collision::Lookup::Ready(_)));
        let ball = floating(&mut doc, Vec3::new(12.0, 5.5, 0.0));
        let mut physics = Physics::new(&mut doc);
        run(&mut physics, &mut doc, 240);
        let decomposed_y = pos_of(&doc, ball).y;
        assert!((decomposed_y - 5.0).abs() < 0.6, "union corner: {decomposed_y}");
        doc.set_prop_live(union, ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(2)));
        let (_, boxed) = part_sig(&doc, union).unwrap();
        assert_eq!(boxed.fidelity, crate::collision::FIDELITY_BOX);
        assert!(mesh_shape(&boxed).is_none());
        doc.set_prop_live(ball, ustr("CFrame"), Variant::CFrame(CFrame::new(
            Vector3::new(12.0, 12.0, 0.0), CFrame::identity().orientation)));
        run(&mut physics, &mut doc, 240);
        let boxed_y = pos_of(&doc, ball).y;
        assert!((boxed_y - 9.01).abs() < 0.2, "changed fidelity must rebuild: {boxed_y}");
    }

    /// A free 2×2×2 part (mass 0.7 × 8 = 5.6) high above the baseplate.
    fn floating(doc: &mut Document, at: Vec3) -> Ref {
        let ws = doc.workspace().unwrap();
        doc.dom.insert(ws, part("Box", at, false))
    }

    #[test]
    fn body_position_hovers_near_its_target() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let goal = Vec3::new(3.0, 26.0, -2.0);
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyPosition").with_property("Position", v3(goal)),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.mover_count(), 1);
        run(&mut p, &mut doc, 180);
        let at = pos_of(&doc, a);
        // Studio holds the weight: it sits on the goal (ReachedTarget needs
        // 0.1 stud).
        assert!(
            (at - goal).length() < 0.05,
            "hovers at {at:?}, goal {goal:?}"
        );
        assert!(vel_of(&p, a).length() < 0.5, "settled: {:?}", vel_of(&p, a));
        // Still holding a few seconds later (forces keep being applied).
        run(&mut p, &mut doc, 120);
        assert!((pos_of(&doc, a) - goal).length() < 0.5);
        // Anchored: the mover does nothing.
        doc.set_prop_live(a, ustr("Anchored"), Variant::Bool(true));
        doc.set_prop_live(
            a,
            ustr("CFrame"),
            Variant::CFrame(CFrame::new(
                Vector3::new(0.0, 40.0, 0.0),
                CFrame::identity().orientation,
            )),
        );
        run(&mut p, &mut doc, 30);
        assert_eq!(pos_of(&doc, a), Vec3::new(0.0, 40.0, 0.0));
    }

    #[test]
    fn body_velocity_drives_at_target_velocity() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 30.0, 0.0));
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.mover_count(), 0);
        // Added mid-run: picked up from the journal.
        let bv = doc.dom.insert(
            a,
            InstanceBuilder::new("BodyVelocity")
                .with_property("Velocity", Vector3::new(12.0, 0.0, -5.0)),
        );
        doc.mark_tree(bv);
        run(&mut p, &mut doc, 60);
        assert_eq!(p.mover_count(), 1);
        let v = vel_of(&p, a);
        assert!(
            (v - Vec3::new(12.0, 0.0, -5.0)).length() < 0.3,
            "velocity {v:?}"
        );
        // Changing Velocity is seen next step.
        doc.set_prop_live(
            bv,
            ustr("Velocity"),
            Variant::Vector3(Vector3::new(0.0, 4.0, 0.0)),
        );
        run(&mut p, &mut doc, 30);
        let v = vel_of(&p, a);
        assert!(
            (v - Vec3::new(0.0, 4.0, 0.0)).length() < 0.3,
            "velocity {v:?}"
        );
        // Removing it lets the part fall.
        doc.dom.transfer_within(bv, Ref::none());
        doc.mark_tree(bv);
        run(&mut p, &mut doc, 20);
        assert_eq!(p.mover_count(), 0);
        assert!(vel_of(&p, a).y < -20.0, "falls: {:?}", vel_of(&p, a));
    }

    #[test]
    fn unanchoring_part_preserves_assigned_velocity() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("RocketCollider")
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 30.0, 0.0), rbx_dom_weak::types::CFrame::identity().orientation))
                .with_property("Anchored", true),
        );
        doc.mark_tree(part);
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 2);
        // Script assigns velocity while Anchored = true, then unanchors next frame.
        p.set_velocity(part, Vec3::new(0.0, 0.0, -90.0));
        run(&mut p, &mut doc, 1);
        doc.set_prop_live(part, ustr("Anchored"), Variant::Bool(false));
        run(&mut p, &mut doc, 2);
        let v = vel_of(&p, part);
        assert!(
            (v.z - (-90.0)).abs() < 1.0,
            "unanchored part should keep velocity assigned while anchored, got {v:?}"
        );
    }

    #[test]
    fn linear_velocity_holds_vector_velocity() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 30.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            a,
            InstanceBuilder::new("LinearVelocity")
                .with_property("Attachment0", att)
                .with_property("VectorVelocity", Vector3::new(0.0, 0.0, 8.0))
                .with_property("MaxForce", 1.0e6f32),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 30);
        let v = vel_of(&p, a);
        assert!(
            (v - Vec3::new(0.0, 0.0, 8.0)).length() < 0.2,
            "velocity {v:?}"
        );
    }

    /// Place A's Movement drive: an unlimited planar LinearVelocity on a box
    /// resting on a Plastic floor holds 10 exactly (rapier's friction took
    /// ~10% off a plain push), and covers the distance at that speed.
    #[test]
    fn unlimited_linear_velocity_beats_floor_friction() {
        use rbx_dom_weak::types::{Enum, Vector2};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.dom.insert(
            ws,
            part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)),
        );
        let a = floating(&mut doc, Vec3::new(0.0, 1.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            a,
            InstanceBuilder::new("LinearVelocity")
                .with_property("Attachment0", att)
                .with_property("RelativeTo", Enum::from_u32(2))
                .with_property("VelocityConstraintMode", Enum::from_u32(1))
                .with_property("PrimaryTangentAxis", Vector3::new(1.0, 0.0, 0.0))
                .with_property("SecondaryTangentAxis", Vector3::new(0.0, 0.0, 1.0))
                .with_property("PlaneVelocity", Vector2::new(10.0, 0.0))
                .with_property("ForceLimitsEnabled", false),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 20);
        let x0 = pos_of(&doc, a).x;
        let n = 120;
        run(&mut p, &mut doc, n);
        let v = vel_of(&p, a);
        assert!((v.x - 10.0).abs() < 0.02 && v.y.abs() < 0.1, "velocity {v:?}");
        let moved = pos_of(&doc, a).x - x0;
        let want = 10.0 * DT * n as f32;
        assert!((moved - want).abs() < 0.05 * want, "moved {moved}, want {want}");
    }

    #[test]
    fn align_position_one_attachment_pulls_to_position() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        let goal = Vec3::new(10.0, 24.0, 5.0);
        doc.dom.insert(
            a,
            InstanceBuilder::new("AlignPosition")
                .with_property("Attachment0", att)
                .with_property("Mode", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("Position", v3(goal))
                .with_property("MaxForce", 1.0e5f32),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 180);
        let at = pos_of(&doc, a);
        assert!((at - goal).length() < 0.3, "at {at:?}, goal {goal:?}");
    }

    #[test]
    fn vector_force_equal_to_weight_floats() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        let vf = doc.dom.insert(
            a,
            InstanceBuilder::new("VectorForce")
                .with_property("Attachment0", att)
                .with_property("RelativeTo", rbx_dom_weak::types::Enum::from_u32(2))
                .with_property("ApplyAtCenterOfMass", true),
        );
        let mut p = Physics::new(&mut doc);
        let mass = mech::PART_DENSITY * 8.0;
        doc.set_prop_live(
            vf,
            ustr("Force"),
            Variant::Vector3(Vector3::new(0.0, mass * p.gravity, 0.0)),
        );
        run(&mut p, &mut doc, 120);
        let v = vel_of(&p, a);
        assert!(v.length() < 0.05, "floats: {v:?}");
        assert!(
            (pos_of(&doc, a).y - 20.0).abs() < 0.05,
            "{:?}",
            pos_of(&doc, a)
        );
    }

    /// A body held up by a VectorForce, joined to a body a mover keeps awake
    /// (a parked car with its driver seated), sleeps in the solver without
    /// saving up the force it gets meanwhile: it stays still. The saved-up
    /// force came out all at once when it woke, a kick up about once a second.
    #[test]
    fn an_asleep_body_does_not_save_up_its_vector_force() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let b = doc.dom.insert(ws, part("Rider", Vec3::new(0.0, 22.5, 0.0), false));
        let att_a = doc.dom.insert(
            a,
            InstanceBuilder::new("Attachment").with_property("CFrame", CFrame::new(Vector3::new(0.0, 1.0, 0.0), CFrame::identity().orientation)),
        );
        let att_b = doc.dom.insert(
            b,
            InstanceBuilder::new("Attachment").with_property("CFrame", CFrame::new(Vector3::new(0.0, -1.5, 0.0), CFrame::identity().orientation)),
        );
        doc.dom.insert(
            a,
            InstanceBuilder::new("BallSocketConstraint").with_property("Attachment0", att_a).with_property("Attachment1", att_b),
        );
        let vf = doc.dom.insert(
            a,
            InstanceBuilder::new("VectorForce")
                .with_property("Attachment0", att_a)
                .with_property("RelativeTo", rbx_dom_weak::types::Enum::from_u32(2))
                .with_property("ApplyAtCenterOfMass", true),
        );
        let mut p = Physics::new(&mut doc);
        let mass = mech::PART_DENSITY * 8.0;
        doc.set_prop_live(vf, ustr("Force"), Variant::Vector3(Vector3::new(0.0, mass * p.gravity, 0.0)));
        // The rider stands in for a seated character: a Humanoid's level request
        // (slot 3) keeps its body awake.
        let keep_awake = |p: &mut Physics| {
            let rider = p.body_of(b).unwrap();
            if let Some(st) = p.studio.as_mut() {
                st.set_level_request(rider, 3, 1);
            }
        };
        if p.studio.is_none() {
            return;
        }
        let mass_b = mech::PART_DENSITY * 8.0;
        doc.set_prop_live(vf, ustr("Force"), Variant::Vector3(Vector3::new(0.0, (mass + mass_b) * p.gravity, 0.0)));
        for _ in 0..240 {
            keep_awake(&mut p);
            run(&mut p, &mut doc, 1);
        }
        let mut worst = 0.0f32;
        for _ in 0..900 {
            keep_awake(&mut p);
            run(&mut p, &mut doc, 1);
            worst = worst.max(vel_of(&p, a).length());
        }
        assert!(worst < 0.5, "the held body kicked: {worst} studs/s");
    }

    #[test]
    fn body_gyro_keeps_orientation() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let tilt = Xform {
            pos: Vec3::new(0.0, 25.0, 0.0),
            rot: Mat3::from_euler(glam::EulerRot::XYZ, 0.5, 0.3, -0.4),
        };
        let a = doc.dom.insert(
            ws,
            part("Box", Vec3::ZERO, false).with_property("CFrame", tilt.to_cframe()),
        );
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyPosition")
                .with_property("Position", Vector3::new(0.0, 25.0, 0.0)),
        );
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyGyro")
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(0.0, 0.0, 0.0), CFrame::identity().orientation),
                )
                .with_property("MaxTorque", Vector3::new(4.0e5, 4.0e5, 4.0e5)),
        );
        let mut p = Physics::new(&mut doc);
        // Kick it spinning too.
        let body = p.body_of(a).unwrap();
        p.world
            .bodies
            .get_mut(body)
            .unwrap()
            .set_angvel(rv(Vec3::new(3.0, -4.0, 2.0)), true);
        run(&mut p, &mut doc, 180);
        let rot = xform_of(&doc, a).unwrap().rot;
        let angle = rot_error(Quat::from_mat3(&rot), Quat::IDENTITY)
            .length()
            .to_degrees();
        assert!(angle < 2.0, "upright within {angle:.2}°");
    }

    #[test]
    fn align_orientation_and_angular_velocity() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 25.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyPosition")
                .with_property("Position", Vector3::new(0.0, 25.0, 0.0)),
        );
        let goal = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(1.0),
        };
        doc.dom.insert(
            a,
            InstanceBuilder::new("AlignOrientation")
                .with_property("Attachment0", att)
                .with_property("Mode", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("CFrame", goal.to_cframe())
                .with_property("MaxTorque", 1.0e6f32),
        );
        let b = floating(&mut doc, Vec3::new(20.0, 25.0, 0.0));
        let att_b = doc.dom.insert(b, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            b,
            InstanceBuilder::new("BodyPosition")
                .with_property("Position", Vector3::new(20.0, 25.0, 0.0)),
        );
        doc.dom.insert(
            b,
            InstanceBuilder::new("AngularVelocity")
                .with_property("Attachment0", att_b)
                .with_property("RelativeTo", rbx_dom_weak::types::Enum::from_u32(2))
                .with_property("AngularVelocity", Vector3::new(0.0, 2.0, 0.0))
                .with_property("MaxTorque", 1.0e6f32),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.mover_count(), 4);
        run(&mut p, &mut doc, 180);
        let rot = xform_of(&doc, a).unwrap().rot;
        let err = rot_error(Quat::from_mat3(&rot), Quat::from_mat3(&goal.rot))
            .length()
            .to_degrees();
        assert!(err < 2.0, "aligned within {err:.2}°");
        let body = p.body_of(b).unwrap();
        let w = gv(p.world.bodies.get(body).unwrap().angvel());
        assert!(
            (w - Vec3::new(0.0, 2.0, 0.0)).length() < 0.05,
            "spins at {w:?}"
        );
    }

    /// A SmoothGrid with one 32³ chunk at the origin whose bottom `layers`
    /// voxel layers are solid Rock (material 8): x, z 0..128 studs.
    fn slab_grid(layers: usize) -> Vec<u8> {
        let mut b = vec![1u8, 5];
        b.extend_from_slice(&[0; 12]);
        // Cells run x fastest, then z, then y; runs of 256.
        let solid = layers * 32 * 32;
        for _ in 0..solid / 256 {
            // Grass: no shift jitter, so the top is flat.
            b.extend_from_slice(&[0x80 | 2, 255]);
        }
        for _ in 0..(32 * 32 * 32 - solid) / 256 {
            b.extend_from_slice(&[0x80, 255]);
        }
        b
    }

    /// Run with: cargo test --release -p rustudio-physics --lib terrain_collider_perf -- --ignored --nocapture
    #[test]
    #[ignore]
    fn terrain_collider_perf() {
        // 16×16 chunks (2048×2048 studs), two solid layers each.
        let mut b = vec![1u8, 5];
        let one = slab_grid(2);
        let mut prev = [0i32; 3];
        for cx in 0..16 {
            for cz in 0..16 {
                let k = [cx, 0, cz];
                let d = [0, 1, 2].map(|a| (k[a] - prev[a]).to_be_bytes());
                for byte in 0..4 {
                    for x in &d {
                        b.push(x[byte]);
                    }
                }
                prev = k;
                b.extend_from_slice(&one[14..]);
            }
        }
        let mut doc = Document::new_place();
        set_smooth_grid(&mut doc, rbx_dom_weak::types::BinaryString::from(b));
        let t = rustudio_core::time::Instant::now();
        let mut p = Physics::new(&mut doc);
        p.set_terrain_focus(Some(Vec3::new(64.0, 10.0, 64.0)));
        println!(
            "{} terrain triangles in {} colliders: {:?}",
            p.terrain_triangles(),
            p.terrain_collider_chunks(),
            t.elapsed()
        );
    }

    /// Fills the place's own Terrain (every place has one) with `grid`.
    fn set_smooth_grid(doc: &mut Document, grid: rbx_dom_weak::types::BinaryString) -> Ref {
        let ws = doc.workspace().unwrap();
        let t = doc.find_named(ws, "Terrain").unwrap();
        doc.dom
            .get_by_ref_mut(t)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("SmoothGrid"), Variant::BinaryString(grid));
        t
    }

    /// A SmoothGrid that stands for a shared grid (terrain_store) builds the
    /// colliders of the grid it names, and a write to that grid rebuilds
    /// only the changed chunks' colliders, ending where a full build of the
    /// same voxels ends.
    #[test]
    fn shared_terrain_colliders_follow_by_chunk_as_a_full_build() {
        use rustudio_core::terrain_store::Shared;
        let rock = terrain::material_index("Rock").unwrap();
        let cells = |x: std::ops::Range<i32>, y: std::ops::Range<i32>, z: std::ops::Range<i32>, mat: u8| {
            let mut out = Vec::new();
            for xi in x {
                for yi in y.clone() {
                    for zi in z.clone() {
                        out.push(([xi, yi, zi], (mat, 255, 0)));
                    }
                }
            }
            out
        };
        let focus = Vec3::new(64.0, 10.0, 64.0);
        let shared = Shared::new();
        shared.write(cells(0..64, 0..2, 0..64, rock));
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let bp = doc.find_named(ws, "Baseplate").unwrap();
        doc.dom.destroy(bp);
        let t = set_smooth_grid(&mut doc, shared.stand_in().into());
        let mut p = Physics::new(&mut doc);
        p.set_terrain_focus(Some(focus));
        let before = p.terrain_triangles();
        assert!(before > 0);
        // a pit dug at the focus, a mound beside it
        shared.write(cells(12..20, 0..2, 12..20, 0));
        shared.write(cells(24..28, 2..6, 24..28, rock));
        doc.set_prop_live(t, ustr("SmoothGrid"), Variant::BinaryString(shared.stand_in().into()));
        p.sync(&mut doc);
        let copy = p.voxels.as_ref().unwrap().encode();
        assert_eq!(copy, shared.read(terrain::Voxels::encode), "the physics' copy is the grid");
        assert_eq!(p.terrain_shared.as_ref().map(|(_, rev)| *rev), Some(shared.snapshot().1));
        let mut full = Document::new_place();
        let bp = full.find_named(full.workspace().unwrap(), "Baseplate").unwrap();
        full.dom.destroy(bp);
        set_smooth_grid(&mut full, copy.into());
        let mut q = Physics::new(&mut full);
        q.set_terrain_focus(Some(focus));
        let (p_tris, q_tris) = (p.terrain_triangles(), q.terrain_triangles());
        let (p_chunks, q_chunks) = (p.terrain_collider_chunks(), q.terrain_collider_chunks());
        assert_eq!((p_tris, p_chunks), (q_tris, q_chunks), "by chunk vs full build (before: {before} tris)");
    }

    #[test]
    fn ball_comes_to_rest_on_terrain() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let bp = doc.find_named(ws, "Baseplate").unwrap();
        doc.dom.destroy(bp);
        let grid = rbx_dom_weak::types::BinaryString::from(slab_grid(2));
        let t = set_smooth_grid(&mut doc, grid);
        let ball = doc.dom.insert(
            ws,
            part("Ball", Vec3::new(64.0, 30.0, 64.0), false)
                .with_property("Shape", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0)),
        );
        let mut p = Physics::new(&mut doc);
        assert!(p.terrain_triangles() > 0);
        let mut touched_terrain = false;
        for _ in 0..240 {
            p.sync(&mut doc);
            let out = p.step(&mut doc, DT);
            touched_terrain |= out
                .touches
                .iter()
                .any(|(x, y, s)| *s && ((*x == ball && *y == t) || (*x == t && *y == ball)));
        }
        let at = pos_of(&doc, ball);
        // Two solid layers (0..8): the surface half a voxel above them at
        // y = 10 (Studio's slab top, round 21), the ball's radius is 2.
        assert!((at.y - 12.0).abs() < 0.3, "rests at {at:?}");
        assert!(
            vel_of(&p, ball).length() < 0.5,
            "at rest: {:?}",
            vel_of(&p, ball)
        );
        assert!(touched_terrain, "Touched reports the Terrain");
        // Clearing the grid removes the colliders (journal mark on SmoothGrid).
        doc.set_prop_live(
            t,
            ustr("SmoothGrid"),
            Variant::BinaryString(Vec::new().into()),
        );
        p.sync(&mut doc);
        assert_eq!(p.terrain_triangles(), 0);
        run(&mut p, &mut doc, 30);
        assert!(
            pos_of(&doc, ball).y < 5.0,
            "falls through: {:?}",
            pos_of(&doc, ball)
        );
    }

    /// Multi-chunk terrain must NOT mesh every chunk up front on Play start;
    /// colliders must build on demand around active bodies & camera focus and
    /// evict far unused chunks when exceeding the chunk budget.
    #[test]
    fn terrain_colliders_stream_on_demand_near_bodies_and_focus() {
        // 12 x 12 = 144 chunks (1,536 x 1,536 studs), two solid layers each.
        let mut b = vec![1u8, 5];
        let one = slab_grid(2);
        let mut prev = [0i32; 3];
        for cx in 0..12 {
            for cz in 0..12 {
                let k = [cx, 0, cz];
                let d = [0, 1, 2].map(|a| (k[a] - prev[a]).to_be_bytes());
                for byte in 0..4 {
                    for x in &d {
                        b.push(x[byte]);
                    }
                }
                prev = k;
                b.extend_from_slice(&one[14..]);
            }
        }
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        if let Some(bp) = doc.find_named(ws, "Baseplate") {
            doc.dom.destroy(bp);
        }
        set_smooth_grid(&mut doc, rbx_dom_weak::types::BinaryString::from(b));

        // 1. Entering Play with no dynamic bodies yet builds 0 chunks up front
        // (avoids freezing/OOMing on 53,550-chunk places).
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.terrain_collider_chunks(), 0);
        assert_eq!(p.terrain_triangles(), 0);

        // 2. Tighten chunk budget to 8 and set focus near chunk [0, 0, 0]:
        // builds only nearby chunks, never all 144.
        p.set_terrain_collider_budget(8, 200_000);
        p.set_terrain_focus(Some(Vec3::new(64.0, 20.0, 64.0)));
        assert!(p.terrain_collider_chunks() > 0 && p.terrain_collider_chunks() <= 8);
        assert!(p.terrain_chunks.contains_key(&[0, 0, 0]));
        assert!(!p.terrain_chunks.contains_key(&[11, 0, 11]));

        // 3. Spawn a dynamic ball far away at chunk [11, 0, 11] and move focus
        // there: colliders stream in on demand so the ball rests on terrain,
        // while old [0, 0, 0] colliders are evicted to stay within budget.
        let far_pos = Vec3::new(11.0 * 128.0 + 64.0, 30.0, 11.0 * 128.0 + 64.0);
        let ball = doc.dom.insert(
            ws,
            part("FarBall", far_pos, false)
                .with_property("Shape", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0)),
        );
        doc.mark_tree(ball);
        p.set_terrain_focus(Some(far_pos));
        for _ in 0..240 {
            p.sync(&mut doc);
            p.step(&mut doc, DT);
        }
        let at = pos_of(&doc, ball);
        assert!((at.y - 12.0).abs() < 0.35, "far ball must land on streamed terrain: {at:?}");
        assert!(p.terrain_collider_chunks() <= 8);
        assert!(p.terrain_chunks.contains_key(&[11, 0, 11]));
        assert!(!p.terrain_chunks.contains_key(&[0, 0, 0]));
    }

    /// Studio solver (SLEEP §7.2): a block asleep on an anchored plate falls when the plate is
    /// deleted, made CanCollide false, moved away, made thinner under it, or given a
    /// collision group that does not collide with the block's; and a plate moved into it
    /// wakes it. (rapier keeps its own behaviour: skipped there.)
    #[test]
    fn sleeping_block_wakes_when_its_support_changes() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let asleep = |p: &Physics, r: Ref| {
            let id = p.parts.get(&r).and_then(|pb| pb.asm).expect("dynamic");
            p.world.bodies.get(p.asms[&id].body).is_some_and(|b| b.is_sleeping())
        };
        for case in ["delete", "cancollide", "move", "resize", "group", "move_into"] {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            let bp = doc.find_named(ws, "Baseplate").unwrap();
            doc.dom.destroy(bp);
            let plate = doc.dom.insert(ws, part("Plate", Vec3::new(0.0, 9.0, 0.0), true).with_property("Size", Vector3::new(8.0, 2.0, 8.0)));
            let block = doc.dom.insert(ws, part("Block", Vec3::new(0.0, 11.0, 0.0), false));
            let mut p = Physics::new(&mut doc);
            let mut slept = false;
            for _ in 0..600 {
                run(&mut p, &mut doc, 1);
                if asleep(&p, block) {
                    slept = true;
                    break;
                }
            }
            assert!(slept, "{case}: the block falls asleep on the plate");
            let y0 = pos_of(&doc, block).y;
            assert!((y0 - 11.0).abs() < 0.05, "{case}: rests on the plate at {y0}");
            let cf = |y: f32, x: f32| Variant::CFrame(CFrame::new(Vector3::new(x, y, 0.0), CFrame::identity().orientation));
            match case {
                "delete" => {
                    doc.remove(&[plate]);
                }
                "cancollide" => doc.set_prop_live(plate, ustr("CanCollide"), Variant::Bool(false)),
                "move" => doc.set_prop_live(plate, ustr("CFrame"), cf(9.0, 40.0)),
                "resize" => doc.set_prop_live(plate, ustr("Size"), Variant::Vector3(Vector3::new(8.0, 0.4, 8.0))),
                "group" => {
                    doc.set_prop_live(plate, ustr("CollisionGroup"), Variant::String("PlateGroup".into()));
                    if let Ok(mut g) = p.groups.lock() {
                        let _ = g.register("PlateGroup");
                        g.set_collidable("PlateGroup", "Default", false);
                    }
                }
                _ => {
                    // A second plate moved up into the sleeping block from below.
                    doc.set_prop_live(plate, ustr("CFrame"), cf(9.6, 0.0));
                }
            }
            run(&mut p, &mut doc, 30);
            let y = pos_of(&doc, block).y;
            if case == "move_into" {
                assert!(y > y0 + 0.3, "{case}: pushed up: {y} (was {y0})");
            } else if case == "resize" {
                // The plate's top drops by 0.8: the block follows it down.
                assert!((y - (y0 - 0.8)).abs() < 0.1, "{case}: settles on the thinner plate: {y} (was {y0})");
            } else {
                assert!(y < y0 - 5.0, "{case}: falls: {y} (was {y0})");
            }
        }
    }

    #[test]
    fn welded_parts_fall_as_one_assembly_and_anchoring_holds_them() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = doc
            .dom
            .insert(ws, part("A", Vec3::new(0.0, 30.0, 0.0), false));
        let b = doc
            .dom
            .insert(ws, part("B", Vec3::new(2.0, 30.0, 0.0), false));
        let w = doc.dom.insert(
            a,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", a)
                .with_property("Part1", b),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 1, "one dynamic assembly");
        for _ in 0..30 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        let ya = xform_of(&doc, a).unwrap().pos;
        let yb = xform_of(&doc, b).unwrap().pos;
        assert!(ya.y < 29.0, "fell: {ya:?}");
        assert!(
            ((yb - ya).length() - 2.0).abs() < 0.01,
            "stayed welded: {ya:?} {yb:?}"
        );
        // Anchoring one part anchors the assembly.
        doc.set_prop_live(b, ustr("Anchored"), Variant::Bool(true));
        p.sync(&mut doc);
        assert_eq!(
            p.counts(),
            (0, 4),
            "A and B fixed, plus baseplate and spawn"
        );
        let before = xform_of(&doc, a).unwrap().pos;
        for _ in 0..10 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        assert_eq!(xform_of(&doc, a).unwrap().pos, before, "held in place");
        // Removing the weld lets A fall alone.
        doc.dom.transfer_within(w, Ref::none());
        doc.mark_tree(w);
        p.sync(&mut doc);
        assert_eq!(p.counts(), (1, 3));
    }

    #[test]
    fn weld_c0_update_reposes_child_without_teleporting_assembly() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // Root (larger volume) + welded child ("Wheel") moving at horizontal velocity.
        let root = doc.dom.insert(
            ws,
            part("Root", Vec3::new(0.0, 50.0, 0.0), false)
                .with_property("Size", Vector3::new(4.0, 2.0, 4.0)),
        );
        let wheel = doc.dom.insert(
            ws,
            part("Wheel", Vec3::new(0.0, 49.0, 0.0), false)
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("CanCollide", false),
        );
        let weld = doc.dom.insert(
            root,
            InstanceBuilder::new("Weld")
                .with_property("Part0", root)
                .with_property("Part1", wheel)
                .with_property(
                    "C0",
                    Xform { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY }.to_cframe(),
                ),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 1, "one dynamic assembly");
        p.set_velocity(root, Vec3::new(24.0, 0.0, 0.0));
        p.sync(&mut doc);
        p.step(&mut doc, 1.0 / 60.0);

        let root_before = xform_of(&doc, root).unwrap();
        let new_c0 = Xform {
            pos: Vec3::new(0.0, 0.75, 0.0),
            rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4),
        };
        let expected_wheel = Xform {
            pos: root_before.apply(new_c0.pos),
            rot: root_before.rot * new_c0.rot,
        };
        // Mimic runtime.rs: editing Weld.C0 marks both Weld.C0 and Wheel.CFrame.
        doc.set_prop_live(weld, ustr("C0"), Variant::CFrame(new_c0.to_cframe()));
        doc.set_prop_live(wheel, ustr("CFrame"), Variant::CFrame(expected_wheel.to_cframe()));
        p.sync(&mut doc);
        p.step(&mut doc, 1.0 / 60.0);

        let root_after = xform_of(&doc, root).unwrap();
        let wheel_after = xform_of(&doc, wheel).unwrap();
        // Root must NOT have teleported up by +1.75 or rotated by 45 deg!
        assert!(
            (root_after.pos.y - root_before.pos.y).abs() < 0.25,
            "root jumped vertically: before={:?} after={:?}",
            root_before.pos,
            root_after.pos
        );
        assert!(
            root_after.pos.x > root_before.pos.x + 0.2,
            "root preserved horizontal motion: before={:?} after={:?}",
            root_before.pos,
            root_after.pos
        );
        assert!(
            root_after.rot.abs_diff_eq(root_before.rot, 0.05),
            "root did not twist with wheel steer: before={:?} after={:?}",
            root_before.rot,
            root_after.rot
        );
        // Wheel must sit at Root * new_c0 in both doc and collider.
        let rel_pos = root_after.rot.transpose() * (wheel_after.pos - root_after.pos);
        let rel_rot = root_after.rot.transpose() * wheel_after.rot;
        assert!(
            (rel_pos - new_c0.pos).length() < 1e-3,
            "wheel local pos follows C0: got={rel_pos:?} want={:?}",
            new_c0.pos
        );
        assert!(
            rel_rot.abs_diff_eq(new_c0.rot, 1e-3),
            "wheel local rot follows C0: got={rel_rot:?} want={:?}",
            new_c0.rot
        );
    }

    /// A live Team Create place (and a file) keeps a WeldConstraint's parts
    /// as Part0Internal / Part1Internal and its Enabled as State: Studio
    /// saves 3 enabled / 0 disabled, the live wire sends 1 (Place E's back rod
    /// fell apart when only Part0 / Enabled were read).
    #[test]
    fn weld_constraint_internal_parts_and_state() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = doc.dom.insert(ws, part("A", Vec3::new(0.0, 30.0, 0.0), false));
        let b = doc.dom.insert(ws, part("B", Vec3::new(2.0, 30.0, 0.0), false));
        let c = doc.dom.insert(ws, part("C", Vec3::new(4.0, 30.0, 0.0), false));
        let w1 = doc.dom.insert(a, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0Internal", a).with_property("Part1Internal", b)
            .with_property("State", 1i32));
        let w0 = doc.dom.insert(a, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0Internal", b).with_property("Part1Internal", c)
            .with_property("State", 0i32));
        assert!(joint_enabled(&doc, w1));
        assert!(!joint_enabled(&doc, w0));
        assert_eq!(joint_parts(&doc, w1), Some((a, b)));
        let p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 2, "A+B welded, C alone");
        // A RigidConstraint joins its attachments' parts.
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = doc.dom.insert(ws, part("A", Vec3::new(0.0, 30.0, 0.0), false));
        let b = doc.dom.insert(ws, part("B", Vec3::new(2.0, 30.0, 0.0), false));
        let a0 = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        let a1 = doc.dom.insert(b, InstanceBuilder::new("Attachment"));
        doc.dom.insert(a, InstanceBuilder::new("RigidConstraint")
            .with_property("Attachment0", a0).with_property("Attachment1", a1));
        let p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 1, "one assembly");
    }

    #[test]
    fn water_buoyancy_floats_wood_and_sinks_metal() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // Wood (density 0.35): 4x4x4 cube dropped at water surface y = 20 -> equilibrium center ~ 20 + (0.5 - 0.35)*4 = 20.6
        let wood = doc.dom.insert(
            ws,
            part("WoodBlock", Vec3::new(8.0, 20.0, 8.0), false)
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
                .with_property("Material", rbx_dom_weak::types::Enum::from_u32(512)), // Enum.Material.Wood = 512
        );
        // Metal (density 7.85): 4x4x4 cube dropped at water surface y = 20 -> sinks to bottom
        let metal = doc.dom.insert(
            ws,
            part("MetalBlock", Vec3::new(20.0, 20.0, 8.0), false)
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
                .with_property("Material", rbx_dom_weak::types::Enum::from_u32(1088)), // Enum.Material.Metal = 1088
        );
        let mut p = Physics::new(&mut doc);
        let mut v = terrain::Voxels::empty();
        for x in 0..8 {
            for y in 0..5 {
                for z in 0..8 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
            }
        }
        p.terrain_bounds = v.world_bounds().map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
        p.voxels = Some(std::sync::Arc::new(v));

        for _ in 0..240 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        let wood_y = xform_of(&doc, wood).unwrap().pos.y;
        let metal_y = xform_of(&doc, metal).unwrap().pos.y;
        assert!(
            (wood_y - 20.6).abs() < 0.35,
            "wood cube should float near y=20.6 (35% submerged in y<=20 water), got {wood_y}"
        );
        assert!(
            metal_y < 5.0,
            "metal cube should sink through water, got {metal_y}"
        );
    }

    #[test]
    fn water_buoyancy_multipart_boat_rights_itself() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // Wide wooden hull (12x2x6) + massless tall sail above it, tilted 15° roll.
        let q = Quat::from_rotation_z(0.25);
        let m = Mat3::from_quat(q);
        let orient = rbx_dom_weak::types::Matrix3::new(
            Vector3::new(m.x_axis.x, m.x_axis.y, m.x_axis.z),
            Vector3::new(m.y_axis.x, m.y_axis.y, m.y_axis.z),
            Vector3::new(m.z_axis.x, m.z_axis.y, m.z_axis.z),
        );
        let hull = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Hull")
                .with_property("Anchored", false)
                .with_property("Size", Vector3::new(12.0, 2.0, 6.0))
                .with_property("Material", rbx_dom_weak::types::Enum::from_u32(512)) // Wood
                .with_property("CFrame", CFrame::new(Vector3::new(16.0, 20.0, 16.0), orient)),
        );
        let sail_pos = Vec3::new(16.0, 20.0, 16.0) + q * Vec3::new(0.0, 6.0, 0.0);
        let sail = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Sail")
                .with_property("Anchored", false)
                .with_property("Massless", true)
                .with_property("Size", Vector3::new(1.0, 10.0, 6.0))
                .with_property("CFrame", CFrame::new(Vector3::new(sail_pos.x, sail_pos.y, sail_pos.z), orient)),
        );
        doc.dom.insert(
            hull,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", hull)
                .with_property("Part1", sail),
        );

        let mut p = Physics::new(&mut doc);
        let mut v = terrain::Voxels::empty();
        for x in 0..10 {
            for y in 0..5 {
                for z in 0..10 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
            }
        }
        p.terrain_bounds = v.world_bounds().map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
        p.voxels = Some(std::sync::Arc::new(v));

        for _ in 0..300 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        let xf = xform_of(&doc, hull).unwrap();
        let up_y = xf.rot.y_axis.y;
        assert!(
            xf.pos.y > 19.5 && xf.pos.y < 21.0,
            "hull should float near waterline y=20, got {}",
            xf.pos.y
        );
        assert!(
            up_y > 0.99,
            "hull should right itself upright in water (up.y ~ 1.0), got {up_y}"
        );
    }

    #[test]
    fn pirate_island_ship_floats() {
        let Some(home) = std::env::var_os("HOME") else { return };
        let path = std::path::PathBuf::from(home).join(".cache/rustudio/templates/264719325/v53.rbxl");
        if !path.exists() {
            return;
        }
        let mut doc = Document::open(&path).expect("open Pirate Island template");
        let ws = doc.workspace().unwrap();
        let cutter = *doc
            .dom
            .get_by_ref(ws)
            .unwrap()
            .children()
            .iter()
            .find(|&&c| doc.dom.get_by_ref(c).is_some_and(|i| i.name == "Cutter"))
            .expect("Cutter model");
        // Weld and unanchor all parts of Cutter, mirroring qShipManager's startup,
        // including its BodyPosition (P=0, D=0) and BodyGyro (lowercase cframe/maxTorque).
        let parts: Vec<Ref> = doc
            .dom
            .descendants_of(cutter)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        let main = parts[0];
        let main_cf = match doc.prop(main, "CFrame") {
            Some(Variant::CFrame(cf)) => cf,
            _ => CFrame::identity(),
        };
        for &pr in &parts {
            if pr != main {
                doc.dom.insert(
                    main,
                    InstanceBuilder::new("WeldConstraint")
                        .with_property("Part0", main)
                        .with_property("Part1", pr),
                );
            }
            doc.set_prop_live(pr, ustr("Anchored"), Variant::Bool(false));
        }
        doc.dom.insert(
            main,
            InstanceBuilder::new("BodyGyro")
                .with_property("P", 1000.0f32)
                .with_property("D", 100.0f32)
                .with_property("cframe", main_cf)
                .with_property("maxTorque", Vector3::new(1e7, 0.0, 1e7)),
        );
        let mut p = Physics::new(&mut doc);
        let p0 = xform_of(&doc, main).unwrap();
        for _ in 1..=300 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        let xf = xform_of(&doc, main).unwrap();
        assert!(
            (xf.pos.y - p0.pos.y).abs() < 6.0 && xf.rot.y_axis.y > 0.95,
            "Pirate Island Cutter sank or capsized! y0={:.2} y1={:.2} up.y={:.4}",
            p0.pos.y, xf.pos.y, xf.rot.y_axis.y
        );
    }

    /// A dead avatar's Head (Massless, as Avatar Settings' collision leaves body parts)
    /// with a hat welded on (an accessory's Handle weighs nothing on a
    /// character) is an assembly with no weight: it still falls, carried by
    /// its root's own mass, as Roblox ignores Massless for a root. It stood
    /// in the air before (mass 0).
    #[test]
    fn a_weightless_head_with_its_hat_still_falls() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let head = doc.dom.insert(model, part("Head", Vec3::new(0.0, 20.0, 0.0), false).with_property("Massless", true));
        let hat = doc.dom.insert(model, InstanceBuilder::new("Accessory").with_name("Hat"));
        let handle = doc.dom.insert(hat, part("Handle", Vec3::new(0.0, 21.5, 0.0), false).with_property("Size", Vector3::new(3.0, 1.0, 3.0)));
        doc.dom.insert(handle, InstanceBuilder::new("WeldConstraint").with_property("Part0", Variant::Ref(head)).with_property("Part1", Variant::Ref(handle)));
        assert_eq!(part_mass(&doc, handle).mass, 0.0);
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 30);
        let y = xform_of(&doc, head).unwrap().pos.y;
        assert!(y < 18.0, "the head and its hat fell from 20 to {y}");
    }

    #[test]
    fn water_underwater_and_humanoid_water_state() {
        let mut doc = Document::new_place();
        let mut p = Physics::new(&mut doc);
        let mut v = terrain::Voxels::empty();
        // Water pool: x,z in 0..8 (0..32 studs), y in 0..5 (0..20 studs) full, y=5 partial 0.5 (20..22 studs).
        for x in 0..8 {
            for z in 0..8 {
                for y in 0..5 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
                v.set([x, 5, z], terrain::WATER, 0.5);
            }
        }
        p.voxels = Some(std::sync::Arc::new(v));
        p.terrain_bounds = Some((Vec3::ZERO, Vec3::new(32.0, 24.0, 32.0)));

        // Water top is at y = 22.0.
        assert!(p.is_point_underwater(Vec3::new(16.0, 21.5, 16.0)).is_some());
        assert!(p.is_point_underwater(Vec3::new(16.0, 22.2, 16.0)).is_none());

        let torso_size = Vec3::new(2.0, 2.0, 1.0);
        // High above surface: neither in_water nor submerged.
        assert_eq!(p.humanoid_water_state(Vec3::new(16.0, 25.0, 16.0), Mat3::IDENTITY, torso_size), (false, false));
        // Torso straddling surface (y=21.8, voxel vy=5, vy+1=6 is Air): in_water=true, submerged=false (surface jump allowed!).
        assert_eq!(p.humanoid_water_state(Vec3::new(16.0, 21.8, 16.0), Mat3::IDENTITY, torso_size), (true, false));
        // Deep underwater (y=12.0, voxel vy=3, vy+1=4 is Water): in_water=true, submerged=true (jump swims up!).
        assert_eq!(p.humanoid_water_state(Vec3::new(16.0, 12.0, 16.0), Mat3::IDENTITY, torso_size), (true, true));
    }

    #[test]
    fn humanoid_r15_swimming_buoyancy_speed_and_surface_match_studio() {
        use crate::humanoid::{FrameIn, Humanoid, StepIn};
        use rustudio_core::body::State;

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Swimmer"));
        let start_y = 12.0f32;
        let at = |x: f32, y: f32, z: f32| CFrame::new(Vector3::new(x, y, z), CFrame::identity().orientation);
        let mk = |name: &str, pos: Vec3, sz: [f32; 3]| {
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property("Anchored", false)
                .with_property("CanCollide", true)
                .with_property("Size", Vector3::new(sz[0], sz[1], sz[2]))
                .with_property("CFrame", at(pos.x, pos.y, pos.z))
        };
        let root_pos = Vec3::new(32.0, start_y, 32.0);
        let root = doc.dom.insert(model, mk("HumanoidRootPart", root_pos, [2.0, 2.0, 1.0]));
        let offsets: &[(&str, [f32; 3])] = &[
            ("Head", [0.0, 1.79, 0.0]),
            ("UpperTorso", [0.0, 0.35, 0.0]),
            ("LowerTorso", [0.0, -0.70, 0.0]),
            ("LeftUpperArm", [-1.47, 0.40, 0.0]),
            ("RightUpperArm", [1.47, 0.40, 0.0]),
            ("LeftLowerArm", [-1.47, -0.60, 0.0]),
            ("RightLowerArm", [1.47, -0.60, 0.0]),
            ("LeftHand", [-1.47, -1.30, 0.0]),
            ("RightHand", [1.47, -1.30, 0.0]),
            ("LeftUpperLeg", [-0.50, -1.45, 0.0]),
            ("RightUpperLeg", [0.50, -1.45, 0.0]),
            ("LeftLowerLeg", [-0.50, -2.55, 0.0]),
            ("RightLowerLeg", [0.50, -2.55, 0.0]),
            ("LeftFoot", [-0.50, -3.04, 0.0]),
            ("RightFoot", [0.50, -3.04, 0.0]),
        ];
        let mut parts_list = vec![(root, Xform { pos: root_pos, rot: Mat3::IDENTITY })];
        for &(name, off) in offsets {
            let sz = mech::R15_DEFAULT_PART_SIZES.iter().find(|(n, _)| *n == name).unwrap().1;
            let pos = root_pos + Vec3::from(off);
            let r = doc.dom.insert(model, mk(name, pos, sz));
            parts_list.push((r, Xform { pos, rot: Mat3::IDENTITY }));
        }

        let mut p = Physics::new(&mut doc);
        p.skip.extend(parts_list.iter().map(|(r, _)| *r));
        p.reconcile(&doc);
        let mut v = terrain::Voxels::empty();
        for x in 0..16 {
            for z in 0..16 {
                for y in 0..6 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
            }
        }
        p.voxels = Some(std::sync::Arc::new(v));
        p.terrain_bounds = Some((Vec3::ZERO, Vec3::new(64.0, 24.0, 64.0)));
        p.add_humanoid(&doc, model, root, &parts_list);

        let mut hum = Humanoid::default();
        let dt = 1.0 / 60.0;
        let run_frames = |p: &mut Physics, doc: &mut Document, hum: &mut Humanoid, n: usize, move_dir: Vec3, jump: bool| {
            for _ in 0..n {
                let (xf, vel, ang) = p.humanoid_root(model).unwrap();
                let (in_water, submerged) = p.humanoid_water_state(xf.pos, xf.rot, Vec3::new(2.0, 2.0, 1.0));
                let inp = FrameIn {
                    dt,
                    move_dir,
                    move_mag: move_dir.length().min(1.0),
                    walk_speed: 16.0,
                    auto_rotate: true,
                    camera_relative: None,
                    jump,
                    jump_velocity: 50.0,
                    sit: false,
                    has_seat: false,
                    platform_stand: false,
                    dead: false,
                    anchored: false,
                    floor: None,
                    full_hip: 3.19,
                    cos_max_slope: 89f32.to_radians().cos(),
                    ladder: false,
                    in_water,
                    submerged,
                    scale: 1.0,
                    root_rot: xf.rot,
                    root_pos: xf.pos,
                    root_v: vel,
                    root_w: ang,
                    torso_up: Some(xf.rot.y_axis),
                    no_neck: false,
                };
                hum.frame(&inp);
                let step = StepIn {
                    floor: None,
                    full_hip: 3.19,
                    cos_max_slope: inp.cos_max_slope,
                    ladder: false,
                    jump_velocity: 50.0,
                    accel_scale: 1.0,
                    ceiling: false,
                };
                p.set_humanoid_ctl(model, Some(hum_body::HumCtl { hum: hum.clone(), step, floor_part: None, hrp: root, last: Default::default(), level: 1 }));
                p.step(doc, dt);
                *hum = p.humanoid_ctl(model).unwrap().hum.clone();
            }
        };

        // 1. Swim forward (-Z) while submerged: check horizontal speed (~11.12), upward float (~1.63), and flat pitch.
        run_frames(&mut p, &mut doc, &mut hum, 45, Vec3::NEG_Z, false);
        let (xf, vel, _) = p.humanoid_root(model).unwrap();
        assert_eq!(hum.state, State::Swimming);
        assert!(
            (-vel.z - 11.12).abs() < 0.8,
            "R15 swim forward speed should match Studio (~11.12): got {:.3} (vel={vel:?})",
            -vel.z
        );
        assert!(
            vel.y > 1.1 && vel.y < 2.2,
            "R15 submerged float rate while swimming forward should match Studio (~1.63): got {:.3}",
            vel.y
        );
        assert!(
            xf.rot.y_axis.z < -0.9 && xf.rot.z_axis.y > 0.9,
            "swimming forward should pitch head along -Z and back along +Y: up={:?} back={:?}",
            xf.rot.y_axis, xf.rot.z_axis
        );

        // 2. Float to surface and tread water idle: settles stably at water_top (~24.0) and stands upright.
        run_frames(&mut p, &mut doc, &mut hum, 240, Vec3::ZERO, false);
        let (xf, vel, _) = p.humanoid_root(model).unwrap();
        assert_eq!(hum.state, State::Swimming);
        assert!(
            xf.pos.y > 23.0 && xf.pos.y < 24.2,
            "treading water should settle near surface (24.0): y={:.3}",
            xf.pos.y
        );
        assert!(vel.y.abs() < 0.5, "surface equilibrium should not jitter: vy={:.3}", vel.y);
        assert!(xf.rot.y_axis.y > 0.95, "treading water should stand upright: up={:?}", xf.rot.y_axis);

        // 3. Dive diagonally down, then hold Space to ascend back toward surface.
        let dive = Vec3::new(0.0, -1.0, -1.0).normalize();
        run_frames(&mut p, &mut doc, &mut hum, 90, dive, false);
        let (xf_dive, _, _) = p.humanoid_root(model).unwrap();
        assert!(xf_dive.pos.y < 18.0, "diving should descend deep underwater: y={:.3}", xf_dive.pos.y);
        assert!(xf_dive.rot.y_axis.y < -0.5, "diving should pitch head downward: up={:?}", xf_dive.rot.y_axis);

        run_frames(&mut p, &mut doc, &mut hum, 45, Vec3::ZERO, true);
        let (xf_up, _, _) = p.humanoid_root(model).unwrap();
        assert!(
            xf_up.pos.y > xf_dive.pos.y + 4.0,
            "holding Jump underwater should ascend cleanly: {:.3} -> {:.3}",
            xf_dive.pos.y, xf_up.pos.y
        );
    }

    #[test]
    fn humanoid_r6_swimming_speed_and_buoyancy_match_studio() {
        use crate::humanoid::{FrameIn, Humanoid, StepIn};
        use rustudio_core::body::State;

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("SwimmerR6"));
        let root_pos = Vec3::new(32.0, 12.0, 32.0);
        let at = |pos: Vec3| CFrame::new(Vector3::new(pos.x, pos.y, pos.z), CFrame::identity().orientation);
        let mk = |name: &str, pos: Vec3, sz: [f32; 3], collide: bool| {
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property("Anchored", false)
                .with_property("CanCollide", collide)
                .with_property("Size", Vector3::new(sz[0], sz[1], sz[2]))
                .with_property("CFrame", at(pos))
        };
        // Default R6: HRP has CanCollide=false; Torso, Head, and 4 limbs collide in Swimming.
        let r6_parts: &[(&str, [f32; 3], [f32; 3], bool)] = &[
            ("HumanoidRootPart", [0.0, 0.0, 0.0], [2.0, 2.0, 1.0], false),
            ("Torso", [0.0, 0.0, 0.0], [2.0, 2.0, 1.0], true),
            ("Head", [0.0, 1.5, 0.0], [2.0, 1.0, 1.0], true),
            ("Left Arm", [-1.5, 0.0, 0.0], [1.0, 2.0, 1.0], true),
            ("Right Arm", [1.5, 0.0, 0.0], [1.0, 2.0, 1.0], true),
            ("Left Leg", [-0.5, -2.0, 0.0], [1.0, 2.0, 1.0], true),
            ("Right Leg", [0.5, -2.0, 0.0], [1.0, 2.0, 1.0], true),
        ];
        let mut parts_list = Vec::new();
        let mut root = Ref::none();
        for &(name, off, sz, collide) in r6_parts {
            let pos = root_pos + Vec3::from(off);
            let r = doc.dom.insert(model, mk(name, pos, sz, collide));
            if name == "HumanoidRootPart" {
                root = r;
            }
            parts_list.push((r, Xform { pos, rot: Mat3::IDENTITY }));
        }

        let mut p = Physics::new(&mut doc);
        p.skip.extend(parts_list.iter().map(|(r, _)| *r));
        p.reconcile(&doc);
        let mut v = terrain::Voxels::empty();
        for x in 0..16 {
            for z in 0..16 {
                for y in 0..6 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
            }
        }
        p.voxels = Some(std::sync::Arc::new(v));
        p.terrain_bounds = Some((Vec3::ZERO, Vec3::new(64.0, 24.0, 64.0)));
        p.add_humanoid(&doc, model, root, &parts_list);

        let mut hum = Humanoid::default();
        let dt = 1.0 / 60.0;
        for _ in 0..45 {
            let (xf, vel, ang) = p.humanoid_root(model).unwrap();
            let (in_water, submerged) = p.humanoid_water_state(xf.pos, xf.rot, Vec3::new(2.0, 2.0, 1.0));
            let inp = FrameIn {
                dt,
                move_dir: Vec3::NEG_Z,
                move_mag: 1.0,
                walk_speed: 16.0,
                auto_rotate: true,
                camera_relative: None,
                jump: false,
                jump_velocity: 50.0,
                sit: false,
                has_seat: false,
                platform_stand: false,
                dead: false,
                anchored: false,
                floor: None,
                full_hip: 3.0,
                cos_max_slope: 89f32.to_radians().cos(),
                ladder: false,
                in_water,
                submerged,
                scale: 1.0,
                root_rot: xf.rot,
                root_pos: xf.pos,
                root_v: vel,
                root_w: ang,
                torso_up: Some(xf.rot.y_axis),
                no_neck: false,
            };
            hum.frame(&inp);
            let step = StepIn {
                floor: None,
                full_hip: 3.0,
                cos_max_slope: inp.cos_max_slope,
                ladder: false,
                jump_velocity: 50.0,
                accel_scale: 1.0,
                ceiling: false,
            };
            p.set_humanoid_ctl(model, Some(hum_body::HumCtl { hum: hum.clone(), step, floor_part: None, hrp: root, last: Default::default(), level: 1 }));
            p.step(&mut doc, dt);
            hum = p.humanoid_ctl(model).unwrap().hum.clone();
        }
        let (_, vel, _) = p.humanoid_root(model).unwrap();
        assert_eq!(hum.state, State::Swimming);
        assert!(
            (-vel.z - 13.26).abs() < 0.8,
            "R6 swim forward speed should match Studio (~13.26): got {:.3} (vel={vel:?})",
            -vel.z
        );
        assert!(
            vel.y > 0.25 && vel.y < 0.75,
            "R6 submerged float rate while swimming forward should match Studio (~0.45): got {:.3}",
            vel.y
        );
    }

    #[test]
    fn unanchored_parts_welded_to_terrain_stay_static() {
        for joint_class in ["Weld", "Snap", "WeldConstraint"] {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            let terrain = doc
                .find_child(ws, "Terrain")
                .unwrap_or_else(|| doc.dom.insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain")));
            let p1 = doc.dom.insert(ws, part("Base", Vec3::new(0.0, 50.0, 0.0), false));
            let p2 = doc.dom.insert(ws, part("Top", Vec3::new(0.0, 54.0, 0.0), false));
            doc.dom.insert(
                p1,
                InstanceBuilder::new(joint_class)
                    .with_property("Part0", Variant::Ref(terrain))
                    .with_property("Part1", Variant::Ref(p1)),
            );
            doc.dom.insert(
                p2,
                InstanceBuilder::new("WeldConstraint")
                    .with_property("Part0", Variant::Ref(p1))
                    .with_property("Part1", Variant::Ref(p2)),
            );
            let mut p = Physics::new(&mut doc);
            run(&mut p, &mut doc, 30);
            let y1 = xform_of(&doc, p1).unwrap().pos.y;
            let y2 = xform_of(&doc, p2).unwrap().pos.y;
            assert!(
                (y1 - 50.0).abs() < 1e-3 && (y2 - 54.0).abs() < 1e-3,
                "{joint_class} to Terrain should keep assembly static, got y1={y1}, y2={y2}"
            );
            assert!(p.parts[&p1].asm.is_none(), "{joint_class}: p1 should be grounded");
            assert!(p.parts[&p2].asm.is_none(), "{joint_class}: p2 should be grounded");
        }
    }

    #[test]
    fn parts_separately_welded_to_terrain_do_not_fuse_when_one_weld_breaks() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let terrain = doc
            .find_child(ws, "Terrain")
            .unwrap_or_else(|| doc.dom.insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain")));
        let a = doc.dom.insert(ws, part("PartA", Vec3::new(-10.0, 50.0, 0.0), false));
        let b = doc.dom.insert(ws, part("PartB", Vec3::new(10.0, 50.0, 0.0), false));
        let wa = doc.dom.insert(
            a,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(terrain))
                .with_property("Part1", Variant::Ref(a)),
        );
        let _wb = doc.dom.insert(
            b,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(terrain))
                .with_property("Part1", Variant::Ref(b)),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 10);
        assert!((xform_of(&doc, a).unwrap().pos.y - 50.0).abs() < 1e-3);
        assert!((xform_of(&doc, b).unwrap().pos.y - 50.0).abs() < 1e-3);
        let col_b_before = p.parts[&b].collider;

        // Break PartA's weld to Terrain; PartA must fall while PartB stays static and untouched.
        doc.dom
            .get_by_ref_mut(wa)
            .unwrap()
            .properties
            .insert(ustr("Enabled"), Variant::Bool(false));
        doc.mark_prop(wa, ustr("Enabled"));
        run(&mut p, &mut doc, 30);

        let ya = xform_of(&doc, a).unwrap().pos.y;
        let yb = xform_of(&doc, b).unwrap().pos.y;
        assert!(ya < 45.0, "PartA should fall after its Terrain weld breaks, got y={ya}");
        assert!((yb - 50.0).abs() < 1e-3, "PartB must stay static, got y={yb}");
        assert_eq!(
            p.parts[&b].collider, col_b_before,
            "DFS must stop at Terrain so breaking PartA's weld does not rebuild PartB"
        );
    }

    #[test]
    fn controller_manager_ground_and_air_with_part_sensor() {
        use rbx_dom_weak::{types::Vector3 as RVec3, InstanceBuilder};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let floor = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Anchored", true)
                .with_property("Size", Variant::Vector3(RVec3::new(200.0, 1.0, 200.0)))
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::new(0.0, 0.0, 0.0), rot: Mat3::IDENTITY }.to_cframe())),
        );
        let root = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Root")
                .with_property("Anchored", false)
                .with_property("Size", Variant::Vector3(RVec3::new(2.0, 2.0, 1.0)))
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::new(0.0, 3.5, 0.0), rot: Mat3::IDENTITY }.to_cframe())),
        );
        let sensor = doc.dom.insert(
            root,
            InstanceBuilder::new("ControllerPartSensor")
                .with_name("GroundSensor")
                .with_property("SearchDistance", 4.0f32),
        );
        let cm = doc.dom.insert(
            ws,
            InstanceBuilder::new("ControllerManager")
                .with_name("ControllerManager")
                .with_property("RootPart", Variant::Ref(root))
                .with_property("GroundSensor", Variant::Ref(sensor))
                .with_property("BaseMoveSpeed", 16.0f32)
                .with_property("BaseTurnSpeed", 8.0f32)
                .with_property("MovingDirection", Variant::Vector3(RVec3::new(1.0, 0.0, 0.0)))
                .with_property("FacingDirection", Variant::Vector3(RVec3::new(1.0, 0.0, 0.0))),
        );
        let gc = doc.dom.insert(
            cm,
            InstanceBuilder::new("GroundController")
                .with_name("GroundController")
                .with_property("GroundOffset", 2.5f32),
        );
        let ac = doc.dom.insert(
            cm,
            InstanceBuilder::new("AirController")
                .with_name("AirController")
                .with_property("LinearImpulse", Variant::Vector3(RVec3::new(0.0, 200.0, 0.0))),
        );
        doc.dom.get_by_ref_mut(cm).unwrap().properties.insert(ustr("ActiveController"), Variant::Ref(gc));
        doc.mark_all();

        let mut phys = Physics::new(&mut doc);
        for _ in 0..90 {
            phys.sync(&mut doc);
            phys.step(&mut doc, 1.0 / 60.0);
        }
        let xf = xform_of(&doc, root).unwrap();
        assert!((xf.pos.y - 3.0).abs() < 0.25, "expected standing near y=3.0 (0.5+2.5), got {}", xf.pos.y);
        assert!(xf.pos.x > 10.0, "expected walking +X, got x={}", xf.pos.x);
        assert!(xf.rot.y_axis.y > 0.95, "expected upright, got up={:?}", xf.rot.y_axis);
        let sensed = live::with_stats(doc.id, |s| s.sensors.get(&sensor).copied()).flatten();
        assert!(matches!(sensed, Some(live::SensorOut::Part { sensed_part: Some(p), .. }) if p == floor), "sensed={sensed:?}");

        let y_before = xf.pos.y;
        doc.dom.get_by_ref_mut(cm).unwrap().properties.insert(ustr("ActiveController"), Variant::Ref(ac));
        doc.mark_prop(cm, ustr("ActiveController"));
        for _ in 0..20 {
            phys.sync(&mut doc);
            phys.step(&mut doc, 1.0 / 60.0);
        }
        let y_after = xform_of(&doc, root).unwrap().pos.y;
        assert!(y_after > y_before + 1.5, "expected jump lift, before={y_before} after={y_after}");
    }

    #[test]
    fn ccd_prevents_fast_part_tunneling_through_thin_wall() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let wall = doc.dom.insert(
            ws,
            part("ThinWall", Vec3::new(10.0, 20.0, 0.0), true)
                .with_property("Size", Vector3::new(0.2, 20.0, 20.0)),
        );
        let bullet = doc.dom.insert(
            ws,
            part("Bullet", Vec3::new(4.0, 20.0, 0.0), false)
                .with_property("Size", Vector3::new(0.5, 0.5, 0.5)),
        );
        doc.mark_all();
        let mut phys = Physics::new(&mut doc);
        phys.set_velocity(bullet, Vec3::new(600.0, 0.0, 0.0));
        let mut saw_touch = false;
        for _ in 0..10 {
            phys.sync(&mut doc);
            let res = phys.step(&mut doc, 1.0 / 60.0);
            if res.touches.iter().any(|&(a, b, started)| started && ((a == bullet && b == wall) || (a == wall && b == bullet))) {
                saw_touch = true;
            }
        }
        let pos = xform_of(&doc, bullet).unwrap().pos;
        assert!(pos.x < 10.0, "fast bullet tunneled past thin wall at x=10: pos={pos:?}");
        assert!(saw_touch, "expected Touched event on CCD wall impact");
    }

    #[test]
    fn aerodynamics_global_wind_pushes_enabled_parts_only() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.set_prop_live(ws, "Gravity".into(), Variant::Float32(0.0));
        doc.set_prop_live(ws, "FluidForces".into(), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)));
        doc.set_prop_live(ws, "AirDensity".into(), Variant::Float32(0.005));
        doc.set_prop_live(ws, "GlobalWind".into(), Variant::Vector3(Vector3::new(80.0, 0.0, 0.0)));
        let sail = doc.dom.insert(
            ws,
            part("Sail", Vec3::new(0.0, 20.0, 0.0), false)
                .with_property("EnableFluidForces", true)
                .with_property("Size", Vector3::new(1.0, 8.0, 8.0)),
        );
        let exempt = doc.dom.insert(
            ws,
            part("Exempt", Vec3::new(0.0, 20.0, 20.0), false)
                .with_property("EnableFluidForces", false)
                .with_property("Size", Vector3::new(1.0, 8.0, 8.0)),
        );
        doc.mark_all();
        let mut phys = Physics::new(&mut doc);
        for _ in 0..60 {
            phys.sync(&mut doc);
            phys.step(&mut doc, 1.0 / 60.0);
        }
        let x_sail = xform_of(&doc, sail).unwrap().pos.x;
        let x_exempt = xform_of(&doc, exempt).unwrap().pos.x;
        assert!(x_sail > 5.0, "expected GlobalWind to push Sail +X, got x={x_sail}");
        assert!(x_exempt.abs() < 1e-3, "expected EnableFluidForces=false part to stay put, got x={x_exempt}");
    }

    #[test]
    fn terrain_per_material_friction_ice_slides_farther_than_asphalt() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let terrain_ref = doc.find_child(ws, "Terrain").unwrap();
        let mut vox = terrain::Voxels::empty();
        let ice = terrain::material_index("Ice").unwrap();
        let asphalt = terrain::material_index("Asphalt").unwrap();
        for x in 1..26 {
            for y in 4..=5 {
                for z in 2..6 {
                    vox.set([x, y, z], ice, 1.0);
                }
                for z in 10..14 {
                    vox.set([x, y, z], asphalt, 1.0);
                }
            }
        }
        let p_ice = doc.dom.insert(
            ws,
            part("IceSlider", Vec3::new(12.0, 26.0, 16.0), false)
                .with_property("Size", Vector3::new(4.0, 1.0, 4.0)),
        );
        let p_asphalt = doc.dom.insert(
            ws,
            part("AsphaltSlider", Vec3::new(12.0, 26.0, 48.0), false)
                .with_property("Size", Vector3::new(4.0, 1.0, 4.0)),
        );
        doc.mark_all();
        let mut phys = Physics::new(&mut doc);
        phys.terrain = Some(terrain_ref);
        phys.terrain_bounds = vox.world_bounds().map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
        phys.voxels = Some(std::sync::Arc::new(vox));
        phys.sync_terrain_colliders();
        for _ in 0..30 {
            phys.sync(&mut doc);
            phys.step(&mut doc, 1.0 / 60.0);
        }
        phys.set_velocity(p_ice, Vec3::new(30.0, 0.0, 0.0));
        phys.set_velocity(p_asphalt, Vec3::new(30.0, 0.0, 0.0));
        for _ in 0..90 {
            phys.sync(&mut doc);
            phys.step(&mut doc, 1.0 / 60.0);
        }
        let x_ice = xform_of(&doc, p_ice).unwrap().pos.x - 12.0;
        let x_asphalt = xform_of(&doc, p_asphalt).unwrap().pos.x - 12.0;
        assert!(
            x_ice > x_asphalt + 5.0,
            "expected Ice terrain slide ({x_ice}) >> Asphalt terrain slide ({x_asphalt})"
        );
    }

    #[test]
    fn vehicle_seat_does_not_auto_drive_hinge_constraint_motors() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let _floor = doc.dom.insert(
            ws,
            part("Road", Vec3::new(0.0, -1.0, 0.0), true)
                .with_property("Size", Vector3::new(200.0, 2.0, 200.0)),
        );
        let seat = doc.dom.insert(
            ws,
            InstanceBuilder::new("VehicleSeat")
                .with_name("DriverSeat")
                .with_property("Anchored", false)
                .with_property("ThrottleFloat", 1.0f32)
                .with_property("MaxSpeed", 30.0f32)
                .with_property("Torque", 15.0f32)
                .with_property("Size", Vector3::new(4.0, 1.0, 6.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 2.0, 0.0), CFrame::identity().orientation)),
        );
        for (idx, (wx, wz)) in [(-2.5, -2.0), (2.5, -2.0), (-2.5, 2.0), (2.5, 2.0)].into_iter().enumerate() {
            let wheel = doc.dom.insert(
                ws,
                part(&format!("Wheel{idx}"), Vec3::new(wx, 1.6, wz), false)
                    .with_property("Shape", rbx_dom_weak::types::Enum::from_u32(2))
                    .with_property("Size", Vector3::new(0.8, 3.0, 3.0)),
            );
            let a0 = doc.dom.insert(
                seat,
                InstanceBuilder::new("Attachment")
                    .with_property("CFrame", CFrame::new(Vector3::new(wx, -0.4, wz), CFrame::identity().orientation)),
            );
            let a1 = doc.dom.insert(
                wheel,
                InstanceBuilder::new("Attachment")
                    .with_property("CFrame", CFrame::identity()),
            );
            doc.dom.insert(
                seat,
                InstanceBuilder::new("HingeConstraint")
                    .with_property("Attachment0", a0)
                    .with_property("Attachment1", a1)
                    .with_property("ActuatorType", rbx_dom_weak::types::Enum::from_u32(1))
                    .with_property("AngularVelocity", 0.0f32)
                    .with_property("MotorMaxTorque", 10000.0f32),
            );
        }
        doc.mark_all();
        let mut phys = Physics::new(&mut doc);
        let z0 = xform_of(&doc, seat).unwrap().pos.z;
        for _ in 0..90 {
            phys.sync(&mut doc);
            phys.step(&mut doc, 1.0 / 60.0);
        }
        let z1 = xform_of(&doc, seat).unwrap().pos.z;
        assert!(
            (z1 - z0).abs() < 0.5,
            "VehicleSeat must only drive legacy Rotate joints, not idle HingeConstraint motors: z0={z0} z1={z1}"
        );
    }
}

/// The calling thread as a one-worker rayon pool (`use_current_thread`): rayon work
/// started on this thread from now on runs on it, inline. Work meant for many
/// threads goes through `par_pool` explicitly (big world steps, the terrain build).
/// None when the thread can't be one (it already is a rayon worker).
fn with_inline_pool<R>(f: impl FnOnce(Option<&rapier3d::rayon::ThreadPool>) -> R) -> R {
    thread_local! {
        static INLINE: Option<rapier3d::rayon::ThreadPool> =
            rapier3d::rayon::ThreadPoolBuilder::new().num_threads(1).use_current_thread().build().ok();
    }
    INLINE.with(|p| f(p.as_ref()))
}

/// The pool for physics work worth spreading over the machine's threads.
fn par_pool() -> Option<&'static rapier3d::rayon::ThreadPool> {
    #[cfg(target_arch = "wasm32")]
    {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    static POOL: std::sync::OnceLock<Option<rapier3d::rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let available = std::thread::available_parallelism().map_or(1, |n| n.get());
        let threads = std::env::var("RUSTUDIO_PHYSICS_THREADS").ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&count| count > 0)
            .unwrap_or(4)
            .min(available);
        rapier3d::rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("physics-par-{i}"))
            .build()
            .ok()
    }).as_ref()
    }
}

/// One thread a world's frame steps on beside the gameplay thread when the
/// world is too small for `par_pool` (a networked client, `Physics::start_frame`).
fn step_thread() -> Option<&'static rapier3d::rayon::ThreadPool> {
    static POOL: std::sync::LazyLock<Option<rapier3d::rayon::ThreadPool>> = std::sync::LazyLock::new(|| {
        rapier3d::rayon::ThreadPoolBuilder::new().num_threads(1).thread_name(|_| "physics-step".into()).build().ok()
    });
    POOL.as_ref()
}

/// The same twelve floats, bit for bit (-0.0 and 0.0 differ, as a script
/// printing them would see).
fn same_bits(a: &rbx_dom_weak::types::CFrame, b: &rbx_dom_weak::types::CFrame) -> bool {
    let f = |c: &rbx_dom_weak::types::CFrame| {
        let (p, o) = (c.position, c.orientation);
        [p.x, p.y, p.z, o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z].map(f32::to_bits)
    };
    f(a) == f(b)
}
