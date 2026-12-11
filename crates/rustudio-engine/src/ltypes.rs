//! Luau datatypes that mirror Roblox's public API reference
//! (create.roblox.com/docs/reference/engine/datatypes): Vector3, Vector2,
//! CFrame, Color3, BrickColor, UDim, UDim2 and Enum / EnumItem, plus Ray,
//! Region3(int16), Vector3int16/Vector2int16, NumberRange, NumberSequence,
//! ColorSequence, Rect, PhysicalProperties, TweenInfo, Random, DateTime,
//! Faces, Axes and Raycast/Overlap/CatalogSearch params. Each userdata sets
//! `__type` so Luau's `typeof()` returns the Roblox type name.
//! [`datatype_to_variant`] / [`variant_to_datatype`] convert the property
//! datatypes to and from rbx_types `Variant`s.

use glam::{Mat3, Vec2, Vec3};
use mlua::{
    FromLua, IntoLua, Lua, MetaMethod, Result as LResult, Table, UserData, UserDataFields, UserDataMethods,
    Value,
};
use rbx_dom_weak::types::BrickColor;

use rustudio_core::doc;
use rustudio_core::math::Xform;
use rustudio_core::mech::PhysicalProperties;

pub fn rt_err(msg: impl Into<String>) -> mlua::Error {
    mlua::Error::RuntimeError(msg.into())
}


/// Float-to-int32 conversion matching x86 `cvttsd2si` (returns `i32::MIN` when out of i32 range or NaN).
#[inline]
pub(crate) fn f64_to_i32_x86(v: f64) -> i32 {
    let t = v.trunc();
    if t.is_finite() && t >= i32::MIN as f64 && t <= i32::MAX as f64 {
        t as i32
    } else {
        i32::MIN
    }
}
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => Some(*n),
        Value::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

/// C's `%.{prec}g` (Studio prints datatypes with `%g` / `%.9g` of the
/// float32 widened to double: Vector2 `0.333333343`, Color3 `0.333333`;
/// `-0` stays `-0`).
pub fn fmt_g(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return if x.is_sign_negative() { "-nan" } else { "nan" }.into();
    }
    if x.is_infinite() {
        return if x < 0.0 { "-inf" } else { "inf" }.into();
    }
    let prec = prec.max(1);
    if x == 0.0 {
        return if x.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let e = format!("{:.*e}", prec - 1, x);
    let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let strip = |t: &str| -> String {
        if t.contains('.') {
            t.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            t.to_string()
        }
    };
    if exp < -4 || exp >= prec as i32 {
        format!("{}e{}{:02}", strip(mant), if exp < 0 { '-' } else { '+' }, exp.abs())
    } else {
        strip(&format!("{:.*}", (prec as i32 - 1 - exp).max(0) as usize, x))
    }
}

/// `%g` and `%.9g` of a float32.
pub fn g6(x: f32) -> String {
    fmt_g(x as f64, 6)
}
pub fn g9(x: f32) -> String {
    fmt_g(x as f64, 9)
}

fn fmt_num(f: f32) -> String {
    let s = format!("{f}");
    if s == "-0" {
        "0".into()
    } else {
        s
    }
}

fn ud<T: 'static + Clone>(v: &Value) -> Option<T> {
    if let Some(x) = vec_any::<T>(v) {
        return Some(x);
    }
    match v {
        Value::UserData(u) => u.borrow::<T>().ok().map(|r| (*r).clone()),
        _ => None,
    }
}

// ----------------------------------------------------------------- Vector3

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LVector3(pub Vec3);

impl FromLua for LVector3 {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        v3_opt(&v).ok_or_else(|| rt_err(format!("Vector3 expected, got {}", crate::cmeta::type_name(&v))))
    }
}

/// Vector3 is Luau's native vector (Studio probes item 1: type "vector",
/// typeof "Vector3", equal values rawequal and the same table key,
/// float32 components, -0 kept).
impl IntoLua for LVector3 {
    fn into_lua(self, _: &Lua) -> LResult<Value> {
        Ok(self.into_value())
    }
}

impl LVector3 {
    pub fn into_value(self) -> Value {
        Value::Vector(mlua::Vector::new(self.0.x, self.0.y, self.0.z))
    }
}

/// The Vector3 in `v`, if it is one.
pub fn v3_opt(v: &Value) -> Option<LVector3> {
    match v {
        Value::Vector(v) => Some(LVector3(Vec3::new(v.x(), v.y(), v.z()))),
        _ => None,
    }
}

/// `v3_opt` for the generic `ud::<T>`-style helpers (T = LVector3), which
/// otherwise only see userdata.
/// `v` as a natively stored datatype `T` (LVector3, a Luau vector; LCFrame,
/// a tagged userdata), None for any other `T`: generic userdata readers
/// (`ud`, `opt_ud`) ask this before mlua's `borrow`, which only knows mlua
/// userdata.
pub fn vec_any<T: 'static>(v: &Value) -> Option<T> {
    let t = std::any::TypeId::of::<T>();
    macro_rules! try_inline {
        ($ty:ty, $extract:expr) => {
            if t == std::any::TypeId::of::<$ty>() {
                let x: $ty = ($extract)(v)?;
                return (&mut Some(x) as &mut dyn std::any::Any).downcast_mut::<Option<T>>()?.take();
            }
        };
    }
    try_inline!(LVector3, v3_opt);
    try_inline!(LCFrame, |v| cframe_value(v).map(LCFrame));
    try_inline!(LVector2, vector2_value);
    try_inline!(LColor3, color3_value);
    try_inline!(LUDim, udim_value);
    try_inline!(LUDim2, udim2_value);
    try_inline!(LBrickColor, brickcolor_value);
    try_inline!(LRect, rect_value);
    try_inline!(LNumberRange, numberrange_value);
    None
}

/// The vector type's metatable: Vector3's members (dtmeta builds the C
/// index / newindex / namecall over these; arithmetic is the VM's).
pub fn install_vector3(lua: &Lua) -> LResult<()> {
    let getters = lua.create_table()?;
    let get = |f: fn(Vec3) -> Value| lua.create_function(move |_, v: LVector3| Ok(f(v.0)));
    for (name, i) in [("X", 0usize), ("Y", 1), ("Z", 2), ("x", 0), ("y", 1), ("z", 2)] {
        getters.raw_set(name, lua.create_function(move |_, v: LVector3| Ok(v.0[i] as f64))?)?;
    }
    for n in ["Magnitude", "magnitude"] {
        getters.raw_set(n, get(|v| Value::Number(v.length() as f64))?)?;
    }
    for n in ["Unit", "unit"] {
        // Studio: the zero vector's Unit is NaN, NaN, NaN (not zero).
        getters.raw_set(n, get(|v| {
            let [ux, uy, uz] = rustudio_core::math::cf32::unit3([v.x, v.y, v.z]);
            LVector3(Vec3::new(ux, uy, uz)).into_value()
        })?)?;
    }
    let methods = lua.create_table()?;
    macro_rules! method {
        ($name:literal, $args:ty, $f:expr) => {
            methods.raw_set($name, lua.create_function(move |_, (this, a): (LVector3, $args)| {
                let f: fn(Vec3, $args) -> LResult<Value> = $f;
                f(this.0, a)
            })?)?;
        };
    }
    method!("Dot", LVector3, |a, o| Ok(Value::Number(a.dot(o.0) as f64)));
    method!("Cross", LVector3, |a, o| Ok(LVector3(a.cross(o.0)).into_value()));
    let v3_lerp = |lua: &Lua, args: mlua::MultiValue| -> LResult<Value> {
        let a = luau_ud::<LVector3>(&args, 1, "Lerp", "Vector3")?.0;
        let o = luau_ud::<LVector3>(&args, 2, "Lerp", "Vector3")?.0;
        let t = luau_num_arg(lua, &args, 3, "Lerp")? as f32;
        Ok(LVector3(Vec3::new(a.x + (o.x - a.x) * t, a.y + (o.y - a.y) * t, a.z + (o.z - a.z) * t)).into_value())
    };
    methods.raw_set("Lerp", lua.create_function(v3_lerp)?)?;
    methods.raw_set("lerp", lua.create_function(v3_lerp)?)?;
    method!("Abs", (), |a, ()| Ok(LVector3(a.abs()).into_value()));
    method!("Floor", (), |a, ()| Ok(LVector3(a.floor()).into_value()));
    method!("Ceil", (), |a, ()| Ok(LVector3(a.ceil()).into_value()));
    method!("Sign", (), |a, ()| {
        Ok(LVector3(a.map(|c| if c == 0.0 { 0.0 } else { c.signum() })).into_value())
    });
    methods.raw_set("Min", lua.create_function(|_, args: mlua::MultiValue| {
        let mut acc = luau_ud::<LVector3>(&args, 1, "Min", "Vector3")?.0;
        for i in 2..=args.len() {
            acc = acc.min(luau_ud::<LVector3>(&args, i, "Min", "Vector3")?.0);
        }
        Ok(LVector3(acc).into_value())
    })?)?;
    methods.raw_set("Max", lua.create_function(|_, args: mlua::MultiValue| {
        let mut acc = luau_ud::<LVector3>(&args, 1, "Max", "Vector3")?.0;
        for i in 2..=args.len() {
            acc = acc.max(luau_ud::<LVector3>(&args, i, "Max", "Vector3")?.0);
        }
        Ok(LVector3(acc).into_value())
    })?)?;
    methods.raw_set("Angle", lua.create_function(|_, args: mlua::MultiValue| {
        if args.len() < 2 {
            return Err(rt_err(format!("Invalid number of arguments: {}, Vector3.Angle expect 2 or 3", args.len())));
        }
        let a = luau_ud::<LVector3>(&args, 1, "Angle", "Vector3")?.0;
        let o = luau_ud::<LVector3>(&args, 2, "Angle", "Vector3")?.0;
        let axis = if args.len() >= 3 {
            Some(luau_ud::<LVector3>(&args, 3, "Angle", "Vector3")?.0)
        } else {
            None
        };
        let c = a.cross(o);
        let mut ang = c.length().atan2(a.dot(o));
        if let Some(ax) = axis {
            if c.dot(ax) < 0.0 {
                ang = -ang;
            }
        }
        Ok(Value::Number(ang as f64))
    })?)?;
    methods.raw_set("FuzzyEq", lua.create_function(|lua, args: mlua::MultiValue| {
        let a = luau_ud::<LVector3>(&args, 1, "FuzzyEq", "Vector3")?.0;
        let o = luau_ud::<LVector3>(&args, 2, "FuzzyEq", "Vector3")?.0;
        let eps = args.get(2).and_then(|v| lua.coerce_number(v.clone()).ok().flatten()).unwrap_or(1e-5) as f32;
        Ok(Value::Boolean((a - o).abs().max_element() <= eps))
    })?)?;
    crate::dtmeta::install_vector(lua, getters, methods)
}

// ----------------------------------------------------------------- Vector2

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LVector2(pub Vec2);

impl FromLua for LVector2 {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LVector2>(&v)
            .ok_or_else(|| rt_err(format!("Vector2 expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(v) = vector2_at(lua.state(), idx) {
                return Ok(v);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

impl UserData for LVector2 {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(VECTOR2_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Vector2");
        for (name, i) in [("X", 0), ("Y", 1), ("x", 0), ("y", 1)] {
            f.add_field_method_get(name, move |_, this| Ok(this.0[i] as f64));
        }
        // (and the deprecated lower-case names, as Studio still answers them:
        // VFX Suite reads `.magnitude`)
        for n in ["Magnitude", "magnitude"] {
            f.add_field_method_get(n, |_, this| Ok(this.0.length() as f64));
        }
        // Studio: Vector2.zero.Unit is NAN, NAN (scripts test for it, e.g.
        // a game's 2D emitter turning a still particle to 0, not 180).
        for n in ["Unit", "unit"] {
            f.add_field_method_get(n, |_, this| {
                let v = this.0;
                let inv = 1.0f32 / (v.x * v.x + v.y * v.y).sqrt();
                Ok(LVector2(glam::Vec2::new(v.x * inv, v.y * inv)))
            });
        }
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_function("Dot", |_, args: mlua::MultiValue| {
            let this = reflected_ud::<LVector2>(&args, 1, "Vector2")?;
            let o = reflected_ud::<LVector2>(&args, 2, "Vector2")?;
            Ok(this.0.dot(o.0) as f64)
        });
        let v2_lerp = |lua: &Lua, args: mlua::MultiValue| -> LResult<LVector2> {
            let this = reflected_ud::<LVector2>(&args, 1, "Vector2")?;
            let a = reflected_float_arg(lua, &args, 3)? as f32;
            let o = reflected_ud::<LVector2>(&args, 2, "Vector2")?;
            Ok(LVector2(glam::Vec2::new(this.0.x + (o.0.x - this.0.x) * a, this.0.y + (o.0.y - this.0.y) * a)))
        };
        m.add_function("Lerp", v2_lerp);
        m.add_function("lerp", v2_lerp);
        m.add_function("Min", |_, args: mlua::MultiValue| {
            let mut acc = luau_ud::<LVector2>(&args, 1, "Min", "Vector2")?.0;
            for i in 2..=args.len() {
                acc = acc.min(luau_ud::<LVector2>(&args, i, "Min", "Vector2")?.0);
            }
            Ok(LVector2(acc))
        });
        m.add_function("Max", |_, args: mlua::MultiValue| {
            let mut acc = luau_ud::<LVector2>(&args, 1, "Max", "Vector2")?.0;
            for i in 2..=args.len() {
                acc = acc.max(luau_ud::<LVector2>(&args, i, "Max", "Vector2")?.0);
            }
            Ok(LVector2(acc))
        });
        m.add_method("Abs", |_, this, ()| Ok(LVector2(this.0.abs())));
        m.add_method("Ceil", |_, this, ()| Ok(LVector2(this.0.ceil())));
        m.add_method("Floor", |_, this, ()| Ok(LVector2(this.0.floor())));
        m.add_method("Sign", |_, this, ()| {
            let sg = |x: f32| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 };
            Ok(LVector2(glam::Vec2::new(sg(this.0.x), sg(this.0.y))))
        });
        m.add_function("Cross", |_, args: mlua::MultiValue| {
            let o = reflected_ud::<LVector2>(&args, 2, "Vector2")?;
            let this = reflected_ud::<LVector2>(&args, 1, "Vector2")?;
            Ok(this.0.perp_dot(o.0) as f64)
        });
        m.add_function("Angle", |_, args: mlua::MultiValue| {
            if args.len() < 2 {
                return Err(rt_err(format!("Invalid number of arguments: {}, Vector2.Angle expects 2 or 3.", args.len())));
            }
            let a = luau_ud::<LVector2>(&args, 1, "Angle", "Vector2")?.0;
            let b = luau_ud::<LVector2>(&args, 2, "Angle", "Vector2")?.0;
            let signed = match args.get(2) {
                None => false,
                Some(Value::Boolean(s)) => *s,
                Some(_) => return Err(luau_arg_err(&args, 3, "Angle", "boolean")),
            };
            let ang = (a.x * b.y - a.y * b.x).atan2(a.x * b.x + a.y * b.y);
            Ok((if signed { ang } else { ang.abs() }) as f64)
        });
        m.add_function("FuzzyEq", |lua, args: mlua::MultiValue| {
            if args.len() < 2 {
                return Err(rt_err(format!("Invalid number of arguments: {}, Vector2.FuzzyEq expects 2 or 3.", args.len())));
            }
            let a = luau_ud::<LVector2>(&args, 1, "FuzzyEq", "Vector2")?.0;
            let b = luau_ud::<LVector2>(&args, 2, "FuzzyEq", "Vector2")?.0;
            let eps = if args.len() >= 3 {
                luau_num_arg(lua, &args, 3, "FuzzyEq")? as f32
            } else {
                1e-5
            };
            if eps.abs() > 0.1 {
                return Err(rt_err("The eps value provided to FuzzyEq should be a small positive value <= 0.1"));
            }
            Ok((a - b).abs().max_element() <= eps)
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            // (Studio prints a Vector2's NaN as NAN, a Vector3's as nan)
            let c = |x: f32| if x.is_nan() { "NAN".to_string() } else { g9(x) };
            Ok(format!("{}, {}", c(this.0.x), c(this.0.y)))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LVector2| Ok(this.0 == o.0));
        m.add_meta_method(MetaMethod::Unm, |_, this, ()| Ok(LVector2(-this.0)));
        m.add_meta_function(MetaMethod::Add, |_, (a, b): (LVector2, LVector2)| {
            Ok(LVector2(a.0 + b.0))
        });
        m.add_meta_function(MetaMethod::Sub, |_, (a, b): (LVector2, LVector2)| {
            Ok(LVector2(a.0 - b.0))
        });
        m.add_meta_function(MetaMethod::Mul, |lua, (a, b): (Value, Value)| {
            let na = lua.coerce_number(a.clone())?;
            let nb = lua.coerce_number(b.clone())?;
            match (ud::<LVector2>(&a), ud::<LVector2>(&b), na, nb) {
                (Some(x), Some(y), _, _) => Ok(LVector2(x.0 * y.0)),
                (Some(x), None, _, Some(k)) => Ok(LVector2(x.0 * k as f32)),
                (None, Some(y), Some(k), _) => Ok(LVector2(y.0 * k as f32)),
                // Studio's own text, location-free.
                _ => Err(rt_err("attempt to multiply a Vector2 with an incompatible value type or nil")),
            }
        });
        m.add_meta_function(MetaMethod::Div, |lua, (a, b): (Value, Value)| {
            let na = lua.coerce_number(a.clone())?;
            let nb = lua.coerce_number(b.clone())?;
            match (ud::<LVector2>(&a), ud::<LVector2>(&b), na, nb) {
                (Some(x), Some(y), _, _) => Ok(LVector2(x.0 / y.0)),
                (Some(x), None, _, Some(k)) => Ok(LVector2(x.0 * (1.0 / k) as f32)),
                (None, Some(y), Some(k), _) => Ok(LVector2(glam::Vec2::splat(k as f32) / y.0)),
                _ => Err(rt_err("attempt to divide a Vector2 with an incompatible value type or nil")),
            }
        });
        m.add_meta_function(MetaMethod::IDiv, |lua, (a, b): (Value, Value)| {
            let na = lua.coerce_number(a.clone())?;
            let nb = lua.coerce_number(b.clone())?;
            match (ud::<LVector2>(&a), ud::<LVector2>(&b), na, nb) {
                (Some(x), Some(y), _, _) => Ok(LVector2((x.0 / y.0).floor())),
                (Some(x), None, _, Some(k)) => Ok(LVector2((x.0 / k as f32).floor())),
                (None, Some(y), Some(k), _) => Ok(LVector2((glam::Vec2::splat(k as f32) / y.0).floor())),
                _ => Err(rt_err("attempt to floor divide a Vector2 with an incompatible value type or nil")),
            }
        });
    }
}

// ------------------------------------------------------------------ CFrame

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LCFrame(pub Xform);

// A CFrame is a plain Luau userdata of tag `CFRAME_TAG` holding its
// `Xform` inline (48 bytes, no destructor, the tag's metatable set by the
// VM on creation), as Studio's CFrame is a fixed-size userdata
// (RE-DATATYPES item 2). Before, it was an mlua userdata: a Luau block
// plus a reference-counted Rust heap cell, a destructor, mlua's lock and
// type lookup on every make and read (~1,400 instructions a CFrame.new).
// The metatable is dtmeta's (`install_cframe`), built from the getters and
// methods below; `typeof` reads its `__type`.

/// The Luau userdata tag of CFrames (mlua uses tag 1 for destructed
/// userdata; Luau's own are past LUA_UTAG_LIMIT).
pub const CFRAME_TAG: std::ffi::c_int = 70;
pub const VECTOR2_TAG: std::ffi::c_int = 71;
pub const COLOR3_TAG: std::ffi::c_int = 72;
pub const UDIM_TAG: std::ffi::c_int = 73;
pub const UDIM2_TAG: std::ffi::c_int = 74;
pub const BRICKCOLOR_TAG: std::ffi::c_int = 75;
pub const RECT_TAG: std::ffi::c_int = 76;
pub const NUMBERRANGE_TAG: std::ffi::c_int = 77;
pub const INST_TAG: std::ffi::c_int = 78;
pub const OBJ_TAG: std::ffi::c_int = 79;
pub const CONN_TAG: std::ffi::c_int = 80;
pub const SIGNAL_TAG: std::ffi::c_int = 81;
const CFRAME_LEN: usize = std::mem::size_of::<Xform>();
const _: () = assert!(CFRAME_LEN == 48);

macro_rules! inline_tagged_helpers {
    ($ty:ty, $tag:ident, $push:ident, $at:ident, $of:ident, $val:ident) => {
        #[inline]
        pub unsafe fn $push(l: *mut mlua::ffi::lua_State, v: $ty) {
            unsafe {
                let p = mlua::ffi::lua_newuserdatataggedwithmetatable(l, std::mem::size_of::<$ty>(), $tag) as *mut $ty;
                p.write_unaligned(v);
            }
        }
        #[inline]
        pub unsafe fn $at(l: *mut mlua::ffi::lua_State, idx: std::ffi::c_int) -> Option<$ty> {
            unsafe {
                let p = mlua::ffi::lua_touserdatatagged(l, idx, $tag) as *const $ty;
                (!p.is_null()).then(|| p.read_unaligned())
            }
        }
        #[inline]
        pub fn $of(u: &mlua::AnyUserData) -> Option<$ty> {
            use std::sync::atomic::Ordering;
            if CF_HEADER.load(Ordering::Relaxed) == 1 {
                let p = u.to_pointer() as *const u8;
                if !p.is_null() {
                    unsafe {
                        if *p.sub(13) == $tag as u8
                            && (p.sub(12) as *const i32).read_unaligned() == std::mem::size_of::<$ty>() as i32
                        {
                            return Some((p as *const $ty).read_unaligned());
                        }
                    }
                }
            }
            u.borrow::<$ty>().ok().map(|r| *r)
        }
        #[inline]
        pub fn $val(v: &Value) -> Option<$ty> {
            match v {
                Value::UserData(u) => $of(u),
                _ => None,
            }
        }
    };
}

inline_tagged_helpers!(LVector2, VECTOR2_TAG, vector2_push, vector2_at, vector2_of, vector2_value);
inline_tagged_helpers!(LColor3, COLOR3_TAG, color3_push, color3_at, color3_of, color3_value);
inline_tagged_helpers!(LUDim, UDIM_TAG, udim_push, udim_at, udim_of, udim_value);
inline_tagged_helpers!(LUDim2, UDIM2_TAG, udim2_push, udim2_at, udim2_of, udim2_value);
inline_tagged_helpers!(LBrickColor, BRICKCOLOR_TAG, brickcolor_push, brickcolor_at, brickcolor_of, brickcolor_value);
inline_tagged_helpers!(LRect, RECT_TAG, rect_push, rect_at, rect_of, rect_value);
inline_tagged_helpers!(LNumberRange, NUMBERRANGE_TAG, numberrange_push, numberrange_at, numberrange_of, numberrange_value);

/// Pushes a new CFrame on `l`. The VM's CFrame metatable must be
/// installed (`cframe_ready`); the caller has a free stack slot.
///
/// # Safety
/// `l` is a running thread of a VM with the CFrame metatable installed.
#[inline]
pub unsafe fn cframe_push(l: *mut mlua::ffi::lua_State, x: Xform) {
    unsafe {
        let p = mlua::ffi::lua_newuserdatataggedwithmetatable(l, CFRAME_LEN, CFRAME_TAG) as *mut Xform;
        p.write_unaligned(x);
    }
}

/// The CFrame at `idx` of `l`, if the value there is one.
///
/// # Safety
/// `idx` is a valid index of `l`.
#[inline]
pub unsafe fn cframe_at(l: *mut mlua::ffi::lua_State, idx: std::ffi::c_int) -> Option<Xform> {
    unsafe {
        let p = mlua::ffi::lua_touserdatatagged(l, idx, CFRAME_TAG) as *const Xform;
        (!p.is_null()).then(|| p.read_unaligned())
    }
}

/// Whether `l`'s VM has the CFrame metatable (pushes nothing).
///
/// # Safety
/// `l` is a running thread with a free stack slot.
pub unsafe fn cframe_ready(l: *mut mlua::ffi::lua_State) -> bool {
    unsafe {
        mlua::ffi::lua_getuserdatametatable(l, CFRAME_TAG);
        let ok = mlua::ffi::lua_type(l, -1) == mlua::ffi::LUA_TTABLE;
        mlua::ffi::lua_pop(l, 1);
        ok
    }
}

/// Luau's userdata header puts the tag 13 bytes and the length 12 bytes
/// before the data (`Udata`: tt, marked, memcat, tag, int len, metatable,
/// data); checked on a real CFrame when the metatable is installed
/// (`probe_cframe_header`). 0 unchecked, 1 holds, 2 doesn't (read through
/// the stack instead).
static CF_HEADER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Checks the header layout on the CFrame at the top of `l`.
pub(crate) unsafe fn probe_cframe_header(l: *mut mlua::ffi::lua_State) {
    use std::sync::atomic::Ordering;
    unsafe {
        let p = mlua::ffi::lua_touserdata(l, -1) as *const u8;
        let ok = !p.is_null()
            && *p.sub(13) == CFRAME_TAG as u8
            && (p.sub(12) as *const i32).read_unaligned() == CFRAME_LEN as i32
            && mlua::ffi::lua_userdatatag(l, -1) == CFRAME_TAG
            && mlua::ffi::lua_objlen(l, -1) as usize == CFRAME_LEN;
        let _ = CF_HEADER.compare_exchange(0, if ok { 1 } else { 2 }, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// The CFrame in an mlua userdata value, if it is one.
pub fn cframe_of(u: &mlua::AnyUserData) -> Option<Xform> {
    use std::sync::atomic::Ordering;
    if CF_HEADER.load(Ordering::Relaxed) == 1 {
        let p = u.to_pointer() as *const u8;
        if p.is_null() {
            return None;
        }
        // SAFETY: every full userdata has the probed header before its data.
        unsafe {
            if *p.sub(13) != CFRAME_TAG as u8 || (p.sub(12) as *const i32).read_unaligned() != CFRAME_LEN as i32 {
                return None;
            }
            return Some((p as *const Xform).read_unaligned());
        }
    }
    let found = std::cell::Cell::new(None);
    // SAFETY: the value is pushed and read on the same stack.
    unsafe {
        let _ = u.weak_lua().upgrade().exec_raw::<()>(u, |l| {
            found.set(cframe_at(l, -1));
            mlua::ffi::lua_settop(l, 0);
        });
    }
    found.get()
}

/// A userdata's `__type` for error messages (natively stored CFrames
/// included; mlua's `metatable()` knows only its own userdata), else
/// "userdata".
pub fn userdata_type_name(u: &mlua::AnyUserData) -> String {
    if CF_HEADER.load(std::sync::atomic::Ordering::Relaxed) == 1 {
        let p = u.to_pointer() as *const u8;
        if !p.is_null() {
            let tag = unsafe { *p.sub(13) } as std::ffi::c_int;
            let name = match tag {
                CFRAME_TAG => Some("CFrame"),
                VECTOR2_TAG => Some("Vector2"),
                COLOR3_TAG => Some("Color3"),
                UDIM_TAG => Some("UDim"),
                UDIM2_TAG => Some("UDim2"),
                BRICKCOLOR_TAG => Some("BrickColor"),
                RECT_TAG => Some("Rect"),
                NUMBERRANGE_TAG => Some("NumberRange"),
                INST_TAG => Some("Instance"),
                OBJ_TAG => Some("Object"),
                CONN_TAG => Some("RBXScriptConnection"),
                _ => None,
            };
            if let Some(n) = name {
                return n.into();
            }
        }
    } else if cframe_of(u).is_some() {
        return "CFrame".into();
    }
    u.metatable().ok().and_then(|m| m.get::<String>("__type").ok()).unwrap_or_else(|| "userdata".into())
}

/// `v` as a CFrame, if it is one.
pub fn cframe_value(v: &Value) -> Option<Xform> {
    match v {
        Value::UserData(u) => cframe_of(u),
        _ => None,
    }
}

impl FromLua for LCFrame {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        cframe_value(&v)
            .map(LCFrame)
            .ok_or_else(|| rt_err(format!("CFrame expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(x) = cframe_at(lua.state(), idx) {
                return Ok(LCFrame(x));
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

impl IntoLua for LCFrame {
    fn into_lua(self, lua: &Lua) -> LResult<Value> {
        // (Unprotected, as mlua's create_userdata when memory errors are
        // unlikely: exec_raw's protected call costs more than the rest.)
        // SAFETY: the value is pushed, taken as a reference and popped.
        let push = || unsafe {
            lua.exec_raw_lua(|raw| {
                let l = raw.state();
                if mlua::ffi::lua_checkstack(l, 2) == 0 {
                    return Err(rt_err("stack overflow"));
                }
                if !cframe_ready(l) {
                    return Ok(None);
                }
                cframe_push(l, self.0);
                let v = raw.rs_stack_value(-1);
                mlua::ffi::lua_pop(l, 1);
                v.map(Some)
            })
        };
        match push()? {
            Some(v) => Ok(v),
            None => {
                crate::dtmeta::install_cframe(lua)?;
                push()?.ok_or_else(|| rt_err("CFrame type missing"))
            }
        }
    }

    unsafe fn push_into_stack(self, lua: &mlua::state::RawLua) -> LResult<()> {
        unsafe {
            let l = lua.state();
            if mlua::ffi::lua_checkstack(l, 2) == 0 || !cframe_ready(l) {
                let v = self.into_lua(lua.rs_lua())?;
                return lua.push_value(&v);
            }
            cframe_push(l, self.0);
            Ok(())
        }
    }
}

// The CFrame products are core's (`math`): physics computes with them too.
pub use rustudio_core::math::{cf_inv, cf_mul};

/// CFrame.lookAt / lookAlong: right = look × up, however short (Studio,
/// round 19: a view 1e-5 off straight down keeps right = +X); only an
/// exactly parallel up falls back to look × X (straight down: right +Z,
/// up +X; straight up: right −Z, up +X; the same with up = X given).
pub fn look_at(pos: Vec3, target: Vec3, up: Vec3) -> Xform {
    let dir = target - pos;
    Xform {
        pos,
        rot: rustudio_core::math::cf32::mat3_of(rustudio_core::math::cf32::look_along(
            [dir.x, dir.y, dir.z],
            [up.x, up.y, up.z],
        )),
    }
}

pub fn look_at_legacy(pos: Vec3, target: Vec3) -> Xform {
    let dir = target - pos;
    Xform {
        pos,
        rot: rustudio_core::math::cf32::mat3_of(rustudio_core::math::cf32::look_g3d([
            dir.x, dir.y, dir.z,
        ])),
    }
}

/// The CFrame type's members, registered by dtmeta's `install_cframe`
/// (`NativeReg`) as an mlua userdata's would be.
impl LCFrame {
    /// The CFrame as a Lua value (`IntoLua`, callable without the trait).
    #[allow(clippy::should_implement_trait)]
    pub fn into_lua(self, lua: &Lua) -> LResult<Value> {
        IntoLua::into_lua(self, lua)
    }

    pub(crate) fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "CFrame");
        f.add_field_method_get("Position", |_, this| Ok(LVector3(this.0.pos)));
        f.add_field_method_get("p", |_, this| Ok(LVector3(this.0.pos)));
        for (name, i) in [("X", 0), ("Y", 1), ("Z", 2), ("x", 0), ("y", 1), ("z", 2)] {
            f.add_field_method_get(name, move |_, this| Ok(this.0.pos[i] as f64));
        }
        f.add_field_method_get("LookVector", |_, this| Ok(LVector3(-this.0.rot.z_axis)));
        f.add_field_method_get("lookVector", |_, this| Ok(LVector3(-this.0.rot.z_axis)));
        f.add_field_method_get("RightVector", |_, this| Ok(LVector3(this.0.rot.x_axis)));
        f.add_field_method_get("UpVector", |_, this| Ok(LVector3(this.0.rot.y_axis)));
        f.add_field_method_get("rightVector", |_, this| Ok(LVector3(this.0.rot.x_axis)));
        f.add_field_method_get("upVector", |_, this| Ok(LVector3(this.0.rot.y_axis)));
        f.add_field_method_get("XVector", |_, this| Ok(LVector3(this.0.rot.x_axis)));
        f.add_field_method_get("YVector", |_, this| Ok(LVector3(this.0.rot.y_axis)));
        f.add_field_method_get("ZVector", |_, this| Ok(LVector3(this.0.rot.z_axis)));
        f.add_field_method_get("Rotation", |_, this| {
            Ok(LCFrame(Xform {
                pos: Vec3::ZERO,
                rot: this.0.rot,
            }))
        });
    }

    pub(crate) fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("Inverse", |_, this, ()| Ok(LCFrame(cf_inv(&this.0))));
        m.add_method("inverse", |_, this, ()| Ok(LCFrame(cf_inv(&this.0))));
        let cf_lerp = |lua: &Lua, args: mlua::MultiValue| -> LResult<LCFrame> {
            use rustudio_core::math::cf32;
            let this = reflected_ud::<LCFrame>(&args, 1, "CoordinateFrame")?;
            let a = reflected_float_arg(lua, &args, 3)? as f32;
            let o = reflected_ud::<LCFrame>(&args, 2, "CoordinateFrame")?;
            let pos = Vec3::new(
                cf32::lerp(this.0.pos.x, o.0.pos.x, a),
                cf32::lerp(this.0.pos.y, o.0.pos.y, a),
                cf32::lerp(this.0.pos.z, o.0.pos.z, a),
            );
            let rot = cf32::mat3_of(cf32::lerp_rotation(
                &cf32::rot_of(&this.0.rot),
                &cf32::rot_of(&o.0.rot),
                a,
            ));
            Ok(LCFrame(Xform { pos, rot }))
        };
        m.add_function("Lerp", cf_lerp);
        m.add_function("lerp", cf_lerp);
        for name in ["ToWorldSpace", "toWorldSpace"] {
            m.add_function(name, move |lua, args: mlua::MultiValue| -> LResult<mlua::MultiValue> {
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let id = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
                let mut out = mlua::MultiValue::new();
                if args.len() <= 1 {
                    out.push_back(LCFrame(cf_mul(&this.0, &id)).into_lua(lua)?);
                    return Ok(out);
                }
                for i in 2..=args.len() {
                    let o = luau_ud::<LCFrame>(&args, i, name, "CFrame")?;
                    out.push_back(LCFrame(cf_mul(&this.0, &o.0)).into_lua(lua)?);
                }
                Ok(out)
            });
        }
        for name in ["ToObjectSpace", "toObjectSpace"] {
            m.add_function(name, move |lua, args: mlua::MultiValue| -> LResult<mlua::MultiValue> {
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let inv = cf_inv(&this.0);
                let id = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
                let mut out = mlua::MultiValue::new();
                if args.len() <= 1 {
                    out.push_back(LCFrame(cf_mul(&inv, &id)).into_lua(lua)?);
                    return Ok(out);
                }
                for i in 2..=args.len() {
                    let o = luau_ud::<LCFrame>(&args, i, name, "CFrame")?;
                    out.push_back(LCFrame(cf_mul(&inv, &o.0)).into_lua(lua)?);
                }
                Ok(out)
            });
        }
        for name in ["PointToWorldSpace", "pointToWorldSpace"] {
            m.add_function(name, move |_, args: mlua::MultiValue| -> LResult<mlua::MultiValue> {
                use rustudio_core::math::cf32;
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let rot = cf32::rot_of(&this.0.rot);
                let mut out = mlua::MultiValue::new();
                if args.len() <= 1 {
                    out.push_back(LVector3(this.0.pos).into_value());
                    return Ok(out);
                }
                for i in 2..=args.len() {
                    let v = luau_ud::<LVector3>(&args, i, name, "Vector3")?.0;
                    let rv = cf32::mat_vec(&rot, [v.x, v.y, v.z]);
                    out.push_back(LVector3(Vec3::new(rv[0] + this.0.pos.x, rv[1] + this.0.pos.y, rv[2] + this.0.pos.z)).into_value());
                }
                Ok(out)
            });
        }
        for name in ["PointToObjectSpace", "pointToObjectSpace"] {
            m.add_function(name, move |_, args: mlua::MultiValue| -> LResult<mlua::MultiValue> {
                use rustudio_core::math::cf32;
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let rot = cf32::rot_of(&this.0.rot);
                let mut out = mlua::MultiValue::new();
                if args.len() <= 1 {
                    let d = [-this.0.pos.x, -this.0.pos.y, -this.0.pos.z];
                    out.push_back(LVector3(Vec3::from_array(cf32::mat_t_vec(&rot, d))).into_value());
                    return Ok(out);
                }
                for i in 2..=args.len() {
                    let v = luau_ud::<LVector3>(&args, i, name, "Vector3")?.0;
                    let d = [v.x - this.0.pos.x, v.y - this.0.pos.y, v.z - this.0.pos.z];
                    out.push_back(LVector3(Vec3::from_array(cf32::mat_t_vec(&rot, d))).into_value());
                }
                Ok(out)
            });
        }
        for name in ["VectorToWorldSpace", "vectorToWorldSpace"] {
            m.add_function(name, move |_, args: mlua::MultiValue| -> LResult<mlua::MultiValue> {
                use rustudio_core::math::cf32;
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let rot = cf32::rot_of(&this.0.rot);
                let mut out = mlua::MultiValue::new();
                if args.len() <= 1 {
                    out.push_back(LVector3(Vec3::ZERO).into_value());
                    return Ok(out);
                }
                for i in 2..=args.len() {
                    let v = luau_ud::<LVector3>(&args, i, name, "Vector3")?.0;
                    out.push_back(LVector3(Vec3::from_array(cf32::mat_vec(&rot, [v.x, v.y, v.z]))).into_value());
                }
                Ok(out)
            });
        }
        for name in ["VectorToObjectSpace", "vectorToObjectSpace"] {
            m.add_function(name, move |_, args: mlua::MultiValue| -> LResult<mlua::MultiValue> {
                use rustudio_core::math::cf32;
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let rot = cf32::rot_of(&this.0.rot);
                let mut out = mlua::MultiValue::new();
                if args.len() <= 1 {
                    out.push_back(LVector3(Vec3::ZERO).into_value());
                    return Ok(out);
                }
                for i in 2..=args.len() {
                    let v = luau_ud::<LVector3>(&args, i, name, "Vector3")?.0;
                    out.push_back(LVector3(Vec3::from_array(cf32::mat_t_vec(&rot, [v.x, v.y, v.z]))).into_value());
                }
                Ok(out)
            });
        }
        m.add_method("GetComponents", |_, this, ()| {
            Ok(mlua::Variadic::from_iter(components(&this.0)))
        });
        m.add_method("components", |_, this, ()| {
            Ok(mlua::Variadic::from_iter(components(&this.0)))
        });
        m.add_method("ToEulerAnglesXYZ", |_, this, ()| {
            let (x, y, z) = rustudio_core::math::cf32::to_euler("XYZ", &rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((x as f64, y as f64, z as f64))
        });
        m.add_method("toEulerAnglesXYZ", |_, this, ()| {
            let (x, y, z) = rustudio_core::math::cf32::to_euler("XYZ", &rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((x as f64, y as f64, z as f64))
        });
        m.add_method("ToOrientation", |_, this, ()| {
            let (x, y, z) = rustudio_core::math::cf32::to_euler("YXZ", &rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((x as f64, y as f64, z as f64))
        });
        m.add_method("toOrientation", |_, this, ()| {
            let (x, y, z) = rustudio_core::math::cf32::to_euler("YXZ", &rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((x as f64, y as f64, z as f64))
        });
        m.add_method("ToEulerAnglesYXZ", |_, this, ()| {
            let (x, y, z) = rustudio_core::math::cf32::to_euler("YXZ", &rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((x as f64, y as f64, z as f64))
        });
        m.add_method("toEulerAnglesYXZ", |_, this, ()| {
            let (x, y, z) = rustudio_core::math::cf32::to_euler("YXZ", &rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((x as f64, y as f64, z as f64))
        });
        for name in ["ToEulerAngles", "toEulerAngles"] {
            m.add_function(name, move |_, args: mlua::MultiValue| {
                let this = luau_ud::<LCFrame>(&args, 1, name, "CFrame")?;
                let order = rotation_order(args.get(1))?;
                let (x, y, z) = rustudio_core::math::cf32::to_euler(order, &rustudio_core::math::cf32::rot_of(&this.0.rot));
                Ok((x as f64, y as f64, z as f64))
            });
        }
        m.add_method("ToAxisAngle", |_, this, ()| {
            let (axis, angle) = rustudio_core::math::cf32::to_axis_angle(&rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((LVector3(Vec3::from_array(axis)), angle as f64))
        });
        m.add_method("toAxisAngle", |_, this, ()| {
            let (axis, angle) = rustudio_core::math::cf32::to_axis_angle(&rustudio_core::math::cf32::rot_of(&this.0.rot));
            Ok((LVector3(Vec3::from_array(axis)), angle as f64))
        });
        m.add_method("Orthonormalize", |_, this, ()| {
            use rustudio_core::math::cf32;
            let rot = cf32::mat3_of(cf32::orthonormalize(&cf32::rot_of(&this.0.rot)));
            Ok(LCFrame(Xform { pos: this.0.pos, rot }))
        });
        m.add_function("AngleBetween", |_, args: mlua::MultiValue| {
            use rustudio_core::math::cf32;
            let count = args.len();
            if count != 2 {
                return Err(rt_err(format!(
                    "Invalid number of arguments. CFrame:AngleBetween expected 2, got {count}."
                )));
            }
            let a = match args.front().and_then(ud::<LCFrame>) {
                Some(cf) => cf,
                None => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #1 to 'AngleBetween' (CFrame expected, got {})",
                        crate::cmeta::type_name(args.front().unwrap())
                    )));
                }
            };
            let b = match args.get(1).and_then(ud::<LCFrame>) {
                Some(cf) => cf,
                None => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #2 (CFrame expected, got {})",
                        crate::cmeta::type_name(args.get(1).unwrap())
                    )));
                }
            };
            Ok(cf32::angle_between(&cf32::rot_of(&a.0.rot), &cf32::rot_of(&b.0.rot)))
        });
        m.add_function("FuzzyEq", |lua, args: mlua::MultiValue| {
            use rustudio_core::math::cf32;
            let count = args.len();
            if count < 2 {
                return Err(rt_err(format!(
                    "Invalid number of arguments: {count}, CFrame.FuzzyEq expects 2 or 3."
                )));
            }
            let a = match args.front().and_then(ud::<LCFrame>) {
                Some(cf) => cf,
                None => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #1 to 'FuzzyEq' (CFrame expected, got {})",
                        crate::cmeta::type_name(args.front().unwrap())
                    )));
                }
            };
            let b = match args.get(1).and_then(ud::<LCFrame>) {
                Some(cf) => cf,
                None => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #2 (CFrame expected, got {})",
                        crate::cmeta::type_name(args.get(1).unwrap())
                    )));
                }
            };
            let eps = match args.get(2) {
                None => 1e-5f32,
                Some(v) => match lua.coerce_number(v.clone())? {
                    Some(n) => n as f32,
                    None => {
                        return Err(crate::cmeta::located(format!(
                            "invalid argument #3 (number expected, got {})",
                            crate::cmeta::type_name(v)
                        )));
                    }
                },
            };
            if eps.abs() > 0.1 {
                return Err(rt_err(
                    "The eps value provided to FuzzyEq should be a small positive value <= 0.1",
                ));
            }
            Ok(cf32::fuzzy_eq_position(a.0.pos, b.0.pos, eps)
                && cf32::fuzzy_eq_rotation(&a.0.rot, &b.0.rot, eps))
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let c = components(&this.0);
            Ok(c.iter()
                .map(|v| {
                    let f = *v as f32;
                    if f.is_nan() { "NAN".to_string() } else { g9(f) }
                })
                .collect::<Vec<_>>()
                .join(", "))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LCFrame| Ok(this.0 == o.0));
        m.add_meta_function(MetaMethod::Mul, |lua, args: mlua::MultiValue| {
            let a = match args.front() {
                Some(v) => ud::<LCFrame>(v).ok_or_else(|| {
                    crate::cmeta::located(format!(
                        "invalid argument #1 (CFrame expected, got {})",
                        crate::cmeta::type_name(v)
                    ))
                })?,
                None => return Err(crate::cmeta::located("missing argument #1 (CFrame expected)")),
            };
            let Some(b) = args.get(1) else {
                return Err(crate::cmeta::located("missing argument #2 (Vector3 expected)"));
            };
            if let Some(o) = ud::<LCFrame>(b) {
                return LCFrame(cf_mul(&a.0, &o.0)).into_lua_value(lua);
            }
            if let Some(v) = ud::<LVector3>(b) {
                return LVector3(a.0.pos + a.0.rot * v.0).into_lua_value(lua);
            }
            Err(crate::cmeta::located(format!(
                "invalid argument #2 (Vector3 expected, got {})",
                crate::cmeta::type_name(b)
            )))
        });
        m.add_meta_function(MetaMethod::Add, |_, (a, v): (LCFrame, LVector3)| {
            Ok(LCFrame(Xform {
                pos: a.0.pos + v.0,
                rot: a.0.rot,
            }))
        });
        m.add_meta_function(MetaMethod::Sub, |_, (a, v): (LCFrame, LVector3)| {
            Ok(LCFrame(Xform {
                pos: a.0.pos - v.0,
                rot: a.0.rot,
            }))
        });
    }
}

