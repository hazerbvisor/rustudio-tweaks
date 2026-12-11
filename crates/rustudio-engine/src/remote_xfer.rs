//! RemoteEvent / UnreliableRemoteEvent / RemoteFunction value transfer (`Xfer`),
//! Studio-compatible table serialization & cycle/key checks, wire-size accounting,
//! and `UnreliableRemoteEvent` payload + rate limits.
//!
//! Matches Roblox Studio behavior:
//! - Lua tables serialize as `ValueArray` when `#t >= 1` (indices `1..=#t` only)
//!   or `ValueTable` when `#t == 0` (stringified keys), with active-ancestor cycle
//!   detection (`"tables cannot be cyclic"`), depth limit 300
//!   (`"Max lua stack size reached"`), and `"Invalid table key type used"` for
//!   boolean/thread/lightuserdata keys.
//! - Supports all Roblox replicated wire datatypes; non-wire values (`SharedTable`,
//!   `RaycastParams`, `OverlapParams`, `RaycastResult`, functions, threads, etc.)
//!   serialize as `nil`.
//! - `UnreliableRemoteEvent` enforces a 1000-byte user payload limit (1022-byte
//!   serialized item limit) with Studio's drop warnings, plus a 6000 / 10 s
//!   per-peer rate limit.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};

use glam::{Vec2, Vec3};
use mlua::{AnyUserData, Lua, Value};
use rbx_dom_weak::types::{BrickColor, Content, ContentType, Font, Ref};
use rustudio_core::log::Level;
use rustudio_core::math::Xform;

use crate::ltypes::*;
use crate::runtime::domains::geometry::nav::LPathWaypoint;
use crate::runtime::domains::services::reflect::LCaps;
use crate::runtime::editable::LContent;
use crate::runtime::{LInst, World, inst_value, rt_err};

/// Maximum table recursion depth before raising `"Max lua stack size reached"`.
const MAX_TABLE_DEPTH: usize = 300;
/// Maximum total visited Lua values in one exported payload before raising `"table too large"`.
const MAX_COPY_VALUES: u64 = 1 << 22;

/// Maximum user Tuple payload size in bytes for `UnreliableRemoteEvent`.
pub const UNRELIABLE_MAX_PAYLOAD_BYTES: usize = 1000;
/// Maximum total serialized item size in bytes for `UnreliableRemoteEvent`.
pub const UNRELIABLE_MAX_ITEM_BYTES: usize = 1022;
/// Fixed unreliable event item framing (packet tag + instance ref + event id).
const UNRELIABLE_ITEM_OVERHEAD_BYTES: usize = 11;
/// Maximum `UnreliableRemoteEvent` messages per rate-limit window.
pub const UNRELIABLE_RATE_LIMIT_MAX: f64 = 6000.0;
/// `UnreliableRemoteEvent` rate-limit window in seconds (10 000 ms).
pub const UNRELIABLE_RATE_LIMIT_WINDOW_SECS: f64 = 10.0;

/// Content payload across VMs (matches wire type `0x3d`).
#[derive(Debug, Clone)]
pub enum XferContent {
    None,
    Uri(String),
    Object(Ref),
}

/// A compact Lua value that can cross between server and client VMs.
///
/// Larger/rarer datatypes are boxed so `size_of::<Xfer>() <= 24` bytes (down from
/// 64 bytes previously), improving cache density for every remote argument list
/// and transferred table.
#[derive(Debug, Clone)]
pub enum Xfer {
    Nil,
    Bool(bool),
    Num(f64),
    Str(Box<[u8]>),
    /// A Luau buffer (copied, as Roblox copies buffers across remotes).
    Buffer(Box<[u8]>),
    /// Studio `ValueArray` (`0x1e`): contiguous `1..=#t` array when `#t >= 1`.
    Array(Box<[Xfer]>),
    /// Studio `ValueTable` (`0x1f`): string-keyed dictionary when `#t == 0`.
    Dict(Box<[(Box<[u8]>, Xfer)]>),
    Inst(Ref),
    /// `InstanceHandle` (`Ref::none()` represents an empty handle).
    InstanceHandle(Ref),
    V3(Vec3),
    V2(Vec2),
    V3i([i16; 3]),
    V2i([i16; 2]),
    CF(Box<Xform>),
    C3([f32; 3]),
    Brick(BrickColor),
    UDim(LUDim),
    UDim2(LUDim2),
    EnumItem(Box<LEnumItem>),
    Ray(Box<LRay>),
    Faces(u8),
    Axes(u8),
    Rect(LRect),
    Region3(Box<LRegion3>),
    Region3i(LRegion3int16),
    NumberRange(LNumberRange),
    NumberSequence(Box<[LNumberSequenceKeypoint]>),
    NumberSequenceKeypoint(LNumberSequenceKeypoint),
    ColorSequence(Box<[LColorSequenceKeypoint]>),
    ColorSequenceKeypoint(LColorSequenceKeypoint),
    PhysicalProperties(Box<LPhysicalProperties>),
    DateTime(i64),
    PathWaypoint(Box<LPathWaypoint>),
    Font(Box<Font>),
    SecurityCapabilities(Box<[String]>),
    Content(Box<XferContent>),
    Random(LRandom),
    TweenInfo(Box<LTweenInfo>),
}

// Keep `Xfer` compact (≤ 32 bytes on 64-bit, half the previous 64-byte size)
// without heap-allocating `Ref` (`align_of::<Ref>() == 16`).
const _: () = assert!(std::mem::size_of::<Xfer>() <= 32);

/// Zero-allocation active-ancestor table set for cycle detection.
/// Uses an inline stack for depths ≤ 16 and spills to a `HashSet` only for deeper trees.
struct ActiveTables {
    inline: [usize; 16],
    len: usize,
    overflow: Option<HashSet<usize>>,
}

