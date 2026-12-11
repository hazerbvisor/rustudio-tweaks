//! BasePart:UnionAsync / SubtractAsync / IntersectAsync, GeometryService's
//! CSG calls (UnionAsync, SubtractAsync, IntersectAsync, FragmentAsync,
//! GenerateFragmentSites, SweepPartAsync, BakeToMeshAsync,
//! CalculateConstraintsToPreserve, CreateBasicMeshPart),
//! PartOperation:SubstituteGeometry and MeshPart:ApplyMesh.
//!
//! As Studio (measured, checks/parity/geometry.md): results are unparented
//! UnionOperation "Union" / IntersectOperation "Intersection" with the main
//! part's properties, its rotation, a world box around the result (Size)
//! and UsePartColor false (each corner keeps its source part's colour);
//! NegateOperations in a union's list are subtracted; an empty
//! intersection is nil (BasePart) or {} (GeometryService); GeometryService
//! splits disconnected pieces (SplitApart) and checks CSGOptions keys.
//! GeometryService keeps the main part's CFrame, its geometry off-centre in
//! the Size box (mesh_bvh::union_offset places it for drawing, colliders and
//! queries); BasePart's calls centre the result on its geometry. Both keep
//! the main part's rotation.

use std::collections::HashMap;
use std::sync::mpsc;

use glam::{DVec3, Mat3, Vec3};
use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Enum, Ref, SharedString, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};

use super::csg::{self, Poly, Shape};
use rustudio_core::doc::{self, Document};
use crate::ltypes::*;
use rustudio_core::math::Xform;
use rustudio_core::time::{Duration, Instant};
use rustudio_physics::physics_mesh::{self, PhysicalConfig};
use crate::runtime::*;

pub const METHODS: &[(&str, &str)] = &[
    ("CalculateConstraintsToPreserve", "GeometryService"),
    ("CreateBasicMeshPart", "GeometryService"),
    ("GenerateFragmentSites", "GeometryService"),
    ("SubstituteGeometry", "PartOperation"),
    ("ApplyMesh", "MeshPart"),
];

pub const LUA_METHODS: &[(&str, &str)] = &[
    ("UnionAsync", "BasePart"),
    ("SubtractAsync", "BasePart"),
    ("IntersectAsync", "BasePart"),
    ("UnionAsync", "GeometryService"),
    ("SubtractAsync", "GeometryService"),
    ("IntersectAsync", "GeometryService"),
    ("FragmentAsync", "GeometryService"),
    ("SweepPartAsync", "GeometryService"),
    ("BakeToMeshAsync", "GeometryService"),
    ("GetSurfaceSlotsAsync", "MeshPart"),
];

const UNKNOWN: &str = "CSG: One of the primitives was of unknown type (error -4)";
const MAX_TRIS: usize = 20000;

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Union,
    Subtract,
    Intersect,
}

fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

