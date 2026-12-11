//! Path2D's control points and curve queries, and the Path2DControlPoint
//! type, as measured in Studio (offline Studio, 2026-11-07; gui_input.md):
//!
//! - a segment joins two points; its shape follows the tangents: both zero
//!   is a straight line, one zero a quadratic Bézier through the other
//!   tangent's end, both set a cubic (P0, P0 + RightTangent, P1 +
//!   LeftTangent, P1); `t` spreads evenly over the segments;
//! - positions come back as a UDim2 of the parent's AbsoluteSize (offset,
//!   with a warning, when the parent has no area); tangents are pixels per
//!   unit of the segment's own t;
//! - GetLength subdivides each segment until a halving no longer lengthens
//!   it (a symmetric S curve whose midpoint is on its chord measures its
//!   chord: Studio's 141.42 for one that is 149.5 long), and the arc-length
//!   queries walk that many pixels along the true curve;
//! - GetBoundingRect is the curve's extent in screen pixels grown by
//!   Thickness / 2 + 0.5 (none at zero thickness); with no segment it is ±FLT_MAX.

use mlua::{Lua, MetaMethod, MultiValue, ObjectLike, UserData, UserDataFields, UserDataMethods, Value};
use rbx_dom_weak::types::Ref;
use std::collections::HashMap;

use crate::ltypes::*;
use crate::runtime::*;
use glam::Vec2;

const MAX_POINTS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LPath2DControlPoint {
    pub pos: LUDim2,
    pub left: LUDim2,
    pub right: LUDim2,
}

fn zero() -> LUDim2 {
    LUDim2 { x: LUDim { scale: 0.0, offset: 0 }, y: LUDim { scale: 0.0, offset: 0 } }
}

fn udim2_text(u: &LUDim2) -> String {
    let n = |x: f32| {
        if x == x.trunc() && x.abs() < 1e15 {
            format!("{}", x as i64)
        } else {
            format!("{x}")
        }
    };
    format!("{{{}, {}}}, {{{}, {}}}", n(u.x.scale), u.x.offset, n(u.y.scale), u.y.offset)
}

impl UserData for LPath2DControlPoint {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Path2DControlPoint");
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::Index, |_, this, key: String| match key.as_str() {
            "Position" => Ok(this.pos),
            "LeftTangent" => Ok(this.left),
            "RightTangent" => Ok(this.right),
            _ => Err(rt_err(format!("'{key}' is not a valid member of Path2DControlPoint"))),
        });
        m.add_meta_method_mut(MetaMethod::NewIndex, |lua, this, (key, v): (String, Value)| {
            let slot = match key.as_str() {
                "Position" => &mut this.pos,
                "LeftTangent" => &mut this.left,
                "RightTangent" => &mut this.right,
                _ => return Err(rt_err(format!("{key} is not a valid member of Path2DControlPoint"))),
            };
            *slot = udim2_of(&v).ok_or_else(|| {
                rt_err(format!("{}invalid argument #3 (UDim2 expected, got {})", caller_loc(lua), lua_type(&v)))
            })?;
            Ok(())
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!(
                "Path2DControlPoint {{ Position = {}, LeftTangent = {}, RightTangent = {} }}",
                udim2_text(&this.pos),
                udim2_text(&this.left),
                udim2_text(&this.right)
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: Value| {
            Ok(match o {
                Value::UserData(u) => u.borrow::<LPath2DControlPoint>().is_ok_and(|o| *o == *this),
                _ => false,
            })
        });
    }
}

fn cp_of(v: &Value) -> Option<LPath2DControlPoint> {
    match v {
        Value::UserData(u) => u.borrow::<LPath2DControlPoint>().ok().map(|c| *c),
        _ => None,
    }
}

fn udim2_of(v: &Value) -> Option<LUDim2> {
    match v {
        Value::UserData(u) => u.borrow::<LUDim2>().ok().map(|c| *c),
        _ => None,
    }
}

/// Lua type name as the native "invalid argument" messages print it; integers are numbers.
fn lua_type(v: &Value) -> &'static str {
    match v {
        Value::Integer(_) | Value::Number(_) => "number",
        v => v.type_name(),
    }
}