trait IntoLuaValue {
    fn into_lua_value(self, lua: &Lua) -> LResult<Value>;
}

impl<T: UserData + 'static> IntoLuaValue for T {
    fn into_lua_value(self, lua: &Lua) -> LResult<Value> {
        Ok(Value::UserData(lua.create_userdata(self)?))
    }
}

impl IntoLuaValue for LCFrame {
    fn into_lua_value(self, lua: &Lua) -> LResult<Value> {
        self.into_lua(lua)
    }
}

impl IntoLuaValue for LVector3 {
    fn into_lua_value(self, _: &Lua) -> LResult<Value> {
        Ok(self.into_value())
    }
}

fn components(x: &Xform) -> Vec<f64> {
    let r = &x.rot;
    vec![
        x.pos.x, x.pos.y, x.pos.z, r.x_axis.x, r.y_axis.x, r.z_axis.x, r.x_axis.y, r.y_axis.y,
        r.z_axis.y, r.x_axis.z, r.y_axis.z, r.z_axis.z,
    ]
    .into_iter()
    .map(|f| f as f64)
    .collect()
}

// ------------------------------------------------------------------ Color3

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LColor3(pub [f32; 3]);

impl FromLua for LColor3 {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LColor3>(&v)
            .ok_or_else(|| rt_err(format!("Color3 expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(c) = color3_at(lua.state(), idx) {
                return Ok(c);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

pub(crate) fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h * 6.0;
    let sector = h.floor();
    if sector < 0.0 {
        return [0.0; 3];
    }
    // HSV inputs can be outside [0, 1]. Studio uses the final sector for
    // hue >= 1 and extrapolates its interpolation past the sector boundary.
    let sector = sector.min(5.0);
    let f = h - sector;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match sector as i32 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

pub(crate) fn rgb_to_hsv(c: [f32; 3]) -> (f32, f32, f32) {
    // G3D Foley-and-van-Dam HSV in float32 (credit: roblox-engine-emulator),
    // preserving C++ std::max/std::min NaN propagation.
    let cmax = |a: f32, b: f32| if a < b { b } else { a };
    let cmin = |a: f32, b: f32| if b < a { b } else { a };
    let v = cmax(cmax(c[0], c[1]), c[2]);
    if v == 0.0 {
        return (0.0, 0.0, v);
    }
    let x = cmin(cmin(c[0], c[1]), c[2]);
    let s = (v - x) / v;
    if s == 0.0 {
        return (0.0, s, v);
    }
    let d = v - x;
    let (rn, gn, bn) = ((v - c[0]) / d, (v - c[1]) / d, (v - c[2]) / d);
    let h = if c[0] == v {
        if c[1] == x { 5.0 + bn } else { 1.0 - gn }
    } else if c[1] == v {
        if c[2] == x { 1.0 + rn } else { 3.0 - bn }
    } else if c[0] == x {
        3.0 + gn
    } else {
        5.0 - rn
    };
    (h / 6.0, s, v)
}

/// WCAG relative luminance of an sRGB colour, in f32 as the engine computes
/// it: each channel clamped to 0..1, linearised (c ≤ 0.04045: c / 12.92,
/// else ((c + 0.055) / 1.055)^2.4), then 0.2126 R + 0.7152 G + 0.0722 B
/// [verified: RobloxPlayer 0.747 @0x1030a0966, constants at
/// 0x10652c758..0x10652c794].
fn relative_luminance(c: [f32; 3]) -> f32 {
    let lin = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    lin(c[0]) * 0.2126 + lin(c[1]) * 0.7152 + lin(c[2]) * 0.0722
}

/// (lighter + 0.05) / (darker + 0.05) [verified: RobloxPlayer 0.747
/// @0x1030a0a88].
fn contrast_ratio(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The candidate with the highest contrast against `base`; the first wins a
/// tie, and with no candidates the choice is black or white (black first)
/// [verified: RobloxPlayer 0.747 @0x1030a0ad2; defaults @0x1030a0be6:
/// Color3 black (zeroed) and white (1, 1, 1)].
fn contrasting_color(base: [f32; 3], candidates: &[LColor3]) -> LColor3 {
    let defaults = [LColor3([0.0; 3]), LColor3([1.0; 3])];
    let list = if candidates.is_empty() { &defaults[..] } else { candidates };
    let mut best = list[0];
    let mut best_ratio = contrast_ratio(base, best.0);
    for c in &list[1..] {
        let r = contrast_ratio(base, c.0);
        if r > best_ratio {
            best = *c;
            best_ratio = r;
        }
    }
    best
}

/// Color3:GetContrastRatio / GetContrastingColor exist behind
/// FFlagColor3ContrastMethods: off in the player's compiled-in defaults
/// (byte 0 at 0x1073cc358), true in Roblox's served client flags
/// (PCDesktopClient); with it off both raise "Color3:<name> is not yet
/// enabled" [verified: RobloxPlayer 0.747 @0x1014a7b22 / @0x1014a7b7e].
/// (A place-filtered value is not looked up: no place id here.)
fn contrast_methods_enabled(name: &str) -> LResult<()> {
    let on = rustudio_core::client_flags::current()
        .and_then(|f| f.flag("Color3ContrastMethods", 0))
        .unwrap_or_else(|| {
            rustudio_core::engine_flags::engine_variable("Color3ContrastMethods")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        });
    if on { Ok(()) } else { Err(rt_err(format!("Color3:{name} is not yet enabled"))) }
}

impl UserData for LColor3 {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(COLOR3_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Color3");
        for (name, i) in [("R", 0), ("G", 1), ("B", 2), ("r", 0), ("g", 1), ("b", 2)] {
            f.add_field_method_get(name, move |_, this| Ok(this.0[i] as f64));
        }
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        let c3_lerp = |lua: &Lua, args: mlua::MultiValue| -> LResult<LColor3> {
            let this = match args.front() {
                None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
                Some(v) => ud::<LColor3>(v).ok_or_else(|| {
                    rt_err(format!("Unable to cast {} to Color3", reflected_cast_name(v)))
                })?,
            };
            let alpha = match args.get(2) {
                None | Some(Value::Nil) => return Err(rt_err("Argument 3 missing or nil")),
                Some(Value::Boolean(b)) => if *b { 1.0f32 } else { 0.0f32 },
                Some(v) => match lua.coerce_number(v.clone())? {
                    Some(n) => n as f32,
                    None => {
                        return Err(rt_err(format!(
                            "Unable to cast {} to float",
                            reflected_cast_name(v)
                        )));
                    }
                },
            };
            let goal = match args.get(1) {
                None | Some(Value::Nil) => return Err(rt_err("Argument 2 missing or nil")),
                Some(v) => ud::<LColor3>(v).ok_or_else(|| {
                    rt_err(format!("Unable to cast {} to Color3", reflected_cast_name(v)))
                })?,
            };
            Ok(LColor3(
                [0, 1, 2].map(|i| this.0[i] + (goal.0[i] - this.0[i]) * alpha),
            ))
        };
        m.add_function("Lerp", c3_lerp);
        m.add_function("lerp", c3_lerp);
        m.add_method("ToHSV", |_, this, ()| {
            let (h, s, v) = rgb_to_hsv(this.0);
            Ok((h as f64, s as f64, v as f64))
        });
        m.add_method("ToHex", |_, this, ()| {
            if !this.0.iter().all(|v| v.is_finite()) {
                return Err(rt_err("Unable to convert color to valid hex code"));
            }
            let c = this.0.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            // Lower case, as Studio's (0.747: MainBackground:ToHex() "191a1f").
            Ok(format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
        });
        m.add_method("GetContrastRatio", |_, this, o: LColor3| {
            contrast_methods_enabled("GetContrastRatio")?;
            Ok(contrast_ratio(this.0, o.0) as f64)
        });
        m.add_method("GetContrastingColor", |_, this, candidates: mlua::Variadic<LColor3>| {
            contrast_methods_enabled("GetContrastingColor")?;
            Ok(contrasting_color(this.0, &candidates))
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!(
                "{}, {}, {}",
                g6(this.0[0]),
                g6(this.0[1]),
                g6(this.0[2])
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LColor3| Ok(this.0 == o.0));
    }
}

// -------------------------------------------------------------- BrickColor

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LBrickColor(pub BrickColor);

impl FromLua for LBrickColor {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LBrickColor>(&v)
            .ok_or_else(|| rt_err(format!("BrickColor expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(b) = brickcolor_at(lua.state(), idx) {
                return Ok(b);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

/// Roblox's 128-entry `BrickColor.palette(0..127)` table.
const BRICK_COLOR_PALETTE: &[u16] = &[
    141, 301, 107, 26, 1012, 303, 1011, 304, 28, 1018, 302, 305, 306, 307, 308, 1021, 309, 310,
    1019, 135, 102, 23, 1010, 312, 313, 37, 1022, 1020, 1027, 311, 315, 1023, 1031, 316, 151, 317,
    318, 319, 1024, 314, 1013, 1006, 321, 322, 104, 1008, 119, 323, 324, 325, 320, 11, 1026, 1016,
    1032, 1015, 327, 1005, 1009, 29, 328, 1028, 208, 45, 329, 330, 331, 1004, 21, 332, 333, 24,
    334, 226, 1029, 335, 336, 342, 343, 338, 1007, 339, 133, 106, 340, 341, 1001, 1, 9, 1025, 337,
    344, 345, 1014, 105, 346, 347, 348, 349, 1030, 125, 101, 350, 192, 351, 352, 353, 354, 1002, 5,
    18, 217, 355, 356, 153, 357, 358, 359, 360, 38, 361, 362, 199, 194, 363, 364, 365, 1003,
];

/// Nearest BrickColor to float32 0..1 RGB components using Roblox's float32 L1
/// distance with `1.0f32 / 255.0` scaling and lowest number winning ties
/// (credit: roblox-engine-emulator).
pub fn nearest_brick_f32(rgb: [f32; 3]) -> BrickColor {
    let unit = 1.0f32 / 255.0;
    let mut best_dist = f32::INFINITY;
    let mut best = BrickColor::from_number(194).expect("medium stone grey");
    for n in 1..=1032u16 {
        if let Some(b) = BrickColor::from_number(n) {
            let c = b.to_color3uint8();
            let dist = (rgb[0] - f32::from(c.r) * unit).abs()
                + (rgb[1] - f32::from(c.g) * unit).abs()
                + (rgb[2] - f32::from(c.b) * unit).abs();
            if dist < best_dist {
                best_dist = dist;
                best = b;
            }
        }
    }
    best
}

/// The BrickColor closest to an RGB colour (how Roblox derives BrickColor from Color).
pub fn nearest_brick(rgb: [u8; 3]) -> BrickColor {
    // Part.BrickColor from Color3uint8: exact integer byte L1 distance in number order
    // (credit: roblox-engine-emulator).
    let (r, g, b) = (i32::from(rgb[0]), i32::from(rgb[1]), i32::from(rgb[2]));
    let mut best_dist = i32::MAX;
    let mut best = BrickColor::from_number(194).expect("medium stone grey");
    for n in 1..=1032u16 {
        if let Some(cand) = BrickColor::from_number(n) {
            let c = cand.to_color3uint8();
            let dist = (r - i32::from(c.r)).abs() + (g - i32::from(c.g)).abs() + (b - i32::from(c.b)).abs();
            if dist < best_dist {
                best_dist = dist;
                best = cand;
            }
        }
    }
    best
}

impl UserData for LBrickColor {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(BRICKCOLOR_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "BrickColor");
        f.add_field_method_get("Name", |_, this| Ok(this.0.to_string()));
        f.add_field_method_get("name", |_, this| Ok(this.0.to_string()));
        f.add_field_method_get("Number", |_, this| Ok(this.0 as u16 as f64));
        f.add_field_method_get("number", |_, this| Ok(this.0 as u16 as f64));
        f.add_field_method_get("Color", |_, this| {
            let c = this.0.to_color3uint8();
            let unit = 1.0f32 / 255.0;
            Ok(LColor3([
                f32::from(c.r) * unit,
                f32::from(c.g) * unit,
                f32::from(c.b) * unit,
            ]))
        });
        for (name, i) in [("r", 0), ("g", 1), ("b", 2)] {
            f.add_field_method_get(name, move |_, this| {
                let c = this.0.to_color3uint8();
                let unit = 1.0f32 / 255.0;
                Ok((f32::from([c.r, c.g, c.b][i]) * unit) as f64)
            });
        }
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(this.0.to_string()));
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LBrickColor| Ok(this.0 == o.0));
    }
}

// ------------------------------------------------------------- UDim, UDim2

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LUDim {
    pub scale: f32,
    pub offset: i32,
}

impl FromLua for LUDim {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LUDim>(&v)
            .ok_or_else(|| rt_err(format!("UDim expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(u) = udim_at(lua.state(), idx) {
                return Ok(u);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

impl UserData for LUDim {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(UDIM_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "UDim");
        f.add_field_method_get("Scale", |_, this| Ok(this.scale as f64));
        f.add_field_method_get("Offset", |_, this| Ok(this.offset as f64));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("{}, {}", g9(this.scale), this.offset))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LUDim| Ok(*this == o));
        m.add_meta_function(MetaMethod::Add, |_, (a, b): (LUDim, LUDim)| {
            Ok(LUDim {
                scale: a.scale + b.scale,
                offset: a.offset + b.offset,
            })
        });
        m.add_meta_function(MetaMethod::Sub, |_, (a, b): (LUDim, LUDim)| {
            Ok(LUDim {
                scale: a.scale - b.scale,
                offset: a.offset - b.offset,
            })
        });
        m.add_meta_method(MetaMethod::Unm, |_, this, ()| {
            Ok(LUDim { scale: -this.scale, offset: this.offset.wrapping_neg() })
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LUDim2 {
    pub x: LUDim,
    pub y: LUDim,
}

impl FromLua for LUDim2 {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LUDim2>(&v)
            .ok_or_else(|| rt_err(format!("UDim2 expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(u) = udim2_at(lua.state(), idx) {
                return Ok(u);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

impl UserData for LUDim2 {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(UDIM2_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "UDim2");
        f.add_field_method_get("X", |_, this| Ok(this.x));
        f.add_field_method_get("Y", |_, this| Ok(this.y));
        f.add_field_method_get("Width", |_, this| Ok(this.x));
        f.add_field_method_get("Height", |_, this| Ok(this.y));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        let do_lerp = |lua: &Lua, args: mlua::MultiValue| -> LResult<LUDim2> {
            let this = reflected_ud::<LUDim2>(&args, 1, "UDim2")?;
            let a = reflected_float_arg(lua, &args, 3)? as f32;
            let o = reflected_ud::<LUDim2>(&args, 2, "UDim2")?;
            let l = |p: LUDim, q: LUDim| LUDim {
                scale: p.scale + (q.scale - p.scale) * a,
                offset: (p.offset as f32 + (q.offset - p.offset) as f32 * a).round() as i32,
            };
            Ok(LUDim2 {
                x: l(this.x, o.x),
                y: l(this.y, o.y),
            })
        };
        m.add_function("Lerp", do_lerp);
        m.add_function("lerp", do_lerp);
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!(
                "{{{}, {}}}, {{{}, {}}}",
                g9(this.x.scale),
                this.x.offset,
                g9(this.y.scale),
                this.y.offset
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LUDim2| Ok(*this == o));
        m.add_meta_function(MetaMethod::Add, |_, (a, b): (LUDim2, LUDim2)| {
            Ok(LUDim2 {
                x: LUDim {
                    scale: a.x.scale + b.x.scale,
                    offset: a.x.offset + b.x.offset,
                },
                y: LUDim {
                    scale: a.y.scale + b.y.scale,
                    offset: a.y.offset + b.y.offset,
                },
            })
        });
        m.add_meta_function(MetaMethod::Sub, |_, (a, b): (LUDim2, LUDim2)| {
            Ok(LUDim2 {
                x: LUDim {
                    scale: a.x.scale - b.x.scale,
                    offset: a.x.offset - b.x.offset,
                },
                y: LUDim {
                    scale: a.y.scale - b.y.scale,
                    offset: a.y.offset - b.y.offset,
                },
            })
        });
        m.add_meta_method(MetaMethod::Unm, |_, this, ()| {
            let neg = |u: LUDim| LUDim { scale: -u.scale, offset: u.offset.wrapping_neg() };
            Ok(LUDim2 { x: neg(this.x), y: neg(this.y) })
        });
    }
}

// -------------------------------------------------------------------- Enum

#[derive(Debug, Clone, PartialEq)]
pub struct LEnumItem {
    pub enum_type: String,
    pub name: String,
    pub value: u32,
}

impl FromLua for LEnumItem {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LEnumItem>(&v)
            .ok_or_else(|| rt_err(format!("EnumItem expected, got {}", crate::cmeta::type_name(&v))))
    }
}

impl LEnumItem {
    /// An enum only api-dump.json knows (missing from the reflection
    /// database): its items.
    fn dump_items(enum_type: &str) -> Option<&'static Vec<(String, u32)>> {
        rustudio_core::api::get()?.enums.get(enum_type)
    }

    /// Whether `Enum.<name>` exists (reflection database or API dump).
    pub fn enum_exists(name: &str) -> bool {
        doc::db().enums.contains_key(name) || Self::dump_items(name).is_some()
    }

    /// Whether a script sees `Enum.<name>`: Studio's API dump when loaded
    /// (the reflection database is another version).
    pub fn script_enum_exists(name: &str) -> bool {
        match rustudio_core::api::get() {
            Some(api) => api.enums.contains_key(name),
            None => Self::enum_exists(name),
        }
    }

    /// All items of an enum, sorted by value (reflection database merged with
    /// any newer items from `api-dump.json`, e.g. `Enum.AssetType.SpawnEffect`).
    pub fn items(enum_type: &str) -> Option<Vec<(String, u32)>> {
        let mut v: Vec<(String, u32)> = match doc::db().enums.get(enum_type) {
            Some(e) => {
                let mut list: Vec<(String, u32)> =
                    e.items.iter().map(|(k, v)| (k.to_string(), *v)).collect();
                if let Some(dump) = Self::dump_items(enum_type) {
                    for (n, val) in dump {
                        if !list.iter().any(|(en, _)| en == n) {
                            list.push((n.clone(), *val));
                        }
                    }
                }
                list
            }
            None => Self::dump_items(enum_type)?.clone(),
        };
        v.sort_by_key(|(_, v)| *v);
        Some(v)
    }

    pub fn from_value(enum_type: &str, value: u32) -> Option<Self> {
        let name = doc::enum_item_name(enum_type, value)?;
        Some(Self { enum_type: enum_type.to_string(), name, value })
    }

    pub fn from_name(enum_type: &str, name: &str) -> Option<Self> {
        let name = if enum_type == "FluidForces" && name == "Enabled" {
            "Experimental"
        } else {
            name
        };
        let (name, value) = doc::enum_item_by_name(enum_type, name)?;
        Some(Self { enum_type: enum_type.to_string(), name: name.to_string(), value })
    }
}

// Enum, Enums and EnumItem metamethods are C functions as in Studio
// (crates/rustudio-engine/src/cmeta.rs; RE-BRIDGE.md 5): reads check self then the key, writes the
// key then self, and every write fails. Methods (GetEnums, GetEnumItems,
// FromName, FromValue, IsA) are new named C functions on every read.
const ITEM_INDEX: crate::cmeta::Spec = crate::cmeta::Spec { self_types: &[c"EnumItem"], key_first: false };
const ITEM_NEWINDEX: crate::cmeta::Spec = crate::cmeta::Spec { self_types: &[c"EnumItem"], key_first: true };
const ENUM_INDEX: crate::cmeta::Spec = crate::cmeta::Spec { self_types: &[c"Enum"], key_first: false };
const ENUM_NEWINDEX: crate::cmeta::Spec = crate::cmeta::Spec { self_types: &[c"Enum"], key_first: true };
const ENUMS: crate::cmeta::Spec = crate::cmeta::Spec { self_types: &[c"Enums"], key_first: true };

/// A metamethod (index or newindex) of an Enum type, cached per VM.
fn enum_meta(
    lua: &Lua,
    key: &str,
    spec: &'static crate::cmeta::Spec,
    f: impl Fn(&Lua, mlua::AnyUserData, String) -> LResult<Value> + mlua::MaybeSend + 'static,
) -> LResult<mlua::Function> {
    crate::cmeta::cached(lua, key, |lua| {
        let inner = lua.create_function(move |lua, (this, key, _): (mlua::AnyUserData, String, Value)| {
            f(lua, this, key)
        })?;
        crate::cmeta::wrap_meta(lua, inner, false, spec)
    })
}

/// A method of an Enum type: a named C function whose self must be
/// `self_type`; `f` gets the call's arguments after self.
fn enum_method<T: 'static + Clone>(
    lua: &Lua,
    name: &str,
    self_type: &str,
    f: impl Fn(&Lua, T, mlua::MultiValue) -> LResult<Value> + mlua::MaybeSend + 'static,
) -> LResult<Value> {
    let check = lua.create_function(move |lua, mut args: mlua::MultiValue| {
        let this = match args.pop_front() {
            Some(Value::UserData(u)) => u.borrow::<T>()?.clone(),
            _ => return Err(rt_err("invalid self")),
        };
        Ok((true, f(lua, this, args)?))
    })?;
    Ok(Value::Function(crate::cmeta::method(lua, name, Some(check), None, Some(self_type))?))
}

impl UserData for LEnumItem {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "EnumItem");
        f.add_meta_field_with("__index", |lua| {
            enum_meta(lua, "rs_enumitem_index", &ITEM_INDEX, |lua, this, key| {
                let this = this.borrow::<LEnumItem>()?.clone();
                Ok(match key.as_str() {
                    "Name" => Value::String(lua.create_string(&this.name)?),
                    "Value" => Value::Number(this.value as f64),
                    "EnumType" => enum_type_value(lua, &this.enum_type)?,
                    "IsA" => enum_method(lua, "IsA", "EnumItem", |_, this: LEnumItem, args| {
                        Ok(Value::Boolean(matches!(
                            args.front(),
                            Some(Value::String(s)) if s.to_str().is_ok_and(|s| *s == this.enum_type)
                        )))
                    })?,
                    _ => {
                        return Err(rt_err(format!(
                            "{key} is not a valid member of \"Enum.{}.{}\"",
                            this.enum_type, this.name
                        )))
                    }
                })
            })
        });
        f.add_meta_field_with("__newindex", |lua| {
            enum_meta(lua, "rs_enumitem_newindex", &ITEM_NEWINDEX, |_, _, key| {
                Err(rt_err(format!("{key} is not a valid member of EnumItem")))
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("Enum.{}.{}", this.enum_type, this.name))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LEnumItem| {
            Ok(this.enum_type == o.enum_type && this.value == o.value)
        });
    }
}

/// `Enum.Material` and friends.
#[derive(Debug, Clone, PartialEq)]
pub struct LEnum(pub String);

impl UserData for LEnum {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Enum");
        f.add_meta_field_with("__index", |lua| {
            enum_meta(lua, "rs_enum_index", &ENUM_INDEX, |lua, this, key| {
                let this = this.borrow::<LEnum>()?.clone();
                LEnum::index(lua, &this, key)
            })
        });
        f.add_meta_field_with("__newindex", |lua| {
            enum_meta(lua, "rs_enum_newindex", &ENUM_NEWINDEX, |_, this, key| {
                let this = this.borrow::<LEnum>()?.clone();
                Err(rt_err(format!("{key} is not a valid member of \"Enum.{}\"", this.0)))
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(this.0.clone()));
    }
}

impl LEnum {
    fn index(lua: &Lua, this: &LEnum, key: String) -> mlua::Result<Value> {
        let key = key.split('\0').next().unwrap_or(&key);
        if let Some(item) = LEnumItem::from_name(&this.0, key) {
            return enum_value(lua, item);
        }
        match key {
            "GetEnumItems" => enum_method(lua, "GetEnumItems", "Enum", |lua, this: LEnum, _| {
                let items = LEnumItem::items(&this.0).ok_or_else(|| rt_err("unknown enum"))?;
                let t = lua.create_table_with_capacity(items.len(), 0)?;
                for (i, (k, v)) in items.into_iter().enumerate() {
                    // The same objects as Enum.X.Y (an admin script keys a table by
                    // GetEnumItems' items, then looks up
                    // Enum.DataStoreRequestType.SetIncrementAsync).
                    t.raw_set(i + 1, enum_value(lua, LEnumItem { enum_type: this.0.clone(), name: k, value: v })?)?;
                }
                Ok(Value::Table(t))
            }),
            // A missing name or value is nil.
            "FromName" => enum_method(lua, "FromName", "Enum", |lua, this: LEnum, args| {
                match args.front() {
                    Some(Value::String(s)) => match LEnumItem::from_name(&this.0, &s.to_str()?) {
                        Some(item) => enum_value(lua, item),
                        None => Ok(Value::Nil),
                    },
                    _ => Ok(Value::Nil),
                }
            }),
            "FromValue" => enum_method(lua, "FromValue", "Enum", |lua, this: LEnum, args| {
                let v = match args.front() {
                    Some(Value::Integer(n)) => *n as f64,
                    Some(Value::Number(n)) => *n,
                    _ => return Ok(Value::Nil),
                };
                if v < 0.0 || v.fract() != 0.0 || v > u32::MAX as f64 {
                    return Ok(Value::Nil);
                }
                match LEnumItem::from_value(&this.0, v as u32) {
                    Some(item) => enum_value(lua, item),
                    None => Ok(Value::Nil),
                }
            }),
            _ => Err(rt_err(format!("{key} is not a valid member of \"Enum.{}\"", this.0))),
        }
    }
}

/// The one Lua object for `Enum.<name>` (`Enum.Material == Enum.Material`).
pub fn enum_type_value(lua: &Lua, name: &str) -> LResult<Value> {
    let cache: Table = match lua.named_registry_value::<Option<Table>>("rs_enum_types")? {
        Some(t) => t,
        None => {
            let t = lua.create_table()?;
            lua.set_named_registry_value("rs_enum_types", t.clone())?;
            t
        }
    };
    if let Value::UserData(u) = cache.raw_get::<Value>(name)? {
        return Ok(Value::UserData(u));
    }
    let u = lua.create_userdata(LEnum(name.to_string()))?;
    cache.raw_set(name, u.clone())?;
    Ok(Value::UserData(u))
}

/// Every enum a script sees (`Enum:GetEnums()`), sorted: Studio's own API
/// dump (app/api-dump.json, 0.744: 652), else the reflection database.
pub fn enum_names() -> Vec<String> {
    let mut v: Vec<String> = match rustudio_core::api::get() {
        Some(api) => api.enums.keys().cloned().collect(),
        None => doc::db().enums.keys().map(|k| k.to_string()).collect(),
    };
    v.sort();
    v.dedup();
    v
}

/// The global `Enum` (typeof "Enums", tostring "Enums").
#[derive(Debug, Clone)]
pub struct LEnums;

impl UserData for LEnums {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Enums");
        f.add_meta_field_with("__index", |lua| {
            enum_meta(lua, "rs_enums_index", &ENUMS, |lua, _, key| {
                let key = key.split('\0').next().unwrap_or(&key);
                if LEnumItem::script_enum_exists(key) {
                    return enum_type_value(lua, key);
                }
                if key == "GetEnums" {
                    return enum_method(lua, "GetEnums", "Enums", |lua, _: LEnums, _| {
                        let names = enum_names();
                        let t = lua.create_table_with_capacity(names.len(), 0)?;
                        for (i, n) in names.iter().enumerate() {
                            t.raw_set(i + 1, enum_type_value(lua, n)?)?;
                        }
                        Ok(Value::Table(t))
                    });
                }
                Err(rt_err(format!("{key} is not a valid member of \"Enum\"")))
            })
        });
        f.add_meta_field_with("__newindex", |lua| {
            enum_meta(lua, "rs_enums_newindex", &ENUMS, |_, _, key| {
                Err(rt_err(format!("{key} is not a valid member of \"Enum\"")))
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, _, ()| Ok("Enums"));
    }
}

// ----------------------------------------------------------- constructors

fn f(v: &Value) -> f32 {
    num(v).unwrap_or(0.0) as f32
}

/// Installs Vector3, Vector2, CFrame, Color3, BrickColor, UDim, UDim2 and
/// Enum into `globals`.
pub fn install(lua: &Lua, g: &Table) -> LResult<()> {
    crate::dtmeta::install_cframe(lua)?;
    crate::dtmeta::install_inline_datatypes(lua)?;
    install_font(lua, g)?;
    crate::sharedtable::install(lua, g)?;
    install_vector3(lua)?;
    // Vector3
    let v3 = lua.create_table()?;
    v3.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            Ok(LVector3(Vec3::new(
                a.first().map(f).unwrap_or(0.0),
                a.get(1).map(f).unwrap_or(0.0),
                a.get(2).map(f).unwrap_or(0.0),
            )))
        })?,
    )?;
    v3.set("zero", LVector3(Vec3::ZERO))?;
    v3.set("one", LVector3(Vec3::ONE))?;
    v3.set("xAxis", LVector3(Vec3::X))?;
    v3.set("yAxis", LVector3(Vec3::Y))?;
    v3.set("zAxis", LVector3(Vec3::Z))?;
    let from_normal_id = |_func: &'static str| {
        lua.create_function(move |_, args: mlua::MultiValue| {
            let n = reflected_enum_arg(&args, 1, "NormalId")?;
            Ok(LVector3(match n.name.as_str() {
                "Right" => Vec3::X,
                "Top" => Vec3::Y,
                "Back" => Vec3::Z,
                "Left" => Vec3::NEG_X,
                "Bottom" => Vec3::NEG_Y,
                _ => Vec3::NEG_Z,
            }))
        })
    };
    let from_axis = |_func: &'static str| {
        lua.create_function(move |_, args: mlua::MultiValue| {
            let a = reflected_enum_arg(&args, 1, "Axis")?;
            Ok(LVector3(match a.name.as_str() {
                "Y" => Vec3::Y,
                "Z" => Vec3::Z,
                _ => Vec3::X,
            }))
        })
    };
    v3.set("FromNormalId", from_normal_id("FromNormalId")?)?;
    v3.set("fromNormalId", from_normal_id("fromNormalId")?)?;
    v3.set("FromAxis", from_axis("FromAxis")?)?;
    v3.set("fromAxis", from_axis("fromAxis")?)?;
    v3.set(
        "min",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            if a.is_empty() {
                return Err(rt_err("missing argument #1 to 'min' (Vector3 expected)"));
            }
            let mut acc = ud::<LVector3>(&a[0]).ok_or_else(|| ctor_arg(&a, 0, "Vector3"))?.0;
            for (i, v) in a.iter().enumerate().skip(1) {
                let u = ud::<LVector3>(v).ok_or_else(|| ctor_arg(&a, i, "Vector3"))?.0;
                acc = acc.min(u);
            }
            Ok(LVector3(acc))
        })?,
    )?;
    v3.set(
        "max",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            if a.is_empty() {
                return Err(rt_err("missing argument #1 to 'max' (Vector3 expected)"));
            }
            let mut acc = ud::<LVector3>(&a[0]).ok_or_else(|| ctor_arg(&a, 0, "Vector3"))?.0;
            for (i, v) in a.iter().enumerate().skip(1) {
                let u = ud::<LVector3>(v).ok_or_else(|| ctor_arg(&a, i, "Vector3"))?.0;
                acc = acc.max(u);
            }
            Ok(LVector3(acc))
        })?,
    )?;
    g.set("Vector3", v3)?;

    let v2 = lua.create_table()?;
    v2.set(
        "new",
        lua.create_function(|_, (x, y): (Option<f32>, Option<f32>)| {
            Ok(LVector2(Vec2::new(x.unwrap_or(0.0), y.unwrap_or(0.0))))
        })?,
    )?;
    v2.set("zero", LVector2(Vec2::ZERO))?;
    v2.set("one", LVector2(Vec2::ONE))?;
    v2.set("xAxis", LVector2(Vec2::X))?;
    v2.set("yAxis", LVector2(Vec2::Y))?;
    v2.set(
        "min",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            if a.is_empty() {
                return Err(rt_err("missing argument #1 to 'min' (Vector2 expected)"));
            }
            let mut acc = ud::<LVector2>(&a[0]).ok_or_else(|| ctor_arg(&a, 0, "Vector2"))?.0;
            for (i, v) in a.iter().enumerate().skip(1) {
                let u = ud::<LVector2>(v).ok_or_else(|| ctor_arg(&a, i, "Vector2"))?.0;
                acc = acc.min(u);
            }
            Ok(LVector2(acc))
        })?,
    )?;
    v2.set(
        "max",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            if a.is_empty() {
                return Err(rt_err("missing argument #1 to 'max' (Vector2 expected)"));
            }
            let mut acc = ud::<LVector2>(&a[0]).ok_or_else(|| ctor_arg(&a, 0, "Vector2"))?.0;
            for (i, v) in a.iter().enumerate().skip(1) {
                let u = ud::<LVector2>(v).ok_or_else(|| ctor_arg(&a, i, "Vector2"))?.0;
                acc = acc.max(u);
            }
            Ok(LVector2(acc))
        })?,
    )?;
    g.set("Vector2", v2)?;

    // CFrame
    let cf = lua.create_table()?;
    cf.set(
        "new",
        lua.create_function(|lua, a: mlua::Variadic<Value>| {
            let f = |v: &Value| lua.coerce_number(v.clone()).ok().flatten().unwrap_or(0.0) as f32;
            let id = Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            };
            Ok(LCFrame(match a.len() {
                0 => id,
                1 => Xform {
                    pos: ud::<LVector3>(&a[0]).ok_or_else(|| ctor_arg(&a, 0, "Vector3"))?.0,
                    rot: Mat3::IDENTITY,
                },
                2 => {
                    let p = ud::<LVector3>(&a[0]).ok_or_else(|| ctor_arg(&a, 0, "Vector3"))?.0;
                    let t = ud::<LVector3>(&a[1]).ok_or_else(|| ctor_arg(&a, 1, "Vector3"))?.0;
                    look_at_legacy(p, t)
                }
                3 => Xform {
                    pos: Vec3::new(f(&a[0]), f(&a[1]), f(&a[2])),
                    rot: Mat3::IDENTITY,
                },
                7 => {
                    use rustudio_core::math::cf32;
                    let rot = cf32::mat3_of(cf32::rot_from_quat([
                        f(&a[3]),
                        f(&a[4]),
                        f(&a[5]),
                        f(&a[6]),
                    ]));
                    Xform {
                        pos: Vec3::new(f(&a[0]), f(&a[1]), f(&a[2])),
                        rot,
                    }
                }
                12 => {
                    let c: Vec<f32> = a.iter().map(f).collect();
                    Xform {
                        pos: Vec3::new(c[0], c[1], c[2]),
                        rot: Mat3::from_cols(
                            Vec3::new(c[3], c[6], c[9]),
                            Vec3::new(c[4], c[7], c[10]),
                            Vec3::new(c[5], c[8], c[11]),
                        ),
                    }
                }
                n => return Err(rt_err(format!("Invalid number of arguments: {n}"))),
            }))
        })?,
    )?;
    let angles = lua.create_function(|lua, args: mlua::MultiValue| {
        use rustudio_core::math::cf32;
        let z = reflected_float_arg(lua, &args, 3)? as f32;
        let y = reflected_float_arg(lua, &args, 2)? as f32;
        let x = reflected_float_arg(lua, &args, 1)? as f32;
        Ok(LCFrame(Xform {
            pos: Vec3::ZERO,
            rot: cf32::mat3_of(cf32::from_euler("XYZ", x, y, z)),
        }))
    })?;
    cf.set("Angles", angles.clone())?;
    cf.set("fromEulerAnglesXYZ", angles)?;
    let orient = lua.create_function(|lua, args: mlua::MultiValue| {
        use rustudio_core::math::cf32;
        let z = reflected_float_arg(lua, &args, 3)? as f32;
        let y = reflected_float_arg(lua, &args, 2)? as f32;
        let x = reflected_float_arg(lua, &args, 1)? as f32;
        Ok(LCFrame(Xform {
            pos: Vec3::ZERO,
            rot: cf32::mat3_of(cf32::from_euler("YXZ", x, y, z)),
        }))
    })?;
    cf.set("fromOrientation", orient.clone())?;
    cf.set("fromEulerAnglesYXZ", orient)?;
    cf.set(
        "fromEulerAngles",
        lua.create_function(|lua, args: mlua::MultiValue| {
            use rustudio_core::math::cf32;
            let z = luau_num_arg(lua, &args, 3, "fromEulerAngles")? as f32;
            let y = luau_num_arg(lua, &args, 2, "fromEulerAngles")? as f32;
            let x = luau_num_arg(lua, &args, 1, "fromEulerAngles")? as f32;
            let order = rotation_order(args.get(3))?;
            Ok(LCFrame(Xform {
                pos: Vec3::ZERO,
                rot: cf32::mat3_of(cf32::from_euler(order, x, y, z)),
            }))
        })?,
    )?;
    cf.set(
        "fromMatrix",
        lua.create_function(|_, args: mlua::MultiValue| {
            use rustudio_core::math::cf32;
            let p = luau_ud::<LVector3>(&args, 1, "fromMatrix", "Vector3")?;
            let vx = luau_ud::<LVector3>(&args, 2, "fromMatrix", "Vector3")?;
            let vy = luau_ud::<LVector3>(&args, 3, "fromMatrix", "Vector3")?;
            let vz = if args.len() >= 4 {
                Some(luau_ud::<LVector3>(&args, 4, "fromMatrix", "Vector3")?)
            } else {
                None
            };
            let x = [vx.0.x, vx.0.y, vx.0.z];
            let y = [vy.0.x, vy.0.y, vy.0.z];
            let z = match vz {
                Some(v) => [v.0.x, v.0.y, v.0.z],
                None => {
                    let c = cf32::cross3(x, y);
                    if cf32::dot3(c, c) > 1e-12 {
                        cf32::unit3(c)
                    } else {
                        c
                    }
                }
            };
            Ok(LCFrame(Xform {
                pos: p.0,
                rot: cf32::mat3_of(cf32::from_columns(x, y, z)),
            }))
        })?,
    )?;
    cf.set(
        "lookAlong",
        lua.create_function(|_, args: mlua::MultiValue| {
            use rustudio_core::math::cf32;
            let p = luau_ud::<LVector3>(&args, 1, "lookAlong", "Vector3")?;
            let dir = luau_ud::<LVector3>(&args, 2, "lookAlong", "Vector3")?;
            let u = if args.len() >= 3 {
                luau_ud::<LVector3>(&args, 3, "lookAlong", "Vector3")?.0
            } else {
                Vec3::Y
            };
            Ok(LCFrame(Xform {
                pos: p.0,
                rot: cf32::mat3_of(cf32::look_along(
                    [dir.0.x, dir.0.y, dir.0.z],
                    [u.x, u.y, u.z],
                )),
            }))
        })?,
    )?;
    cf.set(
        "fromAxisAngle",
        lua.create_function(|lua, args: mlua::MultiValue| {
            use rustudio_core::math::cf32;
            let a = reflected_float_arg(lua, &args, 2)? as f32;
            let axis = reflected_ud::<LVector3>(&args, 1, "Vector3")?;
            Ok(LCFrame(Xform {
                pos: Vec3::ZERO,
                rot: cf32::mat3_of(cf32::from_axis_angle([axis.0.x, axis.0.y, axis.0.z], a)),
            }))
        })?,
    )?;
    cf.set(
        "fromRotationBetweenVectors",
        lua.create_function(|_, (from, to): (LVector3, LVector3)| {
            use rustudio_core::math::cf32;
            let rot = cf32::mat3_of(cf32::rotation_between(
                [from.0.x, from.0.y, from.0.z],
                [to.0.x, to.0.y, to.0.z],
            ));
            Ok(LCFrame(Xform { pos: Vec3::ZERO, rot }))
        })?,
    )?;
    cf.set(
        "lookAt",
        lua.create_function(|_, args: mlua::MultiValue| {
            let p = luau_ud::<LVector3>(&args, 1, "lookAt", "Vector3")?;
            let t = luau_ud::<LVector3>(&args, 2, "lookAt", "Vector3")?;
            let u = if args.len() >= 3 {
                luau_ud::<LVector3>(&args, 3, "lookAt", "Vector3")?.0
            } else {
                Vec3::Y
            };
            Ok(LCFrame(look_at(p.0, t.0, u)))
        })?,
    )?;
    cf.set(
        "identity",
        LCFrame(Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        }),
    )?;
    g.set("CFrame", cf)?;

    // Color3
    let c3 = lua.create_table()?;
    c3.set(
        "new",
        lua.create_function(|_, (r, gg, b): (Option<f32>, Option<f32>, Option<f32>)| {
            Ok(LColor3([
                r.unwrap_or(0.0),
                gg.unwrap_or(0.0),
                b.unwrap_or(0.0),
            ]))
        })?,
    )?;
    c3.set(
        "fromRGB",
        lua.create_function(|_, (r, gg, b): (Option<f32>, Option<f32>, Option<f32>)| {
            Ok(LColor3([
                r.unwrap_or(0.0) / 255.0,
                gg.unwrap_or(0.0) / 255.0,
                b.unwrap_or(0.0) / 255.0,
            ]))
        })?,
    )?;
    c3.set(
        "fromHSV",
        lua.create_function(|lua, args: mlua::MultiValue| {
            if args.len() < 3 {
                return Err(rt_err("Color3.fromHSV requires three arguments"));
            }
            let comp = |i: usize| args.get(i).and_then(|v| lua.coerce_number(v.clone()).ok().flatten()).unwrap_or(0.0) as f32;
            Ok(LColor3(hsv_to_rgb(comp(0), comp(1), comp(2))))
        })?,
    )?;
    c3.set(
        "fromHex",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let hex = match args.front() {
                None => return Err(rt_err("Color3.fromHex requires one argument")),
                Some(v @ (Value::String(_) | Value::Number(_) | Value::Integer(_))) => {
                    lua.coerce_string(v.clone())?.map(|s| s.to_string_lossy()).unwrap_or_default()
                }
                Some(_) => return Err(rt_err("Unable to convert characters to hex value")),
            };
            let hex = hex.split('\0').next().unwrap_or(&hex);
            let h = hex.trim_start_matches('#');
            if h.len() != 3 && h.len() != 6 {
                return Err(rt_err("Unable to convert characters to hex value"));
            }
            let h = if h.len() == 3 {
                h.chars().flat_map(|c| [c, c]).collect::<String>()
            } else {
                h.to_string()
            };
            let n = u32::from_str_radix(&h, 16)
                .map_err(|_| rt_err("Unable to convert characters to hex value"))?;
            Ok(LColor3([
                ((n >> 16) & 255) as f32 / 255.0,
                ((n >> 8) & 255) as f32 / 255.0,
                (n & 255) as f32 / 255.0,
            ]))
        })?,
    )?;
    c3.set(
        "toHSV",
        lua.create_function(|_, c: LColor3| {
            let (h, s, v) = rgb_to_hsv(c.0);
            Ok((h as f64, s as f64, v as f64))
        })?,
    )?;
    g.set("Color3", c3)?;

    // BrickColor
    let bc = lua.create_table()?;
    let bc_new = lua.create_function(|lua, a: mlua::Variadic<Value>| {
        let default_bc = || BrickColor::from_number(194).expect("default brick");
        let from_f64 = |n: f64| {
            let t = n.trunc();
            if t.is_finite() && (0.0..=f64::from(u16::MAX)).contains(&t) {
                BrickColor::from_number(t as u16).unwrap_or_else(default_bc)
            } else {
                default_bc()
            }
        };
        let b = match a.len() {
            0 => BrickColor::from_number(1003).expect("really black"),
            1 => match &a[0] {
                Value::Number(n) => from_f64(*n),
                Value::Integer(n) => u16::try_from(*n)
                    .ok()
                    .and_then(BrickColor::from_number)
                    .unwrap_or_else(default_bc),
                Value::String(s) => {
                    if let Some(n) = lua.coerce_number(Value::String(s.clone()))? {
                        from_f64(n)
                    } else {
                        BrickColor::from_name(&s.to_string_lossy()).unwrap_or_else(default_bc)
                    }
                }
                other => match ud::<LColor3>(other) {
                    Some(c) => nearest_brick_f32(c.0),
                    None => {
                        return Err(crate::cmeta::located(format!(
                            "invalid argument #1 to 'new' (Color3 expected, got {})",
                            crate::cmeta::type_name(other)
                        )));
                    }
                },
            },
            _ => {
                let comp = |i: usize| {
                    a.get(i)
                        .and_then(|v| lua.coerce_number(v.clone()).ok().flatten())
                        .unwrap_or(0.0) as f32
                };
                nearest_brick_f32([comp(0), comp(1), comp(2)])
            }
        };
        Ok(LBrickColor(b))
    })?;
    bc.set("new", bc_new.clone())?;
    bc.set("New", bc_new)?;
    bc.set(
        "palette",
        lua.create_function(|lua, a: mlua::Variadic<Value>| {
            let v = match a.first() {
                None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
                Some(v) => v,
            };
            let idx = match v {
                Value::Number(n) => Some(*n),
                Value::Integer(n) => Some(*n as f64),
                Value::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
                Value::String(_) => lua.coerce_number(v.clone())?,
                _ => None,
            }
            .ok_or_else(|| {
                let tn = match v {
                    Value::Table(t) => if t.raw_len() > 0 || t.is_empty() { "Array".to_string() } else { "Dictionary".to_string() },
                    Value::Function(_) => "Function".to_string(),
                    _ => crate::cmeta::type_name(v),
                };
                rt_err(format!("Unable to cast {tn} to int"))
            })?
            .trunc();
            if idx >= 0.0 && idx < BRICK_COLOR_PALETTE.len() as f64 {
                Ok(LBrickColor(
                    BrickColor::from_number(BRICK_COLOR_PALETTE[idx as usize])
                        .unwrap_or_else(|| BrickColor::from_number(194).expect("default")),
                ))
            } else {
                Err(rt_err(format!("palette index out of bounds ({})", idx as i64)))
            }
        })?,
    )?;
    let random_brick = lua.create_function(|lua, ()| {
        let nanos = rustudio_core::time::SystemTime::now()
            .duration_since(rustudio_core::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let n = (crate::lua_bridge::seed(lua, nanos as u64) % 200) as u16 + 1;
        Ok(LBrickColor(BrickColor::from_number(n).unwrap_or_else(
            || BrickColor::from_number(194).expect("default"),
        )))
    })?;
    bc.set("Random", random_brick.clone())?;
    bc.set("random", random_brick)?;
    for (name, n) in [
        ("White", 1),
        ("Gray", 194),
        ("DarkGray", 199),
        ("Black", 26),
        ("Red", 21),
        ("Yellow", 24),
        ("Green", 28),
        ("Blue", 23),
    ] {
        bc.set(
            name,
            lua.create_function(move |_, ()| {
                Ok(LBrickColor(
                    BrickColor::from_number(n).expect("named brick"),
                ))
            })?,
        )?;
    }
    g.set("BrickColor", bc)?;

    // UDim / UDim2
    let u = lua.create_table()?;
    u.set(
        "new",
        lua.create_function(|_, (s, o): (Option<f32>, Option<f64>)| {
            Ok(LUDim {
                scale: s.unwrap_or(0.0),
                offset: f64_to_i32_x86(o.unwrap_or(0.0)),
            })
        })?,
    )?;
    g.set("UDim", u)?;
    let u2 = lua.create_table()?;
    u2.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            if a.len() == 2 && ud::<LUDim>(&a[0]).is_some() && ud::<LUDim>(&a[1]).is_some() {
                return Ok(LUDim2 {
                    x: ud::<LUDim>(&a[0]).unwrap(),
                    y: ud::<LUDim>(&a[1]).unwrap(),
                });
            }
            let g_f32 = |i: usize| a.get(i).map(f).unwrap_or(0.0);
            let g_f64 = |i: usize| a.get(i).and_then(num).unwrap_or(0.0);
            Ok(LUDim2 {
                x: LUDim {
                    scale: g_f32(0),
                    offset: f64_to_i32_x86(g_f64(1)),
                },
                y: LUDim {
                    scale: g_f32(2),
                    offset: f64_to_i32_x86(g_f64(3)),
                },
            })
        })?,
    )?;
    u2.set(
        "fromScale",
        lua.create_function(|_, (x, y): (Option<f32>, Option<f32>)| {
            Ok(LUDim2 {
                x: LUDim {
                    scale: x.unwrap_or(0.0),
                    offset: 0,
                },
                y: LUDim {
                    scale: y.unwrap_or(0.0),
                    offset: 0,
                },
            })
        })?,
    )?;
    u2.set(
        "fromOffset",
        lua.create_function(|_, (x, y): (Option<f64>, Option<f64>)| {
            Ok(LUDim2 {
                x: LUDim {
                    scale: 0.0,
                    offset: f64_to_i32_x86(x.unwrap_or(0.0)),
                },
                y: LUDim {
                    scale: 0.0,
                    offset: f64_to_i32_x86(y.unwrap_or(0.0)),
                },
            })
        })?,
    )?;
    g.set("UDim2", u2)?;

    g.set("Enum", LEnums)?;
    install_datatypes(lua, g)?;
    Ok(())
}