fn color_of(doc: &Document, r: Ref) -> [f32; 3] {
    match doc.prop(r, "Color") {
        Some(Variant::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
        Some(Variant::Color3(c)) => [c.r, c.g, c.b],
        Some(Variant::BrickColor(b)) => {
            let c = b.to_color3uint8();
            [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
        }
        _ => [163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0],
    }
}

/// Returns true if `r` is a `BasePart` that participates in Solid Modeling
/// (everything inheriting `BasePart` except `Terrain`).
pub fn is_csg_part(doc: &Document, r: Ref) -> bool {
    doc.class_of(r)
        .is_some_and(|c| doc::is_a(&c, "BasePart") && c != "Terrain")
}

/// Returns true if `r` is a `PartOperation` (`UnionOperation`,
/// `IntersectOperation`, `NegateOperation`, or `PartOperation`).
pub fn is_part_operation(doc: &Document, r: Ref) -> bool {
    doc.class_of(r)
        .is_some_and(|c| doc::is_a(&c, "PartOperation"))
}

/// A part's CSG shape (Studio's error for anything else).
fn shape_of_str(doc: &Document, r: Ref) -> Result<Shape, String> {
    let class = doc.class_of(r).ok_or_else(|| UNKNOWN.to_string())?;
    let class = class.as_str();
    if class == "WedgePart" {
        return Ok(Shape::Wedge);
    }
    if class == "CornerWedgePart" {
        return Ok(Shape::CornerWedge);
    }
    if doc::is_a(class, "Part") {
        return Ok(match rustudio_render::scene::enum_u32(doc.prop(r, "Shape")) {
            Some(0) => Shape::Ball,
            Some(2) => Shape::Cylinder,
            Some(3) => Shape::Wedge,
            Some(4) => Shape::CornerWedge,
            _ => Shape::Block,
        });
    }
    if class == "TrussPart" {
        return Ok(Shape::Block);
    }
    if doc::is_a(class, "PartOperation") {
        let Some(id) = rustudio_core::mesh::union_mesh(doc, r).map(|m| m.id) else {
            return Ok(Shape::Block);
        };
        let off = rustudio_core::mesh_bvh::union_offset(&id);
        return match rustudio_core::assets::mesh_colored_triangles(&id) {
            Some(t) => Ok(Shape::ColoredMesh(t, off)),
            None => Err("CSG: Improperly formed or stored Union. Missing child data. (error -6)".into()),
        };
    }
    let mesh_id = if class == "MeshPart" {
        rustudio_render::scene::content_string(doc.prop(r, "MeshId"))
            .or_else(|| rustudio_render::scene::content_string(doc.prop(r, "MeshContent")))
    } else {
        return Err(UNKNOWN.to_string());
    };
    let Some(id) = mesh_id else {
        // An empty MeshPart is its box.
        return Ok(Shape::Block);
    };
    let off = rustudio_core::mesh_bvh::union_offset(&id);
    match rustudio_core::assets::mesh_triangles(&id) {
        Some(t) => Ok(Shape::Mesh(t, off)),
        None => Err("CSG: Improperly formed or stored Union. Missing child data. (error -6)".into()),
    }
}

fn polys_of_str(doc: &Document, r: Ref) -> Result<(Vec<Poly>, Xform), String> {
    let class = doc.class_of(r).ok_or_else(|| UNKNOWN.to_string())?;
    if !doc::is_a(&class, "BasePart") || class == "Terrain" {
        return Err(UNKNOWN.to_string());
    }
    let xf = rustudio_render::scene::xform_of(doc, r).ok_or_else(|| UNKNOWN.to_string())?;
    let size = rustudio_render::scene::vec3_of(doc.prop(r, "Size")).unwrap_or(Vec3::ONE);
    let shape = shape_of_str(doc, r)?;
    Ok((csg::part_polys(&shape, &xf, size, color_of(doc, r)), xf))
}

fn polys_of(doc: &Document, r: Ref) -> mlua::Result<(Vec<Poly>, Xform)> {
    polys_of_str(doc, r).map_err(rt_err)
}

/// Properties a result takes from the main part.
const COPIED: &[&str] = &[
    "Anchored", "Archivable", "BrickColor", "CanCollide", "CanQuery", "CanTouch", "CastShadow", "CollisionGroup",
    "CollisionGroupId", "Color", "CustomPhysicalProperties", "EnableFluidForces", "Locked", "Massless",
    "Material", "MaterialVariant", "MaterialVariantSerialized", "Reflectance", "RootPriority", "Transparency",
    "BackSurface", "BottomSurface", "FrontSurface", "LeftSurface", "RightSurface", "TopSurface",
];

pub struct Piece {
    pub xf: Xform,
    pub size: Vec3,
    pub blob: Vec<u8>,
    pub tris: usize,
    pub phys: PhysicalConfig,
}

fn piece_in_str(
    tris: &[([DVec3; 3], [f32; 3])],
    frame: Xform,
    centred: bool,
    collision_fidelity: u32,
) -> Result<Piece, String> {
    let rot = frame.rot;
    let inv = rot.transpose().as_dmat3();
    let origin = if centred { DVec3::ZERO } else { frame.pos.as_dvec3() };
    let local: Vec<([DVec3; 3], [f32; 3])> = tris.iter().map(|(t, c)| (t.map(|p| inv * (p - origin)), *c)).collect();
    let mut lo = DVec3::splat(f64::MAX);
    let mut hi = DVec3::splat(f64::MIN);
    for (t, _) in &local {
        for p in t {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
    }
    let center = if centred { (lo + hi) * 0.5 } else { DVec3::ZERO };
    let out: Vec<([Vec3; 3], [f32; 3])> = local.iter().map(|(t, c)| (t.map(|p| (p - center).as_vec3()), *c)).collect();
    if out.len() > MAX_TRIS {
        return Err("CSG: Resulting mesh after simplification has triangle count above the supported 20k limit! (error -14)".into());
    }
    let blob = csg::csgmdl(&out).map_err(|_| "CSG: Resulting mesh after simplification has triangle count above the supported 20k limit! (error -14)".to_string())?;
    let size = (hi - lo).as_vec3().max(Vec3::splat(0.001));
    let mut positions = Vec::with_capacity(out.len() * 3);
    for (tri, _) in &out {
        positions.extend_from_slice(tri);
    }
    let phys = physics_mesh::build_physical_config_in_part_space(&positions, &[], size, collision_fidelity);
    Ok(Piece {
        xf: if centred { Xform { pos: (rot.as_dmat3() * center).as_vec3(), rot } } else { frame },
        size,
        blob,
        tris: out.len(),
        phys,
    })
}

/// Lays a result's world triangles out in a frame with `rot`: its centre,
/// size and CSGMDL blob.
/// With `centred` false the result keeps `frame` (its CFrame) and the
/// geometry stays where it is in it (GeometryService).
pub fn piece_in(tris: &[([DVec3; 3], [f32; 3])], frame: Xform, centred: bool) -> mlua::Result<Piece> {
    piece_in_str(tris, frame, centred, physics_mesh::FIDELITY_DEFAULT).map_err(rt_err)
}

/// A result centred on its geometry, with rotation `rot`.
pub fn piece(tris: &[([DVec3; 3], [f32; 3])], rot: Mat3) -> mlua::Result<Piece> {
    piece_in(tris, Xform { pos: Vec3::ZERO, rot }, true)
}

#[derive(Clone, Copy)]
pub struct Fid {
    pub collision: u32,
    pub render: u32,
    pub fluid: u32,
}

impl Default for Fid {
    fn default() -> Self {
        Self { collision: 0, render: 0, fluid: 0 }
    }
}

struct MainPropsSnapshot {
    copied: Vec<(&'static str, Variant)>,
    smoothing_angle: f32,
}

fn snapshot_main_props(doc: &Document, main: Option<Ref>) -> MainPropsSnapshot {
    let mut copied = Vec::new();
    let mut smoothing_angle = 0.0f32;
    if let Some(r) = main {
        if let Some(inst) = doc.dom.get_by_ref(r) {
            for &k in COPIED {
                if let Some(v) = inst.properties.get(&ustr(k)) {
                    copied.push((k, v.clone()));
                }
            }
            if is_part_operation(doc, r) {
                if let Some(Variant::Float32(a)) = inst.properties.get(&ustr("SmoothingAngle")) {
                    smoothing_angle = a.clamp(0.0, 180.0);
                }
            }
        }
    }
    MainPropsSnapshot { copied, smoothing_angle }
}

fn build_result_from_snapshot(
    snap: &MainPropsSnapshot,
    class: &str,
    name: &str,
    p: &Piece,
    fid: &Fid,
    child_data: Option<Vec<u8>>,
) -> InstanceBuilder {
    let mut b = InstanceBuilder::new(class).with_name(name);
    for (k, v) in &snap.copied {
        b = b.with_property(*k, v.clone());
    }
    let (s, xf) = (p.size, p.xf);
    b = b
        .with_property("CFrame", Variant::CFrame(xf.to_cframe()))
        .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(s.x, s.y, s.z)))
        .with_property("InitialSize", Variant::Vector3(rbx_dom_weak::types::Vector3::new(s.x, s.y, s.z)))
        .with_property("MeshData2", Variant::SharedString(SharedString::new(p.blob.clone())))
        .with_property("UsePartColor", Variant::Bool(false))
        .with_property("SmoothingAngle", Variant::Float32(snap.smoothing_angle))
        .with_property("TriangleCount", Variant::Int32(p.tris as i32))
        .with_property("CollisionFidelity", Variant::Enum(Enum::from_u32(fid.collision)))
        .with_property("RenderFidelity", Variant::Enum(Enum::from_u32(fid.render)))
        .with_property("FluidFidelity", Variant::Enum(Enum::from_u32(fid.fluid)));
    for (k, v) in p.phys.dom_properties() {
        b = b.with_property(k, v);
    }
    if let Some(child) = child_data {
        b = b.with_property("ChildData2", Variant::SharedString(SharedString::new(child)));
    }
    b
}

fn build_result(
    doc: &Document,
    main: Ref,
    class: &str,
    name: &str,
    p: &Piece,
    fid: &Fid,
    child_data: Option<Vec<u8>>,
) -> InstanceBuilder {
    let snap = snapshot_main_props(doc, Some(main));
    build_result_from_snapshot(&snap, class, name, p, fid, child_data)
}

/// Runs `op` of `main` with `others`: the result's world triangles, or
/// empty when nothing remains. Positive parts are combined first so
/// `NegateOperation`s always carve out regardless of selection order.
fn run_op_str(doc: &Document, op: Op, main: Ref, others: &[Ref]) -> Result<(Vec<([DVec3; 3], [f32; 3])>, Xform), String> {
    let (mut acc, xf) = polys_of_str(doc, main)?;
    let mut negatives = Vec::new();
    for &r in others {
        if r == main {
            continue;
        }
        let negate = doc.class_of(r).is_some_and(|c| c == "NegateOperation");
        if negate && op != Op::Subtract {
            negatives.push(r);
            continue;
        }
        let (p, _) = polys_of_str(doc, r)?;
        acc = match op {
            Op::Union => csg::union(acc, p),
            Op::Subtract => csg::subtract(acc, p),
            Op::Intersect => csg::intersect(acc, p),
        };
    }
    for r in negatives {
        let (p, _) = polys_of_str(doc, r)?;
        acc = csg::subtract(acc, p);
    }
    Ok((csg::triangles(&acc), xf))
}

fn run_op_snapshots(
    op: Op,
    mut acc: Vec<Poly>,
    positives: Vec<Vec<Poly>>,
    negatives: Vec<Vec<Poly>>,
) -> Vec<([DVec3; 3], [f32; 3])> {
    for p in positives {
        acc = match op {
            Op::Union => csg::union(acc, p),
            Op::Subtract => csg::subtract(acc, p),
            Op::Intersect => csg::intersect(acc, p),
        };
    }
    for p in negatives {
        acc = csg::subtract(acc, p);
    }
    csg::triangles(&acc)
}

fn instances(v: &Value) -> mlua::Result<Vec<Ref>> {
    match v {
        Value::Table(t) => {
            let mut out = Vec::new();
            for x in t.clone().sequence_values::<Value>() {
                let x = x?;
                out.push(opt_inst(&x).ok_or_else(|| rt_err(UNKNOWN))?);
            }
            Ok(out)
        }
        Value::Nil => Err(rt_err("Argument 1 missing or nil")),
        _ => Err(rt_err("Unable to cast value to Objects")),
    }
}

fn enum_arg(v: &Value, ty: &str, default: u32) -> mlua::Result<u32> {
    match v {
        Value::Nil => Ok(default),
        Value::UserData(_) => match opt_ud::<LEnumItem>(v) {
            Some(e) if e.enum_type == ty => Ok(e.value),
            _ => Err(rt_err(format!("Unable to cast value to {ty}"))),
        },
        Value::Number(n) => Ok(*n as u32),
        Value::Integer(n) => Ok(*n as u32),
        Value::String(s) => LEnumItem::from_name(ty, &s.to_str()?).map(|e| e.value).ok_or_else(|| rt_err(format!("Unable to cast string to {ty}"))),
        _ => Err(rt_err(format!("Unable to cast value to {ty}"))),
    }
}

struct Opts {
    fid: Fid,
    split: bool,
}

fn csg_options(lua: &Lua, v: &Value) -> mlua::Result<Opts> {
    let mut o = Opts { fid: Fid::default(), split: true };
    let Value::Table(t) = v else { return Ok(o) };
    for pair in t.clone().pairs::<Value, Value>() {
        let (k, val) = pair?;
        let key = match &k {
            Value::String(s) => s.to_str()?.to_string(),
            _ => continue,
        };
        let want_bool = |val: &Value| match val {
            Value::Boolean(b) => Ok(*b),
            _ => Err(rt_err(format!("argument for Key '{key}' needs to be a bool"))),
        };
        match key.as_str() {
            "CollisionFidelity" => o.fid.collision = enum_arg(&val, "CollisionFidelity", 0)?,
            "RenderFidelity" => o.fid.render = enum_arg(&val, "RenderFidelity", 0)?,
            "FluidFidelity" => o.fid.fluid = enum_arg(&val, "FluidFidelity", 0)?,
            "SplitApart" => o.split = want_bool(&val)?,
            "RebuildHistory" => {
                want_bool(&val)?;
            }
            "UseDynamicConvexDecomposition" => {
                world(lua)?.output.push((rustudio_core::log::Level::Warn, "UseDynamicConvexDecomposition is ignored because it is deprecated.".into()));
            }
            _ => return Err(rt_err(format!("Key '{key}' is not a valid member of CSGOptions"))),
        }
    }
    Ok(o)
}

fn op_of(name: &str) -> Op {
    match name {
        "UnionAsync" => Op::Union,
        "SubtractAsync" => Op::Subtract,
        _ => Op::Intersect,
    }
}

fn result_class(op: Op) -> (&'static str, &'static str) {
    match op {
        Op::Intersect => ("IntersectOperation", "Intersection"),
        _ => ("UnionOperation", "Union"),
    }
}

// ------------------------------------------------------------ async worker pool

#[cfg(test)]
pub(crate) static CSG_SOLVED_OFF_MAIN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(not(target_arch = "wasm32"))]
fn csg_spawn(job: Box<dyn FnOnce() + Send>) {
    use std::sync::{Arc, Mutex, OnceLock};
    static POOL: OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
    let tx = POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..2 {
            let rx = Arc::clone(&rx);
            let _ = std::thread::Builder::new()
                .name(format!("rustudio-csg-{i}"))
                .spawn(move || loop {
                    let task = {
                        let g = rx.lock().unwrap_or_else(|e| e.into_inner());
                        g.recv()
                    };
                    let Ok(task) = task else { break };
                    let _s = rustudio_core::bench::scope("csg_compute");
                    #[cfg(test)]
                    CSG_SOLVED_OFF_MAIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    task();
                });
        }
        tx
    });
    let _ = tx.send(job);
}

