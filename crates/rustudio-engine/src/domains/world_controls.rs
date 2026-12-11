//! Controller-side members (Studio 0.705, measured in an offline Studio):
//! - ControlState: Add*Field declares a field (defaults as the API dump;
//!   a second Add of the same name keeps the first); SetField /
//!   UpdateFields stage values, clamped as Studio does (Number to
//!   [min, max], Int rounded then clamped, Vector3 / Vector2 to their max
//!   magnitude, UnitVector3 normalised) and type-checked with Studio's
//!   messages. Staged values become the state once per frame while the
//!   ControlState is under Workspace, and OnStateChanged fires when that
//!   changed something. GetState(ref) answers the current (or previous)
//!   state as a dictionary (Instance fields aren't in it, as in Studio);
//!   GetChangedState(prev, next) the fields that differ. HasField is
//!   switched off in Studio ("ControlState.HasField is not enabled");
//!   GetReplicationWeight is 64.
//! - Controller (Humanoid / Vehicle / SkateboardController): BindButton
//!   (button, caption) / UnbindButton; GetButton errors until bound, then
//!   answers whether the button is held (Jump = Space; Dismount =
//!   Backspace) on the client; ButtonChanged fires when a bound button's
//!   state changes.
//! - SkateboardPlatform mounting (server; Studio 0.744 measured, mount at
//!): a Humanoid standing on a platform takes it —
//!   ControllingHumanoid is set and the Humanoid goes PlatformStand — and,
//!   when the Humanoid and the platform are both direct children of one
//!   Model, a SkateboardController is made (Controller) and Equipped
//!   (humanoid, controller) fires (also `equipped`). Otherwise Studio logs
//!   "Error mounting skateboard platform. Both Humanoid and
//!   SkateboardPlatform must be direct children of a Model" and leaves the
//!   humanoid platform-standing on it with no controller and no way off.
//!   (Studio itself crashes on the successful mount — twice, in its own
//!   Play — so the riding itself, Steer / Throttle / AxisChanged /
//!   MoveStateChanged / Unequipped, can't be measured: Steer and Throttle
//!   read 0 and those events don't fire.)
//! - SkateboardPlatform:ApplySpecificImpulse(v): adds v to the velocity
//!   (an impulse per unit mass: Studio's 100 up read 97.7 a frame later).
//! - ControllerBase.Active: the ControllerManager's ActiveController with a
//!   RootPart under Workspace. AirController.LinearImpulse reads back what
//!   was written.
//! - ControllerPartSensor:GetExtents() -> (size, center): the box the
//!   sensor's search covers, in its parent part's space (`sensor_extents`).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use glam::{Vec2, Vec3};
use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};

use super::util::*;
use rustudio_core::doc;
use crate::ltypes::*;
use rustudio_core::math::Xform;
use crate::runtime::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Bool,
    Number(f64, f64),
    Int(f64, f64),
    Vector3(f64),
    Unit3,
    Vector2(f64),
    CFrame,
    Instance,
}

/// A ControlState field's value (Server Authority's input stream carries
/// them from the owner's client to the server: input_stream.rs).
#[derive(Clone, PartialEq, Debug)]
pub enum Val {
    Bool(bool),
    Num(f64),
    V3(Vec3),
    V2(Vec2),
    CF([f32; 12]),
    Inst(Ref),
}

#[derive(Default)]
struct State {
    kinds: BTreeMap<String, Kind>,
    current: BTreeMap<String, Val>,
    previous: BTreeMap<String, Val>,
    staged: BTreeMap<String, Val>,
}

#[derive(Clone, Copy, Debug)]
struct BoardMount {
    humanoid: Ref,
    controller: Option<Ref>,
    weld: Option<Ref>,
    throttle: i32,
    steer: i32,
    /// MoveState enum value: 0 = Stopped, 1 = Coasting, 2 = Pushing, 3 = Stopping, 4 = Airborne.
    move_state: u32,
}

thread_local! {
    static STATES: RefCell<HashMap<(u64, Ref), State>> = RefCell::new(HashMap::new());
    /// (document, platform) → active mount state.
    static BOARDS: RefCell<HashMap<(u64, Ref), BoardMount>> = RefCell::new(HashMap::new());
    /// (document, platform) → remaining remount cooldown ticks after dismount.
    static BOARD_COOLDOWN: RefCell<HashMap<(u64, Ref), u8>> = RefCell::new(HashMap::new());
    /// (document, controller) → bound buttons → last held state.
    static BUTTONS: RefCell<HashMap<(u64, Ref), HashMap<u32, bool>>> = RefCell::new(HashMap::new());
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Bool => "a boolean",
        Kind::Number(..) | Kind::Int(..) => "a number",
        Kind::Vector3(_) | Kind::Unit3 => "a Vector3",
        Kind::Vector2(_) => "a Vector2",
        Kind::CFrame => "a CFrame",
        Kind::Instance => "an Instance",
    }
}