// ============================================================================
// Further datatypes from the public reference: Ray, Region3, Region3int16,
// Vector3int16, Vector2int16, NumberRange, NumberSequence(+Keypoint),
// ColorSequence(+Keypoint), Rect, PhysicalProperties, TweenInfo, Random,
// DateTime, Faces, Axes, RaycastParams, OverlapParams, CatalogSearchParams.
// ============================================================================

macro_rules! from_ud {
    ($t:ty, $name:literal) => {
        impl FromLua for $t {
            fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
                ud::<$t>(&v).ok_or_else(|| {
                    rt_err(format!(concat!($name, " expected, got {}"), crate::cmeta::type_name(&v)))
                })
            }
        }
    };
}

fn fnum(x: f32) -> String {
    fmt_num(x)
}

/// `Enum.RotationOrder` argument (EnumItem or omitted → "XYZ").
fn rotation_order(v: Option<&Value>) -> LResult<&'static str> {
    match v {
        None => Ok("XYZ"),
        Some(v) => match ud::<LEnumItem>(v) {
            Some(e) if e.enum_type == "RotationOrder" => match e.name.as_str() {
                "XYZ" => Ok("XYZ"),
                "XZY" => Ok("XZY"),
                "YXZ" => Ok("YXZ"),
                "YZX" => Ok("YZX"),
                "ZXY" => Ok("ZXY"),
                "ZYX" => Ok("ZYX"),
                _ => Err(rt_err("Invalid value for enum 'RotationOrder'")),
            },
            Some(e) => Err(rt_err(format!(
                "Invalid type '{}' for enum 'RotationOrder'",
                e.enum_type
            ))),
            None => Err(rt_err("Invalid value for enum 'RotationOrder'")),
        },
    }
}

fn reflected_cast_name(v: &Value) -> String {
    match v {
        Value::Number(_) | Value::Integer(_) => "double".into(),
        Value::Boolean(_) => "bool".into(),
        Value::String(_) => "string".into(),
        Value::Table(t) => if t.raw_len() > 0 || t.is_empty() { "Array" } else { "Dictionary" }.into(),
        Value::Function(_) => "Function".into(),
        Value::Vector(_) => "Vector3".into(),
        Value::UserData(u) => {
            let name = userdata_type_name(u);
            if name == "CFrame" {
                "CoordinateFrame".into()
            } else if name == "EnumItem" {
                u.borrow::<LEnumItem>().map(|e| e.enum_type.clone()).unwrap_or(name)
            } else {
                name
            }
        }
        other => other.type_name().into(),
    }
}

fn reflected_ud<T: 'static + Clone>(args: &mlua::MultiValue, pos: usize, target: &str) -> LResult<T> {
    match args.get(pos - 1) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {pos} missing or nil"))),
        Some(v) => ud::<T>(v).ok_or_else(|| rt_err(format!("Unable to cast {} to {target}", reflected_cast_name(v)))),
    }
}