/// `short_src:line: ` of the nearest Lua caller, the prefix Luau gives errors raised from Lua code.
fn caller_loc(lua: &Lua) -> String {
    (0..24)
        .map_while(|level| {
            lua.inspect_stack(level, |d| {
                let src = d.source().short_src.map(|s| s.trim_start_matches(['=', '@']).to_string()).unwrap_or_default();
                (src, d.current_line().unwrap_or(0))
            })
        })
        .find(|(src, _)| !src.is_empty() && src != "[C]")
        .map(|(src, line)| format!("{src}:{line}: "))
        .unwrap_or_default()
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let t = lua.create_table()?;
    t.set(
        "new",
        lua.create_function(|lua, args: MultiValue| {
            let (pos, left, right) = match args.len() {
                0 => (zero(), zero(), zero()),
                1 | 3 => {
                    let mut v = [zero(); 3];
                    for (i, a) in args.iter().enumerate() {
                        v[i] = udim2_of(a).ok_or_else(|| {
                            rt_err(format!("{}invalid argument #{} to 'new' (UDim2 expected, got {})", caller_loc(lua), i + 1, lua_type(a)))
                        })?;
                    }
                    (v[0], v[1], v[2])
                }
                _ => return Err(rt_err("Trying to create a Path2DControlPoint with wrong number of arguments")),
            };
            Ok(LPath2DControlPoint { pos, left, right })
        })?,
    )?;
    lua.globals().set("Path2DControlPoint", t)?;
    lua.set_app_data(Paths::default());
    Ok(())
}

#[derive(Default)]
struct Paths {
    points: HashMap<Ref, Vec<LPath2DControlPoint>>,
    /// Trailing spline length (roblox-engine-emulator path2d.rs): SetControlPoints
    /// does not sync it; curve queries sync it; Insert/Update/Remove check against it.
    spline: HashMap<Ref, usize>,
}
fn encode_points(v: &[LPath2DControlPoint]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(v.len() * 48);
    for p in v {
        for u in [p.pos, p.left, p.right] {
            buf.extend_from_slice(&u.x.scale.to_le_bytes());
            buf.extend_from_slice(&u.x.offset.to_le_bytes());
            buf.extend_from_slice(&u.y.scale.to_le_bytes());
            buf.extend_from_slice(&u.y.offset.to_le_bytes());
        }
    }
    buf
}

fn decode_points(buf: &[u8]) -> Vec<LPath2DControlPoint> {
    let mut out = Vec::with_capacity(buf.len() / 48);
    for chunk in buf.chunks_exact(48) {
        let f = |o: usize| f32::from_le_bytes(chunk[o..o + 4].try_into().unwrap());
        let i = |o: usize| i32::from_le_bytes(chunk[o..o + 4].try_into().unwrap());
        out.push(LPath2DControlPoint {
            pos: LUDim2 { x: LUDim { scale: f(0), offset: i(4) }, y: LUDim { scale: f(8), offset: i(12) } },
            left: LUDim2 { x: LUDim { scale: f(16), offset: i(20) }, y: LUDim { scale: f(24), offset: i(28) } },
            right: LUDim2 { x: LUDim { scale: f(32), offset: i(36) }, y: LUDim { scale: f(40), offset: i(44) } },
        });
    }
    out
}

fn points(lua: &Lua, r: Ref) -> Vec<LPath2DControlPoint> {
    if let Some(v) = lua.app_data_ref::<Paths>().and_then(|p| p.points.get(&r).cloned()) {
        return v;
    }
    if let Ok(w) = world(lua) {
        if let Some(Variant::BinaryString(b)) = w.d().prop(r, "_Path2DControlPoints") {
            return decode_points(b.as_ref());
        }
    }
    Vec::new()
}