fn convert(name: &str, k: Kind, v: &Value) -> mlua::Result<Val> {
    let bad = || rt_err(format!("ControlState: field '{name}' expects {}", kind_name(k)));
    Ok(match k {
        Kind::Bool => match v {
            Value::Boolean(b) => Val::Bool(*b),
            _ => return Err(bad()),
        },
        Kind::Number(lo, hi) => Val::Num(crate::ltypes::num(v).ok_or_else(bad)?.clamp(lo, hi.max(lo))),
        Kind::Int(lo, hi) => Val::Num(crate::ltypes::num(v).ok_or_else(bad)?.round().clamp(lo, hi.max(lo))),
        Kind::Vector3(max) => Val::V3(ud::<LVector3>(v).ok_or_else(bad)?.0.clamp_length_max(max as f32)),
        Kind::Unit3 => Val::V3(ud::<LVector3>(v).ok_or_else(bad)?.0.normalize_or_zero()),
        Kind::Vector2(max) => Val::V2(ud::<LVector2>(v).ok_or_else(bad)?.0.clamp_length_max(max as f32)),
        Kind::CFrame => {
            let x = ud::<LCFrame>(v).ok_or_else(bad)?.0;
            let r = x.rot;
            Val::CF([
                x.pos.x, x.pos.y, x.pos.z, r.x_axis.x, r.y_axis.x, r.z_axis.x, r.x_axis.y, r.y_axis.y, r.z_axis.y,
                r.x_axis.z, r.y_axis.z, r.z_axis.z,
            ])
        }
        Kind::Instance => match v {
            Value::Nil => Val::Inst(Ref::none()),
            v => Val::Inst(opt_inst(v).ok_or_else(bad)?),
        },
    })
}

fn to_lua(lua: &Lua, v: &Val) -> mlua::Result<Value> {
    Ok(match v {
        Val::Bool(b) => Value::Boolean(*b),
        Val::Num(n) => Value::Number(*n),
        Val::V3(x) => vec3(lua, *x)?,
        Val::V2(x) => Value::UserData(lua.create_userdata(LVector2(*x))?),
        Val::CF(c) => {
            let rot = glam::Mat3::from_cols(
                Vec3::new(c[3], c[6], c[9]),
                Vec3::new(c[4], c[7], c[10]),
                Vec3::new(c[5], c[8], c[11]),
            );
            LCFrame(Xform { pos: Vec3::new(c[0], c[1], c[2]), rot }).into_lua(lua)?
        }
        Val::Inst(r) => inst_value(lua, *r)?,
    })
}

fn dict(lua: &Lua, m: &BTreeMap<String, Val>) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (k, v) in m {
        if !matches!(v, Val::Inst(_)) {
            t.set(k.as_str(), to_lua(lua, v)?)?;
        }
    }
    Ok(t)
}

fn name_arg(args: &MultiValue, i: usize) -> mlua::Result<String> {
    match arg(args, i) {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        Value::Nil => Err(missing(i)),
        v => Err(rt_err(format!("Unable to cast {} to string", v.type_name()))),
    }
}

/// Which state a StateReferenceFrame names (CurrentState 0, PreviousState
/// 1, LastObservedState 2 = current).
fn pick(st: &State, v: &Value, default_prev: bool) -> BTreeMap<String, Val> {
    let r = enum_of(v, "StateReferenceFrame").unwrap_or(if default_prev { 1 } else { 0 });
    if r == 1 { st.previous.clone() } else { st.current.clone() }
}

fn button_key(b: u32) -> &'static str {
    if b == 32 { "Space" } else { "Backspace" }
}

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if class == "ControlState" {
        return control_state(lua, name, this, args);
    }
    if doc::is_a(class, "Controller") {
        return Some(match name {
            "BindButton" | "bindButton" => (|| {
                if arg(args, 2).is_nil() {
                    return Err(missing(2));
                }
                let b = enum_of(&arg(args, 1), "Button").ok_or_else(|| missing(1))?;
                let id = world(lua)?.d().id;
                BUTTONS.with(|m| m.borrow_mut().entry((id, this)).or_default().insert(b, false));
                none()
            })(),
            "UnbindButton" => (|| {
                let b = enum_of(&arg(args, 1), "Button").ok_or_else(|| missing(1))?;
                let id = world(lua)?.d().id;
                BUTTONS.with(|m| {
                    if let Some(x) = m.borrow_mut().get_mut(&(id, this)) {
                        x.remove(&b);
                    }
                });
                none()
            })(),
            "GetButton" | "getButton" => (|| {
                let b = enum_of(&arg(args, 1), "Button").ok_or_else(|| missing(1))?;
                let (id, held) = {
                    let w = world(lua)?;
                    (w.d().id, w.side == Side::Client && w.keys_down.contains(button_key(b)))
                };
                let bound = BUTTONS.with(|m| m.borrow().get(&(id, this)).is_some_and(|x| x.contains_key(&b)));
                if !bound {
                    return Err(rt_err("Button has not been bound. Call BindButton first."));
                }
                one(Value::Boolean(held))
            })(),
            _ => return None,
        });
    }
    if class == "ControllerPartSensor" && name == "GetExtents" {
        return Some((|| {
            let (center, size) = {
                let w = world(lua)?;
                sensor_extents(w.d(), this)
            };
            Ok(MultiValue::from_iter([vec3(lua, size)?, vec3(lua, center)?]))
        })());
    }
    if class == "SkateboardPlatform" && name == "ApplySpecificImpulse" {
        return Some((|| {
            let j = vec3_arg(args, 1)?;
            let mut w = world(lua)?;
            let v = w
                .velocity_requests
                .iter()
                .rev()
                .find(|(r, _)| *r == this)
                .map(|(_, v)| *v)
                .or_else(|| w.velocities.get(&this).copied())
                .unwrap_or(Vec3::ZERO);
            w.velocity_requests.push((this, v + j));
            none()
        })());
    }
    None
}