fn reflected_float_arg(lua: &Lua, args: &mlua::MultiValue, pos: usize) -> LResult<f64> {
    match args.get(pos - 1) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {pos} missing or nil"))),
        Some(Value::Boolean(b)) => Ok(if *b { 1.0 } else { 0.0 }),
        Some(v) => lua
            .coerce_number(v.clone())?
            .ok_or_else(|| rt_err(format!("Unable to cast {} to float", reflected_cast_name(v)))),
    }
}

fn reflected_enum_arg(args: &mlua::MultiValue, pos: usize, enum_type: &str) -> LResult<LEnumItem> {
    match args.get(pos - 1) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {pos} missing or nil"))),
        Some(v) => {
            if let Some(e) = ud::<LEnumItem>(v) {
                if e.enum_type == enum_type {
                    return Ok(e);
                }
            } else if let Value::String(s) = v {
                if let Some(e) = LEnumItem::from_name(enum_type, &s.to_string_lossy()) {
                    return Ok(e);
                }
            } else if let Some(n) = num(v) {
                if n.is_finite() && n >= 0.0 && n <= u32::MAX as f64 {
                    if let Some(e) = LEnumItem::from_value(enum_type, n as u32) {
                        return Ok(e);
                    }
                }
            }
            Err(rt_err(format!("Unable to cast {} to {enum_type}", reflected_cast_name(v))))
        }
    }
}

fn luau_arg_err(args: &mlua::MultiValue, pos: usize, fname: &str, want: &str) -> mlua::Error {
    match args.get(pos - 1) {
        Some(v) => crate::cmeta::located(format!(
            "invalid argument #{pos} to '{fname}' ({want} expected, got {})",
            crate::cmeta::type_name(v)
        )),
        None => crate::cmeta::located(format!("missing argument #{pos} to '{fname}' ({want} expected)")),
    }
}

fn luau_ud<T: 'static + Clone>(args: &mlua::MultiValue, pos: usize, fname: &str, want: &str) -> LResult<T> {
    match args.get(pos - 1) {
        Some(v) => ud::<T>(v).ok_or_else(|| luau_arg_err(args, pos, fname, want)),
        None => Err(luau_arg_err(args, pos, fname, want)),
    }
}

fn luau_num_arg(lua: &Lua, args: &mlua::MultiValue, pos: usize, fname: &str) -> LResult<f64> {
    match args.get(pos - 1) {
        Some(v @ (Value::Number(_) | Value::Integer(_) | Value::String(_))) => lua
            .coerce_number(v.clone())?
            .ok_or_else(|| luau_arg_err(args, pos, fname, "number")),
        _ => Err(luau_arg_err(args, pos, fname, "number")),
    }
}

fn luau_str_arg(lua: &Lua, args: &mlua::MultiValue, pos: usize, fname: &str) -> LResult<String> {
    match args.get(pos - 1) {
        Some(v @ (Value::String(_) | Value::Number(_) | Value::Integer(_))) => Ok(lua
            .coerce_string(v.clone())?
            .map(|s| s.to_string_lossy())
            .unwrap_or_default()),
        _ => Err(luau_arg_err(args, pos, fname, "string")),
    }
}

/// An EnumItem argument of `enum_type`, accepting the item, its name or its
/// value; nil gives `default`.
pub fn enum_arg(v: Option<&Value>, enum_type: &str, default: &str) -> LResult<LEnumItem> {
    let fallback = || {
        LEnumItem::from_name(enum_type, default).unwrap_or(LEnumItem {
            enum_type: enum_type.into(),
            name: default.into(),
            value: 0,
        })
    };
    match v {
        None | Some(Value::Nil) => Ok(fallback()),
        Some(Value::String(s)) => {
            let s = s.to_str()?;
            LEnumItem::from_name(enum_type, &s)
                .ok_or_else(|| rt_err(format!("'{s}' is not a valid Enum.{enum_type}")))
        }
        Some(v) if num(v).is_some() => {
            let n = num(v).unwrap_or(0.0) as u32;
            LEnumItem::from_value(enum_type, n)
                .ok_or_else(|| rt_err(format!("{n} is not a valid Enum.{enum_type}")))
        }
        Some(v) => match ud::<LEnumItem>(v) {
            Some(e) if e.enum_type == enum_type => Ok(e),
            Some(e) => Err(rt_err(format!(
                "Enum.{enum_type} expected, got Enum.{}",
                e.enum_type
            ))),
            None => Err(rt_err(format!(
                "Enum.{enum_type} expected, got {}",
                crate::cmeta::type_name(v)
            ))),
        },
    }
}

/// Luau's argument error for a constructor (`new`) argument `i` (0-based).
fn ctor_arg(a: &[Value], i: usize, want: &str) -> mlua::Error {
    match a.get(i) {
        Some(v) => crate::cmeta::located(format!(
            "invalid argument #{} to 'new' ({want} expected, got {})",
            i + 1,
            crate::cmeta::type_name(v)
        )),
        None => crate::cmeta::located(format!("missing argument #{} to 'new' ({want} expected)", i + 1)),
    }
}

fn arg_f32(a: &[Value], i: usize) -> f32 {
    a.get(i).and_then(num).unwrap_or(0.0) as f32
}

/// Integer conversion with int16 wrap-around, as Roblox's int16 types do.
fn to_i16(x: f64) -> i16 {
    if x.is_finite() {
        (x.trunc() as i64) as i16
    } else {
        0
    }
}

// --------------------------------------------------------------------- Ray

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LRay {
    pub origin: Vec3,
    pub direction: Vec3,
}
from_ud!(LRay, "Ray");

impl LRay {
    pub fn closest_point(&self, p: Vec3) -> Vec3 {
        let len_sq = self.direction.length_squared();
        if len_sq == 0.0 {
            return self.origin;
        }
        let t = ((p - self.origin).dot(self.direction) / len_sq).max(0.0);
        self.origin + self.direction * t
    }
}

impl UserData for LRay {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Ray");
        f.add_field_method_get("Origin", |_, this| Ok(LVector3(this.origin)));
        f.add_field_method_get("Direction", |_, this| Ok(LVector3(this.direction)));
        f.add_field_method_get("Unit", |_, this| {
            Ok(LRay {
                origin: this.origin,
                direction: this.direction.normalize_or_zero(),
            })
        });
        f.add_field_method_get("unit", |_, this| {
            Ok(LRay {
                origin: this.origin,
                direction: this.direction.normalize_or_zero(),
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("ClosestPoint", |_, this, p: LVector3| {
            Ok(LVector3(this.closest_point(p.0)))
        });
        m.add_method("Distance", |_, this, p: LVector3| {
            Ok(this.closest_point(p.0).distance(p.0) as f64)
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let (o, d) = (this.origin, this.direction);
            Ok(format!(
                "{{{}, {}, {}}}, {{{}, {}, {}}}",
                fnum(o.x),
                fnum(o.y),
                fnum(o.z),
                fnum(d.x),
                fnum(d.y),
                fnum(d.z)
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LRay| Ok(*this == o));
    }
}

// ----------------------------------------------------------------- Region3

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LRegion3 {
    pub min: Vec3,
    pub max: Vec3,
}
from_ud!(LRegion3, "Region3");

impl UserData for LRegion3 {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Region3");
        f.add_field_method_get("CFrame", |_, this| {
            Ok(LCFrame(Xform {
                pos: (this.min + this.max) * 0.5,
                rot: Mat3::IDENTITY,
            }))
        });
        f.add_field_method_get("Size", |_, this| Ok(LVector3(this.max - this.min)));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_function("ExpandToGrid", |lua, args: mlua::MultiValue| {
            let res = reflected_float_arg(lua, &args, 2)? as f32;
            let this = reflected_ud::<LRegion3>(&args, 1, "Region3")?;
            if !(res > 0.0) {
                return Err(rt_err("Region3:ExpandToGrid: resolution must be positive"));
            }
            Ok(LRegion3 {
                min: (this.min / res).floor() * res,
                max: (this.max / res).ceil() * res,
            })
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let c = components(&Xform {
                pos: (this.min + this.max) * 0.5,
                rot: Mat3::IDENTITY,
            });
            let s = this.max - this.min;
            Ok(format!(
                "{}; {}, {}, {}",
                c.iter()
                    .map(|v| fnum(*v as f32))
                    .collect::<Vec<_>>()
                    .join(", "),
                fnum(s.x),
                fnum(s.y),
                fnum(s.z)
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LRegion3| Ok(*this == o));
    }
}

// ------------------------------------------------- Vector3int16 / Vector2int16

macro_rules! int16_vector {
    ($t:ident, $name:literal, $n:literal, [$($field:literal => $i:literal),+]) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $t(pub [i16; $n]);
        from_ud!($t, $name);

        impl $t {
            fn zip(a: Self, b: Self, op: impl Fn(i16, i16) -> i16) -> Self {
                let mut o = [0i16; $n];
                for i in 0..$n {
                    o[i] = op(a.0[i], b.0[i]);
                }
                $t(o)
            }
            fn scale(a: Self, op: impl Fn(f64) -> f64) -> Self {
                $t(a.0.map(|c| to_i16(op(c as f64))))
            }
        }

        impl UserData for $t {
            fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
                f.add_meta_field("__type", $name);
                $( f.add_field_method_get($field, |_, this| Ok(this.0[$i] as f64)); )+
            }

            fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
                m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
                    Ok(this.0.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", "))
                });
                m.add_meta_method(MetaMethod::Eq, |_, this, o: $t| Ok(*this == o));
                m.add_meta_method(MetaMethod::Unm, |_, this, ()| Ok($t(this.0.map(|c| c.wrapping_neg()))));
                m.add_meta_function(MetaMethod::Add, |_, (a, b): ($t, $t)| Ok($t::zip(a, b, i16::wrapping_add)));
                m.add_meta_function(MetaMethod::Sub, |_, (a, b): ($t, $t)| Ok($t::zip(a, b, i16::wrapping_sub)));
                m.add_meta_function(MetaMethod::Mul, |lua, (a, b): (Value, Value)| {
                    let op_num = |v: &Value| lua.coerce_number(v.clone()).ok().flatten().unwrap_or(0.0);
                    match (ud::<$t>(&a), ud::<$t>(&b)) {
                        (Some(x), Some(y)) => Ok($t::zip(x, y, i16::wrapping_mul)),
                        (Some(x), None) => {
                            let k = op_num(&b);
                            if $n == 3 {
                                let ki = f64_to_i32_x86(k) as i16;
                                Ok($t(x.0.map(|c| c.wrapping_mul(ki))))
                            } else {
                                Ok($t(x.0.map(|c| f64_to_i32_x86(f64::from(c) * k) as i16)))
                            }
                        }
                        (None, Some(y)) => {
                            let k = op_num(&a);
                            if $n == 3 {
                                let ki = f64_to_i32_x86(k) as i16;
                                Ok($t(y.0.map(|c| c.wrapping_mul(ki))))
                            } else {
                                Ok($t(y.0.map(|c| f64_to_i32_x86(f64::from(c) * k) as i16)))
                            }
                        }
                        _ => Err(crate::cmeta::located(concat!("missing argument #1 (", $name, " expected)"))),
                    }
                });
                m.add_meta_function(MetaMethod::Div, |lua, (a, b): (Value, Value)| {
                    let op_num = |v: &Value| lua.coerce_number(v.clone()).ok().flatten().unwrap_or(0.0);
                    match (ud::<$t>(&a), ud::<$t>(&b)) {
                        (Some(x), Some(y)) => {
                            if y.0.iter().any(|&c| c == 0) {
                                return Err(rt_err("Divide by zero exception"));
                            }
                            Ok($t::zip(x, y, |p, q| (i32::from(p).wrapping_div(i32::from(q))) as i16))
                        }
                        (Some(x), None) => {
                            let k = op_num(&b);
                            if $n == 2 && k == 0.0 {
                                return Err(rt_err("Divide by zero exception"));
                            }
                            Ok($t(x.0.map(|c| f64_to_i32_x86(f64::from(c) / k) as i16)))
                        }
                        (None, Some(y)) => {
                            if y.0.iter().any(|&c| c == 0) {
                                return Err(rt_err("Divide by zero exception"));
                            }
                            let ki = f64_to_i32_x86(op_num(&a));
                            Ok($t(y.0.map(|c| (ki.wrapping_div(i32::from(c))) as i16)))
                        }
                        _ => Err(rt_err("Divide by zero exception")),
                    }
                });
            }
        }
    };
}

int16_vector!(LVector3int16, "Vector3int16", 3, ["X" => 0, "Y" => 1, "Z" => 2, "x" => 0, "y" => 1, "z" => 2]);
int16_vector!(LVector2int16, "Vector2int16", 2, ["X" => 0, "Y" => 1, "x" => 0, "y" => 1]);

// ------------------------------------------------------------ Region3int16

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LRegion3int16 {
    pub min: LVector3int16,
    pub max: LVector3int16,
}
from_ud!(LRegion3int16, "Region3int16");

impl UserData for LRegion3int16 {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Region3int16");
        f.add_field_method_get("Min", |_, this| Ok(this.min));
        f.add_field_method_get("Max", |_, this| Ok(this.max));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let s = |v: LVector3int16| {
                v.0.iter()
                    .map(|c| c.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            Ok(format!("{}; {}", s(this.min), s(this.max)))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LRegion3int16| Ok(*this == o));
    }
}

// ------------------------------------------------------------- NumberRange

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LNumberRange {
    pub min: f32,
    pub max: f32,
}
impl FromLua for LNumberRange {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LNumberRange>(&v)
            .ok_or_else(|| rt_err(format!("NumberRange expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(nr) = numberrange_at(lua.state(), idx) {
                return Ok(nr);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

impl UserData for LNumberRange {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(NUMBERRANGE_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "NumberRange");
        f.add_field_method_get("Min", |_, this| Ok(this.min as f64));
        f.add_field_method_get("Max", |_, this| Ok(this.max as f64));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("{} {} ", g6(this.min), g6(this.max)))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LNumberRange| Ok(*this == o));
    }
}

// ---------------------------------------------- NumberSequence / ColorSequence

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LNumberSequenceKeypoint {
    pub time: f32,
    pub value: f32,
    pub envelope: f32,
}
from_ud!(LNumberSequenceKeypoint, "NumberSequenceKeypoint");

impl LNumberSequenceKeypoint {
    fn text(&self) -> String {
        format!(
            "{} {} {} ",
            g6(self.time),
            g6(self.value),
            g6(self.envelope)
        )
    }
}

impl UserData for LNumberSequenceKeypoint {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "NumberSequenceKeypoint");
        f.add_field_method_get("Time", |_, this| Ok(this.time as f64));
        f.add_field_method_get("Value", |_, this| Ok(this.value as f64));
        f.add_field_method_get("Envelope", |_, this| Ok(this.envelope as f64));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(this.text()));
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LNumberSequenceKeypoint| {
            Ok(*this == o)
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LDockWidgetPluginGuiInfo {
    pub initial_dock_state: LEnumItem,
    pub initial_enabled: bool,
    pub initial_enabled_should_override_restore: bool,
    pub floating_x_size: i32,
    pub floating_y_size: i32,
    pub min_width: i32,
    pub min_height: i32,
}
from_ud!(LDockWidgetPluginGuiInfo, "DockWidgetPluginGuiInfo");

impl UserData for LDockWidgetPluginGuiInfo {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "DockWidgetPluginGuiInfo");
        f.add_field_method_get("InitialEnabled", |_, this| Ok(this.initial_enabled));
        f.add_field_method_get("InitialEnabledShouldOverrideRestore", |_, this| {
            Ok(this.initial_enabled_should_override_restore)
        });
        f.add_field_method_get("FloatingXSize", |_, this| Ok(this.floating_x_size as f64));
        f.add_field_method_get("FloatingYSize", |_, this| Ok(this.floating_y_size as f64));
        f.add_field_method_get("MinWidth", |_, this| Ok(this.min_width as f64));
        f.add_field_method_get("MinHeight", |_, this| Ok(this.min_height as f64));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let b01 = |v: bool| if v { 1 } else { 0 };
            Ok(format!(
                "InitialDockState:{} InitialEnabled:{} InitialEnabledShouldOverrideRestore:{} FloatingXSize:{} FloatingYSize:{} MinWidth:{} MinHeight:{}",
                this.initial_dock_state.name,
                b01(this.initial_enabled),
                b01(this.initial_enabled_should_override_restore),
                this.floating_x_size,
                this.floating_y_size,
                this.min_width,
                this.min_height,
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LDockWidgetPluginGuiInfo| {
            Ok(*this == o)
        });
    }
}

/// FloatCurveKey (FloatCurve keys, HapticEffect waveforms): every field
/// writable after creation, the tangents nil until set [verified:
/// RobloxPlayer 0.747 has a setter for Time, Value, LeftTangent,
/// RightTangent and Interpolation next to their getters (0x1014b5964 …
/// 0x1014b5af0); Time and Value read argument 3 with lua_tonumberx and
/// store NaN when it isn't a number]. Place D's second admin script builds
/// its haptics from them as its client loads; a game's anti-tamper
/// script writes `key.Value` as it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct LFloatCurveKey {
    pub time: f32,
    pub value: f32,
    pub interpolation: LEnumItem,
    pub left_tangent: Option<f32>,
    pub right_tangent: Option<f32>,
}
from_ud!(LFloatCurveKey, "FloatCurveKey");

impl UserData for LFloatCurveKey {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "FloatCurveKey");
        f.add_field_method_get("Time", |_, this| Ok(this.time as f64));
        f.add_field_method_get("Value", |_, this| Ok(this.value as f64));
        f.add_field_method_get("Interpolation", |lua, this| {
            enum_value(lua, this.interpolation.clone())
        });
        f.add_field_method_get("LeftTangent", |_, this| Ok(this.left_tangent.map(|v| v as f64)));
        f.add_field_method_get("RightTangent", |_, this| Ok(this.right_tangent.map(|v| v as f64)));
        f.add_field_method_set("Time", |lua, this, v: Value| {
            this.time = key_number(lua, v)?;
            Ok(())
        });
        f.add_field_method_set("Value", |lua, this, v: Value| {
            this.value = key_number(lua, v)?;
            Ok(())
        });
        f.add_field_method_set("Interpolation", |_, this, v: Value| {
            const ENUM: &str = "KeyInterpolationMode";
            this.interpolation = match ud::<LEnumItem>(&v) {
                Some(e) if e.enum_type == ENUM => e,
                Some(e) => return Err(rt_err(format!("Invalid type '{}' for enum '{ENUM}'", e.enum_type))),
                None => return Err(rt_err(format!("Invalid value for enum '{ENUM}'"))),
            };
            Ok(())
        });
        f.add_field_method_set("LeftTangent", |_, this, v: Option<f32>| {
            this.left_tangent = v;
            Ok(())
        });
        f.add_field_method_set("RightTangent", |_, this, v: Option<f32>| {
            this.right_tangent = v;
            Ok(())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, _, ()| Ok("FloatCurveKey"));
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LFloatCurveKey| Ok(*this == o));
    }
}

/// A curve key's number field as Roblox's setters read it: lua_tonumberx
/// (numeric strings too), NaN for anything else (see [`LFloatCurveKey`]).
fn key_number(lua: &Lua, v: Value) -> LResult<f32> {
    Ok(lua.coerce_number(v)?.map_or(f32::NAN, |n| n as f32))
}

#[derive(Debug, Clone, PartialEq)]
pub struct LNumberSequence {
    pub keypoints: Vec<LNumberSequenceKeypoint>,
}
from_ud!(LNumberSequence, "NumberSequence");

impl UserData for LNumberSequence {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "NumberSequence");
        f.add_field_method_get("Keypoints", |lua, this| {
            lua.create_sequence_from(this.keypoints.iter().copied())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(this.keypoints.iter().map(|k| k.text()).collect::<String>())
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LNumberSequence| Ok(*this == o));
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LColorSequenceKeypoint {
    pub time: f32,
    pub value: [f32; 3],
}
from_ud!(LColorSequenceKeypoint, "ColorSequenceKeypoint");

impl LColorSequenceKeypoint {
    fn text(&self) -> String {
        format!(
            "{} {} {} {} 0 ",
            g6(self.time),
            g6(self.value[0]),
            g6(self.value[1]),
            g6(self.value[2])
        )
    }
}

impl UserData for LColorSequenceKeypoint {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "ColorSequenceKeypoint");
        f.add_field_method_get("Time", |_, this| Ok(this.time as f64));
        f.add_field_method_get("Value", |_, this| Ok(LColor3(this.value)));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(this.text()));
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LColorSequenceKeypoint| {
            Ok(*this == o)
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LColorSequence {
    pub keypoints: Vec<LColorSequenceKeypoint>,
}
from_ud!(LColorSequence, "ColorSequence");

impl UserData for LColorSequence {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "ColorSequence");
        f.add_field_method_get("Keypoints", |lua, this| {
            lua.create_sequence_from(this.keypoints.iter().copied())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(this.keypoints.iter().map(|k| k.text()).collect::<String>())
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LColorSequence| Ok(*this == o));
    }
}

/// Documented constraints: 2..=20 keypoints, non-descending time, first at 0
/// and last at 1. (Error wording is ours.)
fn check_keypoints(name: &str, times: &[f32]) -> LResult<()> {
    if times.len() < 2 {
        return Err(rt_err(format!("{name}: requires at least 2 keypoints")));
    }
    if times.len() > 20 {
        return Err(rt_err(format!("{name}.new(): table is too long.")));
    }
    if times.windows(2).any(|w| w[1] < w[0]) {
        return Err(rt_err(format!("{name}: all keypoints must be ordered by time")));
    }
    if times[0].abs() > 1e-4 {
        return Err(rt_err(format!("{name} must start at time=0.0")));
    }
    if (times[times.len() - 1] - 1.0).abs() > 1e-4 {
        return Err(rt_err(format!("{name} must end at time=1.0")));
    }
    Ok(())
}

fn keypoint_list<T: 'static + Clone>(t: &Table, kind: &str) -> LResult<Vec<T>> {
    let count = t.raw_len();
    if count > 20 {
        return Err(rt_err(format!("{kind}.new(): table is too long.")));
    }
    let stop = if kind == "ColorSequence" { "." } else { "" };
    let mut out = Vec::with_capacity(count);
    for idx in 1..=count {
        let v: Value = t.raw_get(idx)?;
        match ud::<T>(&v) {
            Some(kp) => out.push(kp),
            None => {
                return Err(rt_err(format!(
                    "{kind}.new(): expected '{kind}Keypoint' at index {idx}{stop}"
                )));
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------- Rect

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LRect {
    pub min: Vec2,
    pub max: Vec2,
}
impl FromLua for LRect {
    fn from_lua(v: Value, _: &Lua) -> LResult<Self> {
        ud::<LRect>(&v)
            .ok_or_else(|| rt_err(format!("Rect expected, got {}", crate::cmeta::type_name(&v))))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> LResult<Self> {
        unsafe {
            if let Some(r) = rect_at(lua.state(), idx) {
                return Ok(r);
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

impl UserData for LRect {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(RECT_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Rect");
        f.add_field_method_get("Min", |_, this| Ok(LVector2(this.min)));
        f.add_field_method_get("Max", |_, this| Ok(LVector2(this.max)));
        f.add_field_method_get("Width", |_, this| Ok((this.max.x - this.min.x) as f64));
        f.add_field_method_get("Height", |_, this| Ok((this.max.y - this.min.y) as f64));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!(
                "{}, {}, {}, {}",
                fnum(this.min.x),
                fnum(this.min.y),
                fnum(this.max.x),
                fnum(this.max.y)
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LRect| Ok(*this == o));
    }
}

// ----------------------------------------------------- PhysicalProperties

/// The plain struct is core's (`mech::PhysicalProperties`): physics and the
/// renderer read it too. Luau sees it through this newtype, so the UserData
/// and FromLua impls below are this crate's to write (a type alias would
/// break the orphan rule once the struct is another crate's).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LPhysicalProperties(pub PhysicalProperties);

impl std::ops::Deref for LPhysicalProperties {
    type Target = PhysicalProperties;
    fn deref(&self) -> &PhysicalProperties {
        &self.0
    }
}

impl LPhysicalProperties {
    pub fn for_material(name: &str) -> Self {
        Self(PhysicalProperties::for_material(name))
    }
}

use rustudio_core::mech::DEFAULT_ACOUSTIC_ABSORPTION;
from_ud!(LPhysicalProperties, "PhysicalProperties");

impl UserData for LPhysicalProperties {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "PhysicalProperties");
        f.add_field_method_get("Density", |_, this| Ok(this.density as f64));
        f.add_field_method_get("Friction", |_, this| Ok(this.friction as f64));
        f.add_field_method_get("Elasticity", |_, this| Ok(this.elasticity as f64));
        f.add_field_method_get("FrictionWeight", |_, this| Ok(this.friction_weight as f64));
        f.add_field_method_get("ElasticityWeight", |_, this| {
            Ok(this.elasticity_weight as f64)
        });
        f.add_field_method_get("AcousticAbsorption", |_, this| {
            Ok(this.acoustic_absorption as f64)
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            if this.default {
                return Ok("default".to_string());
            }
            Ok(format!(
                "{}, {}, {}, {}, {}, {}",
                g9(this.density),
                g9(this.friction),
                g9(this.elasticity),
                g9(this.friction_weight),
                g9(this.elasticity_weight),
                g9(this.acoustic_absorption)
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LPhysicalProperties| {
            Ok(*this == o)
        });
    }
}

// --------------------------------------------------------------- TweenInfo

#[derive(Debug, Clone, PartialEq)]
pub struct LTweenInfo {
    pub time: f64,
    pub easing_style: LEnumItem,
    pub easing_direction: LEnumItem,
    pub repeat_count: i32,
    pub reverses: bool,
    pub delay_time: f64,
}
from_ud!(LTweenInfo, "TweenInfo");

impl UserData for LTweenInfo {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "TweenInfo");
        f.add_field_method_get("Time", |_, this| Ok(this.time));
        f.add_field_method_get("EasingStyle", |_, this| Ok(this.easing_style.clone()));
        f.add_field_method_get("EasingDirection", |_, this| {
            Ok(this.easing_direction.clone())
        });
        f.add_field_method_get("RepeatCount", |_, this| Ok(this.repeat_count as f64));
        f.add_field_method_get("Reverses", |_, this| Ok(this.reverses));
        f.add_field_method_get("DelayTime", |_, this| Ok(this.delay_time));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let fmt_ti = |x: f32| -> String {
                if x.is_nan() && x.is_sign_negative() {
                    "-nan(ind)".into()
                } else {
                    g6(x)
                }
            };
            Ok(format!(
                "Time:{} DelayTime:{} RepeatCount:{} Reverses:{} EasingDirection:{} EasingStyle:{}",
                fmt_ti(this.time as f32),
                fmt_ti(this.delay_time as f32),
                this.repeat_count,
                if this.reverses { "True" } else { "False" },
                this.easing_direction.name,
                this.easing_style.name
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LTweenInfo| Ok(*this == o));
    }
}

// ------------------------------------------------------------------ Random

/// PCG32 (XSH-RR). Deterministic for a given seed; not Roblox's exact stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LRandom {
    state: u64,
    inc: u64,
}
from_ud!(LRandom, "Random");

impl LRandom {
    /// PCG32 as Studio's Random (from Studio, round 21: step at
    /// increment 105): pcg32_srandom with that increment.
    pub fn new(seed: u64) -> Self {
        let mut r = LRandom {
            state: 0,
            inc: rustudio_core::mech::RANDOM_PCG_INC,
        };
        r.next_u32();
        r.state = r.state.wrapping_add(seed);
        r.next_u32();
        r
    }

    fn from_entropy(lua: &mlua::Lua) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        // RUSTUDIO_DETERMINISTIC (test runs): seeds by creation order only.
        let t = if rbx_dom_weak::deterministic() {
            0
        } else {
            rustudio_core::time::SystemTime::now()
                .duration_since(rustudio_core::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0)
        };
        LRandom::new(crate::lua_bridge::seed(
            lua,
            t ^ COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15),
        ))
    }

    pub fn next_u32(&mut self) -> u32 {
        let old = self.state;
        self.state = old
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(self.inc);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        xorshifted.rotate_right((old >> 59) as u32)
    }

    /// Two draws, the second in the high half.
    pub fn next_u64(&mut self) -> u64 {
        let lo = self.next_u32() as u64;
        ((self.next_u32() as u64) << 32) | lo
    }

    /// NextNumber(): the 64 bits × 2⁻⁶⁴ (ldexp, rounded to a double).
    pub fn next_unit(&mut self) -> f64 {
        self.next_u64() as f64 * (-64f64).exp2()
    }

    /// NextNumber(a, b): ends put in order, then
    /// min·(1 − t) + max·t kept inside [min, max].
    pub fn next_range(&mut self, a: f64, b: f64) -> f64 {
        let (lo, hi) = if a > b { (b, a) } else { (a, b) };
        let t = self.next_unit();
        let r = lo * (1.0 - t) + hi * t;
        if r < lo {
            lo
        } else {
            hi.min(r)
        }
    }

    /// Uniform integer in [min, max], both inclusive: one 32-bit draw
    /// scaled by the span (Studio's NextInteger, matched to its sequence;
    /// wider spans take 64 bits).
    /// Uniform integer in [min, max], both inclusive, matching Roblox's
    /// 32-bit/64-bit split multiply (adapted from roblox-engine-emulator).
    pub fn next_int(&mut self, min: i64, max: i64) -> i64 {
        let (lo, hi) = if min > max { (max, min) } else { (min, max) };
        let count = (hi as i128 - lo as i128 + 1) as u64;
        if count < u32::MAX as u64 {
            let offset = (count * self.next_u32() as u64) >> 32;
            return lo.wrapping_add(offset as i64);
        }
        let (x_low, x_high) = (self.next_u32() as u64, self.next_u32() as u64);
        let (c_low, c_high) = (count & 0xFFFF_FFFF, count >> 32);
        let offset = c_high
            .wrapping_mul(x_high)
            .wrapping_add((c_high.wrapping_mul(x_low)) >> 32)
            .wrapping_add((c_low.wrapping_mul(x_high)) >> 32);
        lo.wrapping_add(offset as i64)
    }

    pub fn seed_bits(seed: f64) -> u64 {
        if seed.is_nan() {
            1u64 << 63
        } else if seed.abs() >= 9_007_199_254_740_992.0 {
            0
        } else {
            seed as i64 as u64
        }
    }

    fn int64_cast(v: f64) -> i64 {
        if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&v) {
            v as i64
        } else {
            i64::MIN
        }
    }
}

impl UserData for LRandom {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Random");
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method_mut(
            "NextNumber",
            |lua, this, args: mlua::Variadic<Value>| match args.len() {
                0 => Ok(this.next_unit()),
                1 => Err(crate::cmeta::located("Random:NextNumber requires 0 or 2 arguments")),
                _ => {
                    let lo = lua.coerce_number(args[0].clone())?.ok_or_else(|| {
                        crate::cmeta::located(format!(
                            "invalid argument #2 (number expected, got {})",
                            crate::cmeta::type_name(&args[0])
                        ))
                    })?;
                    let hi = lua.coerce_number(args[1].clone())?.ok_or_else(|| {
                        crate::cmeta::located(format!(
                            "invalid argument #3 (number expected, got {})",
                            crate::cmeta::type_name(&args[1])
                        ))
                    })?;
                    Ok(this.next_range(lo, hi))
                }
            },
        );
        m.add_method_mut("NextInteger", |lua, this, args: mlua::Variadic<Value>| {
            let a = match args.first() {
                None => return Err(crate::cmeta::located("missing argument #2 (number expected)")),
                Some(v) => lua.coerce_number(v.clone())?.ok_or_else(|| {
                    crate::cmeta::located(format!(
                        "invalid argument #2 (number expected, got {})",
                        crate::cmeta::type_name(v)
                    ))
                })?,
            };
            let b = match args.get(1) {
                None => return Err(crate::cmeta::located("missing argument #3 (number expected)")),
                Some(v) => lua.coerce_number(v.clone())?.ok_or_else(|| {
                    crate::cmeta::located(format!(
                        "invalid argument #3 (number expected, got {})",
                        crate::cmeta::type_name(v)
                    ))
                })?,
            };
            let (lo, hi) = (LRandom::int64_cast(a), LRandom::int64_cast(b));
            Ok(this.next_int(lo, hi) as f64)
        });
        m.add_method_mut("NextUnitVector", |_, this, ()| {
            const TWO32: f64 = 4_294_967_296.0;
            let u = (this.next_u32() as f64 / TWO32) as f32;
            let v = (this.next_u32() as f64 / TWO32) as f32;
            let angle = std::f32::consts::TAU * u;
            let z = 2.0f32 * v - 1.0;
            let r = (1.0f32 - z * z).max(0.0).sqrt();
            let x = r * ((angle as f64).cos() as f32);
            let y = r * ((angle as f64).sin() as f32);
            Ok(LVector3(Vec3::new(x, y, z)))
        });
        m.add_method_mut("Shuffle", |_, this, args: mlua::Variadic<Value>| {
            let t = match args.first() {
                None => return Err(crate::cmeta::located("missing argument #2 (table expected)")),
                Some(Value::Table(t)) => t,
                Some(v) => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #2 (table expected, got {})",
                        crate::cmeta::type_name(v)
                    )));
                }
            };
            let len = t.raw_len() as i64;
            for idx in 1..=len {
                if t.raw_get::<Value>(idx)?.is_nil() {
                    return Err(rt_err(
                        "Attempted to shuffle table containing nil values. This is not allowed because the table length may change.",
                    ));
                }
            }
            let mut i = len;
            while i > 1 {
                let j = this.next_int(1, i);
                if j != i {
                    let a: Value = t.raw_get(i)?;
                    let b: Value = t.raw_get(j)?;
                    t.raw_set(i, b)?;
                    t.raw_set(j, a)?;
                }
                i -= 1;
            }
            Ok(())
        });
        m.add_method("Clone", |_, this, ()| Ok(*this));
        m.add_meta_method(MetaMethod::ToString, |_, _, ()| Ok("Random"));
        // Studio: Random.new(42) == Random.new(42) (same state).
        m.add_meta_function(MetaMethod::Eq, |_, (a, b): (mlua::AnyUserData, mlua::AnyUserData)| {
            Ok(match (a.borrow::<LRandom>(), b.borrow::<LRandom>()) {
                (Ok(a), Ok(b)) => *a == *b,
                _ => false,
            })
        });
    }
}