fn set_points(lua: &Lua, r: Ref, v: Vec<LPath2DControlPoint>) -> mlua::Result<()> {
    let shared_pts: Vec<crate::gui::Path2DPointData> = v
        .iter()
        .map(|p| crate::gui::Path2DPointData {
            pos: [p.pos.x.scale, p.pos.x.offset as f32, p.pos.y.scale, p.pos.y.offset as f32],
            left: [p.left.x.scale, p.left.x.offset as f32, p.left.y.scale, p.left.y.offset as f32],
            right: [p.right.x.scale, p.right.x.offset as f32, p.right.y.scale, p.right.y.offset as f32],
        })
        .collect();
    let encoded = encode_points(&v);
    if let Some(mut p) = lua.app_data_mut::<Paths>() {
        p.points.insert(r, v);
    }
    if let Ok(mut w) = world(lua) {
        if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
            i.properties.insert(
                rbx_dom_weak::ustr("_Path2DControlPoints"),
                Variant::BinaryString(encoded.into()),
            );
        }
    }
    {
        let mut sh = crate::gui::share();
        sh.path2d.insert(r, shared_pts);
        sh.path2d_rev = sh.path2d_rev.wrapping_add(1);
    }
    world(lua)?.fire(r, "ControlPointChanged", vec![]);
    Ok(())
}

// Exact Path2D curve math in float32 (polynomial coefficients, adaptive length,
// 32-step RK4 arc-length walk, analytic bounds), adapted from
// roblox-engine-emulator (src/path2d.rs).
#[derive(Clone, Copy)]
enum Seg {
    Line(Vec2, Vec2),
    Quad(Vec2, Vec2, Vec2),
    Cubic(Vec2, Vec2, Vec2, Vec2),
}

impl Seg {
    fn start(&self) -> Vec2 {
        match *self {
            Seg::Line(a, _) | Seg::Quad(a, _, _) | Seg::Cubic(a, _, _, _) => a,
        }
    }

    fn end(&self) -> Vec2 {
        match *self {
            Seg::Line(_, b) | Seg::Quad(_, _, b) | Seg::Cubic(_, _, _, b) => b,
        }
    }

    fn coeffs(&self, axis: usize) -> (f32, f32, f32) {
        let c = |v: Vec2| if axis == 0 { v.x } else { v.y };
        match *self {
            Seg::Line(a, b) => (0.0, 0.0, c(b) - c(a)),
            Seg::Quad(p0, p1, p2) => {
                let (p0, p1, p2) = (c(p0), c(p1), c(p2));
                (0.0, p0 - 2.0 * p1 + p2, 2.0 * (p1 - p0))
            }
            Seg::Cubic(p0, p1, p2, p3) => {
                let (p0, p1, p2, p3) = (c(p0), c(p1), c(p2), c(p3));
                ((p3 - p0) + 3.0 * (p1 - p2), 3.0 * p0 - 6.0 * p1 + 3.0 * p2, 3.0 * p1 - 3.0 * p0)
            }
        }
    }

    fn reach(&self, t: f32) -> Vec2 {
        let axis = |ax: usize| {
            let (a, b, c) = self.coeffs(ax);
            ((a * t + b) * t + c) * t
        };
        Vec2::new(axis(0), axis(1))
    }

    fn at(&self, t: f32) -> Vec2 {
        self.start() + self.reach(t)
    }

    fn tangent(&self, t: f32) -> Vec2 {
        let axis = |ax: usize| {
            let (a, b, c) = self.coeffs(ax);
            match self {
                Seg::Cubic(..) => (3.0 * t * a + 2.0 * b) * t + c,
                _ => 2.0 * b * t + c,
            }
        };
        Vec2::new(axis(0), axis(1))
    }

    fn speed(&self, t: f32) -> f32 {
        let axis = |ax: usize| {
            let (a, b, c) = self.coeffs(ax);
            match self {
                Seg::Cubic(..) => (3.0 * a * t + 2.0 * b) * t + c,
                _ => 2.0 * b * t + c,
            }
        };
        let (x, y) = (axis(0), axis(1));
        (x * x + y * y).sqrt()
    }