#[cfg(target_arch = "wasm32")]
fn csg_spawn(job: Box<dyn FnOnce() + Send>) {
    job();
}

enum CsgOutput {
    PartOp {
        class: &'static str,
        name: &'static str,
        piece: Option<Piece>,
    },
    ServiceOp {
        class: &'static str,
        name: &'static str,
        pieces: Vec<Piece>,
    },
    Fragments {
        rows: Vec<(usize, Piece)>,
    },
    Sweep {
        piece: Piece,
    },
}

struct CsgJob {
    rx: mpsc::Receiver<Result<CsgOutput, String>>,
    snap: MainPropsSnapshot,
    fid: Fid,
    created: Instant,
}

#[derive(Default)]
struct CsgJobs {
    next: u64,
    pending: HashMap<u64, CsgJob>,
}

fn enqueue_csg_job(
    lua: &Lua,
    snap: MainPropsSnapshot,
    fid: Fid,
    work: impl FnOnce() -> Result<CsgOutput, String> + Send + 'static,
) -> u64 {
    let (tx, rx) = mpsc::channel();
    csg_spawn(Box::new(move || {
        let _ = tx.send(work());
    }));
    let mut jobs = lua.app_data_mut::<CsgJobs>().unwrap();
    jobs.next += 1;
    let id = jobs.next;
    jobs.pending.insert(id, CsgJob { rx, snap, fid, created: Instant::now() });
    id
}

fn snapshot_op_inputs(
    doc: &Document,
    op: Op,
    main: Ref,
    others: &[Ref],
) -> mlua::Result<(Vec<Poly>, Xform, Vec<Vec<Poly>>, Vec<Vec<Poly>>, MainPropsSnapshot)> {
    let (acc, xf) = polys_of(doc, main)?;
    let mut positives = Vec::new();
    let mut negatives = Vec::new();
    for &r in others {
        if r == main {
            continue;
        }
        let negate = doc.class_of(r).is_some_and(|c| c == "NegateOperation");
        let (p, _) = polys_of(doc, r)?;
        if negate && op != Op::Subtract {
            negatives.push(p);
        } else {
            positives.push(p);
        }
    }
    let snap = snapshot_main_props(doc, Some(main));
    Ok((acc, xf, positives, negatives, snap))
}

/// BasePart:UnionAsync(parts, collisionFidelity, renderFidelity).
fn begin_part_op(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<u64> {
    let op = op_of(name);
    let others = instances(&arg(args, 0))?;
    let fid = Fid {
        collision: enum_arg(&arg(args, 1), "CollisionFidelity", 0)?,
        render: enum_arg(&arg(args, 2), "RenderFidelity", 0)?,
        fluid: 0,
    };
    let (acc, xf, positives, negatives, snap) = {
        let w = world(lua)?;
        snapshot_op_inputs(w.d(), op, this, &others)?
    };
    let (class, res_name) = result_class(op);
    let col_fid = fid.collision;
    Ok(enqueue_csg_job(lua, snap, fid, move || {
        let tris = run_op_snapshots(op, acc, positives, negatives);
        if tris.is_empty() {
            if op == Op::Intersect {
                return Ok(CsgOutput::PartOp { class, name: res_name, piece: None });
            }
            return Err("CSG: Result is empty (error -3)".into());
        }
        let p = piece_in_str(&tris, Xform { pos: Vec3::ZERO, rot: xf.rot }, true, col_fid)?;
        Ok(CsgOutput::PartOp { class, name: res_name, piece: Some(p) })
    }))
}

/// GeometryService:UnionAsync(part, parts, options) → array.
fn begin_service_op(lua: &Lua, name: &str, args: &MultiValue) -> mlua::Result<u64> {
    let op = op_of(name);
    let main = opt_inst(&arg(args, 0)).ok_or_else(|| rt_err(UNKNOWN))?;
    let others = instances(&arg(args, 1))?;
    let o = csg_options(lua, &arg(args, 2))?;
    let (acc, xf, positives, negatives, snap) = {
        let w = world(lua)?;
        snapshot_op_inputs(w.d(), op, main, &others)?
    };
    let (class, res_name) = result_class(op);
    let col_fid = o.fid.collision;
    let split = o.split;
    Ok(enqueue_csg_job(lua, snap, o.fid, move || {
        let tris = run_op_snapshots(op, acc, positives, negatives);
        if tris.is_empty() {
            return Ok(CsgOutput::ServiceOp { class, name: res_name, pieces: Vec::new() });
        }
        let groups = if split { csg::split_apart(tris) } else { vec![tris] };
        let mut pieces = Vec::with_capacity(groups.len());
        for g in &groups {
            pieces.push(piece_in_str(g, xf, false, col_fid)?);
        }
        Ok(CsgOutput::ServiceOp { class, name: res_name, pieces })
    }))
}

// ------------------------------------------------------------ fragments

fn v3(v: &Value) -> Option<Vec3> {
    opt_ud::<LVector3>(v).map(|v| v.0)
}

/// A random number in [0, 1) (Studio's fragment sites differ every call).
fn rand01() -> f32 {
    use std::cell::Cell;
    thread_local! {
        static SEED: Cell<u64> = Cell::new(rustudio_core::time::SystemTime::now().duration_since(rustudio_core::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1);
    }
    SEED.with(|s| {
        let mut x = s.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.set(x);
        (x >> 40) as f32 / (1u64 << 24) as f32
    })
}

fn option_keys(v: &Value, allowed: &[&str]) -> mlua::Result<()> {
    if let Value::Table(t) = v {
        for pair in t.clone().pairs::<Value, Value>() {
            let (k, _) = pair?;
            let key = match &k {
                Value::String(s) => s.to_str()?.to_string(),
                _ => continue,
            };
            if !allowed.contains(&key.as_str()) {
                return Err(rt_err(format!("Key '{key}' is not a valid option.")));
            }
        }
    }
    Ok(())
}

/// GenerateFragmentSites(part, {SiteSpacing?, Origin?, Radius?}), as Studio
/// (measured): random points inside the part, one per grid cell, 2 per axis
/// by default or ceil(size / SiteSpacing). With Origin and Radius: a grid
/// of 2·ceil(1.5 / SiteSpacing)+1 per axis (SiteSpacing 0.5 by default:
/// 343 sites, whatever the part's size), the sites inside the sphere one
/// by one and every other site in one array first, so FragmentAsync leaves
/// the rest of the part whole.
fn fragment_sites(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let part = opt_inst(&arg(args, 0)).ok_or_else(|| rt_err("GeometryService:GenerateFragmentSites: Parameter 1 must be a BasePart."))?;
    let (xf, size) = {
        let w = world(lua)?;
        let d = w.d();
        if !d.class_of(part).is_some_and(|c| doc::is_a(&c, "BasePart")) {
            return Err(rt_err("GeometryService:GenerateFragmentSites: Parameter 1 must be a BasePart."));
        }
        (rustudio_render::scene::xform_of(d, part).unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }), rustudio_render::scene::vec3_of(d.prop(part, "Size")).unwrap_or(Vec3::ONE))
    };
    let opts = arg(args, 1);
    option_keys(&opts, &["SiteSpacing", "Origin", "Radius"])?;
    let get = |k: &str| match &opts {
        Value::Table(t) => t.get::<Value>(k).unwrap_or(Value::Nil),
        _ => Value::Nil,
    };
    let spacing = match get("SiteSpacing") {
        Value::Nil => None,
        v => match num(&v) {
            Some(n) if n > 0.0 => Some(n as f32),
            _ => return Err(rt_err("GeometryService:GenerateFragmentSites: SiteSpacing must be a positive number.")),
        },
    };
    let origin = v3(&get("Origin"));
    let radius = match get("Radius") {
        Value::Nil => None,
        v => match num(&v) {
            Some(n) if n > 0.0 => Some(n as f32),
            _ => return Err(rt_err("GeometryService:GenerateFragmentSites: Radius must be a positive number.")),
        },
    };
    if origin.is_some() != radius.is_some() {
        return Err(rt_err("GeometryService:GenerateFragmentSites: Either both origin and radius should be provided, or neither."));
    }
    let sphere = origin.zip(radius);
    let n = match (sphere, spacing) {
        (Some(_), sp) => Vec3::splat(2.0 * (1.5 / sp.unwrap_or(0.5)).ceil() + 1.0),
        (None, Some(sp)) => (size / sp).ceil().max(Vec3::ONE),
        (None, None) => Vec3::splat(2.0),
    };
    let cell = size / n;
    let mut inside = Vec::new();
    let mut rest = Vec::new();
    for ix in 0..n.x as i32 {
        for iy in 0..n.y as i32 {
            for iz in 0..n.z as i32 {
                let local = -size * 0.5 + cell * (Vec3::new(ix as f32, iy as f32, iz as f32) + Vec3::new(rand01(), rand01(), rand01()));
                let p = xf.apply(local);
                match sphere {
                    Some((o, r)) if p.distance(o) > r => rest.push(p),
                    _ => inside.push(p),
                }
            }
        }
    }
    let t = lua.create_table()?;
    let mut k = 0;
    if !rest.is_empty() {
        let g = lua.create_table()?;
        for (i, p) in rest.into_iter().enumerate() {
            g.raw_set(i + 1, LVector3(p))?;
        }
        k += 1;
        t.raw_set(k, g)?;
    }
    for p in inside {
        k += 1;
        t.raw_set(k, LVector3(p))?;
    }
    Ok(MultiValue::from_iter([Value::Table(t)]))
}