// ---------------------------------------------------------------- DateTime

/// Days since 1970-01-01 for a proleptic Gregorian date (Hinnant's
/// days_from_civil).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// Broken-down UTC time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Civil {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    milli: i64,
    weekday: i64,
    yday: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LDateTime {
    pub millis: i64,
}
from_ud!(LDateTime, "DateTime");

impl LDateTime {
    pub fn now() -> Self {
        let ms = if rustudio_core::sim_clock::on() {
            (rustudio_core::sim_clock::epoch_secs() * 1000.0).floor() as i64
        } else {
            match rustudio_core::time::SystemTime::now().duration_since(rustudio_core::time::UNIX_EPOCH) {
                Ok(d) => d.as_millis() as i64,
                Err(e) => -(e.duration().as_millis() as i64),
            }
        };
        LDateTime { millis: ms }
    }

    /// Date fields must form a valid date; time fields may overflow.
    pub fn from_universal(
        y: i64,
        mo: i64,
        d: i64,
        h: i64,
        mi: i64,
        s: i64,
        ms: i64,
    ) -> Option<Self> {
        if !(1400..=9999).contains(&y) || !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
            return None;
        }
        let days = days_from_civil(y, mo, d) as i128;
        let total = days * 86_400_000
            + (h as i128) * 3_600_000
            + (mi as i128) * 60_000
            + (s as i128) * 1000
            + (ms as i128);
        if !(Self::MIN_MILLIS as i128..=Self::MAX_MILLIS as i128).contains(&total) {
            return None;
        }
        Some(LDateTime { millis: total as i64 })
    }

    pub const MIN_SECS: i64 = -17_987_443_200;
    pub const MAX_SECS: i64 = 253_402_300_799;
    pub const MIN_MILLIS: i64 = -17_987_443_200_000;
    pub const MAX_MILLIS: i64 = 253_402_300_799_999;

    pub fn from_universal_checked(
        y: i64,
        mo: i64,
        d: i64,
        h: i64,
        mi: i64,
        s: i64,
        ms: i64,
    ) -> LResult<Self> {
        if y < 1400 || !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
            return Err(rt_err(
                "Error interpreting year, month, day, hour, minute, second as a precise point in time. Fields out of range.",
            ));
        }
        if y > 9999 {
            return Err(rt_err("Over the max DateTime supported: 9999-12-31T23:59:59Z"));
        }
        let days = days_from_civil(y, mo, d) as i128;
        let total = days * 86_400_000
            + (h as i128) * 3_600_000
            + (mi as i128) * 60_000
            + (s as i128) * 1000
            + (ms as i128);
        if total > Self::MAX_MILLIS as i128 {
            return Err(rt_err("Over the max DateTime supported: 9999-12-31T23:59:59Z"));
        }
        if total < Self::MIN_MILLIS as i128 {
            return Err(rt_err("Below the min DateTime supported: 1400-01-01T00:00:00Z"));
        }
        Ok(LDateTime { millis: total as i64 })
    }

    /// The same wall-clock reading in the machine's time zone (offset at
    /// that instant), for ToLocalTime / FormatLocalTime.
    fn local(&self) -> Self {
        use chrono::{Local, TimeZone};
        let off = Local
            .timestamp_millis_opt(self.millis)
            .single()
            .map(|t| t.offset().local_minus_utc() as i64)
            .unwrap_or(0);
        LDateTime { millis: self.millis + off * 1000 }
    }

    fn civil(&self) -> Civil {
        let days = self.millis.div_euclid(86_400_000);
        let rem = self.millis.rem_euclid(86_400_000);
        let (year, month, day) = civil_from_days(days);
        Civil {
            year,
            month,
            day,
            hour: rem / 3_600_000,
            minute: rem / 60_000 % 60,
            second: rem / 1000 % 60,
            milli: rem % 1000,
            weekday: (days + 4).rem_euclid(7),
            yday: days - days_from_civil(year, 1, 1) + 1,
        }
    }

    /// ISO 8601, e.g. `2020-01-02T10:30:45Z` (milliseconds appended only when
    /// non-zero — estimated).
    /// ISO 8601 without fractional seconds, matching Roblox's `DateTime:ToIsoDate()`.
    pub fn iso(&self) -> String {
        let c = self.civil();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            c.year, c.month, c.day, c.hour, c.minute, c.second
        )
    }

    /// Parses `YYYY-MM-DD[THH:MM[:SS[.fff]]][Z|±HH[:MM]]`.
    /// Parses ISO-8601 date strings matching Roblox Studio 0.747 (credit: roblox-engine-emulator).
    pub fn parse_iso(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let space = |byte: u8| matches!(byte, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r');
        let alpha = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_alphabetic);
        let digits = |at: &mut usize, least: usize, most: usize| -> Option<u32> {
            let (mut count, mut value) = (0, 0u32);
            while count < most && bytes.get(*at).is_some_and(u8::is_ascii_digit) {
                value = value * 10 + u32::from(bytes[*at] - b'0');
                *at += 1;
                count += 1;
            }
            (count >= least).then_some(value)
        };
        let skip_space = |at: &mut usize| {
            while bytes.get(*at).copied().is_some_and(space) {
                *at += 1;
            }
        };
        let separator = |at: &mut usize| -> bool {
            if *at >= bytes.len() {
                return false;
            }
            *at += 1;
            *at < bytes.len()
        };
        let mut at = 0;
        skip_space(&mut at);
        let year = digits(&mut at, 4, 4)? as i64;
        let (mut month, mut day, mut hour, mut minute, mut second, mut millis, mut offset) =
            (1i64, 1i64, 0i64, 0i64, 0i64, 0i64, 0i64);
        'fields: {
            if !separator(&mut at) {
                break 'fields;
            }
            skip_space(&mut at);
            month = digits(&mut at, 1, 2)? as i64;
            if !separator(&mut at) {
                break 'fields;
            }
            day = digits(&mut at, 2, 2)? as i64;
            if !separator(&mut at) {
                break 'fields;
            }
            hour = digits(&mut at, 2, 2)? as i64;
            if !separator(&mut at) {
                break 'fields;
            }
            minute = digits(&mut at, 2, 2)? as i64;
            if !separator(&mut at) {
                break 'fields;
            }
            second = digits(&mut at, 2, 2)? as i64;
            if bytes.get(at) == Some(&b'.') {
                at += 1;
                let start = at;
                while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                    at += 1;
                }
                let fraction = &bytes[start..at.min(start + 3)];
                let value = fraction.iter().fold(0i64, |v, d| v * 10 + i64::from(d - b'0'));
                millis = value * 10i64.pow(3 - fraction.len() as u32);
            }
            skip_space(&mut at);
            if alpha(at) {
                while alpha(at) {
                    at += 1;
                }
                if !matches!(bytes.get(at), Some(b'+' | b'-')) {
                    break 'fields;
                }
            }
            let Some(&sign) = bytes.get(at) else { break 'fields };
            if !matches!(sign, b'+' | b',' | b'-' | b':') {
                return None;
            }
            at += 1;
            if sign == b',' {
                let from = at;
                while alpha(at) || bytes.get(at) == Some(&b',') {
                    at += 1;
                }
                if !bytes.get(at).is_some_and(u8::is_ascii_digit) {
                    if at > from {
                        break 'fields;
                    }
                    return None;
                }
            }
            let (mut hours, mut parts) = (0u32, [0u32; 2]);
            match digits(&mut at, 1, 2) {
                Some(value) => {
                    hours = value;
                    let mut index = 0;
                    while matches!(bytes.get(at), Some(b':' | b'-')) {
                        at += 1;
                        let value = digits(&mut at, 0, 2).unwrap_or(0);
                        if let Some(part) = parts.get_mut(index) {
                            *part = value;
                        }
                        index += 1;
                    }
                }
                None if sign == b'-' => {}
                None => return None,
            }
            let seconds = i64::from(hours * 3600 + parts[0] * 60 + parts[1]);
            if seconds > if sign == b'-' { 12 * 3600 } else { 14 * 3600 } {
                return None;
            }
            offset = seconds * 1000 * if sign == b'-' { -1 } else { 1 };
            if bytes.get(at).is_some_and(|byte| !space(*byte)) {
                return None;
            }
        }
        if year < 1400 || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
            return None;
        }
        let instant = (days_from_civil(year, month, day) as i128) * 86_400_000
            + (hour as i128) * 3_600_000
            + (minute as i128) * 60_000
            + (second as i128) * 1000
            + (millis as i128)
            - (offset as i128);
        (Self::MIN_MILLIS as i128..=Self::MAX_MILLIS as i128)
            .contains(&instant)
            .then_some(LDateTime { millis: instant as i64 })
    }

    /// Moment.js-style formatting (the token set the reference lists), en-us
    /// only; `[text]` is literal.
    /// Moment.js-style formatting with locale support (en-us, en-gb, fr-fr, de-de, ja-jp).
    pub fn format_locale(&self, fmt: &str, locale: &str) -> String {
        struct DateLocale {
            months: [&'static str; 12],
            months_short: [&'static str; 12],
            days: [&'static str; 7],
            days_short: [&'static str; 7],
            days_min: [&'static str; 7],
            am: (&'static str, &'static str),
            pm: (&'static str, &'static str),
            formats: [(&'static str, &'static str); 10],
        }
        const EN_MONTHS: [&str; 12] = [
            "January", "February", "March", "April", "May", "June",
            "July", "August", "September", "October", "November", "December",
        ];
        const EN_MONTHS_SHORT: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun",
            "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        const EN_DAYS: [&str; 7] = [
            "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
        ];
        const EN_DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const EN_DAYS_MIN: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
        const LOC_EN_US: DateLocale = DateLocale {
            months: EN_MONTHS, months_short: EN_MONTHS_SHORT,
            days: EN_DAYS, days_short: EN_DAYS_SHORT, days_min: EN_DAYS_MIN,
            am: ("AM", "am"), pm: ("PM", "pm"),
            formats: [
                ("LLLL", "dddd, MMMM D, YYYY h:mm A"), ("llll", "ddd, MMM D, YYYY h:mm A"),
                ("LTS", "h:mm:ss A"), ("LLL", "MMMM D, YYYY h:mm A"), ("lll", "MMM D, YYYY h:mm A"),
                ("LL", "MMMM D, YYYY"), ("ll", "MMM D, YYYY"), ("LT", "h:mm A"),
                ("L", "MM/DD/YYYY"), ("l", "M/D/YYYY"),
            ],
        };
        const LOC_EN_GB: DateLocale = DateLocale {
            months: EN_MONTHS, months_short: EN_MONTHS_SHORT,
            days: EN_DAYS, days_short: EN_DAYS_SHORT, days_min: EN_DAYS_MIN,
            am: ("AM", "am"), pm: ("PM", "pm"),
            formats: [
                ("LLLL", "dddd, D MMMM YYYY HH:mm"), ("llll", "ddd, D MMM YYYY HH:mm"),
                ("LTS", "HH:mm:ss"), ("LLL", "D MMMM YYYY HH:mm"), ("lll", "D MMM YYYY HH:mm"),
                ("LL", "D MMMM YYYY"), ("ll", "D MMM YYYY"), ("LT", "HH:mm"),
                ("L", "DD/MM/YYYY"), ("l", "D/M/YYYY"),
            ],
        };
        const LOC_FR_FR: DateLocale = DateLocale {
            months: ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"],
            months_short: ["janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc."],
            days: ["dimanche", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi"],
            days_short: ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."],
            days_min: ["di", "lu", "ma", "me", "je", "ve", "sa"],
            am: ("AM", "am"), pm: ("PM", "pm"),
            formats: [
                ("LLLL", "dddd D MMMM YYYY HH:mm"), ("llll", "ddd D MMM YYYY HH:mm"),
                ("LTS", "HH:mm:ss"), ("LLL", "D MMMM YYYY HH:mm"), ("lll", "D MMM YYYY HH:mm"),
                ("LL", "D MMMM YYYY"), ("ll", "D MMM YYYY"), ("LT", "HH:mm"),
                ("L", "DD/MM/YYYY"), ("l", "D/M/YYYY"),
            ],
        };
        const LOC_DE_DE: DateLocale = DateLocale {
            months: ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"],
            months_short: ["Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sep.", "Okt.", "Nov.", "Dez."],
            days: ["Sonntag", "Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag"],
            days_short: ["So.", "Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa."],
            days_min: ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"],
            am: ("AM", "am"), pm: ("PM", "pm"),
            formats: [
                ("LLLL", "dddd, D. MMMM YYYY HH:mm"), ("llll", "ddd, D. MMM YYYY HH:mm"),
                ("LTS", "HH:mm:ss"), ("LLL", "D. MMMM YYYY HH:mm"), ("lll", "D. MMM YYYY HH:mm"),
                ("LL", "D. MMMM YYYY"), ("ll", "D. MMM YYYY"), ("LT", "HH:mm"),
                ("L", "DD.MM.YYYY"), ("l", "D.M.YYYY"),
            ],
        };
        const LOC_JA_JP: DateLocale = DateLocale {
            months: [
                "\u{4e00}\u{6708}", "\u{4e8c}\u{6708}", "\u{4e09}\u{6708}", "\u{56db}\u{6708}",
                "\u{4e94}\u{6708}", "\u{516d}\u{6708}", "\u{4e03}\u{6708}", "\u{516b}\u{6708}",
                "\u{4e5d}\u{6708}", "\u{5341}\u{6708}", "\u{5341}\u{4e00}\u{6708}", "\u{5341}\u{4e8c}\u{6708}",
            ],
            months_short: [
                "1\u{6708}", "2\u{6708}", "3\u{6708}", "4\u{6708}",
                "5\u{6708}", "6\u{6708}", "7\u{6708}", "8\u{6708}",
                "9\u{6708}", "10\u{6708}", "11\u{6708}", "12\u{6708}",
            ],
            days: [
                "\u{65e5}\u{66dc}\u{65e5}", "\u{6708}\u{66dc}\u{65e5}", "\u{706b}\u{66dc}\u{65e5}",
                "\u{6c34}\u{66dc}\u{65e5}", "\u{6728}\u{66dc}\u{65e5}", "\u{91d1}\u{66dc}\u{65e5}",
                "\u{571f}\u{66dc}\u{65e5}",
            ],
            days_short: ["\u{65e5}", "\u{6708}", "\u{706b}", "\u{6c34}", "\u{6728}", "\u{91d1}", "\u{571f}"],
            days_min: ["\u{65e5}", "\u{6708}", "\u{706b}", "\u{6c34}", "\u{6728}", "\u{91d1}", "\u{571f}"],
            am: ("\u{5348}\u{524d}", "\u{5348}\u{524d}"),
            pm: ("\u{5348}\u{5f8c}", "\u{5348}\u{5f8c}"),
            formats: [
                ("LLLL", "YYYY\u{5e74}M\u{6708}D\u{65e5} dddd HH:mm"),
                ("llll", "YYYY\u{5e74}M\u{6708}D\u{65e5}(ddd) HH:mm"),
                ("LTS", "HH:mm:ss"),
                ("LLL", "YYYY\u{5e74}M\u{6708}D\u{65e5} HH:mm"),
                ("lll", "YYYY\u{5e74}M\u{6708}D\u{65e5} HH:mm"),
                ("LL", "YYYY\u{5e74}M\u{6708}D\u{65e5}"),
                ("ll", "YYYY\u{5e74}M\u{6708}D\u{65e5}"),
                ("LT", "HH:mm"),
                ("L", "YYYY/MM/DD"),
                ("l", "YYYY/MM/DD"),
            ],
        };
        let loc = if locale.eq_ignore_ascii_case("en-gb") {
            &LOC_EN_GB
        } else if locale.eq_ignore_ascii_case("fr-fr") {
            &LOC_FR_FR
        } else if locale.eq_ignore_ascii_case("de-de") {
            &LOC_DE_DE
        } else if locale.eq_ignore_ascii_case("ja-jp") {
            &LOC_JA_JP
        } else {
            &LOC_EN_US
        };
        const SIMPLE_TOKENS: &[&str] = &[
            "YYYY", "MMMM", "DDDD", "dddd", "MMM", "DDD", "ddd", "SSS", "YY", "MM", "DD", "dd",
            "HH", "hh", "mm", "ss", "SS", "M", "D", "d", "H", "h", "m", "s", "S", "A", "a",
        ];
        let c = self.civil();
        let h12 = if c.hour % 12 == 0 { 12 } else { c.hour % 12 };
        let mi = (c.month - 1).clamp(0, 11) as usize;
        let wd = c.weekday as usize;
        let emit_tok = |tok: &str, out: &mut String| {
            use std::fmt::Write;
            match tok {
                "YYYY" => { let _ = write!(out, "{:04}", c.year); }
                "YY" => { let _ = write!(out, "{:02}", c.year.rem_euclid(100)); }
                "MMMM" => out.push_str(loc.months[mi]),
                "MMM" => out.push_str(loc.months_short[mi]),
                "MM" => { let _ = write!(out, "{:02}", c.month); }
                "M" => { let _ = write!(out, "{}", c.month); }
                "DDDD" => { let _ = write!(out, "{:03}", c.yday); }
                "DDD" => { let _ = write!(out, "{}", c.yday); }
                "DD" => { let _ = write!(out, "{:02}", c.day); }
                "D" => { let _ = write!(out, "{}", c.day); }
                "dddd" => out.push_str(loc.days[wd]),
                "ddd" => out.push_str(loc.days_short[wd]),
                "dd" => out.push_str(loc.days_min[wd]),
                "d" => { let _ = write!(out, "{wd}"); }
                "HH" => { let _ = write!(out, "{:02}", c.hour); }
                "H" => { let _ = write!(out, "{}", c.hour); }
                "hh" => { let _ = write!(out, "{:02}", h12); }
                "h" => { let _ = write!(out, "{h12}"); }
                "mm" => { let _ = write!(out, "{:02}", c.minute); }
                "m" => { let _ = write!(out, "{}", c.minute); }
                "ss" => { let _ = write!(out, "{:02}", c.second); }
                "s" => { let _ = write!(out, "{}", c.second); }
                "SSS" => { let _ = write!(out, "{:03}", c.milli); }
                "SS" => { let _ = write!(out, "{:02}", c.milli / 10); }
                "S" => { let _ = write!(out, "{}", c.milli / 100); }
                "A" => out.push_str(if c.hour < 12 { loc.am.0 } else { loc.pm.0 }),
                _ => out.push_str(if c.hour < 12 { loc.am.1 } else { loc.pm.1 }),
            }
        };
        let emit_simple = |s: &str, out: &mut String| {
            let mut rest = s;
            while let Some(ch) = rest.chars().next() {
                if let Some(tok) = SIMPLE_TOKENS.iter().find(|t| rest.starts_with(**t)) {
                    emit_tok(tok, out);
                    rest = &rest[tok.len()..];
                } else {
                    out.push(ch);
                    rest = &rest[ch.len_utf8()..];
                }
            }
        };
        let mut out = String::new();
        let mut rest = fmt;
        while let Some(ch) = rest.chars().next() {
            if ch == '[' {
                if let Some(end) = rest.find(']') {
                    out.push_str(&rest[1..end]);
                    rest = &rest[end + 1..];
                    continue;
                }
            }
            if let Some((tok, exp)) = loc.formats.iter().find(|(t, _)| rest.starts_with(*t)) {
                emit_simple(exp, &mut out);
                rest = &rest[tok.len()..];
                continue;
            }
            if let Some(tok) = SIMPLE_TOKENS.iter().find(|t| rest.starts_with(**t)) {
                emit_tok(tok, &mut out);
                rest = &rest[tok.len()..];
                continue;
            }
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
        out
    }

    pub fn format(&self, fmt: &str) -> String {
        self.format_locale(fmt, "en-us")
    }

    fn table(&self, lua: &Lua) -> LResult<Table> {
        let c = self.civil();
        let t = lua.create_table()?;
        for (k, v) in [
            ("Year", c.year),
            ("Month", c.month),
            ("Day", c.day),
            ("Hour", c.hour),
            ("Minute", c.minute),
            ("Second", c.second),
            ("Millisecond", c.milli),
        ] {
            t.set(k, v as f64)?;
        }
        Ok(t)
    }
}

impl UserData for LDateTime {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "DateTime");
        f.add_field_method_get("UnixTimestamp", |_, this| {
            Ok((this.millis / 1000) as f64)
        });
        f.add_field_method_get("UnixTimestampMillis", |_, this| Ok(this.millis as f64));
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        let dt_self = |args: &mlua::MultiValue| -> LResult<LDateTime> {
            match args.front() {
                None | Some(Value::Nil) => Err(rt_err("Argument 1 missing or nil")),
                Some(Value::String(s)) => {
                    let txt = s.to_string_lossy();
                    let trimmed = txt.trim_start();
                    let mut it = trimmed.chars().peekable();
                    let mut buf = String::new();
                    if matches!(it.peek(), Some('+' | '-')) {
                        buf.push(it.next().unwrap());
                    }
                    while matches!(it.peek(), Some(c) if c.is_ascii_digit()) {
                        buf.push(it.next().unwrap());
                    }
                    let millis = buf.parse::<i64>().unwrap_or(0);
                    Ok(LDateTime { millis })
                }
                Some(v) => ud::<LDateTime>(v)
                    .ok_or_else(|| rt_err(format!("Unable to cast {} to DateTime", reflected_cast_name(v)))),
            }
        };
        m.add_function("ToUniversalTime", move |lua, args: mlua::MultiValue| dt_self(&args)?.table(lua));
        m.add_function("ToLocalTime", move |lua, args: mlua::MultiValue| {
            let this = dt_self(&args)?;
            let is_server = lua
                .app_data_ref::<crate::runtime::World>()
                .is_some_and(|w| w.side == crate::runtime::Side::Server);
            if is_server {
                return this.table(lua);
            }
            let loc = this.local();
            if loc.millis > LDateTime::MAX_MILLIS {
                return Err(rt_err("Over the max DateTime supported: 9999-12-31T23:59:59Z"));
            }
            if loc.millis < LDateTime::MIN_MILLIS {
                return Err(rt_err("Below the min DateTime supported: 1400-01-01T00:00:00Z"));
            }
            loc.table(lua)
        });
        m.add_function("ToIsoDate", move |_, args: mlua::MultiValue| Ok(dt_self(&args)?.iso()));
        m.add_function("FormatUniversalTime", |lua, args: mlua::MultiValue| {
            let this = luau_ud::<LDateTime>(&args, 1, "FormatUniversalTime", "DateTime")?;
            let fmt = luau_str_arg(lua, &args, 2, "FormatUniversalTime")?;
            let locale = luau_str_arg(lua, &args, 3, "FormatUniversalTime")?;
            Ok(this.format_locale(&fmt, &locale))
        });
        m.add_function("FormatLocalTime", |lua, args: mlua::MultiValue| {
            let this = luau_ud::<LDateTime>(&args, 1, "FormatLocalTime", "DateTime")?;
            let fmt = luau_str_arg(lua, &args, 2, "FormatLocalTime")?;
            let locale = luau_str_arg(lua, &args, 3, "FormatLocalTime")?;
            Ok(this.local().format_locale(&fmt, &locale))
        });
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(this.millis.to_string()));
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LDateTime| Ok(*this == o));
    }
}

// ------------------------------------------------------------ Faces / Axes

/// Bit layout matches rbx_types: Right 1, Top 2, Back 4, Left 8, Bottom 16, Front 32.
const FACE_NAMES: [&str; 6] = ["Right", "Top", "Back", "Left", "Bottom", "Front"];
const AXIS_NAMES: [&str; 3] = ["X", "Y", "Z"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LFaces(pub u8);
from_ud!(LFaces, "Faces");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LAxes(pub u8);
from_ud!(LAxes, "Axes");

fn bit_names(bits: u8, names: &[&str]) -> String {
    names
        .iter()
        .enumerate()
        .filter(|(i, _)| bits & (1 << i) != 0)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join(", ")
}

impl UserData for LFaces {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Faces");
        for (i, name) in FACE_NAMES.iter().enumerate() {
            f.add_field_method_get(*name, move |_, this| Ok(this.0 & (1 << i) != 0));
        }
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(bit_names(this.0, &FACE_NAMES))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LFaces| Ok(*this == o));
    }
}

impl UserData for LAxes {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Axes");
        for (i, name) in AXIS_NAMES.iter().enumerate() {
            f.add_field_method_get(*name, move |_, this| Ok(this.0 & (1 << i) != 0));
        }
        // Face aliases: Right/Left ↔ X, Top/Bottom ↔ Y, Back/Front ↔ Z.
        for (name, i) in [
            ("Right", 0),
            ("Left", 0),
            ("Top", 1),
            ("Bottom", 1),
            ("Back", 2),
            ("Front", 2),
        ] {
            f.add_field_method_get(name, move |_, this| Ok(this.0 & (1 << i) != 0));
        }
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(bit_names(this.0, &AXIS_NAMES))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: LAxes| Ok(*this == o));
    }
}

// ----------------------------------------- RaycastParams / OverlapParams

/// Shared state of RaycastParams and OverlapParams, readable by the runtime
/// through [`raycast_params`] / [`overlap_params`].
#[derive(Debug, Clone)]
pub struct QueryParams<V = Value> {
    /// Whatever the script assigned (normally Instance userdata).
    pub filter: Vec<V>,
    /// Enum.RaycastFilterType item.
    pub filter_type: LEnumItem,
    pub ignore_water: bool,
    pub collision_group: String,
    pub respect_can_collide: bool,
    pub brute_force_all_slow: bool,
    /// OverlapParams only; 0 = unlimited.
    pub max_parts: i32,
    /// OverlapParams only; outward expansion margin in [0.0, 0.05] studs.
    pub tolerance: f32,
}

impl<V> QueryParams<V> {
    pub(crate) fn map_filter<U>(&self, convert: impl FnMut(&V) -> LResult<U>) -> LResult<QueryParams<U>> {
        let Self { filter, filter_type, ignore_water, collision_group, respect_can_collide, brute_force_all_slow, max_parts, tolerance } = self;
        Ok(QueryParams {
            filter: filter.iter().map(convert).collect::<LResult<_>>()?, filter_type: filter_type.clone(),
            ignore_water: *ignore_water, collision_group: collision_group.clone(),
            respect_can_collide: *respect_can_collide, brute_force_all_slow: *brute_force_all_slow, max_parts: *max_parts, tolerance: *tolerance,
        })
    }
}

impl Default for QueryParams {
    fn default() -> Self {
        QueryParams {
            filter: Vec::new(),
            filter_type: default_filter_type(),
            ignore_water: false,
            collision_group: "Default".into(),
            respect_can_collide: false,
            brute_force_all_slow: false,
            max_parts: 0,
            tolerance: 0.0,
        }
    }
}

impl QueryParams {
    /// True for Include (formerly Whitelist), false for Exclude/Blacklist.
    #[allow(dead_code)]
    pub fn is_include(&self) -> bool {
        matches!(self.filter_type.name.as_str(), "Include" | "Whitelist")
    }
}

fn default_filter_type() -> LEnumItem {
    LEnumItem::from_name("RaycastFilterType", "Exclude")
        .or_else(|| LEnumItem::from_name("RaycastFilterType", "Blacklist"))
        .unwrap_or(LEnumItem {
            enum_type: "RaycastFilterType".into(),
            name: "Exclude".into(),
            value: 0,
        })
}

trait HasQuery: Sized + 'static {
    const NAME: &'static str;
    const OVERLAP: bool;
    fn q(&self) -> &QueryParams;
    fn q_mut(&mut self) -> &mut QueryParams;
}

#[derive(Debug, Clone, Default)]
pub struct LRaycastParams(pub QueryParams);
from_ud!(LRaycastParams, "RaycastParams");

#[derive(Debug, Clone, Default)]
pub struct LOverlapParams(pub QueryParams);
from_ud!(LOverlapParams, "OverlapParams");

impl HasQuery for LRaycastParams {
    const NAME: &'static str = "RaycastParams";
    const OVERLAP: bool = false;
    fn q(&self) -> &QueryParams {
        &self.0
    }
    fn q_mut(&mut self) -> &mut QueryParams {
        &mut self.0
    }
}

impl HasQuery for LOverlapParams {
    const NAME: &'static str = "OverlapParams";
    const OVERLAP: bool = true;
    fn q(&self) -> &QueryParams {
        &self.0
    }
    fn q_mut(&mut self) -> &mut QueryParams {
        &mut self.0
    }
}

fn query_fields<T: HasQuery, F: UserDataFields<T>>(f: &mut F) {
    f.add_meta_field("__type", T::NAME);
    f.add_field_method_get("FilterDescendantsInstances", |lua, this| {
        lua.create_sequence_from(this.q().filter.iter().cloned())
    });
    f.add_field_method_set("FilterDescendantsInstances", |_, this, t: Table| {
        this.q_mut().filter = t.sequence_values::<Value>().collect::<LResult<Vec<_>>>()?;
        Ok(())
    });
    f.add_field_method_get("FilterType", |_, this| Ok(this.q().filter_type.clone()));
    f.add_field_method_set("FilterType", |_, this, v: Value| {
        this.q_mut().filter_type = enum_arg(Some(&v), "RaycastFilterType", "Exclude")?;
        Ok(())
    });
    f.add_field_method_get("IgnoreWater", |_, this| Ok(this.q().ignore_water));
    f.add_field_method_set("IgnoreWater", |_, this, v: bool| {
        this.q_mut().ignore_water = v;
        Ok(())
    });
    f.add_field_method_get("CollisionGroup", |_, this| {
        Ok(this.q().collision_group.clone())
    });
    f.add_field_method_set("CollisionGroup", |_, this, v: String| {
        this.q_mut().collision_group = v;
        Ok(())
    });
    f.add_field_method_get("RespectCanCollide", |_, this| {
        Ok(this.q().respect_can_collide)
    });
    f.add_field_method_set("RespectCanCollide", |_, this, v: bool| {
        this.q_mut().respect_can_collide = v;
        Ok(())
    });
    f.add_field_method_get("BruteForceAllSlow", |_, this| {
        Ok(this.q().brute_force_all_slow)
    });
    f.add_field_method_set("BruteForceAllSlow", |_, this, v: bool| {
        this.q_mut().brute_force_all_slow = v;
        Ok(())
    });
    // IncludeInstances / ExcludeInstances: the filter list as a whitelist /
    // an ignore list (FilterDescendantsInstances + FilterType in one write).
    // Brushtool 2.1 sets them on OverlapParams for its brush sweeps; reading
    // gives the list while FilterType matches, else an empty table.
    for (name, include) in [("IncludeInstances", true), ("ExcludeInstances", false)] {
        f.add_field_method_get(name, move |lua, this| {
            if this.q().is_include() == include {
                lua.create_sequence_from(this.q().filter.iter().cloned())
            } else {
                lua.create_table()
            }
        });
        f.add_field_method_set(name, move |_, this, t: Table| {
            let q = this.q_mut();
            q.filter = t.sequence_values::<Value>().collect::<LResult<Vec<_>>>()?;
            q.filter_type = enum_arg(None, "RaycastFilterType", if include { "Include" } else { "Exclude" })?;
            Ok(())
        });
    }
    if T::OVERLAP {
        f.add_field_method_get("MaxParts", |_, this| Ok(this.q().max_parts as f64));
        f.add_field_method_set("MaxParts", |_, this, v: f64| {
            this.q_mut().max_parts = v.max(0.0) as i32;
            Ok(())
        });
        f.add_field_method_get("Tolerance", |_, this| Ok(this.q().tolerance as f64));
        f.add_field_method_set("Tolerance", |_, this, v: f64| {
            let f = v as f32;
            if !f.is_finite() || !(0.0..=0.0501).contains(&f) {
                return Err(mlua::Error::external(format!(
                    "Tolerance outside bounds: Expected 0 - 0.050000, got {f:.6}"
                )));
            }
            this.q_mut().tolerance = f;
            Ok(())
        });
    }
}