    fn length(&self) -> f32 {
        match *self {
            Seg::Line(start, _) => start.distance(self.at(1.0)),
            _ => {
                fn span(s: &Seg, from: f32, to: f32, start: Vec2, end: Vec2, depth: u32) -> f32 {
                    let mid_t = (from + to) * 0.5;
                    let mid = s.reach(mid_t);
                    let halves = start.distance(mid) + mid.distance(end);
                    let excess = halves - start.distance(end);
                    if excess <= 1e-5 || !excess.is_finite() || depth >= 18 {
                        return halves;
                    }
                    span(s, from, mid_t, start, mid, depth + 1) + span(s, mid_t, to, mid, end, depth + 1)
                }
                span(self, 0.0, 1.0, self.reach(0.0), self.reach(1.0), 0)
            }
        }
    }

    fn parameter_at(&self, length: f32, whole: f32) -> f32 {
        if matches!(self, Seg::Line(..)) {
            return if whole > 0.0 { length / whole } else { 0.0 };
        }
        const ARC_STEPS: u32 = 32;
        let step = length / ARC_STEPS as f32;
        let rate = |at: f32| step / self.speed(at);
        let mut at = 0.0f32;
        for _ in 0..ARC_STEPS {
            let k1 = rate(at);
            let k2 = rate(at + k1 * 0.5);
            let k3 = rate(at + k2 * 0.5);
            let k4 = rate(at + k3);
            at += (k1 + 2.0 * (k2 + k3) + k4) * (1.0 / 6.0);
        }
        at
    }