fn control_state(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let id = world(lua).ok()?.d().id;
    let with = |f: &mut dyn FnMut(&mut State) -> mlua::Result<MultiValue>| {
        STATES.with(|s| f(s.borrow_mut().entry((id, this)).or_default()))
    };
    let nums = |i: usize, d: f64| num_arg(args, i).unwrap_or(d);
    Some(match name {
        "AddBoolField" | "AddCFrameField" | "AddInstanceField" | "AddIntField" | "AddNumberField"
        | "AddUnitVector3Field" | "AddVector2Field" | "AddVector3Field" => (|| {
            let field = name_arg(args, 1)?;
            let (k, default) = match name {
                "AddBoolField" => (Kind::Bool, Value::Boolean(matches!(arg(args, 2), Value::Boolean(true)))),
                "AddNumberField" => (Kind::Number(nums(3, 0.0), nums(4, 1.0)), Value::Number(nums(2, 0.0))),
                "AddIntField" => (Kind::Int(nums(3, 0.0), nums(4, 255.0)), Value::Number(nums(2, 0.0))),
                "AddVector3Field" => (Kind::Vector3(nums(3, 100.0)), arg(args, 2)),
                "AddUnitVector3Field" => (Kind::Unit3, arg(args, 2)),
                "AddVector2Field" => (Kind::Vector2(nums(3, 1.0)), arg(args, 2)),
                "AddCFrameField" => (Kind::CFrame, arg(args, 2)),
                _ => (Kind::Instance, Value::Nil),
            };
            let default = match (&default, k) {
                (Value::Nil, Kind::Vector3(_) | Kind::Unit3) => vec3(lua, Vec3::ZERO)?,
                (Value::Nil, Kind::Vector2(_)) => Value::UserData(lua.create_userdata(LVector2(Vec2::ZERO))?),
                (Value::Nil, Kind::CFrame) => vec3(lua, Vec3::ZERO).and_then(|_| {
                    Ok(LCFrame(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }).into_lua(lua)?)
                })?,
                _ => default,
            };
            let v = convert(&field, k, &default)?;
            with(&mut |st| {
                if !st.kinds.contains_key(&field) {
                    st.kinds.insert(field.clone(), k);
                    st.current.insert(field.clone(), v.clone());
                    st.previous.insert(field.clone(), v.clone());
                }
                none()
            })
        })(),
        "SetField" => (|| {
            let field = name_arg(args, 1)?;
            let value = arg(args, 2);
            with(&mut |st| {
                let k = *st.kinds.get(&field).ok_or_else(|| rt_err(format!("ControlState: unknown field '{field}'")))?;
                let v = convert(&field, k, &value)?;
                st.staged.insert(field.clone(), v);
                none()
            })
        })(),
        "UpdateFields" => (|| {
            let t = match arg(args, 1) {
                Value::Table(t) => t,
                Value::Nil => return Err(missing(1)),
                v => return Err(rt_err(format!("Unable to cast {} to Dictionary", v.type_name()))),
            };
            let pairs: Vec<(String, Value)> = t.pairs::<String, Value>().collect::<mlua::Result<_>>()?;
            with(&mut |st| {
                for (field, value) in &pairs {
                    let k = *st.kinds.get(field).ok_or_else(|| rt_err(format!("ControlState: unknown field '{field}'")))?;
                    let v = convert(field, k, value)?;
                    st.staged.insert(field.clone(), v);
                }
                none()
            })
        })(),
        "GetState" => {
            let m = STATES.with(|s| s.borrow().get(&(id, this)).map(|st| pick(st, &arg(args, 1), false))).unwrap_or_default();
            dict(lua, &m).map(Value::Table).and_then(one)
        }
        "GetChangedState" => {
            let (a, b) = STATES
                .with(|s| s.borrow().get(&(id, this)).map(|st| (pick(st, &arg(args, 1), true), pick(st, &arg(args, 2), false))))
                .unwrap_or_default();
            let diff: BTreeMap<String, Val> =
                b.into_iter().filter(|(k, v)| a.get(k) != Some(v)).collect();
            dict(lua, &diff).map(Value::Table).and_then(one)
        }
        "HasField" => Err(rt_err("ControlState.HasField is not enabled")),
        "GetReplicationWeight" => one(Value::Number(64.0)),
        _ => return None,
    })
}