fn query_methods<T: HasQuery, M: UserDataMethods<T>>(m: &mut M) {
    m.add_method_mut("AddToFilter", |_, this, v: Value| {
        match &v {
            Value::Table(t) => {
                for item in t.sequence_values::<Value>() {
                    this.q_mut().filter.push(item?);
                }
            }
            Value::Nil => {}
            _ => this.q_mut().filter.push(v),
        }
        Ok(())
    });
    // Studio's text.
    m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
        let q = this.q();
        let filter = q
            .filter
            .iter()
            .map(|v| v.to_string().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(", ");
        let group = if q.collision_group.is_empty() { "Default" } else { q.collision_group.as_str() };
        Ok(if T::OVERLAP {
            format!(
                "OverlapParams{{MaxParts={}, Tolerance={}, BruteForceAllSlow={}, RespectCanCollide={}, CollisionGroup={group}, FilterDescendantsInstances={{{filter}}}}}",
                q.max_parts, q.tolerance, q.brute_force_all_slow, q.respect_can_collide
            )
        } else {
            format!(
                "RaycastParams{{IgnoreWater={}, BruteForceAllSlow={}, RespectCanCollide={}, CollisionGroup={group}, FilterDescendantsInstances={{{filter}}}}}",
                q.ignore_water, q.brute_force_all_slow, q.respect_can_collide
            )
        })
    });
    // Studio: two fresh params are ==.
    m.add_meta_function(MetaMethod::Eq, |_, (a, b): (mlua::AnyUserData, mlua::AnyUserData)| {
        let (Ok(a), Ok(b)) = (a.borrow::<T>(), b.borrow::<T>()) else { return Ok(false) };
        let (a, b) = (a.q(), b.q());
        Ok(a.filter == b.filter
            && a.filter_type == b.filter_type
            && a.ignore_water == b.ignore_water
            && a.collision_group == b.collision_group
            && a.respect_can_collide == b.respect_can_collide
            && a.brute_force_all_slow == b.brute_force_all_slow
            && a.max_parts == b.max_parts
            && a.tolerance == b.tolerance)
    });
}

impl UserData for LRaycastParams {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        query_fields(f);
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        query_methods(m);
    }
}

impl UserData for LOverlapParams {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        query_fields(f);
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        query_methods(m);
    }
}

/// The RaycastParams behind a Lua value (a snapshot), for WorldRoot:Raycast.
#[allow(dead_code)]
pub fn raycast_params(v: &Value) -> Option<QueryParams> {
    ud::<LRaycastParams>(v).map(|p| p.0)
}

/// The OverlapParams behind a Lua value (a snapshot), for GetPartBoundsInBox &co.
#[allow(dead_code)]
pub fn overlap_params(v: &Value) -> Option<QueryParams> {
    ud::<LOverlapParams>(v).map(|p| p.0)
}

// ----------------------------------------------------------- RaycastResult

/// WorldRoot:Raycast's answer: read-only userdata as in Studio
///, `==` by content.
#[derive(Clone)]
pub struct LRaycastResult {
    pub instance: Value,
    /// The hit instance's name when the ray was cast (tostring).
    pub name: String,
    pub position: Vec3,
    pub normal: Vec3,
    pub distance: f32,
    pub material: Option<LEnumItem>,
}

impl UserData for LRaycastResult {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "RaycastResult");
        f.add_field_method_get("Instance", |_, r| Ok(r.instance.clone()));
        f.add_field_method_get("Position", |_, r| Ok(LVector3(r.position)));
        f.add_field_method_get("Normal", |_, r| Ok(LVector3(r.normal)));
        f.add_field_method_get("Distance", |_, r| Ok(r.distance as f64));
        f.add_field_method_get("Material", |lua, r| match &r.material {
            Some(m) => enum_value(lua, m.clone()),
            None => Ok(Value::Nil),
        });
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |lua, r, ()| {
            let live_name = if let Some(rf) = crate::runtime::opt_inst(&r.instance) {
                crate::runtime::world(lua)
                    .ok()
                    .and_then(|w| w.d().dom.get_by_ref(rf).map(|i| i.name.clone()))
                    .unwrap_or_default()
            } else {
                r.name.clone()
            };
            let v = |p: Vec3| format!("{}, {}, {}", fmt_g(p.x as f64, 9), fmt_g(p.y as f64, 9), fmt_g(p.z as f64, 9));
            Ok(format!(
                "RaycastResult{{{} @ {}; normal = {}; material = {}}}",
                live_name,
                v(r.position),
                v(r.normal),
                r.material.as_ref().map(|m| m.name.as_str()).unwrap_or("")
            ))
        });
        m.add_meta_function(MetaMethod::Eq, |_, (a, b): (Value, Value)| {
            let get = |v: &Value| match v {
                Value::UserData(u) => u.borrow::<LRaycastResult>().ok().map(|r| r.clone()),
                _ => None,
            };
            Ok(match (get(&a), get(&b)) {
                (Some(x), Some(y)) => {
                    x.instance == y.instance
                        && x.position == y.position
                        && x.normal == y.normal
                        && x.distance == y.distance
                        && x.material == y.material
                }
                _ => false,
            })
        });
    }
}

impl LRaycastResult {
    /// A throwaway value (for building the type's metatable).
    pub fn sample() -> Self {
        LRaycastResult {
            instance: Value::Nil,
            name: String::new(),
            position: Vec3::ZERO,
            normal: Vec3::Y,
            distance: 0.0,
            material: None,
        }
    }
}

// ----------------------------------------------------- CatalogSearchParams

/// A plain mutable property bag with the documented defaults.
#[derive(Debug, Clone)]
pub struct LCatalogSearchParams {
    pub props: Vec<(&'static str, Value)>,
}

impl UserData for LCatalogSearchParams {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "CatalogSearchParams");
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::Index, |_, this, key: String| {
            this.props
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| {
                    rt_err(format!(
                        "'{key}' is not a valid member of CatalogSearchParams"
                    ))
                })
        });
        m.add_meta_method_mut(
            MetaMethod::NewIndex,
            |_, this, (key, v): (String, Value)| {
                let slot = this
                    .props
                    .iter_mut()
                    .find(|(k, _)| *k == key)
                    .ok_or_else(|| {
                        rt_err(format!(
                            "{key} is not a valid member of CatalogSearchParams"
                        ))
                    })?;
                slot.1 = v;
                Ok(())
            },
        );
        // CatalogSearchParams{SearchKeyword=, CategoryFilter=None, …}: names
        // for enums, lists joined, in Studio's order.
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let text = |v: &Value| -> String {
                match v {
                    Value::Table(t) => t
                        .clone()
                        .sequence_values::<Value>()
                        .filter_map(|x| x.ok())
                        .map(|x| match ud::<LEnumItem>(&x) {
                            Some(e) => e.name,
                            None => x.to_string().unwrap_or_default(),
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                    Value::Boolean(b) => b.to_string(),
                    other => match ud::<LEnumItem>(other) {
                        Some(e) => e.name,
                        None => other.to_string().unwrap_or_default(),
                    },
                }
            };
            let get = |k: &str| {
                this.props.iter().find(|(n, _)| *n == k).map(|(_, v)| text(v)).unwrap_or_default()
            };
            let keys = [
                "SearchKeyword", "CategoryFilter", "SortType", "SortAggregation", "SalesTypeFilter",
                "CreatorName", "Limit", "CreatorType", "BundleTypes", "AssetTypes", "IncludeOffSale",
            ];
            let body = keys.iter().map(|k| format!("{k}={}", get(k))).collect::<Vec<_>>().join(", ");
            Ok(format!("CatalogSearchParams{{{body}}}"))
        });
        m.add_meta_function(MetaMethod::Eq, |_, (a, b): (mlua::AnyUserData, mlua::AnyUserData)| {
            let (Ok(a), Ok(b)) = (a.borrow::<LCatalogSearchParams>(), b.borrow::<LCatalogSearchParams>()) else {
                return Ok(false);
            };
            // Fresh params hold fresh (empty) tables: compare those by contents.
            let same = |x: &Value, y: &Value| match (x, y) {
                (Value::Table(p), Value::Table(q)) => {
                    p.raw_len() == q.raw_len()
                        && p.clone().sequence_values::<Value>().zip(q.clone().sequence_values::<Value>()).all(
                            |(u, v)| matches!((u, v), (Ok(u), Ok(v)) if u == v),
                        )
                }
                _ => x == y,
            };
            Ok(a.props.len() == b.props.len()
                && a.props.iter().zip(b.props.iter()).all(|((k, x), (l, y))| k == l && same(x, y)))
        });
    }
}

fn catalog_search_params(lua: &Lua) -> LResult<LCatalogSearchParams> {
    let e = |ty: &str, name: &str| -> LResult<Value> {
        match LEnumItem::from_name(ty, name) {
            Some(item) => Ok(enum_value(lua, item)?),
            None => Ok(Value::Nil),
        }
    };
    Ok(LCatalogSearchParams {
        props: vec![
            ("SearchKeyword", Value::String(lua.create_string("")?)),
            ("MinPrice", Value::Number(0.0)),
            ("MaxPrice", Value::Number(2_147_483_647.0)),
            ("SortType", e("CatalogSortType", "Relevance")?),
            ("SortAggregation", e("CatalogSortAggregation", "AllTime")?),
            ("CategoryFilter", e("CatalogCategoryFilter", "None")?),
            ("SalesTypeFilter", e("SalesTypeFilter", "All")?),
            ("BundleTypes", Value::Table(lua.create_table()?)),
            ("AssetTypes", Value::Table(lua.create_table()?)),
            ("IncludeOffSale", Value::Boolean(false)),
            ("CreatorName", Value::String(lua.create_string("")?)),
            ("CreatorType", e("CreatorTypeFilter", "All")?),
            ("CreatorId", Value::Number(0.0)),
            ("Limit", Value::Number(30.0)),
        ],
    })
}

// ------------------------------------------------------ Variant conversion

fn rv3(v: Vec3) -> rbx_types::Vector3 {
    rbx_types::Vector3::new(v.x, v.y, v.z)
}

fn rv3i(v: LVector3int16) -> rbx_types::Vector3int16 {
    rbx_types::Vector3int16::new(v.0[0], v.0[1], v.0[2])
}

fn gv3(v: rbx_types::Vector3) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn lv3i(v: rbx_types::Vector3int16) -> LVector3int16 {
    LVector3int16([v.x, v.y, v.z])
}

/// Lua value → property Variant for the datatypes above (NumberSequence, ColorSequence, NumberRange, Rect, PhysicalProperties (as Variant::PhysicalProperties(CustomPhysicalProperties)), Vector3int16, Vector2int16, Region3int16, Faces, Axes). None when `v` isn't one of them.
/// (Ray and Region3 are converted too.)
#[allow(dead_code)]
pub fn datatype_to_variant(v: &mlua::Value) -> Option<rbx_types::Variant> {
    use rbx_types::Variant as V;
    if let Some(p) = v3_opt(v) {
        return Some(V::Vector3(rbx_types::Vector3::new(p.0.x, p.0.y, p.0.z)));
    }
    let Value::UserData(u) = v else { return None };
    if let Ok(x) = u.borrow::<LNumberSequence>() {
        let keypoints = x
            .keypoints
            .iter()
            .map(|k| rbx_types::NumberSequenceKeypoint::new(k.time, k.value, k.envelope))
            .collect();
        return Some(V::NumberSequence(rbx_types::NumberSequence { keypoints }));
    }
    if let Ok(x) = u.borrow::<LColorSequence>() {
        let keypoints = x
            .keypoints
            .iter()
            .map(|k| {
                rbx_types::ColorSequenceKeypoint::new(
                    k.time,
                    rbx_types::Color3::new(k.value[0], k.value[1], k.value[2]),
                )
            })
            .collect();
        return Some(V::ColorSequence(rbx_types::ColorSequence { keypoints }));
    }
    if let Ok(x) = u.borrow::<LNumberRange>() {
        return Some(V::NumberRange(rbx_types::NumberRange::new(x.min, x.max)));
    }
    if let Ok(x) = u.borrow::<LRect>() {
        return Some(V::Rect(rbx_types::Rect::new(
            rbx_types::Vector2::new(x.min.x, x.min.y),
            rbx_types::Vector2::new(x.max.x, x.max.y),
        )));
    }
    if let Ok(x) = u.borrow::<LPhysicalProperties>() {
        if x.default {
            return Some(V::PhysicalProperties(rbx_types::PhysicalProperties::Default));
        }
        let c = rbx_types::CustomPhysicalProperties::new(
            x.density,
            x.friction,
            x.elasticity,
            x.friction_weight,
            x.elasticity_weight,
            x.acoustic_absorption,
        );
        return Some(V::PhysicalProperties(
            rbx_types::PhysicalProperties::Custom(c),
        ));
    }
    if let Ok(x) = u.borrow::<LVector3int16>() {
        return Some(V::Vector3int16(rv3i(*x)));
    }
    if let Ok(x) = u.borrow::<LVector2int16>() {
        return Some(V::Vector2int16(rbx_types::Vector2int16::new(
            x.0[0], x.0[1],
        )));
    }
    if let Ok(x) = u.borrow::<LRegion3int16>() {
        return Some(V::Region3int16(rbx_types::Region3int16::new(
            rv3i(x.min),
            rv3i(x.max),
        )));
    }
    if let Ok(x) = u.borrow::<LFaces>() {
        return rbx_types::Faces::from_bits(x.0).map(V::Faces);
    }
    if let Ok(x) = u.borrow::<LAxes>() {
        return rbx_types::Axes::from_bits(x.0).map(V::Axes);
    }
    if let Ok(x) = u.borrow::<LRay>() {
        return Some(V::Ray(rbx_types::Ray::new(rv3(x.origin), rv3(x.direction))));
    }
    if let Ok(x) = u.borrow::<LRegion3>() {
        return Some(V::Region3(rbx_types::Region3::new(rv3(x.min), rv3(x.max))));
    }
    if let Ok(x) = u.borrow::<crate::runtime::domains::services::reflect::LCaps>() {
        let mut bits = 0u64;
        for name in &x.0 {
            let wire_name = match name.as_str() {
                "Avatar" => "AvatarAppearance",
                "AssetRequire" => "LoadUnownedAsset",
                other => other,
            };
            if let Some((bit, _)) = SECURITY_CAPABILITY_BITS.iter().find(|(_, n)| *n == wire_name) {
                bits |= 1u64 << bit;
            }
        }
        return Some(V::SecurityCapabilities(rbx_types::SecurityCapabilities::from_bits(bits)));
    }
    None
}

/// Property Variant → Lua value for the same types (None for other variants).
/// `PhysicalProperties::Default` maps to `Some(nil)`, like CustomPhysicalProperties.
#[allow(dead_code)]
/// SecurityCapabilities' bits (the wire's and the file's u64), by
/// capability: not the Enum.SecurityCapability values. Measured 2026-11-21:
/// Studio set each capability alone on a folder in a Team Create place and
/// rustudio read the bit it received (every one a plugin may set; Avatar and
/// AssetRequire are AvatarAppearance and LoadUnownedAsset there). The ones a
/// plugin can't set (Plugin, LocalUser, RobloxScript …) read as their bit's
/// number.
pub const SECURITY_CAPABILITY_BITS: [(u8, &str); 41] = [
    (8, "RunClientScript"), (9, "RunServerScript"), (11, "AccessOutsideWrite"), (16, "LoadUnownedAsset"),
    (17, "LoadString"), (18, "ScriptGlobals"), (19, "CreateInstances"), (20, "Basic"), (21, "Audio"),
    (22, "DataStore"), (23, "Network"), (24, "Physics"), (25, "UI"), (26, "CSG"), (27, "Chat"),
    (28, "Animation"), (29, "AvatarAppearance"), (30, "Input"), (31, "Environment"), (32, "RemoteEvent"),
    (33, "LegacySound"), (34, "Players"), (35, "CapabilityControl"), (36, "AssetRead"),
    (37, "AssetManagement"), (38, "DynamicGeneration"), (39, "PlatformAvatarEditing"),
    (40, "AssetCreateUpdate"), (41, "Capture"), (42, "SensitiveInput"), (43, "Monetization"),
    (44, "LoadOwnedAsset"), (45, "Social"), (46, "ServerCommunication"), (47, "Logging"),
    (48, "PromptExternalPurchase"), (49, "Groups"), (50, "Teleport"), (51, "Consequences"), (52, "Material"),
    (53, "AvatarBehavior"),
];

pub fn variant_to_datatype(
    lua: &mlua::Lua,
    v: &rbx_types::Variant,
) -> mlua::Result<Option<mlua::Value>> {
    use rbx_types::Variant as V;
    fn u<T: UserData + 'static>(lua: &Lua, x: T) -> LResult<Option<Value>> {
        Ok(Some(Value::UserData(lua.create_userdata(x)?)))
    }
    match v {
        V::SecurityCapabilities(c) => u(
            lua,
            crate::runtime::domains::services::reflect::LCaps(
                (0..64u8)
                    .filter(|n| c.bits() & (1u64 << n) != 0)
                    .map(|n| {
                        SECURITY_CAPABILITY_BITS
                            .iter()
                            .find(|(b, _)| *b == n)
                            .map_or_else(|| n.to_string(), |(_, name)| name.to_string())
                    })
                    .collect(),
            ),
        ),
        V::NumberSequence(s) => u(
            lua,
            LNumberSequence {
                keypoints: s
                    .keypoints
                    .iter()
                    .map(|k| LNumberSequenceKeypoint {
                        time: k.time,
                        value: k.value,
                        envelope: k.envelope,
                    })
                    .collect(),
            },
        ),
        V::ColorSequence(s) => u(
            lua,
            LColorSequence {
                keypoints: s
                    .keypoints
                    .iter()
                    .map(|k| LColorSequenceKeypoint {
                        time: k.time,
                        value: [k.color.r, k.color.g, k.color.b],
                    })
                    .collect(),
            },
        ),
        V::NumberRange(r) => u(
            lua,
            LNumberRange {
                min: r.min,
                max: r.max,
            },
        ),
        V::Rect(r) => u(
            lua,
            LRect {
                min: Vec2::new(r.min.x, r.min.y),
                max: Vec2::new(r.max.x, r.max.y),
            },
        ),
        V::PhysicalProperties(rbx_types::PhysicalProperties::Custom(c)) => u(
            lua,
            LPhysicalProperties(PhysicalProperties {
                density: c.density(),
                friction: c.friction(),
                elasticity: c.elasticity(),
                friction_weight: c.friction_weight(),
                elasticity_weight: c.elasticity_weight(),
                acoustic_absorption: c.acoustic_absorption(),
                default: false,
            }),
        ),
        V::PhysicalProperties(_) => Ok(Some(Value::Nil)),
        V::Vector3int16(x) => u(lua, lv3i(*x)),
        V::Vector2int16(x) => u(lua, LVector2int16([x.x, x.y])),
        V::Region3int16(r) => u(
            lua,
            LRegion3int16 {
                min: lv3i(r.min),
                max: lv3i(r.max),
            },
        ),
        V::Faces(x) => u(lua, LFaces(x.bits())),
        V::Axes(x) => u(lua, LAxes(x.bits())),
        V::Ray(r) => u(
            lua,
            LRay {
                origin: gv3(r.origin),
                direction: gv3(r.direction),
            },
        ),
        V::Region3(r) => u(
            lua,
            LRegion3 {
                min: gv3(r.min),
                max: gv3(r.max),
            },
        ),
        _ => Ok(None),
    }
}

// ------------------------------------------------------------ constructors