/// FragmentAsync(part, sites, options): the part cut into the Voronoi cells
/// of `sites` (an array of sites makes one fragment of their cells). As
/// Studio: an array of {Index = the site entry, Instance = MeshPart}, each
/// MeshPart unparented with the part's CFrame and properties, its geometry
/// off-centre in it, Size its extents.
fn begin_fragment(lua: &Lua, args: &MultiValue) -> mlua::Result<u64> {
    let part = opt_inst(&arg(args, 0)).ok_or_else(|| rt_err(UNKNOWN))?;
    let bad = || rt_err("GeometryService:FragmentAsync: `sites` must be an array where each element is either a Vector3 or an array of Vector3");
    let groups: Vec<Vec<Vec3>> = match arg(args, 1) {
        Value::Table(t) => {
            let mut g = Vec::new();
            for v in t.sequence_values::<Value>() {
                let v = v?;
                if let Some(p) = v3(&v) {
                    g.push(vec![p]);
                } else if let Value::Table(inner) = v {
                    let mut ps = Vec::new();
                    for x in inner.sequence_values::<Value>() {
                        ps.push(v3(&x?).ok_or_else(bad)?);
                    }
                    g.push(ps);
                } else {
                    return Err(bad());
                }
            }
            g
        }
        _ => return Err(bad()),
    };
    let all: Vec<Vec3> = groups.iter().flatten().copied().collect();
    if all.len() > 10000 {
        return Err(rt_err("GeometryService:FragmentAsync: `sites` exceeds the maximum of 10000 elements."));
    }
    option_keys(&arg(args, 2), &["CollisionFidelity", "RenderFidelity", "FluidFidelity"])?;
    let o = csg_options(lua, &arg(args, 2))?;
    let (base, xf, snap) = {
        let w = world(lua)?;
        let (base, xf) = polys_of(w.d(), part)?;
        let snap = snapshot_main_props(w.d(), Some(part));
        (base, xf, snap)
    };
    let col_fid = o.fid.collision;
    Ok(enqueue_csg_job(lua, snap, o.fid, move || {
        // A cell: the part's polygons less every bisector's far half-space.
        let (lo, hi) = base.iter().flat_map(|p| p.v.iter()).fold(
            (DVec3::splat(f64::MAX), DVec3::splat(f64::MIN)),
            |(a, b), v| (a.min(*v), b.max(*v)),
        );
        let big = (hi - lo).length() * 2.0 + 10.0;
        let mut rows = Vec::new();
        for (gi, g) in groups.iter().enumerate() {
            let mut acc: Vec<Poly> = Vec::new();
            for s in g {
                let s = s.as_dvec3();
                let mut cell = base.clone();
                for o2 in &all {
                    let o2 = o2.as_dvec3();
                    if g.iter().any(|x| x.as_dvec3() == o2) || o2 == s {
                        continue;
                    }
                    let n = (o2 - s).normalize_or_zero();
                    if n == DVec3::ZERO {
                        continue;
                    }
                    let mid = (s + o2) * 0.5;
                    let box_center = mid + n * big * 0.5;
                    let half = Xform { pos: box_center.as_vec3(), rot: basis(n).as_mat3() };
                    let cutter = csg::part_polys(&Shape::Block, &half, Vec3::splat(big as f32), [1.0; 3]);
                    cell = csg::subtract(cell, cutter);
                    if cell.is_empty() {
                        break;
                    }
                }
                acc = csg::union(acc, cell);
            }
            let tris = csg::triangles(&acc);
            if tris.is_empty() {
                continue;
            }
            let p = piece_in_str(&tris, xf, false, col_fid)?;
            rows.push((gi + 1, p));
        }
        Ok(CsgOutput::Fragments { rows })
    }))
}

/// An orthonormal basis whose Z axis is `n`.
fn basis(n: DVec3) -> glam::DMat3 {
    let up = if n.y.abs() < 0.9 { DVec3::Y } else { DVec3::X };
    let x = up.cross(n).normalize();
    let y = n.cross(x);
    glam::DMat3::from_cols(x, y, n)
}

// ------------------------------------------------------------ meshes

/// A MeshPart from a laid-out piece (its mesh registered as generated
/// content; off-centre pieces keep their frame, mesh_bvh::union_offset).
fn mesh_part_from_snapshot(lua: &Lua, snap: &MainPropsSnapshot, fid: &Fid, p: Piece) -> mlua::Result<Ref> {
    let n = {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    };
    let id = format!("rbxtemp://rustudio/geometry/mesh/{n}");
    rustudio_core::assets::register_generated(&id, p.blob.clone());
    let mut w = world(lua)?;
    let d = w.dm();
    let mut b = InstanceBuilder::new("MeshPart").with_name("MeshPart");
    for (k, v) in &snap.copied {
        b = b.with_property(*k, v.clone());
    }
    let s = p.size;
    let sv = Variant::Vector3(rbx_dom_weak::types::Vector3::new(s.x, s.y, s.z));
    b = b
        .with_property("CFrame", Variant::CFrame(p.xf.to_cframe()))
        .with_property("Size", sv.clone())
        .with_property("InitialSize", sv.clone())
        .with_property("MeshSize", sv)
        .with_property("CollisionFidelity", Variant::Enum(Enum::from_u32(fid.collision)))
        .with_property("RenderFidelity", Variant::Enum(Enum::from_u32(fid.render)))
        .with_property("FluidFidelity", Variant::Enum(Enum::from_u32(fid.fluid)))
        .with_property("MeshId", Variant::ContentId(id.clone().into()))
        .with_property("MeshContent", Variant::Content(rbx_dom_weak::types::Content::from_uri(id)));
    for (k, v) in p.phys.dom_properties() {
        b = b.with_property(k, v);
    }
    Ok(d.dom.insert(Ref::none(), b))
}

/// SweepPartAsync(part, cframes, options): the union of the part's convex
/// hull swept between consecutive CFrames (world placements of the part's
/// shape). As Studio (measured): a MeshPart keeping the part's CFrame, its
/// geometry off-centre in it, Size its extents in the part's frame; option
/// keys as CSG's, others "Key 'X' is not a valid option.".
fn begin_sweep(lua: &Lua, args: &MultiValue) -> mlua::Result<u64> {
    let part = opt_inst(&arg(args, 0)).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
    let cfs: Vec<Xform> = match arg(args, 1) {
        Value::Table(t) => {
            let mut v = Vec::new();
            for x in t.sequence_values::<Value>() {
                let x = x?;
                v.push(opt_ud::<LCFrame>(&x).map(|c| c.0).ok_or_else(|| rt_err("GeometryService:SweepPartAsync: CFrames contains a non-CFrame value"))?);
            }
            v
        }
        _ => Vec::new(),
    };
    if cfs.is_empty() {
        return Err(rt_err("GeometryService:SweepPartAsync: CFrames must be a non-empty array of Vector3"));
    }
    option_keys(&arg(args, 2), &["CollisionFidelity", "RenderFidelity", "FluidFidelity"])?;
    let o = csg_options(lua, &arg(args, 2))?;
    let (local_pts, color, part_xf, snap) = {
        let w = world(lua)?;
        let d = w.d();
        let (p, xf) = polys_of(d, part)?;
        let inv = xf.inverse();
        let pts: Vec<Vec3> = p.iter().flat_map(|q| q.v.iter().map(|v| inv.apply(v.as_vec3()))).collect();
        let snap = snapshot_main_props(d, Some(part));
        (pts, color_of(d, part), xf, snap)
    };
    let col_fid = o.fid.collision;
    Ok(enqueue_csg_job(lua, snap, o.fid, move || {
        let mut acc: Vec<Poly> = Vec::new();
        let pairs: Vec<(Xform, Xform)> = if cfs.len() == 1 {
            vec![(cfs[0], cfs[0])]
        } else {
            cfs.windows(2).map(|w| (w[0], w[1])).collect()
        };
        for (a, b) in pairs {
            let pts: Vec<rapier3d::math::Vector> = local_pts
                .iter()
                .flat_map(|p| [a.apply(*p), b.apply(*p)])
                .map(|p| rapier3d::math::Vector::new(p.x, p.y, p.z))
                .collect();
            let Ok((verts, idx)) = rapier3d::parry::transformation::try_convex_hull(&pts) else { continue };
            let hull: Vec<Poly> = idx
                .iter()
                .filter_map(|t| {
                    let v = t
                        .iter()
                        .map(|&i| DVec3::new(verts[i as usize].x as f64, verts[i as usize].y as f64, verts[i as usize].z as f64))
                        .collect();
                    Poly::new(v, color)
                })
                .collect();
            acc = csg::union(acc, hull);
        }
        let tris = csg::triangles(&acc);
        if tris.is_empty() {
            return Err("CSG: Result is empty (error -3)".into());
        }
        let p = piece_in_str(&tris, part_xf, false, col_fid)?;
        Ok(CsgOutput::Sweep { piece: p })
    }))
}