/// ControllerPartSensor:GetExtents: (center, size) of the box the sensor's
/// search sweeps in its parent part's space:
/// - no parent BasePart in Workspace: two zero vectors;
/// - each axis of the parent's Size counts at least 0.05;
/// - Floor (SensorMode 0): a box 0.95 of the part's width and depth (front -Z
///   reaching 1.5x as far as back), from 0.2 below to 0 above a frame
///   0.21 - 0.475*Size.Y up the part, padded 0.01;
/// - ClassicFloor (2): +/-0.4*Size.X wide, +/-0.8*Size.Z deep, +/-0.01 around
///   -0.4*Size.Y;
/// - both swept SearchDistance down along world -Y, unioned in the parent
///   part's space. Ladder modes return zero vectors.
fn sensor_extents(d: &doc::Document, sensor: Ref) -> (Vec3, Vec3) {
    let zero = (Vec3::ZERO, Vec3::ZERO);
    let Some(part) = d
        .dom
        .get_by_ref(sensor)
        .map(|i| i.parent())
        .filter(|p| is_part(d, *p) && in_workspace(d, *p))
    else {
        return zero;
    };
    let size = v3p(d, part, "Size").unwrap_or(Vec3::ONE).max(Vec3::splat(0.05));
    let search = f32p(d, sensor, "SearchDistance", 0.0);
    let pad = 0.01;
    let (offset, lo, hi) = match rustudio_render::scene::enum_u32(d.prop(sensor, "SensorMode")).unwrap_or(0) {
        0 => {
            let h = size * 0.5 * 0.95;
            (
                Vec3::new(0.0, 0.21 - h.y, 0.0),
                Vec3::new(-h.x - pad, -0.2 - pad, -1.5 * h.z - pad),
                Vec3::new(h.x + pad, pad, h.z + pad),
            )
        }
        2 => {
            let y = -0.4 * size.y;
            (
                Vec3::ZERO,
                Vec3::new(-0.4 * size.x - pad, y - pad, -0.8 * size.z - pad),
                Vec3::new(0.4 * size.x + pad, y + pad, 0.8 * size.z + pad),
            )
        }
        _ => return zero,
    };
    let rot = xf(d, part, "CFrame").map(|x| x.rot).unwrap_or(glam::Mat3::IDENTITY);
    // World -Y in the part's space.
    let sweep = rot.transpose() * Vec3::new(0.0, -search, 0.0);
    let (lo, hi) = (lo + offset, hi + offset);
    let (lo, hi) = (lo.min(lo + sweep), hi.max(hi + sweep));
    ((lo + hi) * 0.5, hi - lo)
}

fn move_state_name(ms: u32) -> &'static str {
    match ms {
        1 => "Coasting",
        2 => "Pushing",
        3 => "Stopping",
        4 => "Airborne",
        _ => "Stopped",
    }
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    Ok(Some(match (class, key) {
        ("SkateboardController", "Steer" | "Throttle") => {
            let id = world(lua)?.d().id;
            let v = BOARDS.with(|m| {
                m.borrow()
                    .iter()
                    .find(|((i, _), bm)| *i == id && bm.controller == Some(r))
                    .map(|(_, bm)| if key == "Steer" { bm.steer as f64 } else { bm.throttle as f64 })
                    .unwrap_or(0.0)
            });
            Value::Number(v)
        }
        (_, "Active") if doc::is_a(class, "ControllerBase") => {
            let w = world(lua)?;
            let d = w.d();
            let parent = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
            let on = d.class_of(parent).is_some_and(|c| c == "ControllerManager")
                && refp(d, parent, "ActiveController") == Some(r)
                && refp(d, parent, "RootPart").is_some_and(|p| in_workspace(d, p));
            Value::Boolean(on)
        }
        ("AirController", "LinearImpulse") => vec3(lua, v3p(world(lua)?.d(), r, key).unwrap_or(Vec3::ZERO))?,
        ("SkateboardPlatform", "Controller" | "ControllingHumanoid") => {
            let id = world(lua)?.d().id;
            let b = BOARDS.with(|m| m.borrow().get(&(id, r)).copied());
            let v = match (key, b) {
                ("Controller", Some(bm)) => bm.controller.unwrap_or_else(Ref::none),
                ("ControllingHumanoid", Some(bm)) => bm.humanoid,
                _ => Ref::none(),
            };
            inst_value(lua, v)?
        }
        ("SkateboardPlatform", "MoveState") => {
            let id = world(lua)?.d().id;
            let ms = BOARDS.with(|m| m.borrow().get(&(id, r)).map(|bm| bm.move_state).unwrap_or(0));
            enum_item(lua, "MoveState", move_state_name(ms))?
        }
        _ => return Ok(None),
    }))
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    if (class, key) == ("AirController", "LinearImpulse") {
        let v = ud::<LVector3>(value).map(|v| v.0).ok_or_else(|| {
            rt_err(format!("Unable to assign property {key}. Vector3 expected, got {}", value.type_name()))
        })?;
        store_prop(lua, r, key, Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.x, v.y, v.z)))?;
        if let Ok(doc_id) = world(lua).map(|w| w.d().id) {
            rustudio_physics::physics::live::queue_air_impulse(doc_id, r, v);
        }
        return Ok(true);
    }
    Ok(false)
}

#[derive(Default)]
struct BoardList {
    doc_id: u64,
    workspace: Option<Ref>,
    tree_revision: u64,
    journal: u64,
    boards: Vec<Ref>,
}