fn install_datatypes(lua: &Lua, g: &Table) -> LResult<()> {
    let ray = lua.create_table()?;
    ray.set(
        "new",
        lua.create_function(|_, args: mlua::MultiValue| {
            let o = if args.is_empty() { Vec3::ZERO } else { luau_ud::<LVector3>(&args, 1, "new", "Vector3")?.0 };
            let d = if args.len() < 2 { Vec3::ZERO } else { luau_ud::<LVector3>(&args, 2, "new", "Vector3")?.0 };
            Ok(LRay { origin: o, direction: d })
        })?,
    )?;
    g.set("Ray", ray)?;

    let r3 = lua.create_table()?;
    r3.set(
        "new",
        lua.create_function(|_, args: mlua::MultiValue| {
            let a = if args.is_empty() { Vec3::ZERO } else { luau_ud::<LVector3>(&args, 1, "new", "Vector3")?.0 };
            let b = if args.len() < 2 { Vec3::ZERO } else { luau_ud::<LVector3>(&args, 2, "new", "Vector3")?.0 };
            Ok(LRegion3 { min: a, max: b })
        })?,
    )?;
    g.set("Region3", r3)?;

    let r3i = lua.create_table()?;
    r3i.set(
        "new",
        lua.create_function(|_, args: mlua::MultiValue| {
            let z = LVector3int16([0; 3]);
            let a = if args.is_empty() { z } else { luau_ud::<LVector3int16>(&args, 1, "new", "Vector3int16")? };
            let b = if args.len() < 2 { z } else { luau_ud::<LVector3int16>(&args, 2, "new", "Vector3int16")? };
            Ok(LRegion3int16 { min: a, max: b })
        })?,
    )?;
    g.set("Region3int16", r3i)?;
    let v3i = lua.create_table()?;
    v3i.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            Ok(LVector3int16(
                [0, 1, 2].map(|i| to_i16(a.get(i).and_then(num).unwrap_or(0.0))),
            ))
        })?,
    )?;
    g.set("Vector3int16", v3i)?;

    let v2i = lua.create_table()?;
    v2i.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            Ok(LVector2int16(
                [0, 1].map(|i| to_i16(a.get(i).and_then(num).unwrap_or(0.0))),
            ))
        })?,
    )?;
    g.set("Vector2int16", v2i)?;

    let nr = lua.create_table()?;
    nr.set(
        "new",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let lo = luau_num_arg(lua, &args, 1, "new")? as f32;
            let hi = args
                .get(1)
                .and_then(|v| lua.coerce_number(v.clone()).ok().flatten())
                .map(|x| x as f32)
                .unwrap_or(lo);
            if hi < lo {
                return Err(rt_err("NumberRange: invalid range"));
            }
            Ok(LNumberRange { min: lo, max: hi })
        })?,
    )?;
    g.set("NumberRange", nr)?;

    let nsk = lua.create_table()?;
    nsk.set(
        "new",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let t = luau_num_arg(lua, &args, 1, "new")? as f32;
            let v = luau_num_arg(lua, &args, 2, "new")? as f32;
            let e = args
                .get(2)
                .and_then(|v| lua.coerce_number(v.clone()).ok().flatten())
                .unwrap_or(0.0) as f32;
            Ok(LNumberSequenceKeypoint { time: t, value: v, envelope: e })
        })?,
    )?;
    g.set("NumberSequenceKeypoint", nsk)?;

    let fck = lua.create_table()?;
    fck.set(
        "new",
        lua.create_function(|_, (t, v, mode): (f32, f32, Option<Value>)| {
            Ok(LFloatCurveKey {
                time: t,
                value: v,
                interpolation: enum_arg(mode.as_ref(), "KeyInterpolationMode", "Cubic")?,
                left_tangent: None,
                right_tangent: None,
            })
        })?,
    )?;
    g.set("FloatCurveKey", fck)?;

    let ns = lua.create_table()?;
    ns.set("new", lua.create_function(|lua, a: mlua::Variadic<Value>| {
        let kp = |time, value| LNumberSequenceKeypoint { time, value, envelope: 0.0 };
        let mut keypoints = match (a.first(), a.get(1)) {
            (Some(Value::Table(t)), _) => keypoint_list::<LNumberSequenceKeypoint>(t, "NumberSequence")?,
            (Some(x), None) if lua.coerce_number(x.clone())?.is_some() => {
                let v0 = lua.coerce_number(x.clone())?.unwrap() as f32;
                vec![kp(0.0, v0), kp(1.0, v0)]
            }
            (Some(x), Some(y)) if lua.coerce_number(x.clone())?.is_some() => {
                let v0 = lua.coerce_number(x.clone())?.unwrap() as f32;
                let Some(v1) = lua.coerce_number(y.clone())? else {
                    return Err(rt_err("NumberSequence.new() arg #2: Number expected."));
                };
                vec![kp(0.0, v0), kp(1.0, v1 as f32)]
            }
            _ => return Err(rt_err("NumberSequence.new(): table of NumberSequenceKeypoints expected.")),
        };
        check_keypoints("NumberSequence", &keypoints.iter().map(|k| k.time).collect::<Vec<_>>())?;
        keypoints[0].time = 0.0;
        if let Some(last) = keypoints.last_mut() {
            last.time = 1.0;
        }
        Ok(LNumberSequence { keypoints })
    })?)?;
    g.set("NumberSequence", ns)?;

    let csk = lua.create_table()?;
    csk.set(
        "new",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let t = luau_num_arg(lua, &args, 1, "new")? as f32;
            let Some(c) = args.get(1).and_then(ud::<LColor3>) else {
                return Err(rt_err("could not parse arg #2 to ColorSequenceKeypoint.new(), Color3 expected."));
            };
            Ok(LColorSequenceKeypoint { time: t, value: c.0 })
        })?,
    )?;
    g.set("ColorSequenceKeypoint", csk)?;

    let cs = lua.create_table()?;
    cs.set("new", lua.create_function(|_, a: mlua::Variadic<Value>| {
        let kp = |time, c: LColor3| LColorSequenceKeypoint { time, value: c.0 };
        let mut keypoints = match (a.first(), a.first().and_then(ud::<LColor3>)) {
            (Some(Value::Table(t)), _) => keypoint_list::<LColorSequenceKeypoint>(t, "ColorSequence")?,
            (_, Some(c0)) => {
                let c1 = a.get(1).and_then(ud::<LColor3>).unwrap_or(c0);
                vec![kp(0.0, c0), kp(1.0, c1)]
            }
            _ => return Err(rt_err("ColorSequence.new(): table expected.")),
        };
        check_keypoints("ColorSequence", &keypoints.iter().map(|k| k.time).collect::<Vec<_>>())?;
        keypoints[0].time = 0.0;
        if let Some(last) = keypoints.last_mut() {
            last.time = 1.0;
        }
        Ok(LColorSequence { keypoints })
    })?)?;
    g.set("ColorSequence", cs)?;

    let rect = lua.create_table()?;
    rect.set(
        "new",
        lua.create_function(|lua, args: mlua::MultiValue| match args.len() {
            0 => Ok(LRect { min: Vec2::ZERO, max: Vec2::ZERO }),
            2 => {
                let lo = luau_ud::<LVector2>(&args, 1, "new", "Vector2")?.0;
                let hi = luau_ud::<LVector2>(&args, 2, "new", "Vector2")?.0;
                Ok(LRect { min: lo.min(hi), max: hi.max(lo) })
            }
            4 => {
                let c = |i: usize| args.get(i).and_then(|v| lua.coerce_number(v.clone()).ok().flatten()).unwrap_or(0.0) as f32;
                let lo = Vec2::new(c(0), c(1));
                let hi = Vec2::new(c(2), c(3));
                Ok(LRect { min: lo.min(hi), max: lo.max(hi) })
            }
            n => Err(rt_err(format!("Invalid number of arguments: {n}"))),
        })?,
    )?;
    g.set("Rect", rect)?;

    let pp = lua.create_table()?;
    pp.set("new", lua.create_function(|lua, a: mlua::Variadic<Value>| {
        match a.len() {
            1 => {
                if let Some(m) = a.first().and_then(ud::<LEnumItem>) {
                    if m.enum_type != "Material" {
                        return Err(rt_err("PhysicalProperties.new with 1 argument expects Enum.Material inputs"));
                    }
                    return Ok(LPhysicalProperties::for_material(&m.name));
                }
                if let Value::String(s) = &a[0] {
                    let name = s.to_string_lossy();
                    if LEnumItem::from_name("Material", &name).is_some() {
                        return Ok(LPhysicalProperties::for_material(&name));
                    }
                }
                Ok(LPhysicalProperties(PhysicalProperties {
                    default: true,
                    ..*LPhysicalProperties::for_material("Plastic")
                }))
            }
            3 | 5 | 6 => {
                let n = |i: usize| a.get(i).and_then(|v| lua.coerce_number(v.clone()).ok().flatten()).unwrap_or(0.0) as f32;
                let opt = |i: usize, d: f32| a.get(i).map_or(d, |v| lua.coerce_number(v.clone()).ok().flatten().unwrap_or(0.0) as f32);
                Ok(LPhysicalProperties(PhysicalProperties {
                    density: n(0),
                    friction: n(1),
                    elasticity: n(2),
                    friction_weight: opt(3, 1.0),
                    elasticity_weight: opt(4, 1.0),
                    acoustic_absorption: opt(5, DEFAULT_ACOUSTIC_ABSORPTION),
                    default: false,
                }
                .clamped()))
            }
            count => Err(rt_err(format!(
                "Invalid number of arguments: {count}. Four ways to call PhysicalProperties.new:\n\t\t\t\t\t1. new(material: Material)  -- returns default properties for the given material\n\t\t\t\t\t2. new(density: number, friction: number, elasticity: number)\n\t\t\t\t\t3. new(density: number, friction: number, elasticity: number, frictionWeight: number, elasticityWeight: number)\n\t\t\t\t\t4. new(density: number, friction: number, elasticity: number, frictionWeight: number, elasticityWeight: number, acousticAbsorption: number)\n"
            ))),
        }
    })?)?;
    g.set("PhysicalProperties", pp)?;

    let ti = lua.create_table()?;
    ti.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            let strict_num = |v: &Value| -> Option<f64> {
                match v {
                    Value::Number(n) => Some(*n),
                    Value::Integer(n) => Some(*n as f64),
                    _ => None,
                }
            };
            let strict_enum = |v: &Value, ty: &str| -> Option<LEnumItem> {
                if let Some(e) = ud::<LEnumItem>(v) {
                    return (e.enum_type == ty).then_some(e);
                }
                let n = strict_num(v)?;
                if !n.is_finite() || n < 0.0 || n >= u32::MAX as f64 {
                    return None;
                }
                LEnumItem::from_value(ty, n.trunc() as u32)
            };
            let time = match a.first() {
                None => 1.0,
                Some(v) => strict_num(v)
                    .ok_or_else(|| rt_err("TweenInfo.new first argument expects a number for time."))?,
            };
            let easing_style = match a.get(1) {
                None => LEnumItem::from_name("EasingStyle", "Quad").unwrap(),
                Some(v) => strict_enum(v, "EasingStyle")
                    .ok_or_else(|| rt_err("TweenInfo.new second argument expects Enum.EasingStyle input"))?,
            };
            if matches!(easing_style.name.as_str(), "Spring" | "Bezier") {
                return Err(rt_err(
                    "TweenInfo.new does not support Enum.EasingStyle.Spring or Enum.EasingStyle.Bezier",
                ));
            }
            let easing_direction = match a.get(2) {
                None => LEnumItem::from_name("EasingDirection", "Out").unwrap(),
                Some(v) => strict_enum(v, "EasingDirection")
                    .ok_or_else(|| rt_err("TweenInfo.new third argument expects Enum.EasingDirection input"))?,
            };
            let rep_f = match a.get(3) {
                None => 0.0,
                Some(v) => strict_num(v)
                    .ok_or_else(|| rt_err("TweenInfo.new fourth arg should be a number for RepeatCount."))?,
            };
            let repeat_count = if !rep_f.is_finite() || rep_f < i32::MIN as f64 || rep_f >= 2147483648.0 {
                i32::MIN
            } else {
                rep_f as i32
            };
            let reverses = match a.get(4) {
                None => false,
                Some(Value::Boolean(b)) => *b,
                Some(_) => {
                    return Err(rt_err("TweenInfo.new fifth arg should be a boolean for Reverses."));
                }
            };
            let delay_time = match a.get(5) {
                None => 0.0,
                Some(v) => strict_num(v)
                    .ok_or_else(|| rt_err("TweenInfo.new sixth arg should be a number for DelayTime."))?,
            };
            Ok(LTweenInfo {
                time,
                easing_style,
                easing_direction,
                repeat_count,
                reverses,
                delay_time,
            })
        })?,
    )?;
    g.set("TweenInfo", ti)?;

    let rnd = lua.create_table()?;
    rnd.set(
        "new",
        lua.create_function(|lua, args: mlua::Variadic<Value>| {
            if args.is_empty() || matches!(args.first(), Some(Value::Nil)) {
                return Ok(LRandom::from_entropy(lua));
            }
            match lua.coerce_number(args[0].clone())? {
                Some(s) => Ok(LRandom::new(LRandom::seed_bits(s))),
                None => Err(crate::cmeta::located(format!(
                    "invalid argument #1 to 'new' (number expected, got {})",
                    crate::cmeta::type_name(&args[0])
                ))),
            }
        })?,
    )?;
    g.set("Random", rnd)?;

    let dt = lua.create_table()?;
    dt.set("now", lua.create_function(|_, ()| Ok(LDateTime::now()))?)?;
    dt.set(
        "fromUnixTimestamp",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let s = if args.is_empty() {
                0.0
            } else {
                luau_num_arg(lua, &args, 1, "fromUnixTimestamp")?
            };
            let sec = s.trunc();
            if !sec.is_finite()
                || sec < LDateTime::MIN_SECS as f64
                || sec > LDateTime::MAX_SECS as f64
            {
                return Err(rt_err(
                    "Error interpreting timestamp as a precise point in time. Fields out of range. UnixTimestamp should be between -17987443200 and 253402300799.",
                ));
            }
            Ok(LDateTime {
                millis: (sec as i64) * 1000,
            })
        })?,
    )?;
    dt.set(
        "fromUnixTimestampMillis",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let ms = if args.is_empty() {
                0.0
            } else {
                luau_num_arg(lua, &args, 1, "fromUnixTimestampMillis")?
            };
            let m = ms.trunc();
            if !m.is_finite()
                || m < LDateTime::MIN_MILLIS as f64
                || m > LDateTime::MAX_MILLIS as f64
            {
                return Err(rt_err(
                    "Error interpreting timestampMillis as a precise point in time. Fields out of range. UnixTimestampMillis should be between -17987443200000 and 253402300799999.",
                ));
            }
            Ok(LDateTime { millis: m as i64 })
        })?,
    )?;
    let make_from_parts = |fname: &'static str| {
        lua.create_function(move |lua, args: mlua::MultiValue| {
            let i32_unit = |v: f64| -> i32 {
                let w = v.trunc();
                if (-2_147_483_648.0..=2_147_483_647.0).contains(&w) {
                    w as i32
                } else {
                    i32::MIN
                }
            };
            for i in (0..args.len().min(7)).rev() {
                luau_num_arg(lua, &args, i + 1, fname)?;
            }
            let opt_num = |idx: usize| -> LResult<Option<f64>> {
                match args.get(idx) {
                    None => Ok(None),
                    Some(_) => Ok(Some(luau_num_arg(lua, &args, idx + 1, fname)?)),
                }
            };
            let y = opt_num(0)?.map_or(1970, i32_unit) as i64;
            let mo = opt_num(1)?.map_or(1, i32_unit) as i64;
            let d = opt_num(2)?.map_or(1, i32_unit) as i64;
            let time_unit = |idx: usize| -> LResult<i64> {
                Ok(match opt_num(idx)?.map_or(0, i32_unit) {
                    i32::MIN => 2_147_483_648,
                    n => n as i64,
                })
            };
            let h = time_unit(3)?;
            let mi = time_unit(4)?;
            let s = time_unit(5)?;
            let ms = match opt_num(6)? {
                None => 0i64,
                Some(m) => {
                    let micros = m.trunc() * 1000.0;
                    if (-2_147_483_648.0..=2_147_483_647.0).contains(&micros) {
                        (micros as i64).div_euclid(1000)
                    } else {
                        (-2_147_483_648_i64).div_euclid(1000)
                    }
                }
            };
            LDateTime::from_universal_checked(y, mo, d, h, mi, s, ms)
        })
    };
    dt.set("fromUniversalTime", make_from_parts("fromUniversalTime")?)?;
    dt.set("fromLocalTime", make_from_parts("fromLocalTime")?)?;
    dt.set(
        "fromIsoDate",
        lua.create_function(|lua, args: mlua::MultiValue| {
            if args.is_empty() {
                return Ok(None);
            }
            let s = luau_str_arg(lua, &args, 1, "fromIsoDate")?;
            Ok(LDateTime::parse_iso(&s))
        })?,
    )?;
    g.set("DateTime", dt)?;

    let faces = lua.create_table()?;
    faces.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            let mut bits = 0u8;
            for v in a.iter() {
                // Studio ignores anything else (Faces.new("a") is empty).
                let Some(e) = ud::<LEnumItem>(v) else { continue };
                if let Some(i) = FACE_NAMES.iter().position(|n| *n == e.name) {
                    bits |= 1 << i;
                }
            }
            Ok(LFaces(bits))
        })?,
    )?;
    g.set("Faces", faces)?;

    let axes = lua.create_table()?;
    axes.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            let mut bits = 0u8;
            for v in a.iter() {
                let Some(e) = ud::<LEnumItem>(v) else { continue };
                let i = match e.name.as_str() {
                    "X" | "Right" | "Left" => 0,
                    "Y" | "Top" | "Bottom" => 1,
                    "Z" | "Back" | "Front" => 2,
                    _ => continue,
                };
                bits |= 1 << i;
            }
            Ok(LAxes(bits))
        })?,
    )?;
    g.set("Axes", axes)?;

    let rp = lua.create_table()?;
    rp.set(
        "new",
        lua.create_function(|_, ()| Ok(LRaycastParams::default()))?,
    )?;
    g.set("RaycastParams", rp)?;
    let op = lua.create_table()?;
    op.set(
        "new",
        lua.create_function(|_, ()| Ok(LOverlapParams::default()))?,
    )?;
    g.set("OverlapParams", op)?;
    let csp = lua.create_table()?;
    csp.set(
        "new",
        lua.create_function(|lua, ()| catalog_search_params(lua))?,
    )?;
    g.set("CatalogSearchParams", csp)?;
    let sc = lua.create_table()?;
    sc.set(
        "new",
        lua.create_function(|_, args: mlua::MultiValue| {
            let mut out = Vec::new();
            for v in args {
                let name = match &v {
                    Value::UserData(u) => {
                        let e = u
                            .borrow::<LEnumItem>()
                            .map_err(|_| mlua::Error::runtime("Expected Enum.SecurityCapability"))?;
                        if e.enum_type != "SecurityCapability" {
                            return Err(mlua::Error::runtime("Expected Enum.SecurityCapability"));
                        }
                        e.name.clone()
                    }
                    Value::String(s) => s.to_string_lossy(),
                    _ => return Err(mlua::Error::runtime("Expected Enum.SecurityCapability")),
                };
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            Ok(crate::runtime::domains::services::reflect::LCaps(out))
        })?,
    )?;
    sc.set(
        "fromCurrent",
        lua.create_function(|lua, ()| {
            let bits = crate::runtime::security::current_capabilities_bits(lua);
            Ok(crate::runtime::domains::services::reflect::LCaps::from_bits(bits))
        })?,
    )?;
    g.set("SecurityCapabilities", sc)?;
    let dwpgi = lua.create_table()?;
    dwpgi.set(
        "new",
        lua.create_function(|_, a: mlua::Variadic<Value>| {
            let dock_state = match a.first() {
                None | Some(Value::Nil) => LEnumItem {
                    enum_type: "InitialDockState".into(),
                    name: "Right".into(),
                    value: 0,
                },
                Some(Value::Integer(n)) => {
                    LEnumItem::from_value("InitialDockState", *n as u32).ok_or_else(|| {
                        rt_err("DockWidgetPluginGuiInfo.new first argument expects InitialDockState input")
                    })?
                }
                Some(Value::Number(n)) => {
                    LEnumItem::from_value("InitialDockState", *n as u32).ok_or_else(|| {
                        rt_err("DockWidgetPluginGuiInfo.new first argument expects InitialDockState input")
                    })?
                }
                Some(v) => match ud::<LEnumItem>(v) {
                    Some(e) if e.enum_type == "InitialDockState" => e,
                    _ => {
                        return Err(rt_err(
                            "DockWidgetPluginGuiInfo.new first argument expects InitialDockState input",
                        ))
                    }
                },
            };
            let n = |i: usize| -> i32 {
                let v = a.get(i).and_then(num).unwrap_or(0.0);
                if v >= i32::MIN as f64 && v <= i32::MAX as f64 {
                    v as i32
                } else {
                    i32::MIN
                }
            };
            let truthy = |i: usize| !matches!(a.get(i), None | Some(Value::Nil | Value::Boolean(false)));
            Ok(LDockWidgetPluginGuiInfo {
                initial_dock_state: dock_state,
                initial_enabled: truthy(1),
                initial_enabled_should_override_restore: truthy(2),
                floating_x_size: n(3),
                floating_y_size: n(4),
                min_width: n(5),
                min_height: n(6),
            })
        })?,
    )?;
    g.set("DockWidgetPluginGuiInfo", dwpgi)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lua() -> Lua {
        let lua = Lua::new();
        install(&lua, &lua.globals()).expect("install");
        lua
    }

    fn eval<T: FromLua>(lua: &Lua, src: &str) -> T {
        lua.load(src)
            .eval()
            .unwrap_or_else(|e| panic!("{src}\n=> {e}"))
    }

    /// WCAG contrast as the player computes it: black on white is 21:1, a
    /// colour against itself 1:1; the most contrasting candidate wins (the
    /// first on a tie), black or white when none is given.
    #[test]
    fn color3_contrast_ratio_and_contrasting_color() {
        assert!((contrast_ratio([0.0; 3], [1.0; 3]) - 21.0).abs() < 1e-4);
        assert!((contrast_ratio([0.3, 0.6, 0.9], [0.3, 0.6, 0.9]) - 1.0).abs() < 1e-6);
        // #767676 is the classic 4.54:1 grey on white.
        let g = 0x76 as f32 / 255.0;
        assert!((contrast_ratio([g; 3], [1.0; 3]) - 4.54).abs() < 0.01);
        assert_eq!(contrasting_color([0.1; 3], &[]).0, [1.0; 3]);
        assert_eq!(contrasting_color([0.9; 3], &[]).0, [0.0; 3]);
        let red = LColor3([1.0, 0.0, 0.0]);
        let navy = LColor3([0.0, 0.0, 0.5]);
        assert_eq!(contrasting_color([1.0; 3], &[red, navy]).0, navy.0);
        assert_eq!(contrasting_color([1.0; 3], &[red, red]).0, red.0);
        let lua = lua();
        let err = lua.load("return Color3.new(1, 1, 1):GetContrastingColor()").exec().unwrap_err().to_string();
        assert!(err.contains("Color3:GetContrastingColor is not yet enabled"), "{err}");
    }

    /// Studio's answers (offline Studio, round 19), as GetComponents' 9 rotation numbers.
    #[test]
    fn look_at_vertical_like_studio() {
        let lua = lua();
        let cases: [(&str, [f64; 9]); 5] = [
            ("CFrame.lookAt(Vector3.zero, Vector3.new(0, -1, 0))", [0., 1., 0., 0., 0., 1., 1., 0., 0.]),
            ("CFrame.lookAt(Vector3.zero, Vector3.new(0, 1, 0))", [0., 1., 0., 0., 0., -1., -1., 0., 0.]),
            ("CFrame.lookAt(Vector3.zero, Vector3.new(0, -1, -0.00001))", [1., 0., 0., 0., 1e-5, 1., 0., -1., 1e-5]),
            ("CFrame.lookAt(Vector3.zero, Vector3.new(0, -1, 0), Vector3.xAxis)", [0., 1., 0., 0., 0., 1., 1., 0., 0.]),
            ("CFrame.new(Vector3.zero, Vector3.new(0, -1, -0.00001))", [0., 1., 0., -1e-5, 0., 1., 1., 0., 1e-5]),
        ];
        for (src, want) in cases {
            let got: Vec<f64> = eval(&lua, &format!("{{select(4, ({src}):GetComponents())}}"));
            for (g, w) in got.iter().zip(want) {
                assert!((g - w).abs() < 1e-4, "{src}: {got:?} vs Studio {want:?}");
            }
        }
    }

    #[test]
    fn ltypes_typeof_all() {
        let lua = lua();
        let cases = [
            ("Vector3.new()", "Vector3"),
            ("Vector2.new()", "Vector2"),
            ("CFrame.new()", "CFrame"),
            ("Color3.new()", "Color3"),
            ("BrickColor.new(1)", "BrickColor"),
            ("UDim.new()", "UDim"),
            ("UDim2.new()", "UDim2"),
            ("Enum.Material.Plastic", "EnumItem"),
            ("Enum.Material", "Enum"),
            ("Enum", "Enums"),
            ("Ray.new(Vector3.new(), Vector3.new(0,0,1))", "Ray"),
            ("Region3.new(Vector3.new(), Vector3.one)", "Region3"),
            (
                "Region3int16.new(Vector3int16.new(), Vector3int16.new(1,1,1))",
                "Region3int16",
            ),
            ("Vector3int16.new(1,2,3)", "Vector3int16"),
            ("Vector2int16.new(1,2)", "Vector2int16"),
            ("NumberRange.new(1)", "NumberRange"),
            ("NumberSequenceKeypoint.new(0, 1)", "NumberSequenceKeypoint"),
            ("NumberSequence.new(1)", "NumberSequence"),
            (
                "ColorSequenceKeypoint.new(0, Color3.new())",
                "ColorSequenceKeypoint",
            ),
            ("ColorSequence.new(Color3.new())", "ColorSequence"),
            ("Rect.new(0,0,1,1)", "Rect"),
            (
                "PhysicalProperties.new(Enum.Material.Wood)",
                "PhysicalProperties",
            ),
            ("TweenInfo.new()", "TweenInfo"),
            ("Random.new(1)", "Random"),
            ("DateTime.now()", "DateTime"),
            ("Faces.new()", "Faces"),
            ("Axes.new()", "Axes"),
            ("RaycastParams.new()", "RaycastParams"),
            ("OverlapParams.new()", "OverlapParams"),
            ("CatalogSearchParams.new()", "CatalogSearchParams"),
        ];
        for (expr, ty) in cases {
            let got: String = eval(&lua, &format!("return typeof({expr})"));
            assert_eq!(got, ty, "typeof({expr})");
        }
    }

    #[test]
    fn ltypes_cframe_and_vector_extras() {
        let lua = lua();
        let ok: bool = eval(
            &lua,
            r#"
            local a = CFrame.fromEulerAnglesXYZ(0.3, 0.5, 0.7)
            local b = CFrame.fromEulerAngles(0.3, 0.5, 0.7, Enum.RotationOrder.XYZ)
            local c = CFrame.fromEulerAngles(0.3, 0.5, 0.7)
            local d = CFrame.fromEulerAnglesYXZ(0.3, 0.5, 0.7)
            local e = CFrame.fromEulerAngles(0.3, 0.5, 0.7, Enum.RotationOrder.YXZ)
            local x, y, z = d:ToEulerAnglesYXZ()
            local x2, y2, z2 = a:ToEulerAngles(Enum.RotationOrder.XYZ)
            local m = CFrame.fromMatrix(Vector3.new(1,2,3), Vector3.xAxis, Vector3.yAxis)
            local la = CFrame.lookAlong(Vector3.new(), Vector3.new(0,0,-5))
            local o = CFrame.new(0,0,0, 2,0,0, 0,1,0, 0,0,1):Orthonormalize()
            local _h, _s, v = Color3.toHSV(Color3.new(0.5, 0.25, 0))
            return a:FuzzyEq(b) and a:FuzzyEq(c) and d:FuzzyEq(e)
                and math.abs(x - 0.3) < 1e-4 and math.abs(y - 0.5) < 1e-4 and math.abs(z - 0.7) < 1e-4
                and math.abs(x2 - 0.3) < 1e-4 and math.abs(y2 - 0.5) < 1e-4 and math.abs(z2 - 0.7) < 1e-4
                and m.Position == Vector3.new(1,2,3) and m.ZVector == Vector3.zAxis
                and la.LookVector:FuzzyEq(Vector3.new(0,0,-1))
                and o.RightVector:FuzzyEq(Vector3.xAxis)
                and Vector3.FromAxis(Enum.Axis.Y) == Vector3.yAxis
                and Vector3.fromAxis(Enum.Axis.Y) == Vector3.yAxis
                and Vector3.fromAxis(Enum.Axis.Z) == Vector3.zAxis
                and Vector3.fromNormalId(Enum.NormalId.Top) == Vector3.yAxis
                and Vector3.fromNormalId(Enum.NormalId.Left) == -Vector3.xAxis
                and Vector3.min(Vector3.new(1, 5, 3), Vector3.new(4, 2, 0)) == Vector3.new(1, 2, 0)
                and Vector3.max(Vector3.new(1, 5, 3), Vector3.new(4, 2, 0)) == Vector3.new(4, 5, 3)
                and Vector2.xAxis == Vector2.new(1, 0)
                and Vector2.yAxis == Vector2.new(0, 1)
                and Vector2.min(Vector2.new(1, 5), Vector2.new(4, 2)) == Vector2.new(1, 2)
                and Vector2.max(Vector2.new(1, 5), Vector2.new(4, 2)) == Vector2.new(4, 5)
                and typeof(PhysicalProperties.new({ Density = 0.0001, 0.3, 0.5 })) == "PhysicalProperties"
                and typeof(PhysicalProperties.new("bad")) == "PhysicalProperties"
                and math.abs(v - 0.5) < 1e-6
                and typeof(BrickColor.random()) == "BrickColor"
            "#,
        );
        assert!(ok);
    }

    #[test]
    fn ltypes_basic_constructors() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local r = Ray.new(Vector3.new(0,0,0), Vector3.new(0,0,10))
            local out = {}
            table.insert(out, tostring(r.Unit.Direction))
            table.insert(out, tostring(r:ClosestPoint(Vector3.new(3,0,4))))
            table.insert(out, tostring(r:Distance(Vector3.new(3,0,4))))
            local reg = Region3.new(Vector3.new(0,0,0), Vector3.new(2,4,6))
            table.insert(out, tostring(reg.CFrame.Position) .. "|" .. tostring(reg.Size))
            local g = Region3.new(Vector3.new(0.5,0.5,0.5), Vector3.new(3.5,3.5,3.5)):ExpandToGrid(4)
            table.insert(out, tostring(g.Size))
            local v = Vector3int16.new(1,2,3) + Vector3int16.new(1,1,1)
            table.insert(out, tostring(v * 2) .. "|" .. tostring(v / 2) .. "|" .. v.Z)
            table.insert(out, tostring(Vector2int16.new(5, -6) - Vector2int16.new(1, 1)))
            table.insert(out, tostring(Region3int16.new(Vector3int16.new(0,0,0), Vector3int16.new(1,2,3)).Max))
            local rc = Rect.new(Vector2.new(1,2), Vector2.new(4,6))
            table.insert(out, rc.Width .. "," .. rc.Height .. "|" .. tostring(Rect.new(0,0,3,3)))
            local nr = NumberRange.new(2)
            table.insert(out, nr.Min .. "," .. nr.Max .. "|" .. tostring(NumberRange.new(1, 5)))
            table.insert(out, tostring(pcall(NumberRange.new, 5, 1)))
            return table.concat(out, ";")
            "#,
        );
        assert_eq!(s, "0, 0, 1;0, 0, 4;3;1, 2, 3|2, 4, 6;4, 4, 4;4, 6, 8|1, 1, 2|4;4, -7;1, 2, 3;3,4|0, 0, 3, 3;2,2|1 5 ;false");
    }

    #[test]
    fn ltypes_sequences() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local out = {}
            local a = NumberSequence.new(0.5)
            table.insert(out, tostring(a))
            local b = NumberSequence.new({NumberSequenceKeypoint.new(0, 1, 0.5), NumberSequenceKeypoint.new(0.5, 2), NumberSequenceKeypoint.new(1, 3)})
            table.insert(out, #b.Keypoints .. " " .. b.Keypoints[1].Envelope .. " " .. b.Keypoints[2].Value)
            table.insert(out, tostring(pcall(NumberSequence.new, {NumberSequenceKeypoint.new(0.2, 1), NumberSequenceKeypoint.new(1, 1)})))
            table.insert(out, tostring(pcall(NumberSequence.new, {NumberSequenceKeypoint.new(0, 1), NumberSequenceKeypoint.new(0.5, 1)})))
            local c = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1))
            table.insert(out, tostring(c.Keypoints[2].Value) .. " " .. typeof(c.Keypoints[1]))
            table.insert(out, tostring(NumberSequence.new(1, 2) == NumberSequence.new(1, 2)))
            return table.concat(out, ";")
            "#,
        );
        assert_eq!(
            s,
            "0 0.5 0 1 0.5 0 ;3 0.5 2;false;false;0, 0, 1 ColorSequenceKeypoint;true"
        );
    }

    #[test]
    fn ltypes_physical_and_tween() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local p = PhysicalProperties.new(Enum.Material.Ice)
            local q = PhysicalProperties.new(1, 0.5, 0.25)
            local t = TweenInfo.new()
            local u = TweenInfo.new(2, Enum.EasingStyle.Linear, Enum.EasingDirection.InOut, 3, true, 0.5)
            return table.concat({
                string.format("%.3f %.2f %.2f %g", p.Density, p.Friction, p.Elasticity, p.FrictionWeight),
                tostring(q), q.ElasticityWeight,
                t.Time .. " " .. tostring(t.EasingStyle) .. " " .. tostring(t.EasingDirection) .. " " .. t.RepeatCount .. " " .. tostring(t.Reverses) .. " " .. t.DelayTime,
                tostring(t.EasingStyle == Enum.EasingStyle.Quad),
                tostring(u),
            }, ";")
            "#,
        );
        assert_eq!(
            s,
            "0.919 0.02 0.15 3;1, 0.5, 0.25, 1, 1, 1;1;1 Enum.EasingStyle.Quad Enum.EasingDirection.Out 0 false 0;true;\
             Time:2 DelayTime:0.5 RepeatCount:3 Reverses:True EasingDirection:InOut EasingStyle:Linear"
        );
    }

    #[test]
    fn ltypes_random_matches_studio() {
        // Studio's own numbers (tools/fidelity place_c_terrain.luau FIDRNG).
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local out = {}
            for _, seed in { 0, 1001, 123456789 } do
                local r = Random.new(seed)
                table.insert(out, string.format("%.17g,%.17g,%d,%d", r:NextNumber(), r:NextNumber(0, 1000), r:NextInteger(1, 1000000), r:NextInteger(-5, 5)))
            end
            return table.concat(out, ";")
            "#,
        );
        assert_eq!(
            s,
            "0.55145569047490739,17.231024361130142,334180,4;\
             0.11421535570982778,692.03661140012446,905151,-1;\
             0.16504106969308055,130.56711073615963,871626,4"
        );
    }

    /// GetEnumItems hands out the same EnumItem objects as Enum.X.Y, so
    /// they work as table keys (round 26: an admin script's mock DataStore).
    #[test]
    fn ltypes_enum_items_are_unique() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local t = {}
            for _, e in Enum.DataStoreRequestType:GetEnumItems() do t[e] = e.Name end
            return tostring(t[Enum.DataStoreRequestType.SetIncrementAsync]) .. " " .. tostring(rawequal(Enum.KeyCode.W, Enum.KeyCode:GetEnumItems()[table.find(Enum.KeyCode:GetEnumItems(), Enum.KeyCode.W)]))
            "#,
        );
        assert_eq!(s, "SetIncrementAsync true");
    }

    /// FloatCurveKey.new (round 26: Place D's second admin script haptics).
    #[test]
    fn ltypes_float_curve_key() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local k = FloatCurveKey.new(1, 0.5, Enum.KeyInterpolationMode.Constant)
            local c = FloatCurveKey.new(0, 2)
            c.RightTangent = 3
            return table.concat({typeof(k), k.Time, k.Value, k.Interpolation.Name,
                tostring(k.LeftTangent), c.Interpolation.Name, c.RightTangent}, " ")
            "#,
        );
        assert_eq!(s, "FloatCurveKey 1 0.5 Constant nil Cubic 3");
    }

    /// FloatCurveKey's Time, Value and Interpolation are writable, as in
    /// RobloxPlayer 0.747 (a game's anti-tamper script writes
    /// `key.Value` as it starts): numbers and numeric strings, NaN for
    /// anything else; Interpolation takes only a KeyInterpolationMode item.
    #[test]
    fn ltypes_float_curve_key_fields_are_writable() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local k = FloatCurveKey.new(1, 0.5)
            k.Value = 8
            k.Time = "2.5"
            k.Interpolation = Enum.KeyInterpolationMode.Linear
            local bad = FloatCurveKey.new(0, 1)
            bad.Value = {}
            local okType, eType = pcall(function() k.Interpolation = Enum.KeyCode.A end)
            local okNil, eNil = pcall(function() k.Interpolation = nil end)
            local function has(e, text) return tostring(string.find(tostring(e), text, 1, true) ~= nil) end
            return table.concat({k.Value, k.Time, k.Interpolation.Name, tostring(bad.Value ~= bad.Value),
                tostring(okType), has(eType, "Invalid type 'KeyCode' for enum 'KeyInterpolationMode'"),
                tostring(okNil), has(eNil, "Invalid value for enum 'KeyInterpolationMode'")}, " | ")
            "#,
        );
        assert_eq!(s, "8 | 2.5 | Linear | true | false | true | false | true");
    }

    #[test]
    fn ltypes_random_deterministic() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local a, b = Random.new(42), Random.new(42)
            for _ = 1, 100 do
                local x, y = a:NextNumber(), b:NextNumber()
                assert(x == y and x >= 0 and x <= 1)
                local i, j = a:NextInteger(-3, 3), b:NextInteger(-3, 3)
                assert(i == j and i >= -3 and i <= 3 and i == math.floor(i))
                local n = a:NextNumber(5, 6); b:NextNumber(5, 6)
                assert(n >= 5 and n <= 6)
            end
            local c = a:Clone()
            assert(c:NextInteger(1, 1000000) == a:NextInteger(1, 1000000))
            local v = a:NextUnitVector()
            assert(math.abs(v.Magnitude - 1) < 1e-4)
            local t = {1, 2, 3, 4, 5, 6, 7, 8}
            Random.new(7):Shuffle(t)
            local t2 = {1, 2, 3, 4, 5, 6, 7, 8}
            Random.new(7):Shuffle(t2)
            local sum = 0
            for i = 1, 8 do sum += t[i]; assert(t[i] == t2[i]) end
            assert(sum == 36)
            local sw = a:NextInteger(5, 1); assert(sw >= 1 and sw <= 5)
            return tostring(Random.new(1):NextInteger(1, 1e9) == Random.new(1):NextInteger(1, 1e9))
                .. tostring(Random.new(1):NextNumber() ~= Random.new(2):NextNumber())
            "#,
        );
        assert_eq!(s, "truetrue");
    }

    #[test]
    fn ltypes_datetime() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local d = DateTime.fromUniversalTime(2000, 1, 1)
            local out = { d.UnixTimestamp, d:ToIsoDate() }
            local e = DateTime.fromUnixTimestamp(946684800)
            table.insert(out, tostring(e == d))
            local t = DateTime.fromUnixTimestampMillis(1583188245123):ToUniversalTime()
            table.insert(out, string.format("%d-%d-%d %d:%d:%d.%d", t.Year, t.Month, t.Day, t.Hour, t.Minute, t.Second, t.Millisecond))
            local f = DateTime.fromUniversalTime(2020, 1, 2, 10, 30, 45)
            table.insert(out, f:ToIsoDate())
            table.insert(out, DateTime.fromIsoDate("2020-01-02T10:30:45Z").UnixTimestamp == f.UnixTimestamp and "iso-ok" or "iso-bad")
            table.insert(out, tostring(DateTime.fromIsoDate("2020-01-02T12:30:45+02:00") == f))
            table.insert(out, tostring(DateTime.fromIsoDate("not a date")))
            table.insert(out, f:FormatUniversalTime("dddd, MMMM D YYYY HH:mm:ss A [at] LT", "en-us"))
            table.insert(out, tostring(pcall(DateTime.fromUniversalTime, 2021, 2, 29)))
            table.insert(out, DateTime.fromUniversalTime(2024, 2, 29, 25):ToIsoDate())
            table.insert(out, DateTime.fromUniversalTime(1969, 12, 31, 23, 59, 59, 500).UnixTimestampMillis)
            table.insert(out, tostring(DateTime.fromUnixTimestamp(0).UnixTimestampMillis < DateTime.now().UnixTimestampMillis))
            return table.concat(out, ";")
            "#,
        );
        assert_eq!(
            s,
            "946684800;2000-01-01T00:00:00Z;true;2020-3-2 22:30:45.123;2020-01-02T10:30:45Z;iso-ok;true;nil;\
             Thursday, January 2 2020 10:30:45 AM at 10:30 AM;false;2024-03-01T01:00:00Z;-500;true"
        );
        // Calendar maths round trip across a wide range.
        for days in (-800_000i64..800_000).step_by(997) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }

    #[test]
    fn ltypes_faces_axes_params() {
        let lua = lua();
        let s: String = eval(
            &lua,
            r#"
            local f = Faces.new(Enum.NormalId.Top, Enum.NormalId.Front)
            local a = Axes.new(Enum.Axis.X, Enum.NormalId.Top)
            local rp = RaycastParams.new()
            local out = { tostring(f), tostring(f.Top), tostring(f.Left), tostring(a), tostring(a.Y), tostring(a.Z) }
            table.insert(out, tostring(rp.FilterType) .. " " .. #rp.FilterDescendantsInstances .. " " .. tostring(rp.IgnoreWater) .. " " .. rp.CollisionGroup)
            rp.FilterDescendantsInstances = {1, 2}
            rp.FilterType = Enum.RaycastFilterType.Include
            rp.IgnoreWater = true
            rp:AddToFilter({3})
            rp:AddToFilter(4)
            table.insert(out, tostring(rp.FilterType) .. " " .. #rp.FilterDescendantsInstances .. " " .. tostring(rp.IgnoreWater))
            local op = OverlapParams.new()
            op.MaxParts = 5
            table.insert(out, op.MaxParts .. " " .. tostring(pcall(function() rp.MaxParts = 1 end)))
            local c = CatalogSearchParams.new()
            c.SearchKeyword = "hat"
            table.insert(out, c.SearchKeyword .. " " .. c.Limit)
            return table.concat(out, ";")
            "#,
        );
        assert_eq!(s, "Top, Front;true;false;X, Y;true;false;Enum.RaycastFilterType.Exclude 0 false Default;Enum.RaycastFilterType.Include 4 true;5 false;hat 30");
    }

    #[test]
    fn ltypes_param_accessor() {
        let lua = lua();
        let v: Value = eval(&lua, "local p = RaycastParams.new(); p.FilterType = Enum.RaycastFilterType.Include; p.CollisionGroup = 'G'; return p");
        let q = raycast_params(&v).expect("params");
        assert!(q.is_include());
        assert_eq!(q.collision_group, "G");
        assert!(overlap_params(&v).is_none());
    }

    #[test]
    fn ltypes_variant_round_trips() {
        let lua = lua();
        let exprs = [
            "NumberSequence.new({NumberSequenceKeypoint.new(0, 1, 0.5), NumberSequenceKeypoint.new(0.4, 2), NumberSequenceKeypoint.new(1, 3)})",
            "ColorSequence.new({ColorSequenceKeypoint.new(0, Color3.new(1, 0, 0)), ColorSequenceKeypoint.new(1, Color3.new(0, 1, 0.5))})",
            "NumberRange.new(1, 4)",
            "Rect.new(1, 2, 3, 4)",
            "PhysicalProperties.new(2, 0.4, 0.3, 2, 3)",
            "Vector3int16.new(1, -2, 3)",
            "Vector2int16.new(7, 8)",
            "Region3int16.new(Vector3int16.new(0, 1, 2), Vector3int16.new(3, 4, 5))",
            "Faces.new(Enum.NormalId.Left, Enum.NormalId.Back)",
            "Axes.new(Enum.Axis.Z)",
            "Ray.new(Vector3.new(1, 2, 3), Vector3.new(0, -1, 0))",
            "Region3.new(Vector3.new(0, 0, 0), Vector3.new(1, 2, 3))",
        ];
        let check: mlua::Function = eval(
            &lua,
            "return function(a, b) return a == b and tostring(a) == tostring(b) end",
        );
        for expr in exprs {
            let v: Value = eval(&lua, &format!("return {expr}"));
            let variant =
                datatype_to_variant(&v).unwrap_or_else(|| panic!("no variant for {expr}"));
            let back = variant_to_datatype(&lua, &variant)
                .expect("convert")
                .expect("some");
            assert_eq!(datatype_to_variant(&back), Some(variant), "{expr}");
            assert!(check.call::<bool>((v, back)).expect("call"), "{expr}");
        }
        assert!(datatype_to_variant(&Value::Number(1.0)).is_none());
        let none = variant_to_datatype(&lua, &rbx_types::Variant::Bool(true)).expect("ok");
        assert!(none.is_none());
        let nil = variant_to_datatype(
            &lua,
            &rbx_types::Variant::PhysicalProperties(rbx_types::PhysicalProperties::Default),
        )
        .expect("ok");
        assert!(matches!(nil, Some(Value::Nil)));
    }
}

// ------------------------------------------------------------------ Font

/// Roblox `Font`: a font family (asset path of a family JSON) plus weight and
/// style. Text isn't drawn yet; scripts can build, read and assign fonts.
#[derive(Debug, Clone, PartialEq)]
pub struct LFont(pub rbx_types::Font);

fn font_weight_item(w: rbx_types::FontWeight) -> Option<LEnumItem> {
    LEnumItem::from_value("FontWeight", w.as_u16() as u32)
}

fn font_style_item(s: rbx_types::FontStyle) -> Option<LEnumItem> {
    LEnumItem::from_value("FontStyle", s.as_u8() as u32)
}

fn font_from_parts(
    family: String,
    weight: Option<&Value>,
    style: Option<&Value>,
) -> LResult<LFont> {
    let weight = match weight {
        None | Some(Value::Nil) => rbx_types::FontWeight::default(),
        Some(v) => match ud::<LEnumItem>(v) {
            Some(e) if e.enum_type == "FontWeight" => rbx_types::FontWeight::from_u16(e.value as u16).unwrap_or_default(),
            _ => return Err(rt_err("Invalid value for enum 'FontWeight'")),
        },
    };
    let style = match style {
        None | Some(Value::Nil) => rbx_types::FontStyle::default(),
        Some(v) => match ud::<LEnumItem>(v) {
            Some(e) if e.enum_type == "FontStyle" => rbx_types::FontStyle::from_u8(e.value as u8).unwrap_or_default(),
            _ => return Err(rt_err("Invalid value for enum 'FontStyle'")),
        },
    };
    Ok(LFont(rbx_types::Font {
        family,
        weight,
        style,
        cached_face_id: None,
    }))
}

impl UserData for LFont {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Font");
        f.add_field_method_get("Family", |_, this| Ok(this.0.family.clone()));
        f.add_field_method_get("Weight", |lua, this| {
            match font_weight_item(this.0.weight) {
                Some(i) => Ok(enum_value(lua, i)?),
                None => Ok(Value::Nil),
            }
        });
        f.add_field_method_get("Style", |lua, this| match font_style_item(this.0.style) {
            Some(i) => Ok(enum_value(lua, i)?),
            None => Ok(Value::Nil),
        });
        f.add_field_method_get("Bold", |_, this| Ok(this.0.weight.as_u16() >= 600));
        // Font is mutable in Studio.
        f.add_field_method_set("Family", |_, this, v: String| {
            this.0.family = v;
            this.0.cached_face_id = None;
            Ok(())
        });
        f.add_field_method_set("Weight", |_, this, v: LEnumItem| {
            this.0.weight = rbx_types::FontWeight::from_u16(v.value as u16).unwrap_or_default();
            Ok(())
        });
        f.add_field_method_set("Style", |_, this, v: LEnumItem| {
            this.0.style = rbx_types::FontStyle::from_u8(v.value as u8).unwrap_or_default();
            Ok(())
        });
        f.add_field_method_set("Bold", |_, this, v: bool| {
            let w = if v { 700 } else { 400 };
            this.0.weight = rbx_types::FontWeight::from_u16(w).unwrap_or_default();
            Ok(())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!(
                "Font {{ Family = {}, Weight = {:?}, Style = {:?} }}",
                this.0.family, this.0.weight, this.0.style
            ))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, other: mlua::AnyUserData| {
            Ok(other.borrow::<LFont>().is_ok_and(|o| *o == *this))
        });
    }
}