// ------------------------------------------------------------ constraints

fn ref_prop(d: &Document, r: Ref, k: &str) -> Ref {
    match d.prop(r, k) {
        Some(Variant::Ref(a)) => a,
        _ => Ref::none(),
    }
}

/// CalculateConstraintsToPreserve(source, destination, options), as Studio
/// (measured):
/// - per constraint on one of the source's attachments: {Attachment,
///   AttachmentParent, Constraint, ConstraintParent}; the parent is the
///   destination part holding the attachment (within `tolerance`), left
///   out when none does; ConstraintParent only when the constraint was
///   parented to the source. Attachments without constraints aren't listed.
/// - per NoCollisionConstraint with the source, one row per destination
///   part: the source replaced by it, NoCollisionParent it when the
///   constraint was under the source.
/// - per WeldConstraint with the source (weldConstraintPreserve All 0,
///   None 1, Touching 2 = default): one row per destination part (All) or
///   per destination touching the other part (Touching), the source
///   replaced; WeldConstraintParent only when the weld was under the
///   source; with no such destination, one row as it is.
fn constraints_to_preserve(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let source = opt_inst(&arg(args, 0)).ok_or_else(|| rt_err("CalculateConstraintsToPreserve: source cannot be nil"))?;
    let dest: Vec<Ref> = match arg(args, 1) {
        Value::Table(t) => {
            let n = t.raw_len();
            let mut v = Vec::new();
            for i in 1..=n.max(1) {
                let x: Value = t.raw_get(i)?;
                if x.is_nil() && n == 0 {
                    break;
                }
                v.push(opt_inst(&x).ok_or_else(|| rt_err("CalculateConstraintsToPreserve: cannot have nil as a destination"))?);
            }
            // A hole ({a, nil, b}) is a nil destination too.
            let max_key = t.clone().pairs::<Value, Value>().filter_map(|p| p.ok()).filter_map(|(k, _)| num(&k)).fold(0.0, f64::max) as usize;
            if max_key > v.len() {
                return Err(rt_err("CalculateConstraintsToPreserve: cannot have nil as a destination"));
            }
            v
        }
        _ => return Err(rt_err("CalculateConstraintsToPreserve: cannot have nil as a destination")),
    };
    let opts = arg(args, 2);
    let mut tolerance = 0.0f32;
    let mut weld_mode = 2u32;
    if let Value::Table(t) = &opts {
        for pair in t.clone().pairs::<Value, Value>() {
            let (k, v) = pair?;
            let key = match &k {
                Value::String(s) => s.to_str()?.to_string(),
                _ => continue,
            };
            match key.as_str() {
                "tolerance" => tolerance = num(&v).ok_or_else(|| rt_err("argument for Key 'tolerance' needs to be a number"))? as f32,
                "weldConstraintPreserve" => weld_mode = enum_arg(&v, "WeldConstraintPreserve", 2)?,
                "dropAttachmentsWithoutConstraints" => {}
                _ => return Err(rt_err(format!("Key '{key}' is not a valid member of CSGConstraintOptions"))),
            }
        }
    }
    type Row = Vec<(&'static str, Ref)>;
    let rows: Vec<Row> = {
        let w = world(lua)?;
        let d = w.d();
        let boxes: Vec<(Ref, Xform, Vec3)> = dest
            .iter()
            .filter_map(|r| Some((*r, rustudio_render::scene::xform_of(d, *r)?, rustudio_render::scene::vec3_of(d.prop(*r, "Size"))?)))
            .collect();
        let home = |p: Vec3| -> Option<Ref> {
            let mut best: Option<(Ref, f32)> = None;
            for (r, xf, size) in &boxes {
                let q = xf.inverse().apply(p);
                let out = (q.abs() - *size * 0.5).max(Vec3::ZERO).length();
                if out <= tolerance + 1e-3 && best.is_none_or(|b| out < b.1) {
                    best = Some((*r, out));
                }
            }
            best.map(|b| b.0)
        };
        let touching = |other: Ref| -> Vec<Ref> {
            let (Some(oxf), Some(os)) = (rustudio_render::scene::xform_of(d, other), rustudio_render::scene::vec3_of(d.prop(other, "Size"))) else { return Vec::new() };
            let grow = Vec3::splat(2.0 * (tolerance + 0.01));
            boxes.iter().filter(|(_, xf, s)| rustudio_physics::query_shapes::obb_obb(xf, *s + grow, &oxf, os)).map(|b| b.0).collect()
        };
        let atts: Vec<Ref> = d
            .dom
            .get_by_ref(source)
            .map(|i| i.children().iter().copied().filter(|c| d.class_of(*c).is_some_and(|k| k == "Attachment")).collect())
            .unwrap_or_default();
        // Constraints under the source come first (Studio's order).
        let mine = d.subtree(source);
        let all: Vec<Ref> = mine.iter().copied().chain(d.subtree(d.dom.root_ref()).into_iter().filter(|r| !mine.contains(r))).collect();
        let parent_of = |r: Ref| d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or(Ref::none());
        let (mut att_rows, mut nc_rows, mut weld_rows) = (Vec::new(), Vec::new(), Vec::new());
        for c in &all {
            let Some(class) = d.class_of(*c) else { continue };
            if class == "WeldConstraint" || class == "NoCollisionConstraint" {
                let (p0, p1) = (ref_prop(d, *c, "Part0"), ref_prop(d, *c, "Part1"));
                if p0 != source && p1 != source {
                    continue;
                }
                let other = if p0 == source { p1 } else { p0 };
                let under = parent_of(*c) == source;
                let swap = |t: Ref| if p0 == source { (t, p1) } else { (p0, t) };
                if class == "NoCollisionConstraint" {
                    for t in &dest {
                        let (n0, n1) = swap(*t);
                        let mut row: Row = vec![("NoCollisionConstraint", *c)];
                        if under {
                            row.push(("NoCollisionParent", *t));
                        }
                        row.extend([("NoCollisionPart0", n0), ("NoCollisionPart1", n1)]);
                        nc_rows.push(row);
                    }
                    continue;
                }
                let targets = match weld_mode {
                    1 => continue,
                    0 => dest.clone(),
                    _ => touching(other),
                };
                if targets.is_empty() {
                    weld_rows.push(vec![("WeldConstraint", *c), ("WeldConstraintPart0", p0), ("WeldConstraintPart1", p1)]);
                }
                for t in targets {
                    let (n0, n1) = swap(t);
                    let mut row: Row = vec![("WeldConstraint", *c)];
                    if under {
                        row.push(("WeldConstraintParent", t));
                    }
                    row.extend([("WeldConstraintPart0", n0), ("WeldConstraintPart1", n1)]);
                    weld_rows.push(row);
                }
            } else if doc::is_a(&class, "Constraint") {
                for a in [ref_prop(d, *c, "Attachment0"), ref_prop(d, *c, "Attachment1")] {
                    if !atts.contains(&a) {
                        continue;
                    }
                    let p = rustudio_core::attachment::world(d, a, true).map(|x| x.pos).unwrap_or(Vec3::ZERO);
                    let h = home(p);
                    let mut row: Row = vec![("Attachment", a)];
                    if let Some(h) = h {
                        row.push(("AttachmentParent", h));
                    }
                    row.push(("Constraint", *c));
                    if let (Some(h), true) = (h, parent_of(*c) == source) {
                        row.push(("ConstraintParent", h));
                    }
                    att_rows.push(row);
                }
            }
        }
        att_rows.into_iter().chain(nc_rows).chain(weld_rows).collect()
    };
    let t = lua.create_table()?;
    for (i, row) in rows.into_iter().enumerate() {
        let e = lua.create_table()?;
        for (k, r) in row {
            e.set(k, inst_value(lua, r)?)?;
        }
        t.raw_set(i + 1, e)?;
    }
    Ok(MultiValue::from_iter([Value::Table(t)]))
}

// ------------------------------------------------------------ dispatch

const MESH_PROPS: &[&str] = &[
    "MeshData",
    "MeshData2",
    "SolidMeshHolder",
    "PhysicalConfigData",
    "PhysicsData",
    "UnscaledVolume",
    "UnscaledCofm",
    "UnscaledVolInertiaDiags",
    "UnscaledVolInertiaOffDiags",
    "CollisionFidelity",
    "RenderFidelity",
    "FluidFidelity",
    "SmoothingAngle",
    "AssetId",
    "ChildData",
    "ChildData2",
    "InitialSize",
    "MeshSize",
    "TriangleCount",
    "FormFactor",
];

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if !METHODS.iter().any(|(m, _)| *m == name) {
        return None;
    }
    let class = world(lua).ok()?.d().class_of(this)?;
    let class = class.as_str();
    // The method's own arguments (args[0] is self).
    let rest: MultiValue = args.iter().skip(1).cloned().collect();
    let args = &rest;
    let a = |i: usize| arg(args, i);
    Some((|| match (class, name) {
        ("GeometryService", "CalculateConstraintsToPreserve") => constraints_to_preserve(lua, args),
        ("GeometryService", "GenerateFragmentSites") => fragment_sites(lua, args),
        ("GeometryService", "CreateBasicMeshPart") => {
            // Studio, in a game script: the API isn't released.
            let _ = a(0);
            Err(rt_err("GeometryService:CreateBasicMeshPart: This API is not yet released!"))
        }
        (c, "SubstituteGeometry") if doc::is_a(c, "PartOperation") => {
            // Studio: the source's geometry and Size; this part keeps its
            // CFrame. A plain part source works too (its shape becomes the
            // geometry).
            let src = opt_inst(&a(0)).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let (props, built) = {
                let w = world(lua)?;
                let d = w.d();
                let k = d.class_of(src).ok_or_else(|| rt_err(UNKNOWN))?;
                if doc::is_a(&k, "PartOperation") {
                    let mut props: Vec<(String, Variant)> = MESH_PROPS
                        .iter()
                        .filter_map(|k| d.dom.get_by_ref(src).and_then(|i| i.properties.get(&ustr(k)).cloned()).map(|v| (k.to_string(), v)))
                        .collect();
                    if let Some(v) = d.prop(src, "Size") {
                        props.push(("Size".into(), v));
                    }
                    (props, None)
                } else {
                    let (polys, xf) = polys_of(d, src)?;
                    (Vec::new(), Some(piece(&csg::triangles(&polys), xf.rot)?))
                }
            };
            for (k, v) in props {
                store_prop(lua, this, &k, v)?;
            }
            if let Some(p) = built {
                let s = p.size;
                let sv = Variant::Vector3(rbx_dom_weak::types::Vector3::new(s.x, s.y, s.z));
                store_prop(lua, this, "MeshData2", Variant::SharedString(SharedString::new(p.blob)))?;
                store_prop(lua, this, "TriangleCount", Variant::Int32(p.tris as i32))?;
                store_prop(lua, this, "Size", sv.clone())?;
                store_prop(lua, this, "InitialSize", sv)?;
                for (k, v) in p.phys.dom_properties() {
                    store_prop(lua, this, k.as_str(), v)?;
                }
            }
            Ok(MultiValue::new())
        }
        (c, "ApplyMesh") if c == "MeshPart" => {
            let src = opt_inst(&a(0)).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            let props: Vec<(&str, Variant)> = {
                let w = world(lua)?;
                let d = w.d();
                if !d.class_of(src).is_some_and(|k| k == "MeshPart") {
                    return Err(rt_err("ApplyMesh requires an MeshPart object"));
                }
                let mut list: Vec<(&str, Variant)> = [
                    "MeshContent",
                    "InitialSize",
                    "CollisionFidelity",
                    "PhysicalConfigData",
                    "PhysicsData",
                    "UnscaledVolume",
                    "UnscaledCofm",
                    "UnscaledVolInertiaDiags",
                    "UnscaledVolInertiaOffDiags",
                    "HasSkinnedMesh",
                    "HasJointOffset",
                    "JointOffset",
                ]
                    .into_iter()
                    .filter_map(|k| d.prop(src, k).map(|v| (k, v)))
                    .collect();
                // Keep MeshId populated alongside MeshContent for URI meshes
                // (storing MeshContent alone clears legacy MeshId in store_prop),
                // without clobbering an EditableMesh Object MeshContent.
                let is_object_content = list.iter().any(|(k, v)| {
                    *k == "MeshContent"
                        && matches!(v, Variant::Content(c) if c.as_object().is_some())
                });
                if !is_object_content {
                    if let Some(v) = d.prop(src, "MeshId") {
                        if rustudio_core::doc::content_string(Some(v.clone()))
                            .is_some_and(|s| !s.is_empty())
                        {
                            list.push(("MeshId", v));
                        }
                    }
                }
                list
            };
            for (k, v) in props {
                store_prop(lua, this, k, v)?;
            }
            crate::runtime::editable::link_like(src, this);
            rustudio_render::skin::forget_lookup(this);
            Ok(MultiValue::new())
        }
        _ => Ok(MultiValue::new()),
    })())
}