impl BoardList {
    fn update(&mut self, d: &doc::Document) {
        let workspace = d.workspace();
        let marks = d.marks_since(self.journal);
        self.journal = d.journal_end();
        let same_workspace = self.doc_id == d.id && self.workspace == workspace;
        if same_workspace && self.tree_revision == d.tree_revision {
            return;
        }
        self.doc_id = d.id;
        self.workspace = workspace;
        self.tree_revision = d.tree_revision;
        let Some(ws) = workspace else {
            self.boards.clear();
            return;
        };
        if let Some(marks) = marks.filter(|_| same_workspace) {
            self.boards.retain(|r| d.exists(*r) && (*r == ws || d.is_ancestor(ws, *r)));
            for r in marks.iter().filter_map(|mark| match mark {
                doc::Mark::Tree(r) if d.exists(*r) && (*r == ws || d.is_ancestor(ws, *r)) => Some(*r),
                _ => None,
            }) {
                for i in d.dom.descendants_of(r).filter(|i| i.class == "SkateboardPlatform") {
                    if !self.boards.contains(&i.referent()) {
                        self.boards.push(i.referent());
                    }
                }
            }
            // Match the Workspace walk's breadth-first order, including
            // when a script moves a platform or its ancestor.
            self.boards.sort_by_cached_key(|r| {
                let mut path = Vec::new();
                for i in d.dom.ancestors_of(*r).take_while(|i| i.referent() != ws) {
                    let parent = d.dom.get_by_ref(i.parent()).expect("platform parent");
                    path.push(parent.children().iter().position(|child| *child == i.referent()).unwrap());
                }
                path.reverse();
                (path.len(), path)
            });
            return;
        }
        self.boards = d.dom.descendants_of(ws)
            .filter(|i| i.class == "SkateboardPlatform")
            .map(|i| i.referent())
            .collect();
    }
}