/// Installs the `Font` global.
/// Roblox's RBXScriptSignal: a userdata (type "userdata", typeof
/// "RBXScriptSignal") over the prelude's signal table, its methods from the
/// prelude's Signal. Round 26: as tables, libraries took signals for plain
/// tables (an admin script's Wrap copied their fields and lost Connect; another admin script
/// Admin's Flux assigned to FocusLost).
pub struct LSignal {
    pub(crate) inst: rbx_dom_weak::types::Ref,
    pub(crate) name: rbx_dom_weak::Ustr,
    /// `None` for standard Instance signals (zero Table allocation / zero registry refs);
    /// `Some((data, methods))` only for custom Lua signals (`LuaSignal.new()`).
    custom: Option<(Table, Table)>,
}

impl LSignal {
    #[inline]
    pub fn inst_signal(inst: rbx_dom_weak::types::Ref, name: rbx_dom_weak::Ustr) -> LSignal {
        LSignal { inst, name, custom: None }
    }
    /// The Instance signal this is (None: a custom Lua signal).
    pub(crate) fn instance_signal(&self) -> Option<(rbx_dom_weak::types::Ref, rbx_dom_weak::Ustr)> {
        self.custom.is_none().then_some((self.inst, self.name))
    }
    pub fn new(data: Table, methods: Table) -> LSignal {
        LSignal {
            inst: rbx_dom_weak::types::Ref::none(),
            name: rbx_dom_weak::Ustr::default(),
            custom: Some((data, methods)),
        }
    }
}

const SIGNAL: crate::cmeta::Spec =
    crate::cmeta::Spec { self_types: &[c"RBXScriptSignal"], key_first: true };

impl UserData for LSignal {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "RBXScriptSignal");
        // C functions checking the key, then self. A
        // method is a new named C function on every read, as Studio's
        // (`sig.Connect ~= sig.Connect`), over the prelude's Lua one.
        f.add_meta_field_with("__index", |lua| {
            crate::cmeta::cached(lua, "rs_signal_index", |lua| {
                let inner = lua.create_function(|lua, (this, key): (mlua::AnyUserData, String)| {
                    let key = key.split('\0').next().unwrap_or(&key);
                    let this = this.borrow::<LSignal>()?;
                    if let Some((data, methods)) = &this.custom {
                        let v: Value = data.raw_get(key)?;
                        if !v.is_nil() {
                            return Ok(v);
                        }
                        if let Value::Function(f) = methods.raw_get::<Value>(key)? {
                            let self_type = (!matches!(key, "ConnectParallel" | "connectParallel")).then_some("RBXScriptSignal");
                            return crate::cmeta::method(lua, key, None, Some(f), self_type)
                                .map(Value::Function);
                        }
                    } else {
                        if key == "__inst" {
                            return crate::runtime::inst_value(lua, this.inst);
                        }
                        if key == "__name" {
                            return Ok(Value::String(lua.create_string(this.name.as_str())?));
                        }
                        if let Ok(methods) = lua.named_registry_value::<Table>("rs_sig_methods") {
                            if let Value::Function(f) = methods.raw_get::<Value>(key)? {
                                let self_type = (!matches!(key, "ConnectParallel" | "connectParallel")).then_some("RBXScriptSignal");
                                return crate::cmeta::method(lua, key, None, Some(f), self_type)
                                    .map(Value::Function);
                            }
                        }
                    }
                    Err(rt_err(format!("{key} is not a valid member of RBXScriptSignal")))
                })?;
                crate::cmeta::wrap_meta(lua, inner, false, &SIGNAL)
            })
        });
        f.add_meta_field_with("__newindex", |lua| {
            crate::cmeta::cached(lua, "rs_signal_newindex", |lua| {
                let inner = lua.create_function(|_, (_, key): (Value, String)| {
                    Err::<(), _>(rt_err(format!("{key} is not a valid member of RBXScriptSignal")))
                })?;
                crate::cmeta::wrap_meta(lua, inner, false, &SIGNAL)
            })
        });
        f.add_meta_field_with("__namecall", |lua| {
            crate::cmeta::cached(lua, "rs_signal_namecall", |lua| {
                let dispatch = lua.create_function(
                    |lua, (name_ptr, this): (mlua::LightUserData, mlua::AnyUserData)| {
                        let key = unsafe {
                            std::ffi::CStr::from_ptr(name_ptr.0 as *const std::ffi::c_char)
                                .to_string_lossy()
                        };
                        let key = key.split('\0').next().unwrap_or(&key);
                        let this = this.borrow::<LSignal>()?;
                        if let Some((data, methods)) = &this.custom {
                            if let Value::Function(f) = methods.raw_get::<Value>(key)? {
                                return Ok(mlua::MultiValue::from_iter([Value::Function(f)]));
                            }
                            if let Value::Function(f) = data.raw_get::<Value>(key)? {
                                return Ok(mlua::MultiValue::from_iter([Value::Function(f)]));
                            }
                        } else if let Ok(methods) = lua.named_registry_value::<Table>("rs_sig_methods") {
                            if let Value::Function(f) = methods.raw_get::<Value>(key)? {
                                return Ok(mlua::MultiValue::from_iter([Value::Function(f)]));
                            }
                        }
                        Ok(mlua::MultiValue::from_iter([
                            Value::Boolean(false),
                            Value::String(lua.create_string(format!(
                                "{key} is not a valid member of RBXScriptSignal"
                            ))?),
                        ]))
                    },
                )?;
                let fallback = crate::cmeta::simple_namecall(lua, dispatch, Some("RBXScriptSignal"))?;
                unsafe extern "C-unwind" fn signal_namecall_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
                    use mlua::ffi;
                    unsafe {
                        let n = ffi::lua_gettop(l);
                        if n == 2 && ffi::lua_type(l, 2) == ffi::LUA_TFUNCTION {
                            let name = ffi::lua_namecallatom(l, std::ptr::null_mut());
                            if !name.is_null() {
                                let bytes = std::ffi::CStr::from_ptr(name).to_bytes();
                                let once = if bytes == b"Connect" || bytes == b"connect" {
                                    Some(false)
                                } else if bytes == b"Once" {
                                    Some(true)
                                } else {
                                    None
                                };
                                if let Some(once) = once {
                                    let lua = Lua::get_or_init_from_ptr(l);
                                    if let Some((inst, uname)) = lua.peek_userdata_scoped::<LSignal, _>(l, 1, |s| (s.inst, s.name)) {
                                        if inst.is_some()
                                            && crate::runtime::connect_signal_fast(lua, l, inst, uname, once)
                                        {
                                            return 1;
                                        }
                                    }
                                }
                            }
                        }
                        ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                        ffi::lua_insert(l, 1);
                        ffi::lua_pcallyieldable(l, n, ffi::LUA_MULTRET, 0)
                    }
                }
                unsafe extern "C-unwind" fn signal_namecall_cont(
                    l: *mut mlua::ffi::lua_State,
                    status: std::ffi::c_int,
                ) -> std::ffi::c_int {
                    unsafe {
                        if status != mlua::ffi::LUA_OK {
                            mlua::ffi::lua_error(l);
                        }
                        mlua::ffi::lua_gettop(l)
                    }
                }
                unsafe {
                    lua.exec_raw::<mlua::Function>(fallback, |l| {
                        mlua::ffi::lua_pushcclosurek(
                            l,
                            signal_namecall_fast,
                            std::ptr::null(),
                            1,
                            Some(signal_namecall_cont),
                        );
                    })
                }
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // Every read of an event is a new object (Studio probes
        // RBXScriptSignal.values: `a == b`, not rawequal); equal when they
        // are the same event.
        m.add_meta_function(mlua::MetaMethod::Eq, |_, (a, b): (Value, Value)| {
            let (Value::UserData(ua), Value::UserData(ub)) = (&a, &b) else {
                return Ok(false);
            };
            let (Ok(sa), Ok(sb)) = (ua.borrow::<LSignal>(), ub.borrow::<LSignal>()) else {
                return Ok(false);
            };
            Ok(match (&sa.custom, &sb.custom) {
                (None, None) => sa.inst == sb.inst && sa.name == sb.name,
                (Some((da, _)), Some((db, _))) => da == db,
                _ => false,
            })
        });
        m.add_meta_method(mlua::MetaMethod::ToString, |_, this, ()| {
            let custom_name;
            let raw: &str = if let Some((data, _)) = &this.custom {
                custom_name = data.raw_get::<Option<String>>("__name")?;
                custom_name.as_deref().unwrap_or("Event")
            } else {
                let s = this.name.as_str();
                if s.is_empty() { "Event" } else { s }
            };
            if let Some(prop) = raw.strip_prefix("Changed:") {
                Ok(format!("Signal {prop}Changed"))
            } else {
                Ok(format!("Signal {raw}"))
            }
        });
    }
}

/// Zero-table, zero-heap-box inline tagged Luau userdata (`SIGNAL_TAG`) for all Instance signals
/// (`part.Changed`, `part:GetPropertyChangedSignal(...)`, `RunService.Heartbeat`, `be.Event`, etc.).
/// 16 bytes inline, `Copy`, zero Drop; `AnyUserData::is::<LSignal>()` matches via `inline_tag_aliases`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LInstSignal {
    pub inst: rbx_dom_weak::types::Ref,
    pub name: rbx_dom_weak::Ustr,
}

#[inline]
pub unsafe fn inst_signal_push(
    l: *mut mlua::ffi::lua_State,
    inst: rbx_dom_weak::types::Ref,
    name: rbx_dom_weak::Ustr,
) {
    unsafe {
        let p = mlua::ffi::lua_newuserdatataggedwithmetatable(
            l,
            std::mem::size_of::<LInstSignal>(),
            SIGNAL_TAG,
        ) as *mut LInstSignal;
        p.write_unaligned(LInstSignal { inst, name });
    }
}

impl UserData for LInstSignal {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(SIGNAL_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "RBXScriptSignal");
        f.add_meta_field_with("__index", |lua| {
            crate::cmeta::cached(lua, "rs_inst_signal_index", |lua| {
                let inner = lua.create_function(|lua, (this, key): (mlua::AnyUserData, String)| {
                    let key = key.split('\0').next().unwrap_or(&key);
                    let sig = *this.borrow::<LInstSignal>()?;
                    if key == "__inst" {
                        return crate::runtime::inst_value(lua, sig.inst);
                    }
                    if key == "__name" {
                        return Ok(Value::String(lua.create_string(crate::runtime::sig_text(lua, sig.name.as_str()))?));
                    }
                    if let Ok(methods) = lua.named_registry_value::<Table>("rs_sig_methods") {
                        if let Value::Function(f) = methods.raw_get::<Value>(key)? {
                            let self_type = (!matches!(key, "ConnectParallel" | "connectParallel"))
                                .then_some("RBXScriptSignal");
                            return crate::cmeta::method(lua, key, None, Some(f), self_type)
                                .map(Value::Function);
                        }
                    }
                    Err(rt_err(format!("{key} is not a valid member of RBXScriptSignal")))
                })?;
                crate::cmeta::wrap_meta(lua, inner, false, &SIGNAL)
            })
        });
        f.add_meta_field_with("__newindex", |lua| {
            crate::cmeta::cached(lua, "rs_signal_newindex", |lua| {
                let inner = lua.create_function(|_, (_, key): (Value, String)| {
                    Err::<(), _>(rt_err(format!("{key} is not a valid member of RBXScriptSignal")))
                })?;
                crate::cmeta::wrap_meta(lua, inner, false, &SIGNAL)
            })
        });
        f.add_meta_field_with("__namecall", |lua| {
            crate::cmeta::cached(lua, "rs_inst_signal_namecall", |lua| {
                let dispatch = lua.create_function(
                    |lua, (name_ptr, _this): (mlua::LightUserData, mlua::AnyUserData)| {
                        let key = unsafe {
                            std::ffi::CStr::from_ptr(name_ptr.0 as *const std::ffi::c_char)
                                .to_string_lossy()
                        };
                        let key = key.split('\0').next().unwrap_or(&key);
                        if let Ok(methods) = lua.named_registry_value::<Table>("rs_sig_methods") {
                            if let Value::Function(f) = methods.raw_get::<Value>(key)? {
                                return Ok(mlua::MultiValue::from_iter([Value::Function(f)]));
                            }
                        }
                        Ok(mlua::MultiValue::from_iter([
                            Value::Boolean(false),
                            Value::String(lua.create_string(format!(
                                "{key} is not a valid member of RBXScriptSignal"
                            ))?),
                        ]))
                    },
                )?;
                let fallback = crate::cmeta::simple_namecall(lua, dispatch, Some("RBXScriptSignal"))?;
                unsafe extern "C-unwind" fn inst_signal_namecall_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
                    use mlua::ffi;
                    unsafe {
                        let n = ffi::lua_gettop(l);
                        if n == 2 && ffi::lua_type(l, 2) == ffi::LUA_TFUNCTION {
                            let name = ffi::lua_namecallatom(l, std::ptr::null_mut());
                            if !name.is_null() {
                                let bytes = std::ffi::CStr::from_ptr(name).to_bytes();
                                let once = if bytes == b"Connect" || bytes == b"connect" {
                                    Some(false)
                                } else if bytes == b"Once" {
                                    Some(true)
                                } else {
                                    None
                                };
                                if let Some(once) = once {
                                    let p = ffi::lua_touserdatatagged(l, 1, SIGNAL_TAG) as *const LInstSignal;
                                    if !p.is_null() {
                                        let sig = p.read_unaligned();
                                        let lua = Lua::get_or_init_from_ptr(l);
                                        if sig.inst.is_some()
                                            && crate::runtime::connect_signal_fast(lua, l, sig.inst, sig.name, once)
                                        {
                                            return 1;
                                        }
                                    }
                                }
                            }
                        }
                        ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                        ffi::lua_insert(l, 1);
                        ffi::lua_pcallyieldable(l, n, ffi::LUA_MULTRET, 0)
                    }
                }
                unsafe extern "C-unwind" fn inst_signal_namecall_cont(
                    l: *mut mlua::ffi::lua_State,
                    status: std::ffi::c_int,
                ) -> std::ffi::c_int {
                    unsafe {
                        if status != mlua::ffi::LUA_OK {
                            mlua::ffi::lua_error(l);
                        }
                        mlua::ffi::lua_gettop(l)
                    }
                }
                unsafe {
                    lua.exec_raw::<mlua::Function>(fallback, |l| {
                        mlua::ffi::lua_pushcclosurek(
                            l,
                            inst_signal_namecall_fast,
                            std::ptr::null(),
                            1,
                            Some(inst_signal_namecall_cont),
                        );
                    })
                }
            })
        });
        f.add_meta_field_with("__eq", |lua| {
            unsafe extern "C-unwind" fn inst_signal_eq(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
                use mlua::ffi;
                unsafe {
                    let pa = ffi::lua_touserdatatagged(l, 1, SIGNAL_TAG) as *const LInstSignal;
                    let pb = ffi::lua_touserdatatagged(l, 2, SIGNAL_TAG) as *const LInstSignal;
                    let eq = if !pa.is_null() && !pb.is_null() {
                        let a = pa.read_unaligned();
                        let b = pb.read_unaligned();
                        a.inst == b.inst && a.name == b.name
                    } else {
                        false
                    };
                    ffi::lua_pushboolean(l, eq as _);
                    1
                }
            }
            unsafe {
                lua.exec_raw::<mlua::Function>((), |l| {
                    mlua::ffi::lua_pushcclosurek(l, inst_signal_eq, std::ptr::null(), 0, None);
                })
            }
        });
        f.add_meta_field_with("__tostring", |lua| {
            unsafe extern "C-unwind" fn inst_signal_tostring(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
                use mlua::ffi;
                unsafe {
                    let p = ffi::lua_touserdatatagged(l, 1, SIGNAL_TAG) as *const LInstSignal;
                    let name = if !p.is_null() { Some(p.read_unaligned().name) } else { None };
                    // (a script-named signal's key is a slot: its name)
                    let full = name
                        .filter(|n| n.as_str().starts_with('\u{1}'))
                        .map(|n| crate::runtime::sig_text(Lua::get_or_init_from_ptr(l), n.as_str()));
                    let raw = match (&full, name) {
                        (Some(t), _) => t.as_str(),
                        (None, Some(n)) if !n.as_str().is_empty() => n.as_str(),
                        _ => "Event",
                    };
                    let text = if let Some(prop) = raw.strip_prefix("Changed:") {
                        format!("Signal {prop}Changed")
                    } else if let Some(attr) = raw.strip_prefix("AttributeChanged:") {
                        format!("Signal {attr}AttributeChanged")
                    } else {
                        format!("Signal {raw}")
                    };
                    ffi::lua_pushlstring(l, text.as_ptr() as *const _, text.len());
                    1
                }
            }
            unsafe {
                lua.exec_raw::<mlua::Function>((), |l| {
                    mlua::ffi::lua_pushcclosurek(l, inst_signal_tostring, std::ptr::null(), 0, None);
                })
            }
        });
    }
}

pub fn install_font(lua: &Lua, g: &Table) -> LResult<()> {
    g.set(
        "__rs_set_signal_methods",
        lua.create_function(|lua, methods: Table| {
            lua.set_named_registry_value("rs_sig_methods", methods)
        })?,
    )?;
    g.set(
        "__rs_make_inst_signal",
        lua.create_function(|lua, (inst, name): (Value, mlua::LuaString)| {
            let r = crate::runtime::opt_inst(&inst).unwrap_or_else(rbx_dom_weak::types::Ref::none);
            let text = name.to_str().map(|t| t.to_string()).unwrap_or_default();
            crate::runtime::signal(lua, r, &text)
        })?,
    )?;
    g.set(
        "__rs_make_signal",
        lua.create_function(|_, (data, methods): (Table, Table)| {
            Ok(LSignal::new(data, methods))
        })?,
    )?;
    let t = lua.create_table()?;
    t.set(
        "new",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let family = luau_str_arg(lua, &args, 1, "new")?;
            font_from_parts(family, args.get(1), args.get(2))
        })?,
    )?;
    t.set(
        "fromName",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let name = luau_str_arg(lua, &args, 1, "fromName")?;
            font_from_parts(
                format!("rbxasset://fonts/families/{name}.json"),
                args.get(1),
                args.get(2),
            )
        })?,
    )?;
    t.set(
        "fromId",
        lua.create_function(|lua, args: mlua::MultiValue| {
            let id = luau_num_arg(lua, &args, 1, "fromId")?;
            font_from_parts(
                format!("rbxassetid://{}", id as u64),
                args.get(1),
                args.get(2),
            )
        })?,
    )?;
    t.set(
        "fromEnum",
        lua.create_function(|_, e: Value| {
            let item = match ud::<LEnumItem>(&e) {
                Some(i) if i.enum_type == "Font" => i,
                Some(i) => {
                    return Err(rt_err(format!(
                        "Invalid type '{}' for enum 'Font'",
                        i.enum_type
                    )));
                }
                None => return Err(rt_err("Invalid value for enum 'Font'")),
            };
            let Some(face) = crate::font_enum::face_of_enum(item.value) else {
                return Err(crate::cmeta::located(format!("Enum.Font.{} can't be passed to Font.fromEnum", item.name)));
            };
            Ok(LFont(face))
        })?,
    )?;
    g.set("Font", t)?;
    Ok(())
}

/// Locks the Enum types' metatables (cmeta::lock).
pub fn lock_enums(lua: &Lua) -> LResult<()> {
    crate::cmeta::lock(lua, &lua.create_userdata(LEnums)?)?;
    crate::cmeta::lock(lua, &lua.create_userdata(LEnum(String::new()))?)?;
    crate::cmeta::lock(
        lua,
        &lua.create_userdata(LEnumItem { enum_type: String::new(), name: String::new(), value: 0 })?,
    )
}

/// The one Lua object for an EnumItem (Roblox EnumItems are unique, so
/// `Enum.KeyCode.W == Enum.KeyCode.W` and they work as table keys).
pub fn enum_value(lua: &Lua, item: LEnumItem) -> LResult<Value> {
    let cache: Table = match lua.named_registry_value::<Option<Table>>("rs_enum_items")? {
        Some(t) => t,
        None => {
            let t = lua.create_table()?;
            lua.set_named_registry_value("rs_enum_items", t.clone())?;
            t
        }
    };
    let key = format!("{}.{}", item.enum_type, item.value);
    if let Value::UserData(u) = cache.raw_get::<Value>(key.as_str())? {
        return Ok(Value::UserData(u));
    }
    let u = lua.create_userdata(item)?;
    cache.raw_set(key, u.clone())?;
    Ok(Value::UserData(u))
}

/// The EnumItem userdata `enum_value` hands out, by enum type and value,
/// so a property read of an enum (Material, …) finds it without making the
/// item's names or the registry table's text key first.
#[derive(Default)]
pub(crate) struct EnumItems {
    map: rustc_hash::FxHashMap<(rbx_dom_weak::Ustr, u32), (mlua::AnyUserData, i32)>,
    next_slot: i32,
    pub(crate) reg_key: Option<mlua::RegistryKey>,
}


/// `enum_value(LEnumItem::from_value(enum_type, value))`, the same userdata
/// (None: no such item).
pub fn enum_value_of(lua: &Lua, enum_type: &str, value: u32) -> LResult<Option<Value>> {
    let k = (rustudio_core::doc::key(enum_type), value);
    if let Some(u) = lua.app_data_ref::<EnumItems>().and_then(|c| c.map.get(&k).map(|(u, _)| u.clone())) {
        return Ok(Some(Value::UserData(u)));
    }
    let Some(item) = LEnumItem::from_value(enum_type, value) else { return Ok(None) };
    let v = enum_value(lua, item)?;
    if let Value::UserData(u) = &v {
        if lua.app_data_ref::<EnumItems>().is_none() {
            let slots_tbl = lua.create_table()?;
            let reg_key = lua.create_registry_value(slots_tbl)?;
            lua.set_app_data(EnumItems { map: Default::default(), next_slot: 0, reg_key: Some(reg_key) });
        }
        let slot_and_tbl = if let Some(mut c) = lua.app_data_mut::<EnumItems>() {
            c.next_slot += 1;
            let slot = c.next_slot;
            c.map.insert(k, (u.clone(), slot));
            c.reg_key.as_ref().and_then(|rk| lua.registry_value::<Table>(rk).ok()).map(|t| (slot, t))
        } else {
            None
        };
        if let Some((slot, tbl)) = slot_and_tbl {
            let _ = tbl.raw_set(slot, u.clone());
        }
    }
    Ok(Some(v))
}

/// Pushes the cached `EnumItem` for `(enum_type, value)` onto `l` using a single `lua_rawgeti`,
/// returning `true` on cache hit (pushing nothing on miss).
///
/// # Safety
/// `l` is a running thread of `lua` with 2 free stack slots.
#[inline]
pub(crate) unsafe fn enum_push_cached_ustr(lua: &Lua, l: *mut mlua::ffi::lua_State, enum_type: rbx_dom_weak::Ustr, value: u32) -> bool {
    let hit = unsafe {
        lua.with_app_data_ref::<EnumItems, _>(|c| {
            let rk = c.reg_key.as_ref()?;
            let slot = c.map.get(&(enum_type, value)).map(|(_, slot)| *slot)?;
            Some((rk.id(), slot))
        })
    }
    .flatten();
    if let Some((tbl_id, slot)) = hit {
        unsafe {
            if mlua::ffi::lua_rawgeti(l, mlua::ffi::LUA_REGISTRYINDEX, tbl_id as _) == mlua::ffi::LUA_TTABLE {
                let ty = mlua::ffi::lua_rawgeti(l, -1, slot as _);
                mlua::ffi::lua_remove(l, -2);
                if ty == mlua::ffi::LUA_TUSERDATA {
                    return true;
                }
                mlua::ffi::lua_pop(l, 1);
            } else {
                mlua::ffi::lua_pop(l, 1);
            }
        }
    }
    false
}

#[cfg(test)]
mod direct_call_tests {
    /// tools/parity_probe/datatypes/crash.txt: a script that captures the
    /// function raising a datatype operation (`debug.info(2, "f")`) and
    /// calls it with no arguments reached `lua_error` with an empty stack
    /// (mlua's internal `error`), a Luau API assert left on in release
    /// builds -> SIGILL. Every raiser of the probe corpus, called direct.
    #[test]
    // Debug builds keep Luau's API asserts on (vendor/luau0-src, src/lib.rs),
    // and this is the case they trap on: release builds only.
    #[cfg_attr(debug_assertions, ignore = "Luau API asserts are on in debug builds")]
    fn captured_raisers_called_direct_do_not_crash() {
        let lua = mlua::Lua::new();
        super::install(&lua, &lua.globals()).unwrap();
        let n: i64 = lua
            .load(
                r#"
                local makers = {
                    function() return Vector3.new(1/3, -0, 1e20) end, function() return Vector2.new(1/3, -0) end,
                    function() return Vector3int16.new(1, 2, 3) end, function() return Vector2int16.new(1, 2) end,
                    function() return CFrame.new(1/3, 2, 3) end, function() return Color3.new(1/3, 0.5, 1) end,
                    function() return BrickColor.new(21) end, function() return UDim.new(1/3, 7) end,
                    function() return UDim2.new(1/3, 7, 0.5, -8) end, function() return Rect.new(1, 2, 3, 4) end,
                    function() return Ray.new(Vector3.new(1, 2, 3), Vector3.new(4, 5, 6)) end,
                    function() return Region3.new(Vector3.zero, Vector3.one) end,
                    function() return NumberRange.new(1/3, 2) end, function() return NumberSequence.new(0.5) end,
                    function() return NumberSequenceKeypoint.new(0, 0.5, 0.1) end,
                    function() return ColorSequence.new(Color3.new(1, 0, 0)) end,
                    function() return ColorSequenceKeypoint.new(0, Color3.new(1, 0, 0)) end,
                    function() return TweenInfo.new(1/3) end, function() return PhysicalProperties.new(1, 0.5, 0.5) end,
                    function() return Faces.new(Enum.NormalId.Top) end, function() return Axes.new(Enum.Axis.X) end,
                    function() return DateTime.fromUnixTimestamp(0) end, function() return Random.new(42) end,
                    function() return OverlapParams.new() end, function() return RaycastParams.new() end,
                    function() return CatalogSearchParams.new() end,
                }
                local ops = {
                    function(o) return o.____________ end, function(o) o.____________ = 1 end,
                    function(o) o.X = 1 end, function(o) return o:____________() end,
                    function(o) return o + 1 end, function(o) return o * Color3.new() end,
                    function(o) return o < o end, function(o) return o <= o end, function(o) return #o end,
                    function(o) return o .. "x" end, function(o) return -o end,
                    function(o) return o // 2 end, function(o) return o % 2 end,
                }
                local calls = 0
                for _, make in ipairs(makers) do
                    local o = make()
                    for _, op in ipairs(ops) do
                        local f
                        xpcall(function() return op(o) end, function() f = debug.info(2, "f") end)
                        if f then
                            pcall(f); pcall(f, {}, {}); pcall(f, o)
                            pcall(function() return f() end)
                            calls += 1
                        end
                    end
                end
                return calls
                "#,
            )
            .eval()
            .unwrap();
        assert!(n > 100, "{n} raisers captured");
    }
}

/// An enum argument as Roblox reads one: the EnumItem, its name, or its value.
fn enum_arg_named(v: &Value, en: &str, func: &str) -> mlua::Result<LEnumItem> {
    let bad = || mlua::Error::runtime(format!("invalid argument #1 to '{func}' (EnumItem expected, got {})", crate::cmeta::type_name(v)));
    match v {
        Value::UserData(u) => u.borrow::<LEnumItem>().map(|e| e.clone()).map_err(|_| bad()),
        Value::String(s) => LEnumItem::from_name(en, &s.to_string_lossy()).ok_or_else(bad),
        Value::Integer(_) | Value::Number(_) => {
            let n = match v { Value::Integer(i) => *i as u32, Value::Number(f) => *f as u32, _ => 0 };
            LEnumItem::dump_items(en)
                .and_then(|items| items.iter().find(|(_, val)| *val == n).map(|(name, _)| name.clone()))
                .and_then(|name| LEnumItem::from_name(en, &name))
                .ok_or_else(bad)
        }
        _ => Err(bad()),
    }
}