    fn bounds(&self, least: &mut Vec2, most: &mut Vec2) {
        let c = |v: Vec2, axis: usize| if axis == 0 { v.x } else { v.y };
        let mut hold = |axis: usize, val: f32| {
            if axis == 0 {
                least.x = least.x.min(val);
                most.x = most.x.max(val);
            } else {
                least.y = least.y.min(val);
                most.y = most.y.max(val);
            }
        };
        for axis in 0..2 {
            hold(axis, c(self.start(), axis));
            hold(axis, c(self.end(), axis));
            match *self {
                Seg::Line(..) => {}
                Seg::Quad(start, control, end) => {
                    let (p0, p1, p2) = (c(start, axis), c(control, axis), c(end, axis));
                    let t = (p0 - p1) / (p0 - 2.0 * p1 + p2);
                    if t > 0.0 && t < 1.0 {
                        let s = 1.0 - t;
                        hold(axis, s * (s * p0 + 2.0 * t * p1) + t * t * p2);
                    }
                }
                Seg::Cubic(start, first, second, end) => {
                    let (p0, p1, p2, p3) = (c(start, axis), c(first, axis), c(second, axis), c(end, axis));
                    let a = (p3 - p0) + 3.0 * (p1 - p2);
                    let b = p0 - 2.0 * p1 + p2;
                    let cc = p1 - p0;
                    let root = b * b - a * cc;
                    if a != 0.0 && root > 0.0 {
                        let root = root.sqrt();
                        for t in [(-b - root) / a, (-b + root) / a] {
                            if t > 0.0 && t < 1.0 {
                                let s = 1.0 - t;
                                hold(
                                    axis,
                                    s * s * s * p0
                                        + t * (s * s * (3.0 * p1) + t * (s * (3.0 * p2) + t * p3)),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The parent's AbsolutePosition and AbsoluteSize, or Studio's error.
fn parent_box(lua: &Lua, r: Ref) -> mlua::Result<(Vec2, Vec2)> {
    let parent = {
        let w = world(lua)?;
        let d = w.d();
        let p = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
        let ok = d.class_of(p).is_some_and(|c| rustudio_core::doc::is_a(&c, "GuiBase2d"));
        ok.then_some(p)
    };
    let p = parent.ok_or_else(|| rt_err("Attempting to use Path2D with invalid parent"))?;
    let Value::UserData(u) = inst_value(lua, p)? else {
        return Err(rt_err("Attempting to use Path2D with invalid parent"));
    };
    let v2 = |k: &str| -> mlua::Result<Vec2> {
        match u.get::<Value>(k)? {
            Value::UserData(x) => Ok(x.borrow::<LVector2>().map(|v| v.0).unwrap_or(Vec2::ZERO)),
            _ => Ok(Vec2::ZERO),
        }
    };
    Ok((v2("AbsolutePosition")?, v2("AbsoluteSize")?))
}

fn resolve(u: &LUDim2, size: Vec2) -> Vec2 {
    Vec2::new(u.x.scale * size.x + u.x.offset as f32, u.y.scale * size.y + u.y.offset as f32)
}

fn segments(lua: &Lua, r: Ref, pts: &[LPath2DControlPoint], origin: Vec2, size: Vec2) -> Vec<Seg> {
    let closed = matches!(world(lua).ok().and_then(|w| w.d().prop(r, "Closed")), Some(Variant::Bool(true)));
    let n = pts.len();
    let mut out = Vec::new();
    let count = if closed && n > 2 { n } else { n.saturating_sub(1) };
    for i in 0..count {
        let a = &pts[i];
        let b = &pts[(i + 1) % n];
        let p0 = origin + resolve(&a.pos, size);
        let p1 = origin + resolve(&b.pos, size);
        let rt = resolve(&a.right, size);
        let lt = resolve(&b.left, size);
        out.push(match (rt == Vec2::ZERO, lt == Vec2::ZERO) {
            (true, true) => Seg::Line(p0, p1),
            (false, true) => Seg::Quad(p0, p0 + rt, p1),
            (true, false) => Seg::Quad(p0, p1 + lt, p1),
            (false, false) => Seg::Cubic(p0, p0 + rt, p1 + lt, p1),
        });
    }
    out
}

fn seg_count(lua: &Lua, r: Ref, n: usize) -> usize {
    let closed = matches!(world(lua).ok().and_then(|w| w.d().prop(r, "Closed")), Some(Variant::Bool(true)));
    if closed && n > 2 {
        n
    } else {
        n.saturating_sub(1)
    }
}

fn number(args: &MultiValue, i: usize, what: &str) -> mlua::Result<f64> {
    match args.get(i) {
        Some(Value::Number(n)) => Ok(*n),
        Some(Value::Integer(n)) => Ok(*n as f64),
        Some(Value::String(s)) => s
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| rt_err(format!("Unable to cast string to {what}"))),
        Some(v) => Err(rt_err(format!("Unable to cast {} to {what}", v.type_name()))),
        None => Err(rt_err(format!("Argument {i} missing or nil"))),
    }
}

/// A point of the curve as Studio gives it: UDim2 of the parent's size.
fn as_udim2(lua: &Lua, p: Vec2, origin: Vec2, size: Vec2) -> mlua::Result<Value> {
    let rel = p - origin;
    let u = if size.x * size.y == 0.0 {
        world(lua)?
            .output
            .push((rustudio_core::log::Level::Warn, "Path2D parent rectangle has zero area.".into()));
        LUDim2 {
            x: LUDim { scale: 0.0, offset: rel.x as i32 },
            y: LUDim { scale: 0.0, offset: rel.y as i32 },
        }
    } else {
        LUDim2 {
            x: LUDim { scale: rel.x / size.x, offset: 0 },
            y: LUDim { scale: rel.y / size.y, offset: 0 },
        }
    };
    Ok(Value::UserData(lua.create_userdata(u)?))
}

/// The segment and its own t for a curve t (even over segments, clamped).
fn locate(t: f32, n: usize) -> (usize, f32) {
    let t = t.clamp(0.0, 1.0) * n as f32;
    let i = (t.floor() as usize).min(n - 1);
    (i, t - i as f32)
}

/// Segment and local t after walking `dist` pixels along the curve (32-step RK4).
fn walk(segs: &[Seg], dist: f32) -> (usize, f32) {
    let mut left = dist.max(0.0);
    for (i, s) in segs.iter().enumerate() {
        let whole = s.length();
        if left <= whole || i + 1 == segs.len() {
            return (i, s.parameter_at(left, whole));
        }
        left -= whole;
    }
    (segs.len().saturating_sub(1), 1.0)
}

/// Index argument as Studio casts it: booleans are 1 or 0, numbers round half away from zero,
/// and values outside the i32 range become i32::MIN.
fn index_arg(args: &MultiValue, i: usize) -> mlua::Result<i64> {
    if let Some(Value::Boolean(b)) = args.get(i) {
        return Ok(*b as i64);
    }
    let r = number(args, i, "int")?.round();
    if r.is_finite() && r >= i32::MIN as f64 && r <= i32::MAX as f64 {
        Ok(r as i64)
    } else {
        Ok(i32::MIN as i64)
    }
}

/// Studio's type name for a value in a cast error.
fn rbx_type(v: &Value) -> String {
    match v {
        Value::Number(_) => "double".into(),
        Value::Boolean(_) => "bool".into(),
        Value::String(_) => "string".into(),
        Value::Table(_) => "Dictionary".into(),
        v => v.type_name().into(),
    }
}

/// Control point argument: a missing or nil argument and a wrong type are reported separately.
fn point_arg(args: &MultiValue, i: usize) -> mlua::Result<LPath2DControlPoint> {
    match args.get(i) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(v) => cp_of(v).ok_or_else(|| rt_err(format!("Unable to cast {} to Path2DControlPoint", rbx_type(v)))),
    }
}

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let one = |v: Value| Ok(MultiValue::from_iter([v]));
    let ud = |v: LUDim2| -> mlua::Result<Value> { Ok(Value::UserData(lua.create_userdata(v)?)) };
    let _ = ud;
    let pts = points(lua, this);
    let index = |i: usize, what: &str, n: usize| -> mlua::Result<usize> {
        let k = index_arg(args, i)?;
        if k < 1 || k as usize > n {
            return Err(rt_err(format!("Path2D:{what}() at index {k} access out of bounds")));
        }
        Ok(k as usize - 1)
    };
    match name {
        "GetMaxControlPoints" => one(crate::lua_int(MAX_POINTS as i64)),
        "GetControlPoints" => {
            let t = lua.create_table()?;
            for p in &pts {
                t.push(*p)?;
            }
            one(Value::Table(t))
        }
        "GetControlPoint" => {
            let i = index(1, "GetControlPoint", pts.len())?;
            one(Value::UserData(lua.create_userdata(pts[i])?))
        }
        "SetControlPoints" => {
            let t = match args.get(1) {
                Some(Value::Table(t)) => t.clone(),
                None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
                Some(v) => return Err(rt_err(format!("Unable to cast {} to Array", rbx_type(v)))),
            };
            // Array cast: integer keys must run contiguously from 1; other keys are ignored.
            // A gap or a non-point value fails after the prefix before it is stored.
            let mut int_keys = 0usize;
            for kv in t.pairs::<Value, Value>() {
                if matches!(kv?.0, Value::Integer(_)) {
                    int_keys += 1;
                }
            }
            if int_keys == 0 && t.pairs::<Value, Value>().next().is_some() {
                return Err(rt_err("Unable to cast Dictionary to Array"));
            }
            let mut failed = false;
            let mut v = Vec::new();
            let mut i: i64 = 1;
            loop {
                let x: Value = t.raw_get(i)?;
                if x.is_nil() {
                    break;
                }
                match cp_of(&x) {
                    Some(p) => v.push(p),
                    None => {
                        failed = true;
                        break;
                    }
                }
                i += 1;
            }
            failed |= v.len() != int_keys;
            let over = v.len() > MAX_POINTS;
            v.truncate(MAX_POINTS);
            set_points(lua, this, v)?;
            if failed {
                return Err(rt_err("Variant cast failed"));
            }
            if over {
                return Err(rt_err("Path2D:SetControlPoints() only supports 100 control points."));
            }
            Ok(MultiValue::new())
        }
        "InsertControlPoint" => {
            let k = index_arg(args, 1)?;
            let n = pts.len() as i64;
            if k < 1 || k > n + 1 {
                return Err(rt_err(format!("Path2D:InsertControlPoint() at index {k} access out of bounds")));
            }
            if n >= MAX_POINTS as i64 {
                return Err(rt_err("Path2D:InsertControlPoint() only supports 100 control points."));
            }
            let p = point_arg(args, 2)?;
            parent_box(lua, this)?;
            let mut v = pts;
            v.insert(k as usize - 1, p);
            let idx0 = (k - 1) as usize;
            let spline_len = lua
                .app_data_ref::<Paths>()
                .and_then(|st| st.spline.get(&this).copied())
                .unwrap_or(0);
            if idx0 > spline_len {
                // List keeps the edit, spline reports out of bounds without firing ControlPointChanged.
                if let Some(mut st) = lua.app_data_mut::<Paths>() {
                    st.points.insert(this, v.clone());
                }
                let encoded = encode_points(&v);
                if let Ok(mut w) = world(lua) {
                    if let Some(i) = w.dm().dom.get_by_ref_mut(this) {
                        i.properties.insert(
                            rbx_dom_weak::ustr("_Path2DControlPoints"),
                            Variant::BinaryString(encoded.into()),
                        );
                    }
                }
                return Err(rt_err(format!("Spline inserting control point at index {idx0} access out of bounds")));
            }
            if let Some(mut st) = lua.app_data_mut::<Paths>() {
                st.spline.insert(this, spline_len + 1);
            }
            set_points(lua, this, v)?;
            Ok(MultiValue::new())
        }
        "UpdateControlPoint" => {
            let i = index(1, "UpdateControlPoint", pts.len())?;
            let p = point_arg(args, 2)?;
            parent_box(lua, this)?;
            let mut v = pts;
            v[i] = p;
            let spline_len = lua
                .app_data_ref::<Paths>()
                .and_then(|st| st.spline.get(&this).copied())
                .unwrap_or(0);
            if i >= spline_len {
                if let Some(mut st) = lua.app_data_mut::<Paths>() {
                    st.points.insert(this, v.clone());
                }
                let encoded = encode_points(&v);
                if let Ok(mut w) = world(lua) {
                    if let Some(inst) = w.dm().dom.get_by_ref_mut(this) {
                        inst.properties.insert(
                            rbx_dom_weak::ustr("_Path2DControlPoints"),
                            Variant::BinaryString(encoded.into()),
                        );
                    }
                }
                return Err(rt_err(format!("Spline updating control point at index {i} access out of bounds")));
            }
            set_points(lua, this, v)?;
            Ok(MultiValue::new())
        }
        "RemoveControlPoint" => {
            let k = index_arg(args, 1)?;
            let n = pts.len() as i64;
            if k < 1 || (n > 0 && k > n) {
                return Err(rt_err(format!("Path2D:RemoveControlPoint() at index {k} access out of bounds")));
            }
            let idx0 = (k - 1) as usize;
            let mut v = pts;
            let removed = if k <= n {
                v.remove(idx0);
                true
            } else {
                false
            };
            let parent_ok = parent_box(lua, this).is_ok();
            let spline_len = lua
                .app_data_ref::<Paths>()
                .and_then(|st| st.spline.get(&this).copied())
                .unwrap_or(0);
            if !parent_ok || idx0 >= spline_len {
                if removed {
                    if let Some(mut st) = lua.app_data_mut::<Paths>() {
                        st.points.insert(this, v.clone());
                    }
                    let encoded = encode_points(&v);
                    if let Ok(mut w) = world(lua) {
                        if let Some(inst) = w.dm().dom.get_by_ref_mut(this) {
                            inst.properties.insert(
                                rbx_dom_weak::ustr("_Path2DControlPoints"),
                                Variant::BinaryString(encoded.into()),
                            );
                        }
                    }
                }
                return Err(rt_err(format!("Spline removing control point at index {idx0} access out of bounds")));
            }
            if let Some(mut st) = lua.app_data_mut::<Paths>() {
                st.spline.insert(this, spline_len - 1);
            }
            if removed {
                set_points(lua, this, v)?;
            }
            Ok(MultiValue::new())
        }
        "GetLength" => {
            if pts.is_empty() {
                return one(Value::Number(0.0));
            }
            let (o, s) = parent_box(lua, this)?;
            if let Some(mut st) = lua.app_data_mut::<Paths>() {
                st.spline.insert(this, pts.len());
            }
            if seg_count(lua, this, pts.len()) == 0 {
                return one(Value::Number(0.0));
            }
            let len: f32 = segments(lua, this, &pts, o, s).iter().map(Seg::length).sum();
            one(Value::Number(len as f64))
        }
        "GetBoundingRect" => {
            let m = f32::MAX;
            let unbounded = LRect { min: Vec2::splat(-m), max: Vec2::splat(m) };
            if pts.is_empty() {
                return one(Value::UserData(lua.create_userdata(unbounded)?));
            }
            let (o, s) = parent_box(lua, this)?;
            if let Some(mut st) = lua.app_data_mut::<Paths>() {
                st.spline.insert(this, pts.len());
            }
            if seg_count(lua, this, pts.len()) == 0 {
                return one(Value::UserData(lua.create_userdata(unbounded)?));
            }
            let segs = segments(lua, this, &pts, o, s);
            let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
            for sg in &segs {
                sg.bounds(&mut lo, &mut hi);
            }
            let th = match world(lua)?.d().prop(this, "Thickness") {
                Some(Variant::Float32(t)) => t,
                _ => 1.0,
            };
            let pad = if th > 0.0 { th * 0.5 + 0.5 } else { 0.0 };
            one(Value::UserData(lua.create_userdata(LRect { min: lo - pad, max: hi + pad })?))
        }
        "GetPositionOnCurve" | "GetTangentOnCurve" | "GetPositionOnCurveArcLength" | "GetTangentOnCurveArcLength" => {
            let t = number(args, 1, "float")? as f32;
            let n = seg_count(lua, this, pts.len());
            if n == 0 {
                return Err(rt_err(format!("Path2D:{name}() attempting to query with zero segments")));
            }
            let (o, s) = parent_box(lua, this)?;
            if let Some(mut st) = lua.app_data_mut::<Paths>() {
                st.spline.insert(this, pts.len());
            }
            let segs = segments(lua, this, &pts, o, s);
            let (i, lt) = if name.ends_with("ArcLength") {
                let total: f32 = segs.iter().map(Seg::length).sum();
                walk(&segs, t.clamp(0.0, 1.0) * total)
            } else {
                locate(t, segs.len())
            };
            if name.starts_with("GetPosition") {
                one(as_udim2(lua, segs[i].at(lt), o, s)?)
            } else {
                one(Value::UserData(lua.create_userdata(LVector2(segs[i].tangent(lt)))?))
            }
        }
        _ => Err(rt_err(format!("{name} is not a valid member of Path2D"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path2d_lengths_as_studio() {
        // Studio: 141.42135 (midpoint on the chord) and 408.86673.
        let s = Seg::Cubic(Vec2::ZERO, Vec2::new(50.0, 0.0), Vec2::new(50.0, 100.0), Vec2::new(100.0, 100.0));
        assert!((s.length() - 141.42135).abs() < 1e-3, "{}", s.length());
        let l = Seg::Cubic(Vec2::ZERO, Vec2::new(300.0, 0.0), Vec2::new(100.0, 300.0), Vec2::new(100.0, 0.0));
        assert!((l.length() - 408.8667).abs() < 0.05, "{}", l.length());
        // Arc 1.0 of the first stops short of the end: (91.97, 99.07).
        let (i, t) = walk(&[s], s.length());
        let p = [s][i].at(t);
        assert!((p - Vec2::new(91.9652, 99.0735)).length() < 0.05, "{p}");
        // One zero tangent: a quadratic; (25, 18.75) at a quarter.
        let q = Seg::Quad(Vec2::ZERO, Vec2::new(50.0, 50.0), Vec2::new(100.0, 0.0));
        assert!((q.at(0.25) - Vec2::new(25.0, 18.75)).length() < 1e-4);
        assert!((q.tangent(0.0) - Vec2::new(100.0, 100.0)).length() < 1e-4);
    }
}