/// Server: mounts, drives, and dismounts SkateboardPlatforms.
fn skateboards(lua: &Lua) -> mlua::Result<()> {
    let _scope = rustudio_core::bench::scope("control_skateboards");
    if lua.app_data_ref::<BoardList>().is_none() {
        lua.set_app_data(BoardList::default());
    }
    let (id, is_server, boards_snapshot) = {
        let w = world(lua)?;
        if w.side != Side::Server {
            return Ok(());
        }
        let d = w.d();
        let mut board_list = lua.app_data_mut::<BoardList>().expect("skateboard platforms");
        board_list.update(d);
        (d.id, true, board_list.boards.clone())
    };
    if !is_server || boards_snapshot.is_empty() {
        return Ok(());
    }
    // Tick remount cooldowns.
    BOARD_COOLDOWN.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(i, _), ticks| {
            if *i != id {
                return true;
            }
            if *ticks > 1 {
                *ticks -= 1;
                true
            } else {
                false
            }
        });
    });

    // 1. Update currently mounted boards (dismount check + input/drive + events).
    let active: Vec<(Ref, BoardMount)> = BOARDS.with(|m| {
        m.borrow()
            .iter()
            .filter(|((i, _), _)| *i == id)
            .map(|((_, b), bm)| (*b, *bm))
            .collect()
    });
    for (b, mut bm) in active {
        let h = bm.humanoid;
        let (should_dismount, axis_events, state_change) = {
            let mut w = world(lua)?;
            let board_ok = w.d().exists(b);
            let hum_ok = w.d().exists(h);
            let weld_ok = bm.weld.is_none_or(|wr| w.d().exists(wr));
            let health = if hum_ok { f32p(w.d(), h, "Health", 100.0) } else { 0.0 };
            let jump = hum_ok && matches!(w.d().prop(h, "Jump"), Some(Variant::Bool(true)));
            let pstand = hum_ok && matches!(w.d().prop(h, "PlatformStand"), Some(Variant::Bool(true)));
            if !board_ok || !hum_ok || !weld_ok || health <= 0.0 || jump || !pstand {
                (true, Vec::new(), None)
            } else if bm.controller.is_some() {
                let d = w.d();
                let bx = xf(d, b, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                let prop_throttle = f32p(d, b, "Throttle", 0.0).round().clamp(-1.0, 1.0) as i32;
                let prop_steer = f32p(d, b, "Steer", 0.0).round().clamp(-1.0, 1.0) as i32;
                let move_dir = v3p(d, h, "MoveDirection").unwrap_or(Vec3::ZERO);
                let fwd = (-bx.rot.z_axis).normalize_or(Vec3::NEG_Z);
                let right = bx.rot.x_axis.normalize_or(Vec3::X);
                let throttle = if prop_throttle != 0 {
                    prop_throttle
                } else {
                    let df = move_dir.dot(fwd);
                    if df > 0.25 { 1 } else if df < -0.25 { -1 } else { 0 }
                };
                let steer = if prop_steer != 0 {
                    prop_steer
                } else {
                    let dr = move_dir.dot(right);
                    if dr > 0.25 { 1 } else if dr < -0.25 { -1 } else { 0 }
                };
                let mut ax = Vec::new();
                if throttle != bm.throttle {
                    bm.throttle = throttle;
                    ax.push("Throttle");
                }
                if steer != bm.steer {
                    bm.steer = steer;
                    ax.push("Steer");
                }
                let sticky = matches!(d.prop(b, "StickyWheels"), Some(Variant::Bool(true)));
                let anchored = matches!(d.prop(b, "Anchored"), Some(Variant::Bool(true)));
                let vel = w.velocities.get(&b).copied().unwrap_or(Vec3::ZERO);
                let fwd_speed = vel.dot(fwd);
                let airborne = vel.y.abs() > 4.0;
                let next_state = if airborne {
                    4 // Airborne
                } else if throttle > 0 {
                    2 // Pushing
                } else if throttle < 0 && fwd_speed > 1.0 {
                    3 // Stopping
                } else if vel.length() > 1.0 {
                    1 // Coasting
                } else {
                    0 // Stopped
                };
                let sc = if next_state != bm.move_state {
                    let old = bm.move_state;
                    bm.move_state = next_state;
                    Some((next_state, old))
                } else {
                    None
                };
                if !anchored && (throttle != 0 || steer != 0 || sticky) {
                    const MAX_SPEED: f32 = 30.0;
                    const ACCEL: f32 = 36.0;
                    const TURN_RATE: f32 = 2.4;
                    let dt = 1.0 / 60.0;
                    let mut new_vel = vel;
                    if throttle != 0 {
                        let target_fwd = throttle as f32 * MAX_SPEED;
                        let delta_v = (target_fwd - fwd_speed).clamp(-ACCEL * dt, ACCEL * dt);
                        new_vel += fwd * delta_v;
                    }
                    if sticky && !airborne {
                        // Gentle downward adhesion along board -Y when StickyWheels is enabled.
                        new_vel -= bx.rot.y_axis * (12.0 * dt);
                    }
                    if (new_vel - vel).length_squared() > 1e-6 {
                        w.velocity_requests.push((b, new_vel));
                    }
                    if steer != 0 {
                        let yaw_vel = bx.rot.y_axis * (-steer as f32 * TURN_RATE);
                        w.dm().set_prop_live(
                            b,
                            "AssemblyAngularVelocity".into(),
                            Variant::Vector3(rbx_dom_weak::types::Vector3::new(yaw_vel.x, yaw_vel.y, yaw_vel.z)),
                        );
                    }
                }
                (false, ax, sc)
            } else {
                (false, Vec::new(), None)
            }
        };

        if should_dismount {
            BOARDS.with(|m| m.borrow_mut().remove(&(id, b)));
            BOARD_COOLDOWN.with(|c| c.borrow_mut().insert((id, b), 20));
            if let Some(wr) = bm.weld {
                if world(lua)?.d().exists(wr) {
                    let _ = world(lua)?.dm().remove(&[wr]);
                }
            }
            if world(lua)?.d().exists(h) {
                let _ = store_prop(lua, h, "PlatformStand", Variant::Bool(false));
                world(lua)?.fire(h, "PlatformStanding", vec![Value::Boolean(false)]);
            }
            if world(lua)?.d().exists(b) && bm.controller.is_some() {
                let args = vec![inst_value(lua, h)?];
                let mut w = world(lua)?;
                w.fire(b, "Unequipped", args.clone());
                w.fire(b, "unequipped", args);
            }
        } else {
            BOARDS.with(|m| m.borrow_mut().insert((id, b), bm));
            if let Some(ctrl) = bm.controller {
                for axis in axis_events {
                    let s = Value::String(lua.create_string(axis)?);
                    world(lua)?.fire(ctrl, "AxisChanged", vec![s]);
                }
            }
            if let Some((new_s, old_s)) = state_change {
                let new_v = enum_item(lua, "MoveState", move_state_name(new_s))?;
                let old_v = enum_item(lua, "MoveState", move_state_name(old_s))?;
                world(lua)?.fire(b, "MoveStateChanged", vec![new_v, old_v]);
            }
        }
    }

    // 2. Check for new humanoids stepping onto free SkateboardPlatforms.
    let mounts: Vec<(Ref, Ref, Ref, f32, bool)> = {
        let w = world(lua)?;
        let d = w.d();
        let taken: HashSet<Ref> = BOARDS.with(|m| m.borrow().keys().filter(|(i, _)| *i == d.id).map(|(_, r)| *r).collect());
        let cooling: HashSet<Ref> = BOARD_COOLDOWN.with(|c| c.borrow().keys().filter(|(i, _)| *i == d.id).map(|(_, r)| *r).collect());
        let mut v = Vec::new();
        for b in boards_snapshot.iter().copied().filter(|b| !taken.contains(b) && !cooling.contains(b) && d.exists(*b)) {
            let (Some(bx), Some(bs)) = (xf(d, b, "CFrame"), v3p(d, b, "Size")) else { continue };
            let top = bx.pos.y + bs.y * 0.5;
            // A humanoid's root over the board, its feet on it.
            for h in d.dom.descendants().filter(|i| i.class == "Humanoid").map(|i| i.referent()) {
                if f32p(d, h, "Health", 100.0) <= 0.0 {
                    continue;
                }
                let model = d.dom.get_by_ref(h).map(|i| i.parent()).unwrap_or_else(Ref::none);
                let Some(root) = d.dom.get_by_ref(model).and_then(|m| m.children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.name == "HumanoidRootPart"))) else { continue };
                let Some(rx) = xf(d, root, "CFrame") else { continue };
                let local = bx.rot.transpose() * (rx.pos - bx.pos);
                let hip = f32p(d, h, "HipHeight", 2.0);
                let rh = v3p(d, root, "Size").map(|s| s.y * 0.5).unwrap_or(1.0);
                let gap = rx.pos.y - rh - hip - top;
                if local.x.abs() <= bs.x * 0.5 && local.z.abs() <= bs.z * 0.5 && gap.abs() < 1.0 {
                    let parent = d.dom.get_by_ref(b).map(|i| i.parent()).unwrap_or_else(Ref::none);
                    let same_model = parent == model && d.class_of(model).is_some_and(|c| doc::is_a(&c, "Model"));
                    v.push((b, h, root, bs.y * 0.5 + hip + rh, same_model));
                    break;
                }
            }
        }
        v
    };
    for (b, h, root, ride_y, same_model) in mounts {
        let controller = if same_model { Some(crate::runtime::ext::create_any(lua, "SkateboardController")?) } else { None };
        let weld = if same_model {
            let mut w = world(lua)?;
            let c0 = rbx_dom_weak::types::CFrame::new(
                rbx_dom_weak::types::Vector3::new(0.0, ride_y, 0.0),
                rbx_dom_weak::types::Matrix3::identity(),
            );
            let builder = rbx_dom_weak::InstanceBuilder::new("Weld")
                .with_name("SkateboardWeld")
                .with_property("Part0", Variant::Ref(b))
                .with_property("Part1", Variant::Ref(root))
                .with_property("C0", Variant::CFrame(c0));
            Some(w.dm().insert(b, builder))
        } else {
            None
        };
        BOARDS.with(|m| {
            m.borrow_mut().insert(
                (id, b),
                BoardMount {
                    humanoid: h,
                    controller,
                    weld,
                    throttle: 0,
                    steer: 0,
                    move_state: 0,
                },
            );
        });
        let was = matches!(world(lua)?.d().prop(h, "PlatformStand"), Some(Variant::Bool(true)));
        store_prop(lua, h, "PlatformStand", Variant::Bool(true))?;
        if !was {
            world(lua)?.fire(h, "PlatformStanding", vec![Value::Boolean(true)]);
        }
        match controller {
            Some(c) => {
                let args = vec![inst_value(lua, h)?, inst_value(lua, c)?];
                let mut w = world(lua)?;
                w.fire(b, "Equipped", args.clone());
                w.fire(b, "equipped", args);
            }
            None => world(lua)?.output.push((
                rustudio_core::log::Level::Error,
                "Error mounting skateboard platform. Both Humanoid and SkateboardPlatform must be direct children of a Model".into(),
            )),
        }
    }
    Ok(())
}