/// `__geo_ops_begin(name, self, ...)`: validates args, snapshots inputs, and
/// dispatches BSP + convex decomposition onto `csg_pool`.
fn ops_begin(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<u64> {
    let class = world(lua)?.d().class_of(this).map(|c| c.to_string()).unwrap_or_default();
    match (class.as_str(), name) {
        ("GeometryService", "UnionAsync" | "SubtractAsync" | "IntersectAsync") => begin_service_op(lua, name, args),
        ("GeometryService", "FragmentAsync") => begin_fragment(lua, args),
        ("GeometryService", "SweepPartAsync") => begin_sweep(lua, args),
        // Studio (this build) hasn't the member switched on.
        ("GeometryService", "BakeToMeshAsync") => {
            Err(rt_err("BakeToMeshAsync is not a valid member of GeometryService \"GeometryService\""))
        }
        // Studio (this build): the API is switched off.
        ("MeshPart", "GetSurfaceSlotsAsync") => Err(rt_err("MeshPart:GetSurfaceSlotsAsync is not yet enabled")),
        (c, "UnionAsync" | "SubtractAsync" | "IntersectAsync") if doc::is_a(c, "BasePart") => begin_part_op(lua, name, this, args),
        _ => Err(rt_err(format!("{name} is not a valid member of {class}"))),
    }
}

/// `__geo_ops_poll(id)`: returns `(false)` while the worker is still running,
/// `(true, true, result)` on completion, or `(true, false, err)` on failure.
fn ops_poll(lua: &Lua, id: u64) -> mlua::Result<MultiValue> {
    let outcome = {
        let mut jobs = lua.app_data_mut::<CsgJobs>().unwrap();
        let Some(job) = jobs.pending.get(&id) else {
            return Ok(MultiValue::from_iter([
                Value::Boolean(true),
                Value::Boolean(false),
                Value::String(lua.create_string("CSG job not found")?),
            ]));
        };
        let polled = if cfg!(test) {
            match job.rx.recv() {
                Ok(v) => Some(v),
                Err(_) => Some(Err("CSG worker exited unexpectedly".into())),
            }
        } else {
            match rustudio_core::sim_clock::job_recv(&job.rx) {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("CSG worker exited unexpectedly".into())),
            }
        };
        let Some(res) = polled else {
            return Ok(MultiValue::from_iter([Value::Boolean(false)]));
        };
        let job = jobs.pending.remove(&id).unwrap();
        (res, job.snap, job.fid)
    };

    let (res, snap, fid) = outcome;
    let output = match res {
        Ok(o) => o,
        Err(msg) => {
            return Ok(MultiValue::from_iter([
                Value::Boolean(true),
                Value::Boolean(false),
                Value::String(lua.create_string(msg)?),
            ]));
        }
    };

    let val = match output {
        CsgOutput::PartOp { class, name, piece } => match piece {
            None => Value::Nil,
            Some(p) => {
                let r = {
                    let mut w = world(lua)?;
                    let b = build_result_from_snapshot(&snap, class, name, &p, &fid, None);
                    w.dm().dom.insert(Ref::none(), b)
                };
                inst_value(lua, r)?
            }
        },
        CsgOutput::ServiceOp { class, name, pieces } => {
            let t = lua.create_table()?;
            for (i, p) in pieces.iter().enumerate() {
                let r = {
                    let mut w = world(lua)?;
                    let b = build_result_from_snapshot(&snap, class, name, p, &fid, None);
                    w.dm().dom.insert(Ref::none(), b)
                };
                t.raw_set(i + 1, inst_value(lua, r)?)?;
            }
            Value::Table(t)
        }
        CsgOutput::Fragments { rows } => {
            let t = lua.create_table()?;
            for (i, (index, p)) in rows.into_iter().enumerate() {
                let r = mesh_part_from_snapshot(lua, &snap, &fid, p)?;
                let row = lua.create_table()?;
                row.set("Index", index as f64)?;
                row.set("Instance", inst_value(lua, r)?)?;
                t.raw_set(i + 1, row)?;
            }
            Value::Table(t)
        }
        CsgOutput::Sweep { piece } => {
            let r = mesh_part_from_snapshot(lua, &snap, &fid, piece)?;
            inst_value(lua, r)?
        }
    };

    Ok(MultiValue::from_iter([Value::Boolean(true), Value::Boolean(true), val]))
}