impl ActiveTables {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [0; 16],
            len: 0,
            overflow: None,
        }
    }

    #[inline]
    fn insert(&mut self, id: usize) -> bool {
        if self.inline[..self.len].contains(&id) {
            return false;
        }
        if let Some(ref mut set) = self.overflow {
            return set.insert(id);
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = id;
            self.len += 1;
            true
        } else {
            let mut set = HashSet::with_capacity(32);
            set.insert(id);
            self.overflow = Some(set);
            true
        }
    }

    #[inline]
    fn remove(&mut self, id: usize) {
        if let Some(ref mut set) = self.overflow {
            if set.remove(&id) {
                return;
            }
        }
        if self.len > 0 && self.inline[self.len - 1] == id {
            self.len -= 1;
            return;
        }
        if let Some(pos) = self.inline[..self.len].iter().position(|&x| x == id) {
            self.inline.copy_within(pos + 1..self.len, pos);
            self.len -= 1;
        }
    }
}

/// Converts a `ValueTable` key to bytes matching Roblox Studio's table key rules
/// (adapted from roblox-engine-emulator).
fn key_to_bytes(lua: &Lua, k: &Value) -> mlua::Result<Box<[u8]>> {
    match k {
        Value::String(s) => Ok(Box::from(&*s.as_bytes())),
        Value::Integer(i) => Ok(format_i64_bytes(*i)),
        Value::Number(n) => {
            // Numeric dictionary keys truncate to int64 and format as base-10.
            let iv = if n.is_finite() && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 {
                n.trunc() as i64
            } else {
                i64::MIN
            };
            Ok(format_i64_bytes(iv))
        }
        // Boolean, thread, nil, lightuserdata, and error keys are rejected.
        Value::Boolean(_) | Value::Thread(_) | Value::LightUserData(_) | Value::Nil | Value::Error(_) | Value::Other(..) => {
            Err(rt_err("Invalid table key type used"))
        }
        _ => {
            let text = crate::runtime::table_copy::raw_tostring_key(lua, k)?;
            let tag = crate::runtime::ext::table_key_type_tag(k);
            Ok(format!("<{tag}> ({text})").into_bytes().into_boxed_slice())
        }
    }
}
/// Formats an `i64` into base-10 ASCII without intermediate `String` overhead.
#[inline]
fn format_i64_bytes(n: i64) -> Box<[u8]> {
    let mut buf = [0u8; 24];
    let mut i = buf.len();
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    loop {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    buf[i..].into()
}

/// Single-dispatch userdata export using `AnyUserData::type_id()` (one `TypeId`
/// lookup instead of up to 30 sequential `mlua::borrow::<T>()` FFI checks).
#[inline]
fn export_userdata(v: &Value, u: &AnyUserData) -> mlua::Result<Xfer> {
    let Some(tid) = u.type_id() else {
        // Inline C-tagged userdata (CFrame, Vector2, Color3, UDim, UDim2,
        // BrickColor, Rect, NumberRange, Instance) have no mlua Rust TypeId.
        if let Some(cf) = cframe_of(u) {
            return Ok(Xfer::CF(Box::new(cf)));
        }
        if let Some(r) = crate::runtime::opt_inst(v) {
            return Ok(Xfer::Inst(r));
        }
        if let Some(x) = vector2_of(u) {
            return Ok(Xfer::V2(x.0));
        }
        if let Some(x) = color3_of(u) {
            return Ok(Xfer::C3(x.0));
        }
        if let Some(x) = udim_of(u) {
            return Ok(Xfer::UDim(x));
        }
        if let Some(x) = udim2_of(u) {
            return Ok(Xfer::UDim2(x));
        }
        if let Some(x) = brickcolor_of(u) {
            return Ok(Xfer::Brick(x.0));
        }
        if let Some(x) = rect_of(u) {
            return Ok(Xfer::Rect(x));
        }
        if let Some(x) = numberrange_of(u) {
            return Ok(Xfer::NumberRange(x));
        }
        return Ok(Xfer::Nil);
    };
    // Ordered by hot-path frequency in real Roblox games.
    if tid == TypeId::of::<LInst>() {
        return Ok(u.borrow::<LInst>().map(|r| Xfer::Inst(r.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<crate::runtime::instance_handle::LInstanceHandle>() {
        return Ok(u
            .borrow::<crate::runtime::instance_handle::LInstanceHandle>()
            .map(|h| Xfer::InstanceHandle(h.0.unwrap_or_else(Ref::none)))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LCFrame>() {
        return Ok(u.borrow::<LCFrame>().map(|c| Xfer::CF(Box::new(c.0))).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LVector3>() {
        return Ok(u.borrow::<LVector3>().map(|v| Xfer::V3(v.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LColor3>() {
        return Ok(u.borrow::<LColor3>().map(|c| Xfer::C3(c.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LEnumItem>() {
        return Ok(u.borrow::<LEnumItem>().map(|e| Xfer::EnumItem(Box::new(e.clone()))).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LVector2>() {
        return Ok(u.borrow::<LVector2>().map(|v| Xfer::V2(v.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LUDim2>() {
        return Ok(u.borrow::<LUDim2>().map(|x| Xfer::UDim2(*x)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LUDim>() {
        return Ok(u.borrow::<LUDim>().map(|x| Xfer::UDim(*x)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LBrickColor>() {
        return Ok(u.borrow::<LBrickColor>().map(|b| Xfer::Brick(b.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LContent>() {
        return Ok(u
            .borrow::<LContent>()
            .map(|c| {
                let xc = match c.0.value() {
                    ContentType::None => XferContent::None,
                    ContentType::Uri(s) => XferContent::Uri(s.to_owned()),
                    ContentType::Object(r) => XferContent::Object(*r),
                    _ => XferContent::None,
                };
                Xfer::Content(Box::new(xc))
            })
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LRect>() {
        return Ok(u.borrow::<LRect>().map(|x| Xfer::Rect(*x)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LRay>() {
        return Ok(u.borrow::<LRay>().map(|x| Xfer::Ray(Box::new(*x))).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LRegion3>() {
        return Ok(u
            .borrow::<LRegion3>()
            .map(|x| {
                // Roblox wire format transmits Region3 as (center, size), then
                // reconstructs (min, max) = (center - size*0.5, center + size*0.5).
                let center = (x.min + x.max) * 0.5;
                let half = (x.max - x.min) * 0.5;
                Xfer::Region3(Box::new(LRegion3 {
                    min: center - half,
                    max: center + half,
                }))
            })
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LRegion3int16>() {
        return Ok(u.borrow::<LRegion3int16>().map(|x| Xfer::Region3i(*x)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LVector3int16>() {
        return Ok(u.borrow::<LVector3int16>().map(|x| Xfer::V3i(x.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LVector2int16>() {
        return Ok(u.borrow::<LVector2int16>().map(|x| Xfer::V2i(x.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LNumberRange>() {
        return Ok(u.borrow::<LNumberRange>().map(|x| Xfer::NumberRange(*x)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LNumberSequence>() {
        return Ok(u
            .borrow::<LNumberSequence>()
            .map(|x| Xfer::NumberSequence(x.keypoints.clone().into_boxed_slice()))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LNumberSequenceKeypoint>() {
        return Ok(u
            .borrow::<LNumberSequenceKeypoint>()
            .map(|x| Xfer::NumberSequenceKeypoint(*x))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LColorSequence>() {
        if let Ok(x) = u.borrow::<LColorSequence>() {
            for kp in &x.keypoints {
                if kp.value.iter().any(|c| !(0.0..=1.0).contains(c)) {
                    return Err(rt_err("ColorSequence: color value out of range"));
                }
            }
            return Ok(Xfer::ColorSequence(x.keypoints.clone().into_boxed_slice()));
        }
        return Ok(Xfer::Nil);
    }
    if tid == TypeId::of::<LColorSequenceKeypoint>() {
        return Ok(u
            .borrow::<LColorSequenceKeypoint>()
            .map(|x| Xfer::ColorSequenceKeypoint(*x))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LPhysicalProperties>() {
        return Ok(u
            .borrow::<LPhysicalProperties>()
            .map(|x| Xfer::PhysicalProperties(Box::new(*x)))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LTweenInfo>() {
        return Ok(u
            .borrow::<LTweenInfo>()
            .map(|x| Xfer::TweenInfo(Box::new(x.clone())))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LDateTime>() {
        return Ok(u.borrow::<LDateTime>().map(|x| Xfer::DateTime(x.millis)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LFaces>() {
        return Ok(u.borrow::<LFaces>().map(|x| Xfer::Faces(x.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LAxes>() {
        return Ok(u.borrow::<LAxes>().map(|x| Xfer::Axes(x.0)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LFont>() {
        return Ok(u.borrow::<LFont>().map(|x| Xfer::Font(Box::new(x.0.clone()))).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LPathWaypoint>() {
        return Ok(u
            .borrow::<LPathWaypoint>()
            .map(|x| Xfer::PathWaypoint(Box::new(x.clone())))
            .unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LRandom>() {
        return Ok(u.borrow::<LRandom>().map(|x| Xfer::Random(*x)).unwrap_or(Xfer::Nil));
    }
    if tid == TypeId::of::<LCaps>() {
        return Ok(u
            .borrow::<LCaps>()
            .map(|x| Xfer::SecurityCapabilities(x.0.clone().into_boxed_slice()))
            .unwrap_or(Xfer::Nil));
    }
    // Non-wire types (`SharedTable`, `RaycastParams`, `OverlapParams`, `RaycastResult`,
    // `EditableMesh`/`EditableImage` directly via `LObj`, `CatalogSearchParams`,
    // `DockWidgetPluginGuiInfo`, `FloatCurveKey`, `RotationCurveKey`, etc.) serialize as nil.
    Ok(Xfer::Nil)
}

fn export_inner(v: &Value, depth: usize, active: &mut ActiveTables, tally: &mut u64) -> mlua::Result<Xfer> {
    *tally += 1;
    if *tally > MAX_COPY_VALUES {
        return Err(rt_err("table too large"));
    }
    match v {
        Value::Nil => Ok(Xfer::Nil),
        Value::Boolean(b) => Ok(Xfer::Bool(*b)),
        Value::Number(n) => Ok(Xfer::Num(*n)),
        Value::Integer(i) => Ok(Xfer::Num(*i as f64)),
        Value::String(s) => Ok(Xfer::Str(Box::from(&*s.as_bytes()))),
        Value::Buffer(b) => Ok(Xfer::Buffer(b.to_vec().into_boxed_slice())),
        Value::Vector(_) => Ok(Xfer::V3(v3_opt(v).map(|x| x.0).unwrap_or_default())),
        Value::Table(t) => {
            if depth >= MAX_TABLE_DEPTH {
                return Err(rt_err("Max lua stack size reached"));
            }
            let id = t.to_pointer() as usize;
            if !active.insert(id) {
                return Err(rt_err("tables cannot be cyclic"));
            }
            let res = (|| -> mlua::Result<Xfer> {
                // `lua_objlen` (`raw_len`) decides ValueArray (`#t >= 1`) vs ValueTable (`#t == 0`).
                let array_len = t.raw_len();
                if array_len >= 1 {
                    let mut out = Vec::with_capacity(array_len);
                    for i in 1..=array_len {
                        let elem: Value = t.raw_get(i)?;
                        out.push(export_inner(&elem, depth + 1, active, tally)?);
                    }
                    Ok(Xfer::Array(out.into_boxed_slice()))
                } else {
                    let lua = t.weak_lua().upgrade();
                    let next_fn: mlua::Function = lua.globals().get("next")?;
                    let mut out: Vec<(Box<[u8]>, Xfer)> = Vec::new();
                    let mut cur_key = Value::Nil;
                    loop {
                        let (k, val): (Value, Value) = next_fn.call((t.clone(), cur_key))?;
                        if k.is_nil() {
                            break;
                        }
                        let kb = key_to_bytes(&lua, &k)?;
                        let xv = export_inner(&val, depth + 1, active, tally)?;
                        out.push((kb, xv));
                        cur_key = k;
                    }
                    if out.is_empty() {
                        Ok(Xfer::Array(Box::new([])))
                    } else {
                        Ok(Xfer::Dict(out.into_boxed_slice()))
                    }
                }
            })();
            active.remove(id);
            res
        }
        Value::UserData(u) => export_userdata(v, u),
        // Functions, threads, lightuserdata, errors become nil across remotes.
        _ => Ok(Xfer::Nil),
    }
}

/// Converts a single Lua value for the other VM, enforcing Roblox Studio's
/// cyclic-table, mixed-table, and table-key rules.
pub fn export(v: &Value) -> mlua::Result<Xfer> {
    let mut active = ActiveTables::new();
    let mut tally = 0u64;
    export_inner(v, 0, &mut active, &mut tally)
}

/// Converts a sequence of Lua remote arguments, reusing one stack-allocated
/// `ActiveTables` across all arguments.
pub fn export_args<'a>(it: impl Iterator<Item = &'a Value>) -> mlua::Result<Vec<Xfer>> {
    export_args_with_depth(it, 0)
}

/// Converts a sequence of Lua remote arguments starting from `initial_depth`.
pub fn export_args_with_depth<'a>(
    it: impl Iterator<Item = &'a Value>,
    initial_depth: usize,
) -> mlua::Result<Vec<Xfer>> {
    let (lo, _) = it.size_hint();
    let mut out = Vec::with_capacity(lo);
    let mut active = ActiveTables::new();
    let mut tally = 0u64;
    for v in it {
        out.push(export_inner(v, initial_depth, &mut active, &mut tally)?);
    }
    Ok(out)
}

/// Rebuilds a transferred value in this VM; `map` turns the sender's
/// instance refs into ours (unknown instances arrive as nil).
pub fn import(lua: &Lua, x: &Xfer, map: &dyn Fn(Ref) -> Option<Ref>) -> mlua::Result<Value> {
    let ud = |u: AnyUserData| Value::UserData(u);
    Ok(match x {
        Xfer::Nil => Value::Nil,
        Xfer::Bool(b) => Value::Boolean(*b),
        Xfer::Num(n) => Value::Number(*n),
        Xfer::Str(s) => Value::String(lua.create_string(s)?),
        Xfer::Buffer(b) => Value::Buffer(lua.create_buffer(b.as_ref())?),
        Xfer::Array(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                if !matches!(item, Xfer::Nil) {
                    t.raw_set(i + 1, import(lua, item, map)?)?;
                }
            }
            Value::Table(t)
        }
        Xfer::Dict(items) => {
            let t = lua.create_table_with_capacity(0, items.len())?;
            for (k, v) in items.iter() {
                if !matches!(v, Xfer::Nil) {
                    t.raw_set(lua.create_string(k)?, import(lua, v, map)?)?;
                }
            }
            Value::Table(t)
        }
        Xfer::Inst(r) => match map(*r) {
            Some(m) => inst_value(lua, m)?,
            None => Value::Nil,
        },
        Xfer::InstanceHandle(r) => {
            let target = if r.is_some() { map(*r) } else { None };
            crate::runtime::instance_handle::make_handle(lua, target)?
        }
        Xfer::V3(v) => LVector3(*v).into_value(),
        Xfer::V2(v) => ud(lua.create_userdata(LVector2(*v))?),
        Xfer::V3i(v) => ud(lua.create_userdata(LVector3int16(*v))?),
        Xfer::V2i(v) => ud(lua.create_userdata(LVector2int16(*v))?),
        Xfer::CF(c) => LCFrame(**c).into_lua(lua)?,
        Xfer::C3(c) => ud(lua.create_userdata(LColor3(*c))?),
        Xfer::Brick(b) => ud(lua.create_userdata(LBrickColor(*b))?),
        Xfer::UDim(u) => ud(lua.create_userdata(*u)?),
        Xfer::UDim2(u) => ud(lua.create_userdata(*u)?),
        Xfer::EnumItem(e) => match enum_value_of(lua, &e.enum_type, e.value)? {
            Some(v) => v,
            None => enum_value(lua, e.as_ref().clone())?,
        },
        Xfer::Ray(r) => ud(lua.create_userdata(**r)?),
        Xfer::Faces(f) => ud(lua.create_userdata(LFaces(*f))?),
        Xfer::Axes(a) => ud(lua.create_userdata(LAxes(*a))?),
        Xfer::Rect(r) => ud(lua.create_userdata(*r)?),
        Xfer::Region3(r) => ud(lua.create_userdata(**r)?),
        Xfer::Region3i(r) => ud(lua.create_userdata(*r)?),
        Xfer::NumberRange(r) => ud(lua.create_userdata(*r)?),
        Xfer::NumberSequence(ks) => ud(lua.create_userdata(LNumberSequence {
            keypoints: ks.to_vec(),
        })?),
        Xfer::NumberSequenceKeypoint(k) => ud(lua.create_userdata(*k)?),
        Xfer::ColorSequence(ks) => ud(lua.create_userdata(LColorSequence {
            keypoints: ks.to_vec(),
        })?),
        Xfer::ColorSequenceKeypoint(k) => ud(lua.create_userdata(*k)?),
        Xfer::PhysicalProperties(p) => ud(lua.create_userdata(**p)?),
        Xfer::DateTime(ms) => ud(lua.create_userdata(LDateTime { millis: *ms })?),
        Xfer::PathWaypoint(w) => ud(lua.create_userdata(w.as_ref().clone())?),
        Xfer::Font(f) => ud(lua.create_userdata(LFont(f.as_ref().clone()))?),
        Xfer::SecurityCapabilities(caps) => ud(lua.create_userdata(LCaps(caps.to_vec()))?),
        Xfer::Content(c) => {
            let content = match c.as_ref() {
                XferContent::None => Content::none(),
                XferContent::Uri(u) => Content::from(u.clone()),
                XferContent::Object(r) => match map(*r) {
                    Some(m) => Content::from_referent(m),
                    // Unmapped object references fall back to Content.none.
                    None => Content::none(),
                },
            };
            ud(lua.create_userdata(LContent(content))?)
        }
        Xfer::Random(r) => ud(lua.create_userdata(*r)?),
        Xfer::TweenInfo(t) => ud(lua.create_userdata(t.as_ref().clone())?),
    })
}

// --------------------------------------------------- Wire Size & Unreliable Limits

#[inline]
const fn varint_bytes(n: usize) -> usize {
    if n < (1 << 7) {
        1
    } else if n < (1 << 14) {
        2
    } else if n < (1 << 21) {
        3
    } else if n < (1 << 28) {
        4
    } else {
        5
    }
}

/// True when `cf.rot` is one of the 24 axis-aligned basis rotations (compressed
/// CFrame `0x1b` encodes only the 1-byte rotation id with 0 extra bytes).
#[inline]
fn is_axis_aligned(cf: &Xform) -> bool {
    let cols = [cf.rot.x_axis, cf.rot.y_axis, cf.rot.z_axis];
    cols.iter().all(|c| {
        let ax = c.x.abs();
        let ay = c.y.abs();
        let az = c.z.abs();
        let ones = ((ax - 1.0).abs() < 1e-4) as u8
            + ((ay - 1.0).abs() < 1e-4) as u8
            + ((az - 1.0).abs() < 1e-4) as u8;
        let zeros = (ax < 1e-4) as u8 + (ay < 1e-4) as u8 + (az < 1e-4) as u8;
        ones == 1 && zeros == 2
    })
}

/// Serialized wire size in bytes for one tagged `Xfer` element.
pub fn wire_xfer_bytes(x: &Xfer) -> usize {
    wire_xfer_bytes_inner(x, false)
}

fn buffer_wire_bytes(bytes: &[u8], compress: bool) -> usize {
    let raw = 2 + varint_bytes(bytes.len()) + bytes.len();
    if !compress || bytes.is_empty() {
        return raw;
    }
    match zstd::bulk::compress(bytes, 1) {
        Ok(frame) => {
            let comp = 1 + varint_bytes(bytes.len()) + varint_bytes(frame.len()) + frame.len();
            comp.min(raw)
        }
        Err(_) => raw,
    }
}

fn wire_xfer_bytes_inner(x: &Xfer, compress_buffers: bool) -> usize {
    match x {
        Xfer::Nil => 1,
        Xfer::Bool(_) => 2,
        Xfer::Num(_) => 9,
        Xfer::Str(s) => 1 + varint_bytes(s.len()) + s.len(),
        // `0x38`: 1B tag + varint comp_len (1B when 0) + varint decomp_len + raw bytes
        Xfer::Buffer(b) => buffer_wire_bytes(b, compress_buffers),
        Xfer::Array(items) => {
            1 + varint_bytes(items.len())
                + items
                    .iter()
                    .map(|item| wire_xfer_bytes_inner(item, compress_buffers))
                    .sum::<usize>()
        }
        Xfer::Dict(items) => {
            1 + varint_bytes(items.len())
                + items
                    .iter()
                    .map(|(k, v)| varint_bytes(k.len()) + k.len() + wire_xfer_bytes_inner(v, compress_buffers))
                    .sum::<usize>()
        }
        Xfer::Inst(r) | Xfer::InstanceHandle(r) => 1 + if r.is_some() { 5 } else { 1 },
        Xfer::V3(_) => 13,
        Xfer::V2(_) => 9,
        Xfer::V3i(_) => 7,
        Xfer::V2i(_) => 5,
        Xfer::CF(cf) => 1 + 12 + 1 + if is_axis_aligned(cf) { 0 } else { 6 },
        Xfer::C3(_) => 13,
        Xfer::Brick(_) => 3,
        Xfer::UDim(_) => 9,
        Xfer::UDim2(_) => 17,
        // `0x07` inside container: 1B tag + 2B enum_id + varint u32 value
        Xfer::EnumItem(e) => 3 + varint_bytes(e.value as usize),
        Xfer::Ray(_) => 25,
        Xfer::Faces(_) | Xfer::Axes(_) => 5,
        Xfer::Rect(_) => 17,
        Xfer::Region3(_) => 25,
        Xfer::Region3i(_) => 13,
        Xfer::NumberRange(_) => 9,
        Xfer::NumberSequence(ks) => 5 + ks.len() * 12,
        Xfer::NumberSequenceKeypoint(_) => 13,
        Xfer::ColorSequence(ks) => 5 + ks.len() * 20,
        Xfer::ColorSequenceKeypoint(_) => 21,
        Xfer::PhysicalProperties(p) => 2 + if p.default { 0 } else { 24 },
        Xfer::DateTime(_) | Xfer::Random(_) | Xfer::SecurityCapabilities(_) => 9,
        Xfer::PathWaypoint(w) => 1 + 12 + 1 + 4 + w.label.len(),
        Xfer::Font(f) => {
            1 + 2 + 1 + 4 + f.family.len() + 4 + f.cached_face_id.as_deref().map_or(0, str::len)
        }
        Xfer::Content(c) => {
            2 + match c.as_ref() {
                XferContent::None => 0,
                XferContent::Uri(u) => varint_bytes(u.len()) + u.len(),
                XferContent::Object(r) => if r.is_some() { 5 } else { 1 },
            }
        }
        Xfer::TweenInfo(_) => 16,
    }
}

/// Wire byte size of a `Tuple` (`0x1d`: `varint count` + tagged arguments).
#[inline]
pub fn wire_tuple_bytes(args: &[Xfer]) -> usize {
    varint_bytes(args.len()) + args.iter().map(wire_xfer_bytes).sum::<usize>()
}

/// Per-peer token-bucket rate limiter (6000 events per 10 000 ms).
#[derive(Debug, Clone, Copy)]
struct RateBucket {
    tokens: f64,
    last_time: f64,
}

impl RateBucket {
    #[inline]
    fn new(now: f64) -> Self {
        Self {
            tokens: UNRELIABLE_RATE_LIMIT_MAX,
            last_time: now,
        }
    }

    #[inline]
    fn take(&mut self, now: f64) -> bool {
        let dt = (now - self.last_time).max(0.0);
        self.last_time = now;
        let refill = dt * (UNRELIABLE_RATE_LIMIT_MAX / UNRELIABLE_RATE_LIMIT_WINDOW_SECS);
        self.tokens = (self.tokens + refill).min(UNRELIABLE_RATE_LIMIT_MAX);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Tracks `UnreliableRemoteEvent` rate limits with zero allocations on the client
/// fast path (inline bucket) and per-player buckets on the server.
#[derive(Default)]
pub struct UnreliableRateTracker {
    default_bucket: Option<RateBucket>,
    per_player: HashMap<Ref, RateBucket>,
}

impl UnreliableRateTracker {
    #[inline]
    pub fn allow(&mut self, target: Option<Ref>, now: f64) -> bool {
        match target {
            None => self
                .default_bucket
                .get_or_insert_with(|| RateBucket::new(now))
                .take(now),
            Some(p) => self
                .per_player
                .entry(p)
                .or_insert_with(|| RateBucket::new(now))
                .take(now),
        }
    }
}

/// Enforces `UnreliableRemoteEvent` payload size & rate limits. Returns `true`
/// if the event should be sent, or `false` if dropped (emitting Roblox Studio's
/// warning when oversized).
pub fn check_unreliable_send(w: &mut World, target: Option<Ref>, payload: &[Xfer]) -> bool {
    let mut payload_bytes = wire_tuple_bytes(payload);
    if payload_bytes > UNRELIABLE_MAX_PAYLOAD_BYTES + 1
        || UNRELIABLE_ITEM_OVERHEAD_BYTES + payload_bytes > UNRELIABLE_MAX_ITEM_BYTES
    {
        let compressed = varint_bytes(payload.len())
            + payload
                .iter()
                .map(|x| wire_xfer_bytes_inner(x, true))
                .sum::<usize>();
        payload_bytes = payload_bytes.min(compressed);
    }
    let over_payload = payload_bytes.saturating_sub(UNRELIABLE_MAX_PAYLOAD_BYTES + 1);
    let item_bytes = UNRELIABLE_ITEM_OVERHEAD_BYTES + payload_bytes;
    let over_item = item_bytes.saturating_sub(UNRELIABLE_MAX_ITEM_BYTES);
    if over_payload > 0 {
        w.output.push((
            Level::Warn,
            format!(
                "Unreliable Event dropped as its payload is too large. Consider reducing the total size of the arguments. Payload went over by: {over_payload} bytes"
            ),
        ));
        return false;
    }
    if over_item > 0 {
        w.output.push((
            Level::Warn,
            format!(
                "Unreliable Event dropped as internal serialization is too large. Reducing the total size of the arguments may help. Payload went over by: {over_item} bytes"
            ),
        ));
        return false;
    }
    let now = w.time;
    w.unreliable_rate.allow(target, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RunMode, Runtime, Side, World};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;

    fn make_rt(side: Side) -> Runtime {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        d.insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Rel"));
        d.insert(rs, InstanceBuilder::new("UnreliableRemoteEvent").with_name("Unrel"));
        d.insert(rs, InstanceBuilder::new("RemoteFunction").with_name("Rpc"));
        let mut w = World::new(d, RunMode::Play);
        w.side = side;
        w.has_peer = true;
        let rt = Runtime::new().unwrap();
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.install_side().unwrap();
        rt
    }

    #[test]
    fn all_roblox_wire_datatypes_round_trip_and_non_wire_become_nil() {
        let rt = make_rt(Side::Client);
        let lua = &rt.lua;
        let val: Value = lua
            .load(
                r#"
                local p = Instance.new("Part")
                p.Parent = workspace
                local r = Random.new(12345)
                r:NextNumber() -- advance state
                return {
                    b = true,
                    n = 42.5,
                    s = "hello\0world",
                    buf = buffer.fromstring("abc123"),
                    inst = p,
                    v3 = Vector3.new(1, 2, 3),
                    v2 = Vector2.new(4, 5),
                    v3i = Vector3int16.new(-10, 20, 300),
                    v2i = Vector2int16.new(-7, 88),
                    cf = CFrame.new(1, 2, 3) * CFrame.Angles(0.5, 0.25, 0.1),
                    c3 = Color3.fromRGB(10, 20, 30),
                    bc = BrickColor.new("Bright red"),
                    ud = UDim.new(0.5, 12),
                    ud2 = UDim2.new(0.25, 4, 0.75, -8),
                    en = Enum.PartType.Ball,
                    ray = Ray.new(Vector3.new(1, 2, 3), Vector3.new(0, 1, 0)),
                    faces = Faces.new(Enum.NormalId.Top, Enum.NormalId.Front),
                    axes = Axes.new(Enum.Axis.X, Enum.Axis.Z),
                    rect = Rect.new(1, 2, 10, 20),
                    reg = Region3.new(Vector3.new(-1, -2, -3), Vector3.new(4, 5, 6)),
                    regi = Region3int16.new(Vector3int16.new(-1, -2, -3), Vector3int16.new(4, 5, 6)),
                    nr = NumberRange.new(1.5, 9.5),
                    ns = NumberSequence.new({NumberSequenceKeypoint.new(0, 1, 0.2), NumberSequenceKeypoint.new(1, 5, 0.4)}),
                    nsk = NumberSequenceKeypoint.new(0.5, 3.0, 0.1),
                    cs = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1)),
                    csk = ColorSequenceKeypoint.new(0.5, Color3.new(0, 1, 0)),
                    pp = PhysicalProperties.new(2.0, 0.4, 0.6, 1.5, 2.5, 0.8),
                    dt = DateTime.fromUnixTimestampMillis(1700000000123),
                    pw = PathWaypoint.new(Vector3.new(7, 8, 9), Enum.PathWaypointAction.Jump, "hop"),
                    font = Font.new("rbxasset://fonts/families/GothamSSm.json", Enum.FontWeight.Bold, Enum.FontStyle.Italic),
                    caps = SecurityCapabilities.new(Enum.SecurityCapability.RunClientScript),
                    c_none = Content.none,
                    c_uri = Content.fromUri("rbxassetid://123456"),
                    rng = r,
                    ti = TweenInfo.new(1.5, Enum.EasingStyle.Quad, Enum.EasingDirection.InOut, 2, true, 0.25),
                    -- Non-wire types must become nil:
                    st = SharedTable.new({a = 1}),
                    rp = RaycastParams.new(),
                    op = OverlapParams.new(),
                    fn = function() end,
                }
            "#,
            )
            .eval()
            .unwrap();

        let x = export(&val).expect("export must succeed");
        let rt2 = make_rt(Side::Server);
        let imported = import(&rt2.lua, &x, &|r| Some(r)).expect("import must succeed");
        rt2.lua.globals().set("GOT", imported).unwrap();

        rt2.lua
            .load(
                r#"
                assert(GOT.b == true)
                assert(GOT.n == 42.5)
                assert(GOT.s == "hello\0world")
                assert(buffer.tostring(GOT.buf) == "abc123")
                assert(typeof(GOT.inst) == "Instance")
                assert(GOT.v3 == Vector3.new(1, 2, 3))
                assert(GOT.v2 == Vector2.new(4, 5))
                assert(GOT.v3i == Vector3int16.new(-10, 20, 300))
                assert(GOT.v2i == Vector2int16.new(-7, 88))
                assert((GOT.cf.Position - Vector3.new(1, 2, 3)).Magnitude < 1e-4)
                assert(GOT.c3 == Color3.fromRGB(10, 20, 30))
                assert(GOT.bc == BrickColor.new("Bright red"))
                assert(GOT.ud == UDim.new(0.5, 12))
                assert(GOT.ud2 == UDim2.new(0.25, 4, 0.75, -8))
                assert(GOT.en == Enum.PartType.Ball)
                assert(GOT.ray.Origin == Vector3.new(1, 2, 3) and GOT.ray.Direction == Vector3.new(0, 1, 0))
                assert(GOT.faces.Top == true and GOT.faces.Front == true and GOT.faces.Back == false)
                assert(GOT.axes.X == true and GOT.axes.Z == true and GOT.axes.Y == false)
                assert(GOT.rect == Rect.new(1, 2, 10, 20))
                assert((GOT.reg.Size - Vector3.new(5, 7, 9)).Magnitude < 1e-4)
                assert(GOT.regi.Min == Vector3int16.new(-1, -2, -3) and GOT.regi.Max == Vector3int16.new(4, 5, 6))
                assert(GOT.nr == NumberRange.new(1.5, 9.5))
                assert(#GOT.ns.Keypoints == 2 and math.abs(GOT.ns.Keypoints[2].Value - 5) < 1e-4)
                assert(math.abs(GOT.nsk.Time - 0.5) < 1e-4 and math.abs(GOT.nsk.Value - 3.0) < 1e-4)
                assert(#GOT.cs.Keypoints == 2 and GOT.cs.Keypoints[1].Value == Color3.new(1, 0, 0))
                assert(GOT.csk.Value == Color3.new(0, 1, 0))
                assert(math.abs(GOT.pp.Density - 2.0) < 1e-4 and math.abs(GOT.pp.AcousticAbsorption - 0.8) < 1e-4)
                assert(GOT.dt.UnixTimestampMillis == 1700000000123)
                assert(GOT.pw.Position == Vector3.new(7, 8, 9) and GOT.pw.Action == Enum.PathWaypointAction.Jump and GOT.pw.Label == "hop")
                assert(GOT.font.Family == "rbxasset://fonts/families/GothamSSm.json" and GOT.font.Weight == Enum.FontWeight.Bold and GOT.font.Style == Enum.FontStyle.Italic)
                assert(typeof(GOT.caps) == "SecurityCapabilities")
                assert(GOT.c_none.SourceType == Enum.ContentSourceType.None)
                assert(GOT.c_uri.Uri == "rbxassetid://123456")
                -- Random state preserved deterministically:
                local expected_r = Random.new(12345)
                expected_r:NextNumber()
                assert(GOT.rng:NextNumber() == expected_r:NextNumber())
                assert(math.abs(GOT.ti.Time - 1.5) < 1e-5 and GOT.ti.EasingStyle == Enum.EasingStyle.Quad and GOT.ti.RepeatCount == 2 and GOT.ti.Reverses == true)
                -- Non-wire values serialize as nil:
                assert(GOT.st == nil and GOT.rp == nil and GOT.op == nil and GOT.fn == nil)
            "#,
            )
            .exec()
            .unwrap();
    }

    #[test]
    fn table_cycle_mixed_and_key_sanitization_match_studio() {
        let rt = make_rt(Side::Client);
        let lua = &rt.lua;

        // 1. Direct & mutual cycles raise "tables cannot be cyclic".
        let err: String = lua
            .load(
                r#"
                local re = game:GetService("ReplicatedStorage").Rel
                local a = {}
                a.self = a
                local ok, msg = pcall(function() re:FireServer(a) end)
                assert(not ok, "cyclic table must error")
                return tostring(msg)
            "#,
            )
            .eval()
            .unwrap();
        assert!(err.contains("tables cannot be cyclic"), "unexpected error: {err}");

        // 2. Non-cyclic DAG succeeds and duplicates cleanly.
        let dag: Value = lua
            .load(
                r#"
                local shared = { x = 7 }
                return { a = shared, b = shared }
            "#,
            )
            .eval()
            .unwrap();
        let xdag = export(&dag).expect("DAG must not be rejected as cyclic");
        let got_dag = import(lua, &xdag, &|_| None).unwrap();
        lua.globals().set("DAG", got_dag).unwrap();
        lua.load("assert(DAG.a.x == 7 and DAG.b.x == 7 and DAG.a ~= DAG.b)")
            .exec()
            .unwrap();

        // 3. Mixed table (#t >= 1) keeps only 1..=#t (ValueArray semantics).
        let mixed: Value = lua.load("return { 10, 20, extra = 'drop_me' }").eval().unwrap();
        let xmixed = export(&mixed).unwrap();
        let got_mixed = import(lua, &xmixed, &|_| None).unwrap();
        lua.globals().set("MIXED", got_mixed).unwrap();
        lua.load("assert(MIXED[1] == 10 and MIXED[2] == 20 and MIXED.extra == nil)")
            .exec()
            .unwrap();

        // 4. Sparse numeric table (#t == 0) stringifies keys to base-10 strings (ValueTable).
        let sparse: Value = lua.load("return { [2] = 'two', [5] = 'five' }").eval().unwrap();
        let xsparse = export(&sparse).unwrap();
        let got_sparse = import(lua, &xsparse, &|_| None).unwrap();
        lua.globals().set("SPARSE", got_sparse).unwrap();
        lua.load("assert(SPARSE['2'] == 'two' and SPARSE['5'] == 'five' and SPARSE[2] == nil)")
            .exec()
            .unwrap();

        // 5. Boolean key raises "Invalid table key type used".
        let kerr: String = lua
            .load(
                r#"
                local re = game:GetService("ReplicatedStorage").Rel
                local ok, msg = pcall(function() re:FireServer({ [true] = 1 }) end)
                assert(not ok, "boolean key must error")
                return tostring(msg)
            "#,
            )
            .eval()
            .unwrap();
        assert!(kerr.contains("Invalid table key type used"), "unexpected error: {kerr}");
    }

    #[test]
    fn unreliable_remote_event_payload_size_and_rate_limits() {
        let rt = make_rt(Side::Client);
        let lua = &rt.lua;

        // 1. Payload <= 1000 bytes succeeds.
        lua.load(
            r#"
            local u = game:GetService("ReplicatedStorage").Unrel
            u:FireServer(string.rep("a", 990))
        "#,
        )
        .exec()
        .unwrap();
        {
            let w = crate::runtime::world(lua).unwrap();
            assert_eq!(w.outbox.len(), 1, "990B unreliable payload should be queued");
            assert!(w.output.is_empty(), "no warning for valid payload");
        }

        // 2. Payload > 1000 bytes is dropped (no Lua error) with exact Studio warning.
        lua.load(
            r#"
            local u = game:GetService("ReplicatedStorage").Unrel
            u:FireServer(string.rep("a", 1010))
        "#,
        )
        .exec()
        .unwrap();
        {
            let mut w = crate::runtime::world(lua).unwrap();
            assert_eq!(w.outbox.len(), 1, "1010B unreliable payload must be dropped");
            assert!(
                w.output.iter().any(|(lvl, msg)| {
                    *lvl == Level::Warn
                        && msg.contains("Unreliable Event dropped as its payload is too large")
                        && msg.contains("Payload went over by:")
                }),
                "expected exact Studio oversized warning, got {:?}",
                w.output
            );
            w.outbox.clear();
            w.output.clear();
        }

        // 3. Reliable RemoteEvent with 5000B payload still succeeds.
        lua.load(
            r#"
            local r = game:GetService("ReplicatedStorage").Rel
            r:FireServer(string.rep("x", 5000))
        "#,
        )
        .exec()
        .unwrap();
        {
            let mut w = crate::runtime::world(lua).unwrap();
            assert_eq!(w.outbox.len(), 1, "reliable RemoteEvent must allow >1000B payloads");
            w.outbox.clear();
        }

        // 4. Rate limit: 6000 burst passes (1 already used above -> 5999 left), next drops,
        //    then advancing time refills at 600/sec.
        lua.load(
            r#"
            local u = game:GetService("ReplicatedStorage").Unrel
            for i = 1, 6010 do
                u:FireServer(i)
            end
        "#,
        )
        .exec()
        .unwrap();
        {
            let mut w = crate::runtime::world(lua).unwrap();
            assert_eq!(
                w.outbox.len(),
                5999,
                "burst cap must enforce 6000 per 10s window (1 already consumed)"
            );
            w.outbox.clear();
            w.time += 1.0; // refills 600 tokens
        }
        lua.load(
            r#"
            local u = game:GetService("ReplicatedStorage").Unrel
            for i = 1, 650 do
                u:FireServer(i)
            end
        "#,
        )
        .exec()
        .unwrap();
        {
            let w = crate::runtime::world(lua).unwrap();
            assert_eq!(w.outbox.len(), 600, "1s elapsed must refill exactly 600 tokens");
        }
    }
}