/// Export every `ControlState`'s declared field schema `(cs_ref, [(name, kind, default_val)])`
/// from this side's document so the owning client can replicate server-declared
/// fields (e.g. `AvatarAbilities` custom ability fields like `Interact` / `Carry`).
pub fn export_schemas(lua: &Lua) -> Vec<(Ref, Vec<(String, Kind, Val)>)> {
    let Ok(id) = world(lua).map(|w| w.d().id) else { return Vec::new() };
    STATES.with(|s| {
        s.borrow()
            .iter()
            .filter(|((i, _), st)| *i == id && !st.kinds.is_empty())
            .map(|((_, r), st)| {
                let fields = st
                    .kinds
                    .iter()
                    .filter_map(|(k, kind)| st.current.get(k).map(|v| (k.clone(), *kind, v.clone())))
                    .collect();
                (*r, fields)
            })
            .collect()
    })
}

/// Mirror server-declared `ControlState` field schemas onto this side's matching
/// `ControlState` instances without overwriting values already staged or set.
pub fn import_schemas<S: std::hash::BuildHasher>(
    lua: &Lua,
    schemas: &[(Ref, Vec<(String, Kind, Val)>)],
    s2c: &HashMap<Ref, Ref, S>,
) {
    let Ok(id) = world(lua).map(|w| w.d().id) else { return };
    STATES.with(|s| {
        let mut s = s.borrow_mut();
        for (srv_cs, fields) in schemas {
            let Some(&cli_cs) = s2c.get(srv_cs) else { continue };
            let st = s.entry((id, cli_cs)).or_default();
            for (name, kind, val) in fields {
                if !st.kinds.contains_key(name) {
                    st.kinds.insert(name.clone(), *kind);
                    st.current.insert(name.clone(), val.clone());
                    st.previous.insert(name.clone(), val.clone());
                }
            }
        }
    });
}

/// Server Authority (input_stream.rs), on the owner's client: each
/// ControlState whose Owner is `owner` with its fields, the values staged
/// since the last commit over the committed ones. The PlayerModule's
/// `UpdateFields` runs in a render step after this side's `step`, so the
/// committed state alone would be a frame old.
pub fn owned_fields(lua: &Lua, owner: Ref) -> Vec<(Ref, Vec<(String, Val)>)> {
    let Ok(w) = world(lua) else { return Vec::new() };
    let d = w.d();
    let id = d.id;
    STATES.with(|s| {
        s.borrow()
            .iter()
            .filter(|((i, r), _)| *i == id && refp(d, *r, "Owner") == Some(owner) && owner.is_some())
            .map(|((_, r), st)| {
                let mut m = st.current.clone();
                m.extend(st.staged.iter().map(|(k, v)| (k.clone(), v.clone())));
                (*r, m.into_iter().collect())
            })
            .collect()
    })
}

/// Server Authority (input_stream.rs), on the server: the owner's fields
/// become this ControlState's state now (not at the next commit: no frame
/// of delay), OnStateChanged firing when that changed something. Fields
/// the server hasn't declared are left out.
pub fn set_remote_fields(lua: &Lua, cs: Ref, fields: &[(String, Val)]) {
    let Ok(id) = world(lua).map(|w| w.d().id) else { return };
    let changed = STATES.with(|s| {
        let mut s = s.borrow_mut();
        let Some(st) = s.get_mut(&(id, cs)) else { return false };
        let before = st.current.clone();
        for (k, v) in fields {
            if st.kinds.contains_key(k) {
                st.current.insert(k.clone(), v.clone());
            }
        }
        if st.current != before {
            st.previous = before;
            true
        } else {
            false
        }
    });
    if changed {
        if let Ok(mut w) = world(lua) {
            w.fire(cs, "OnStateChanged", vec![]);
        }
    }
}