pub fn step(lua: &Lua, _dt: f64) -> mlua::Result<()> {
    let Some(mut jobs) = lua.app_data_mut::<CsgJobs>() else {
        return Ok(());
    };
    if jobs.pending.is_empty() {
        return Ok(());
    }
    let now = Instant::now();
    jobs.pending.retain(|_, j| now.duration_since(j.created) < Duration::from_secs(30));
    Ok(())
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(CsgJobs::default());
    let g = lua.globals();
    g.set(
        "__geo_ops_begin",
        lua.create_function(|lua, (name, this, rest): (String, Value, MultiValue)| {
            let r = opt_inst(&this).ok_or_else(|| rt_err(format!("Expected ':' not '.' calling member function {name}")))?;
            Ok(match ops_begin(lua, &name, r, &rest) {
                Ok(id) => MultiValue::from_iter([Value::Boolean(true), Value::Number(id as f64)]),
                Err(e) => MultiValue::from_iter([Value::Boolean(false), Value::String(lua.create_string(super::plain_error(&e))?)]),
            })
        })?,
    )?;
    g.set(
        "__geo_ops_poll",
        lua.create_function(|lua, id: f64| ops_poll(lua, id as u64))?,
    )?;
    lua.load(
        r#"
local M = __rs_lua_methods
local begin_op = __geo_ops_begin
local poll_op = __geo_ops_poll
for _, name in {"UnionAsync", "SubtractAsync", "IntersectAsync", "FragmentAsync", "SweepPartAsync", "BakeToMeshAsync", "GetSurfaceSlotsAsync"} do
    M[name] = function(self, ...)
        local ok, id_or_err = begin_op(name, self, ...)
        if not ok then
            task.wait()
            error(id_or_err, 0)
        end
        if not coroutine.isyieldable() then
            error("thread is not yieldable", 0)
        end
        while true do
            task.wait()
            local done, rok, res = poll_op(id_or_err)
            if done then
                if not rok then error(res, 0) end
                return res
            end
        end
    end
end
"#,
    )
    .set_name("geometry_ops")
    .exec()?;
    Ok(())
}

// ------------------------------------------------- the editor's CSG tools

/// Encodes `parts` (and their subtrees) as a binary RBXM for `ChildData2`,
/// converting every `BasePart`'s `CFrame` into `union_xf`-local space — matching
/// Roblox Studio so moving, rotating, or scaling the union before `Separate`
/// restores parts in their exact transformed world positions.
pub fn encode_child_data(doc: &Document, parts: &[Ref], union_xf: Xform) -> Vec<u8> {
    let mut tmp = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
    let roots = doc.dom.clone_multiple_into_external(parts, &mut tmp);
    let inv_rot = union_xf.rot.transpose();
    // Walk original and cloned trees together so `xform_of(doc, orig)` is used
    // (handles both `CFrame` and legacy `Position`/`Orientation` properties).
    let mut stack: Vec<(Ref, Ref)> = parts.iter().copied().zip(roots.iter().copied()).collect();
    while let Some((orig_r, clone_r)) = stack.pop() {
        let orig_kids = doc
            .dom
            .get_by_ref(orig_r)
            .map(|i| i.children().to_vec())
            .unwrap_or_default();
        let clone_kids = tmp
            .get_by_ref(clone_r)
            .map(|i| i.children().to_vec())
            .unwrap_or_default();
        if let Some(inst) = tmp.get_by_ref(clone_r) {
            if doc::is_a(inst.class.as_str(), "BasePart") {
                let world_xf = rustudio_render::scene::xform_of(doc, orig_r)
                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                let local_xf = Xform {
                    pos: inv_rot * (world_xf.pos - union_xf.pos),
                    rot: inv_rot * world_xf.rot,
                };
                if let Some(inst_mut) = tmp.get_by_ref_mut(clone_r) {
                    inst_mut.properties.insert(ustr("CFrame"), Variant::CFrame(local_xf.to_cframe()));
                    inst_mut.properties.remove(&ustr("Position"));
                    inst_mut.properties.remove(&ustr("Orientation"));
                    inst_mut.properties.remove(&ustr("Rotation"));
                }
            }
        }
        for (ok, ck) in orig_kids.into_iter().zip(clone_kids.into_iter()) {
            stack.push((ok, ck));
        }
    }
    let mut out = Vec::new();
    let _ = rustudio_core::doc::binary_to_writer(&mut out, &tmp, &roots);
    out
}

/// Decodes a `PartOperation`'s `ChildData2` / `ChildData` into a `WeakDom` and
/// transforms every restored `BasePart` from operation-local space back to
/// world space, applying the operation's current `CFrame` and `Size / InitialSize`
/// scale (matching Roblox Studio's `Separate` behavior).
pub fn decode_separate_dom(doc: &Document, op: Ref) -> Result<rbx_dom_weak::WeakDom, String> {
    if !is_part_operation(doc, op) {
        return Err("Separate failed: instance is not a PartOperation".into());
    }
    let bytes = rustudio_core::mesh::csg_child_data(doc, op)
        .ok_or_else(|| "Separate failed: the union has no part data".to_string())?;
    let mut sub = Document::decode(&bytes)
        .map_err(|_| "Separate failed: the union has no part data".to_string())?;
    let roots = sub.root().children().to_vec();
    if roots.is_empty() {
        return Err("Separate failed: the union has no part data".into());
    }
    let op_xf = rustudio_render::scene::xform_of(doc, op)
        .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    let op_size = rustudio_render::scene::vec3_of(doc.prop(op, "Size")).unwrap_or(Vec3::ONE);
    let init_size = rustudio_render::scene::vec3_of(doc.prop(op, "InitialSize")).unwrap_or(op_size);
    let scale = Vec3::new(
        if init_size.x.abs() > 1e-5 { op_size.x / init_size.x } else { 1.0 },
        if init_size.y.abs() > 1e-5 { op_size.y / init_size.y } else { 1.0 },
        if init_size.z.abs() > 1e-5 { op_size.z / init_size.z } else { 1.0 },
    );
    let scaled = (scale - Vec3::ONE).abs().max_element() > 1e-4;

    let mut stack = roots;
    while let Some(r) = stack.pop() {
        let Some(inst) = sub.get_by_ref(r) else { continue };
        let kids = inst.children().to_vec();
        let is_bp = doc::is_a(inst.class.as_str(), "BasePart");
        if is_bp {
            let local_xf = match inst.properties.get(&ustr("CFrame")) {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(cf),
                _ => match inst.properties.get(&ustr("Position")) {
                    Some(Variant::Vector3(v)) => Xform { pos: Vec3::new(v.x, v.y, v.z), rot: Mat3::IDENTITY },
                    _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                },
            };
            let world_pos = op_xf.pos + op_xf.rot * (local_xf.pos * scale);
            let world_rot = op_xf.rot * local_xf.rot;
            let mut size_ratio = Vec3::ONE;
            let new_size = if scaled {
                let old_size = inst
                    .properties
                    .get(&ustr("Size"))
                    .or_else(|| inst.properties.get(&ustr("size")))
                    .and_then(|v| match v {
                        Variant::Vector3(v) => Some(Vec3::new(v.x, v.y, v.z)),
                        _ => None,
                    });
                old_size.map(|os| {
                    let ax = Vec3::new(
                        (scale * local_xf.rot.x_axis).length(),
                        (scale * local_xf.rot.y_axis).length(),
                        (scale * local_xf.rot.z_axis).length(),
                    );
                    let ns = (os * ax).max(Vec3::splat(0.001));
                    size_ratio = Vec3::new(
                        if os.x.abs() > 1e-5 { ns.x / os.x } else { 1.0 },
                        if os.y.abs() > 1e-5 { ns.y / os.y } else { 1.0 },
                        if os.z.abs() > 1e-5 { ns.z / os.z } else { 1.0 },
                    );
                    ns
                })
            } else {
                None
            };
            if let Some(inst_mut) = sub.get_by_ref_mut(r) {
                inst_mut.properties.insert(
                    ustr("CFrame"),
                    Variant::CFrame(Xform { pos: world_pos, rot: world_rot }.to_cframe()),
                );
                inst_mut.properties.remove(&ustr("Position"));
                inst_mut.properties.remove(&ustr("Orientation"));
                inst_mut.properties.remove(&ustr("Rotation"));
                if let Some(ns) = new_size {
                    inst_mut.properties.insert(
                        ustr("Size"),
                        Variant::Vector3(rbx_dom_weak::types::Vector3::new(ns.x, ns.y, ns.z)),
                    );
                    inst_mut.properties.remove(&ustr("size"));
                }
            }
            // Keep direct child Attachments positioned proportionally on scaled parts.
            if scaled && (size_ratio - Vec3::ONE).abs().max_element() > 1e-4 {
                for &ck in &kids {
                    if let Some(ci) = sub.get_by_ref_mut(ck) {
                        if doc::is_a(ci.class.as_str(), "Attachment") {
                            if let Some(Variant::CFrame(cf)) = ci.properties.get(&ustr("CFrame")).cloned() {
                                let mut axf = Xform::from_cframe(&cf);
                                axf.pos *= size_ratio;
                                ci.properties.insert(ustr("CFrame"), Variant::CFrame(axf.to_cframe()));
                            }
                        }
                    }
                }
            }
        }
        stack.extend(kids);
    }
    Ok(sub)
}

fn dedup_refs(parts: &[Ref]) -> Vec<Ref> {
    let mut out = Vec::with_capacity(parts.len());
    for &r in parts {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

fn build_editor_csg(doc: &Document, op: &str, raw_parts: &[Ref]) -> Result<(Ref, InstanceBuilder), String> {
    let unsupported = || {
        format!("{op} failed: Part type not supported in CSG. Only blocks, spheres, cylinders, wedges and corner-wedges are currently supported.")
    };
    let parts = dedup_refs(raw_parts);
    if parts.is_empty() {
        return Err(unsupported());
    }
    for &r in &parts {
        if !is_csg_part(doc, r) {
            return Err(unsupported());
        }
    }
    let positives: Vec<Ref> = parts
        .iter()
        .copied()
        .filter(|&r| doc.class_of(r).as_deref() != Some("NegateOperation"))
        .collect();
    let negatives: Vec<Ref> = parts
        .iter()
        .copied()
        .filter(|&r| doc.class_of(r).as_deref() == Some("NegateOperation"))
        .collect();
    let all_neg = positives.is_empty();
    let main = if all_neg { negatives[0] } else { positives[0] };
    let o = if op == "Intersect" { Op::Intersect } else { Op::Union };

    let (tris, xf) = if all_neg {
        // Union/Intersect of only NegateOperations produces a compound NegateOperation.
        let (mut acc, xf) = polys_of_str(doc, main).map_err(|_| unsupported())?;
        for &r in &negatives[1..] {
            let (p, _) = polys_of_str(doc, r).map_err(|_| unsupported())?;
            acc = match o {
                Op::Intersect => csg::intersect(acc, p),
                _ => csg::union(acc, p),
            };
        }
        (csg::triangles(&acc), xf)
    } else {
        let mut others = Vec::with_capacity(parts.len().saturating_sub(1));
        others.extend_from_slice(&positives[1..]);
        others.extend_from_slice(&negatives);
        run_op_str(doc, o, main, &others).map_err(|_| unsupported())?
    };

    if tris.is_empty() {
        return Err(format!("{op} failed: the result is empty"));
    }
    let col_fid = if all_neg { physics_mesh::FIDELITY_BOX } else { physics_mesh::FIDELITY_DEFAULT };
    let p = piece_in_str(&tris, Xform { pos: Vec3::ZERO, rot: xf.rot }, true, col_fid)?;
    let child = encode_child_data(doc, &parts, p.xf);
    let (class, name) = if all_neg {
        ("NegateOperation", "NegativePart")
    } else if op == "Intersect" {
        ("IntersectOperation", "Intersection")
    } else {
        ("UnionOperation", "Union")
    };
    let builder = build_result(doc, main, class, name, &p, &Fid { collision: col_fid, render: 0, fluid: 0 }, Some(child));
    Ok((main, builder))
}

fn build_editor_negate(doc: &Document, part: Ref) -> Result<InstanceBuilder, String> {
    if !is_csg_part(doc, part) {
        return Err("Negate failed: Part type not supported in CSG. Only blocks, spheres, cylinders, wedges and corner-wedges are currently supported.".into());
    }
    let (polys, xf) = polys_of_str(doc, part)?;
    let tris = csg::triangles(&polys);
    if tris.is_empty() {
        return Err("Negate failed: the result is empty".into());
    }
    let p = piece_in_str(&tris, Xform { pos: Vec3::ZERO, rot: xf.rot }, true, physics_mesh::FIDELITY_BOX)?;
    let child = encode_child_data(doc, &[part], p.xf);
    Ok(build_result(
        doc,
        part,
        "NegateOperation",
        "NegativePart",
        &p,
        &Fid { collision: physics_mesh::FIDELITY_BOX, render: 0, fluid: 0 },
        Some(child),
    ))
}

fn parent_or_default(doc: &Document, r: Ref) -> Ref {
    doc.dom
        .get_by_ref(r)
        .map(|i| i.parent())
        .filter(|p| p.is_some() && doc.exists(*p))
        .unwrap_or_else(|| doc.default_parent())
}

/// Editor Solid Modeling: Union `parts` in place as one undoable step.
pub fn doc_union(doc: &mut Document, parts: &[Ref]) -> Result<Ref, String> {
    let parts = dedup_refs(parts);
    let (main, builder) = build_editor_csg(doc, "Union", &parts)?;
    let parent = parent_or_default(doc, main);
    let created = doc.replace_instances("Union", &parts, vec![(parent, builder)], Vec::new());
    created
        .into_iter()
        .next()
        .ok_or_else(|| "Union failed: could not insert result".into())
}

/// Editor Solid Modeling: Intersect `parts` in place as one undoable step.
pub fn doc_intersect(doc: &mut Document, parts: &[Ref]) -> Result<Ref, String> {
    let parts = dedup_refs(parts);
    let (main, builder) = build_editor_csg(doc, "Intersect", &parts)?;
    let parent = parent_or_default(doc, main);
    let created = doc.replace_instances("Intersect", &parts, vec![(parent, builder)], Vec::new());
    created
        .into_iter()
        .next()
        .ok_or_else(|| "Intersect failed: could not insert result".into())
}

/// Editor Solid Modeling: Negate `parts` (or un-negate any already-negated
/// `NegateOperation`s) in place as one undoable step.
pub fn doc_negate(doc: &mut Document, parts: &[Ref]) -> Result<Vec<Ref>, String> {
    let parts = dedup_refs(parts);
    if parts.is_empty() {
        return Err("Negate failed: no parts selected".into());
    }
    let mut builders = Vec::new();
    let mut extra_doms = Vec::new();
    for &r in &parts {
        let parent = parent_or_default(doc, r);
        if doc.class_of(r).as_deref() == Some("NegateOperation") {
            extra_doms.push((parent, decode_separate_dom(doc, r)?));
        } else {
            builders.push((parent, build_editor_negate(doc, r)?));
        }
    }
    Ok(doc.replace_instances("Negate", &parts, builders, extra_doms))
}

/// Editor Solid Modeling: Separate `PartOperation`s back into their source
/// parts (transformed to each operation's current CFrame & Size) as one
/// undoable step.
pub fn doc_separate(doc: &mut Document, ops: &[Ref]) -> Result<Vec<Ref>, String> {
    let ops = dedup_refs(ops);
    if ops.is_empty() {
        return Err("Separate failed: no unions selected".into());
    }
    let mut extra_doms = Vec::new();
    for &op in &ops {
        let parent = parent_or_default(doc, op);
        extra_doms.push((parent, decode_separate_dom(doc, op)?));
    }
    Ok(doc.replace_instances("Separate", &ops, Vec::new(), extra_doms))
}

/// Studio's Model-tab CSG as plugins call it (plugin:Union / Intersect /
/// Negate, src/plugin_host/api_studio.rs): the result, unparented, made
/// from `parts` (the first positive part is the main part: its CFrame frame
/// and properties), with the source parts kept in its ChildData2 (as a
/// local-space rbxm) so Separate can bring them back. `op` is "Union" or
/// "Intersect".
pub fn editor_csg(lua: &Lua, op: &str, parts: &[Ref]) -> mlua::Result<Ref> {
    let builder = {
        let w = world(lua)?;
        let (_, b) = build_editor_csg(w.d(), op, parts).map_err(rt_err)?;
        b
    };
    Ok(world(lua)?.dm().dom.insert(Ref::none(), builder))
}

/// plugin:Negate of one part: a NegateOperation named "NegativePart" with
/// the part's geometry (and the part in local-space ChildData2).
pub fn editor_negate(lua: &Lua, part: Ref) -> mlua::Result<Ref> {
    let builder = {
        let w = world(lua)?;
        build_editor_negate(w.d(), part).map_err(rt_err)?
    };
    Ok(world(lua)?.dm().dom.insert(Ref::none(), builder))
}