/// Commits staged ControlState values (under Workspace) and watches bound
/// controller buttons.
pub fn step(lua: &Lua) -> mlua::Result<()> {
    skateboards(lua)?;
    let (id, live, keys, client) = {
        let w = world(lua)?;
        let d = w.d();
        let live: HashSet<Ref> = STATES.with(|s| {
            s.borrow().keys().filter(|(i, r)| *i == d.id && in_workspace(d, *r)).map(|(_, r)| *r).collect()
        });
        (d.id, live, w.keys_down.clone(), w.side == Side::Client)
    };
    let mut changed = Vec::new();
    STATES.with(|s| {
        let mut s = s.borrow_mut();
        s.retain(|(i, r), _| *i != id || world(lua).is_ok_and(|w| w.d().exists(*r)));
        for r in &live {
            if let Some(st) = s.get_mut(&(id, *r)) {
                st.previous = st.current.clone();
                for (k, v) in std::mem::take(&mut st.staged) {
                    st.current.insert(k, v);
                }
                if st.current != st.previous {
                    changed.push(*r);
                }
            }
        }
    });
    let mut presses = Vec::new();
    BUTTONS.with(|b| {
        for ((i, r), m) in b.borrow_mut().iter_mut() {
            if *i != id {
                continue;
            }
            for (btn, held) in m.iter_mut() {
                let now = client && keys.contains(button_key(*btn));
                if now != *held {
                    *held = now;
                    presses.push((*r, *btn));
                }
            }
        }
    });
    let mut w = world(lua)?;
    for r in changed {
        w.fire(r, "OnStateChanged", vec![]);
    }
    drop(w);
    for (r, b) in presses {
        let item = match LEnumItem::from_value("Button", b) {
            Some(e) => enum_value(lua, e)?,
            None => Value::Nil,
        };
        world(lua)?.fire(r, "ButtonChanged", vec![item]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    /// ControllerPartSensor:GetExtents from a script, against a known part
    /// (Size 4x1x2, turned 90 deg about Y so the box must stay in the part's
    /// space): Floor's box is 0.95 of the part, its front deeper, hanging
    /// below the part's middle; ClassicFloor's is +/-0.4*X, +/-0.8*Z around
    /// -0.4*Y, swept SearchDistance down; no parent part or a ladder mode
    /// answers zeros.
    #[test]
    fn controller_part_sensor_extents_cover_its_search() {
        use crate::runtime::{RunMode, Runtime, World};
        let mut d = doc::Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_property(
                "Source",
                r#"
local function near(v, x, y, z)
    assert(math.abs(v.X - x) < 1e-4 and math.abs(v.Y - y) < 1e-4 and math.abs(v.Z - z) < 1e-4, tostring(v))
end
local p = Instance.new("Part")
p.Anchored = true
p.Size = Vector3.new(4, 1, 2)
p.CFrame = CFrame.new(10, 20, 30) * CFrame.Angles(0, math.pi / 2, 0)
p.Parent = workspace
local s = Instance.new("ControllerPartSensor")
local size, center = s:GetExtents()
near(size, 0, 0, 0); near(center, 0, 0, 0)
s.Parent = p
assert(s.SensorMode == Enum.SensorMode.Floor)
size, center = s:GetExtents()
near(size, 3.82, 0.22, 2.395)
near(center, 0, -0.365, -0.2375)
s.SensorMode = Enum.SensorMode.ClassicFloor
s.SearchDistance = 3
size, center = s:GetExtents()
near(size, 3.22, 3.02, 3.22)
near(center, 0, -1.9, 0)
s.SensorMode = Enum.SensorMode.Ladder
size, center = s:GetExtents()
near(size, 0, 0, 0)
print("extents-pass")
"#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, t)| t.contains("extents-pass")), "{out:?}");
    }

    #[test]
    fn skateboard_index_follows_subtrees_in_workspace_order() {
        let mut d = doc::Document::new_place();
        let workspace = d.workspace().unwrap();
        let root = d.dom.root_ref();
        let mut list = BoardList::default();
        list.update(&d);
        assert!(list.boards.is_empty());

        let folder = d.dom.insert(root, InstanceBuilder::new("Folder")
            .with_child(InstanceBuilder::new("SkateboardPlatform")));
        let nested = d.dom.get_by_ref(folder).unwrap().children()[0];
        d.mark_tree(folder);
        list.update(&d);
        assert!(list.boards.is_empty());

        d.dom.transfer_within(folder, workspace);
        d.mark_tree(folder);
        list.update(&d);
        assert_eq!(list.boards, [nested]);

        let top = d.dom.insert(workspace, InstanceBuilder::new("SkateboardPlatform"));
        d.mark_tree(top);
        list.update(&d);
        assert_eq!(list.boards, [top, nested]);

        d.dom.transfer_within(folder, root);
        d.mark_tree(folder);
        list.update(&d);
        assert_eq!(list.boards, [top]);

        d.dom.destroy(top);
        d.mark_all();
        list.update(&d);
        assert!(list.boards.is_empty());
    }
}
