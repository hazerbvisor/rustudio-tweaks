//! TweenService stepped natively, as Studio does (Studio,
//! notes in Studio measurements).
//!
//! Studio: TweenService steps (profiler "TweenService") inside the UI
//! layout update (before "UpdateUILayouts"), so a
//! client steps its tweens right after the PreRender handlers with the render
//! frame's dt; a server (no render) steps them after Heartbeat with
//! Heartbeat's dt (probes t_order / studio_t_order_*.txt). The generic
//! stepper `updateGenericTweens`: drops dead entries, moves
//! the tweens Played since the last step into the active list (Studio
//! for each: a newer tween takes over the properties it shares with older
//! ones; an older one left with none is Cancelled), then steps the list
//! from the back (float dt) and swap-removes the ones that
//! finished. So tweens finishing in the same step fire Completed in reverse
//! Play order.
//!
//! Per tween (measured with probes):
//! - Play from Begin / Completed / Cancelled starts over: Delayed while
//!   DelayTime runs (the step that ends the delay writes nothing), then the
//!   start values are read on the first playing step, which already
//!   advances by that step's dt. Play while Playing or Delayed does nothing;
//!   Play while Paused resumes with the elapsed time and start values kept.
//! - A repetition lasts Time (twice with Reverses; the turn carries the
//!   overshoot). Its last step writes the end value; the overshoot is
//!   dropped and the next repetition (after DelayTime again) starts from
//!   the same start values. RepeatCount < 0 repeats forever.
//! - The last step writes the goal and fires Completed(Completed).
//! - Pause only acts while Playing; Cancel while Playing / Delayed / Paused
//!   (state Cancelled, Completed(Cancelled) at the call; values stay).
//! - Destroying the tween or its instance doesn't stop it.
//! - Numbers / vectors / CFrames (position lerp, rotation slerp) / colours /
//!   UDims / Rects interpolate; integer properties round; booleans and
//!   anything else take the goal on the first step.
//! - Easing = TweenService:GetValue (all 33 style × direction rows equal
//!   Studio's to 1e-6, t_ease); Elastic's period is 4/13 (pose easing keeps
//!   its own 0.3, library.luau).

use std::collections::HashMap;

use glam::{Mat3, Quat};
use mlua::{Lua, Value};
use rbx_dom_weak::types::{Ref, Variant};

use crate::runtime::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Begin,
    Delayed,
    Playing,
    Paused,
    Completed,
    Cancelled,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Begin => "Begin",
            State::Delayed => "Delayed",
            State::Playing => "Playing",
            State::Paused => "Paused",
            State::Completed => "Completed",
            State::Cancelled => "Cancelled",
        }
    }
}

pub struct Tween {
    /// The Tween's own Lua value while it is in the active list (keeps it
    /// from being collected, as Studio's list holds it).
    me: Option<Value>,
    inst: Ref,
    inst_val: Value,
    info: Value,
    time: f64,
    style: String,
    dir: String,
    repeats: i32,
    reverses: bool,
    delay: f64,
    /// The properties passed to Create, kept across cancellation and replay.
    original_goals: Vec<(String, Value)>,
    /// The current run may lose properties to a newer overlapping tween.
    goals: Vec<(String, Value)>,
    starts: Option<Vec<Option<(Value, bool)>>>,
    state: State,
    elapsed: f64,
    delay_elapsed: f64,
    rep: i32,
}

#[derive(Default)]
pub struct Tweens {
    pub all: rustc_hash::FxHashMap<Ref, Tween>,
    active: Vec<Ref>,
    to_add: Vec<Ref>,
    steps: u64,
}

fn tweens(lua: &Lua) -> mlua::AppDataRefMut<'_, Tweens> {
    if lua.app_data_ref::<Tweens>().is_none() {
        lua.set_app_data(Tweens::default());
    }
    lua.app_data_mut::<Tweens>().expect("tween state")
}

// ------------------------------------------------------------------ easing

fn bounce_out(mut t: f64) -> f64 {
    if t < 1.0 / 2.75 {
        7.5625 * t * t
    } else if t < 2.0 / 2.75 {
        t -= 1.5 / 2.75;
        7.5625 * t * t + 0.75
    } else if t < 2.5 / 2.75 {
        t -= 2.25 / 2.75;
        7.5625 * t * t + 0.9375
    } else {
        t -= 2.625 / 2.75;
        7.5625 * t * t + 0.984375
    }
}

#[inline]
fn f32r(x: f64) -> f64 {
    (x as f32) as f64
}

/// Adapted from `roblox-engine-emulator` (`src/services/tween.rs`):
/// bit-exact Studio `TweenService:GetValue` easing curves (float32 alpha & rounding).
fn ease_in(style: &str, t: f64) -> f64 {
    const HALF_PI: f64 = std::f64::consts::PI / 2.0;
    match style {
        "Linear" => t,
        "Sine" => f32r(1.0 - (t * HALF_PI).cos()),
        "Cubic" => f32r(t * t * t),
        "Quart" => f32r(t * t * t * t),
        "Quint" => f32r(t * t * t * t * t),
        "Exponential" => f32r(2f64.powf(f32r(f32r(t - 1.0) * 10.0))),
        "Circular" => f32r(1.0 - f32r(f32r(1.0 - f32r(t * t)).max(0.0).sqrt())),
        "Back" => {
            let s = f32r(1.70158);
            let s1 = f32r(s + 1.0);
            f32r(f32r(t * t) * f32r(f32r(s1 * t) - s))
        }
        "Elastic" => f32r((13.0 * HALF_PI * t).sin() * 2f64.powf(f32r(f32r(t - 1.0) * 10.0))),
        "Bounce" => f32r(1.0 - bounce_out(f32r(1.0 - t))),
        _ => f32r(t * t), // Quad
    }
}

/// TweenService:GetValue(alpha, style, direction).
pub fn ease(alpha: f64, style: &str, dir: &str) -> f64 {
    if alpha.is_nan() {
        return f64::NAN;
    }
    let t = f32r(alpha);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let out = match dir {
        "In" => ease_in(style, t),
        "InOut" => {
            if t < 0.5 {
                f32r(ease_in(style, f32r(t * 2.0)) * 0.5)
            } else {
                f32r(1.0 - f32r(ease_in(style, f32r(f32r(1.0 - t) * 2.0)) * 0.5))
            }
        }
        _ => f32r(1.0 - ease_in(style, f32r(1.0 - t))),
    };
    if out == 0.0 { 0.0 } else { out }
}

// ---------------------------------------------------------- interpolation

fn ud<T: 'static + Clone>(v: &Value) -> Option<T> {
    if let Some(x) = crate::ltypes::vec_any::<T>(v) {
        return Some(x);
    }
    match v {
        Value::UserData(u) => u.borrow::<T>().ok().map(|r| (*r).clone()),
        _ => None,
    }
}

/// start → goal at k (in Lua values). `int`: the property holds an integer.
fn lerp(lua: &Lua, a: &Value, b: &Value, k: f64, int: bool) -> mlua::Result<Value> {
    use mlua::IntoLua;
    let kf = k as f32;
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        let v = x + (y - x) * k;
        return Ok(Value::Number(if int { v.round() } else { v }));
    }
    if let (Some(x), Some(y)) = (crate::ltypes::v3_opt(a), crate::ltypes::v3_opt(b)) {
        return LVector3(x.0.lerp(y.0, kf)).into_lua(lua);
    }
    if let (Some(x), Some(y)) = (ud::<LCFrame>(a), ud::<LCFrame>(b)) {
        let q = Quat::from_mat3(&x.0.rot).slerp(Quat::from_mat3(&y.0.rot), kf);
        return LCFrame(rustudio_core::math::Xform { pos: x.0.pos.lerp(y.0.pos, kf), rot: Mat3::from_quat(q) }).into_lua(lua);
    }
    if let (Some(x), Some(y)) = (ud::<LColor3>(a), ud::<LColor3>(b)) {
        return LColor3([0, 1, 2].map(|i| x.0[i] + (y.0[i] - x.0[i]) * kf)).into_lua(lua);
    }
    if let (Some(x), Some(y)) = (ud::<LVector2>(a), ud::<LVector2>(b)) {
        return LVector2(x.0.lerp(y.0, kf)).into_lua(lua);
    }
    let udim = |p: LUDim, q: LUDim| LUDim {
        scale: p.scale + (q.scale - p.scale) * kf,
        offset: (p.offset as f32 + (q.offset - p.offset) as f32 * kf).round() as i32,
    };
    if let (Some(x), Some(y)) = (ud::<LUDim2>(a), ud::<LUDim2>(b)) {
        return LUDim2 { x: udim(x.x, y.x), y: udim(x.y, y.y) }.into_lua(lua);
    }
    if let (Some(x), Some(y)) = (ud::<LUDim>(a), ud::<LUDim>(b)) {
        return udim(x, y).into_lua(lua);
    }
    if let (Some(x), Some(y)) = (ud::<LRect>(a), ud::<LRect>(b)) {
        return LRect { min: x.min.lerp(y.min, kf), max: x.max.lerp(y.max, kf) }.into_lua(lua);
    }
    // Booleans and the rest: the goal from the first step on.
    Ok(if k > 0.0 { b.clone() } else { a.clone() })
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => Some(*n),
        Value::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

// ------------------------------------------------------------------ API

fn enum_name(v: &Value, dflt: &str) -> String {
    ud::<LEnumItem>(v).map(|e| e.name).unwrap_or_else(|| dflt.to_string())
}

fn state_value(lua: &Lua, s: State) -> mlua::Result<Value> {
    match LEnumItem::from_name("PlaybackState", s.name()) {
        Some(e) => crate::ltypes::enum_value(lua, e),
        None => Ok(Value::Nil),
    }
}

fn completed(lua: &Lua, tw: Ref, s: State) -> mlua::Result<()> {
    let v = state_value(lua, s)?;
    world(lua)?.fire(tw, "Completed", vec![v]);
    signal_timing::flush_immediate(lua);
    Ok(())
}

/// TweenService:Create: a Tween instance, registered here (Studio 0.747
/// right-to-left argument validation; credit: roblox-engine-emulator).
fn tween_prop_types(vt: rbx_dom_weak::types::VariantType) -> Option<(&'static str, &'static str)> {
    use rbx_dom_weak::types::VariantType as VT;
    Some(match vt {
        VT::Float64 => ("number", "double"),
        VT::Float32 => ("number", "float"),
        VT::Int32 => ("number", "int"),
        VT::Int64 => ("number", "int64"),
        VT::Bool => ("boolean", "bool"),
        VT::CFrame => ("CFrame", "CoordinateFrame"),
        VT::Rect => ("Rect", "Rect2D"),
        VT::Color3 | VT::Color3uint8 => ("Color3", "Color3"),
        VT::UDim => ("UDim", "UDim"),
        VT::UDim2 => ("UDim2", "UDim2"),
        VT::Vector2 => ("Vector2", "Vector2"),
        VT::Vector2int16 => ("Vector2int16", "Vector2int16"),
        VT::Vector3 => ("Vector3", "Vector3"),
        _ => return None,
    })
}

fn create(lua: &Lua, args: MultiValue) -> mlua::Result<Value> {
    use crate::runtime::stubs::cast_value_name;
    let inst = args.get(0).cloned().unwrap_or(Value::Nil);
    let info = args.get(1).cloned().unwrap_or(Value::Nil);
    let goals = args.get(2).cloned().unwrap_or(Value::Nil);
    // 3: propertyTable (Dictionary)
    let goals = match goals {
        Value::Nil => return Err(rt_err("Argument 3 missing or nil")),
        Value::Table(t) if t.raw_len() == 0 => t,
        other => {
            return Err(rt_err(format!(
                "Unable to cast {} to Dictionary",
                cast_value_name(lua, &other)
            )))
        }
    };
    let mut list = Vec::new();
    for pair in goals.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let (key, is_str_key) = match k {
            Value::String(s) => (s.to_str()?.to_string(), true),
            Value::Integer(n) => (n.to_string(), false),
            Value::Number(n) => (n.to_string(), false),
            _ => return Err(rt_err("Invalid table key type used")),
        };
        list.push((key, is_str_key, v));
    }
    // 2: tweenInfo (TweenInfo or non-empty string)
    let (info_val, ti) = match &info {
        Value::Nil => return Err(rt_err("Argument 2 missing or nil")),
        _ if ud::<LTweenInfo>(&info).is_some() => (info.clone(), ud::<LTweenInfo>(&info).unwrap()),
        Value::String(s) if !s.as_bytes().is_empty() => {
            let time = lua.coerce_number(info.clone())?.unwrap_or(0.0);
            let target_is_nil = inst.is_nil();
            let ti = LTweenInfo {
                time,
                easing_style: LEnumItem {
                    enum_type: "EasingStyle".into(),
                    name: if target_is_nil { String::new() } else { "Linear".into() },
                    value: 0,
                },
                easing_direction: LEnumItem {
                    enum_type: "EasingDirection".into(),
                    name: String::new(),
                    value: 0,
                },
                repeat_count: 0,
                reverses: false,
                delay_time: 0.0,
            };
            let ud_val = Value::UserData(lua.create_userdata(ti.clone())?);
            (ud_val, ti)
        }
        other => {
            return Err(rt_err(format!(
                "Unable to cast {} to TweenInfo",
                cast_value_name(lua, other)
            )))
        }
    };
    // 1: instance (nil allowed if goals is empty; else Instance)
    let target = match &inst {
        Value::Nil => None,
        _ => match opt_inst(&inst) {
            Some(r) => Some(r),
            None => return Err(rt_err("Unable to cast value to Object")),
        },
    };
    let mut validated_goals = Vec::with_capacity(list.len());
    for (key, is_str_key, goal) in list {
        let Some(tr) = target else {
            return Err(rt_err("TweenService:Create failed because Instance is null"));
        };
        let (class, obj_name) = {
            let w = world(lua)?;
            let Some(i) = w.d().dom.get_by_ref(tr) else {
                return Err(rt_err("TweenService:Create failed because Instance is null"));
            };
            (i.class.to_string(), i.name.clone())
        };
        let desc = if is_str_key {
            crate::runtime::tween_prop_info(&class, &key)
        } else {
            None
        };
        let Some((canon, vt, read_only)) = desc else {
            return Err(rt_err(format!(
                "TweenService:Create no property named '{key}' for object '{obj_name}'"
            )));
        };
        if read_only {
            return Err(rt_err(format!(
                "TweenService:Create property named '{key}' on object '{obj_name}' is read only"
            )));
        }
        let Some((script_ty, engine_ty)) = tween_prop_types(vt) else {
            return Err(rt_err(format!(
                "TweenService:Create property named '{key}' on object '{obj_name}' is not a data type that can be tweened"
            )));
        };
        let goal_ty = crate::cmeta::lua_typeof(lua, &goal);
        if goal_ty != script_ty {
            return Err(rt_err(format!(
                "TweenService:Create property named '{key}' cannot be tweened due to type mismatch (property is a '{engine_ty}', but given type is '{}')",
                cast_value_name(lua, &goal)
            )));
        }
        validated_goals.push((canon.to_string(), goal));
    }
    let list = validated_goals;
    let target_ref = target.unwrap_or_else(Ref::none);
    let r = super::super::super::ext::create_any(lua, "Tween")?;
    let (time, style, dir, repeats, reverses, delay) = (
        ti.time,
        ti.easing_style.name.clone(),
        if ti.easing_direction.name.is_empty() {
            "In".into()
        } else {
            ti.easing_direction.name.clone()
        },
        ti.repeat_count,
        ti.reverses,
        ti.delay_time,
    );
    tweens(lua).all.insert(
        r,
        Tween {
            me: None,
            inst: target_ref,
            inst_val: inst,
            info: info_val,
            time,
            style,
            dir,
            repeats,
            reverses,
            delay,
            original_goals: list.clone(),
            goals: list,
            starts: None,
            state: State::Begin,
            elapsed: 0.0,
            delay_elapsed: 0.0,
            rep: 0,
        },
    );
    inst_value(lua, r)
}

fn play(lua: &Lua, me: Value) -> mlua::Result<bool> {
    let Some(r) = opt_inst(&me) else { return Ok(false) };
    let mut t = tweens(lua);
    let Some(tw) = t.all.get_mut(&r) else { return Ok(false) };
    match tw.state {
        State::Playing | State::Delayed => return Ok(true),
        State::Paused => tw.state = State::Playing,
        _ => {
            tw.elapsed = 0.0;
            tw.delay_elapsed = 0.0;
            tw.rep = 0;
            tw.starts = None;
            // Conflict resolution only removes properties from the current
            // run. A new Play must animate all of Create's original goals
            // again (e.g. the reusable ProximityPrompt fade-in/out tweens).
            if tw.goals.len() != tw.original_goals.len() {
                tw.goals.clone_from(&tw.original_goals);
            }
            tw.state = if tw.delay > 0.0 { State::Delayed } else { State::Playing };
        }
    }
    tw.me = Some(me);
    if !t.active.contains(&r) && !t.to_add.contains(&r) {
        t.to_add.push(r);
    }
    Ok(true)
}

fn pause(lua: &Lua, me: Value) -> mlua::Result<bool> {
    let Some(r) = opt_inst(&me) else { return Ok(false) };
    let mut t = tweens(lua);
    let Some(tw) = t.all.get_mut(&r) else { return Ok(false) };
    if tw.state == State::Playing {
        tw.state = State::Paused;
    }
    Ok(true)
}

fn cancel(lua: &Lua, me: Value) -> mlua::Result<bool> {
    let Some(r) = opt_inst(&me) else { return Ok(false) };
    let fire = {
        let mut t = tweens(lua);
        let Some(tw) = t.all.get_mut(&r) else { return Ok(false) };
        if matches!(tw.state, State::Playing | State::Delayed | State::Paused) {
            tw.state = State::Cancelled;
            tw.elapsed = 0.0;
            true
        } else {
            false
        }
    };
    if fire {
        completed(lua, r, State::Cancelled)?;
    }
    Ok(true)
}

/// Tween.PlaybackState / Instance / TweenInfo (runtime_ext asks through
/// the `__rs_tween_get` global).
fn get(lua: &Lua, (me, key): (Value, String)) -> mlua::Result<Value> {
    let Some(r) = opt_inst(&me) else { return Ok(Value::Nil) };
    let (state, inst, info) = {
        let t = tweens(lua);
        match t.all.get(&r) {
            Some(tw) => (tw.state, tw.inst_val.clone(), tw.info.clone()),
            None => (State::Begin, Value::Nil, Value::Nil),
        }
    };
    match key.as_str() {
        "PlaybackState" => state_value(lua, state),
        "Instance" => Ok(inst),
        "TweenInfo" => {
            if matches!(info, Value::Nil) {
                let f: mlua::Function = lua.globals().get::<mlua::Table>("TweenInfo")?.get("new")?;
                f.call(())
            } else {
                Ok(info)
            }
        }
        _ => Ok(Value::Nil),
    }
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    g.set("__rs_tween_create", lua.create_function(create)?)?;
    g.set("__rs_tween_play", lua.create_function(play)?)?;
    g.set("__rs_tween_pause", lua.create_function(pause)?)?;
    g.set("__rs_tween_cancel", lua.create_function(cancel)?)?;
    g.set("__rs_tween_get", lua.create_function(get)?)?;
    g.set(
        "__rs_tween_ease",
        lua.create_function(|_, (a, s, d): (f64, Value, Value)| {
            let resolve = |v: &Value, ty: &str, dflt: &str| -> String {
                if let Some(e) = ud::<LEnumItem>(v) {
                    return e.name;
                }
                match v {
                    Value::String(st) => st.to_str().ok().map(|x| x.to_string()).unwrap_or_else(|| dflt.to_string()),
                    Value::Integer(n) => LEnumItem::from_value(ty, *n as u32)
                        .map(|e| e.name)
                        .unwrap_or_else(|| dflt.to_string()),
                    Value::Number(n) => LEnumItem::from_value(ty, n.trunc() as u32)
                        .map(|e| e.name)
                        .unwrap_or_else(|| dflt.to_string()),
                    _ => dflt.to_string(),
                }
            };
            let style = resolve(&s, "EasingStyle", "Quad");
            if matches!(style.as_str(), "Spring" | "Bezier") {
                return Err(rt_err(
                    "TweenService:GetValue does not support Enum.EasingStyle.Spring or Enum.EasingStyle.Bezier",
                ));
            }
            let dir = resolve(&d, "EasingDirection", "Out");
            Ok(ease(a, &style, &dir))
        })?,
    )?;
    Ok(())
}

// ------------------------------------------------------------------ step

/// The property's current value, and whether it holds an integer.
fn read(lua: &Lua, inst: Ref, key: &str) -> Option<(Value, bool)> {
    let v = index(lua, inst, key).ok()?;
    let int = world(lua).ok().is_some_and(|w| {
        matches!(w.d().prop(inst, key), Some(Variant::Int32(_) | Variant::Int64(_)))
    });
    Some((v, int))
}

fn write(lua: &Lua, inst: Ref, key: &str, v: Value) {
    if newindex(lua, inst, key, v).is_ok() {
        signal_timing::flush_immediate(lua);
    }
}

/// One tween's step; false once it leaves the active list.
fn step_one(lua: &Lua, r: Ref, dt: f64) -> mlua::Result<bool> {
    // State bookkeeping first (no Lua runs while the state is borrowed).
    let need_starts = {
        let mut t = tweens(lua);
        let Some(tw) = t.all.get_mut(&r) else { return Ok(false) };
        match tw.state {
            State::Delayed => {
                tw.delay_elapsed += dt;
                if tw.delay_elapsed >= tw.delay {
                    tw.state = State::Playing;
                    tw.elapsed = 0.0;
                }
                return Ok(true);
            }
            State::Playing => {}
            _ => return Ok(false),
        }
        tw.starts.is_none().then(|| (tw.inst, tw.goals.iter().map(|g| g.0.clone()).collect::<Vec<_>>()))
    };
    if let Some((inst, keys)) = need_starts {
        let starts: Vec<Option<(Value, bool)>> = keys.iter().map(|k| read(lua, inst, k)).collect();
        if let Some(tw) = tweens(lua).all.get_mut(&r) {
            tw.starts = Some(starts);
        }
    }
    // (inst, writes, k, end of a repetition)
    let (inst, list, k, rep_end) = {
        let mut t = tweens(lua);
        let Some(tw) = t.all.get_mut(&r) else { return Ok(false) };
        if tw.state != State::Playing {
            return Ok(false);
        }
        // A tween created with `nil` instance stays Playing forever without completing.
        if tw.inst.is_none() {
            return Ok(true);
        }
        tw.elapsed += dt;
        let period = tw.time * if tw.reverses { 2.0 } else { 1.0 };
        let rep_end = tw.elapsed >= period || tw.time <= 0.0;
        let k = if rep_end {
            if tw.reverses { 0.0 } else { 1.0 }
        } else {
            let a = if tw.elapsed < tw.time { tw.elapsed / tw.time } else { (period - tw.elapsed) / tw.time };
            ease(a, &tw.style, &tw.dir)
        };
        let starts = tw.starts.clone().unwrap_or_default();
        let list: Vec<(String, Value, Value, bool)> = tw
            .goals
            .iter()
            .zip(starts)
            .filter_map(|((key, goal), s)| s.map(|(sv, int)| (key.clone(), sv, goal.clone(), int)))
            .collect();
        (tw.inst, list, k, rep_end)
    };
    for (key, a, b, int) in list {
        // A repetition's end writes the end value itself.
        let v = if rep_end && !int {
            if k == 1.0 { b } else { a }
        } else {
            lerp(lua, &a, &b, k, int)?
        };
        write(lua, inst, &key, v);
    }
    if !rep_end {
        return Ok(true);
    }
    // The state moves after the writes (their Changed handlers still see
    // Playing, as in Studio), unless a handler paused / cancelled it.
    let done = {
        let mut t = tweens(lua);
        let Some(tw) = t.all.get_mut(&r) else { return Ok(false) };
        if tw.state != State::Playing {
            return Ok(tw.state == State::Delayed);
        }
        tw.rep += 1;
        if tw.repeats >= 0 && tw.rep > tw.repeats {
            tw.state = State::Completed;
            tw.me = None;
            true
        } else {
            tw.elapsed = 0.0;
            if tw.delay > 0.0 {
                tw.state = State::Delayed;
                tw.delay_elapsed = 0.0;
            }
            false
        }
    };
    if done {
        completed(lua, r, State::Completed)?;
        return Ok(false);
    }
    Ok(true)
}

/// The frame's tween step (frame hook `\0tween`): Studio's
/// updateGenericTweens.
pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    let adding = {
        let mut t = tweens(lua);
        t.steps += 1;
        // Tween instances the collector freed (not playing, unreferenced).
        if t.steps % 120 == 0 && !t.all.is_empty() {
            let w = world(lua)?;
            let d = w.d();
            t.all.retain(|r, tw| tw.me.is_some() || d.dom.get_by_ref(*r).is_some());
        }
        if t.active.is_empty() && t.to_add.is_empty() {
            return Ok(());
        }
        std::mem::take(&mut t.to_add)
    };
    // New tweens take over the properties they share with older ones.
    // (Only an older tween of the same instance can lose properties: the
    // active list by instance, in its order, instead of a scan of every
    // active tween for every new one. a large test place's rain scripts create tweens
    // for many parts every frame.)
    let mut by_inst: Option<rustc_hash::FxHashMap<Ref, Vec<Ref>>> = None;
    for r in adding {
        let cancelled: Vec<Ref> = {
            let mut t = tweens(lua);
            let Some(new) = t.all.get(&r) else { continue };
            let (inst, keys): (Ref, Vec<String>) = (new.inst, new.goals.iter().map(|g| g.0.clone()).collect());
            let by_inst = by_inst.get_or_insert_with(|| {
                let mut m: rustc_hash::FxHashMap<Ref, Vec<Ref>> = Default::default();
                for &o in &t.active {
                    if let Some(tw) = t.all.get(&o) {
                        m.entry(tw.inst).or_default().push(o);
                    }
                }
                m
            });
            let same: Vec<Ref> = by_inst.get(&inst).cloned().unwrap_or_default();
            let mut out = Vec::new();
            for o in same {
                if o == r {
                    continue;
                }
                let Some(old) = t.all.get_mut(&o) else { continue };
                if old.inst != inst || !matches!(old.state, State::Playing | State::Delayed) {
                    continue;
                }
                let before = old.goals.len();
                let mut i = 0;
                old.goals.retain(|g| {
                    let keep = !keys.contains(&g.0);
                    if let Some(s) = old.starts.as_mut() {
                        if !keep && i < s.len() {
                            s.remove(i);
                        } else {
                            i += 1;
                        }
                    }
                    keep
                });
                if old.goals.is_empty() && before > 0 {
                    old.state = State::Cancelled;
                    old.me = None;
                    out.push(o);
                }
            }
            t.active.push(r);
            by_inst.entry(inst).or_default().push(r);
            out
        };
        for o in cancelled {
            completed(lua, o, State::Cancelled)?;
        }
    }
    // Back to front; a finished tween's slot takes the last one.
    let mut i = tweens(lua).active.len();
    while i > 0 {
        i -= 1;
        let r = match tweens(lua).active.get(i) {
            Some(r) => *r,
            None => continue,
        };
        if !step_one(lua, r, dt)? {
            let mut t = tweens(lua);
            if i < t.active.len() && t.active[i] == r {
                t.active.swap_remove(i);
            } else if let Some(j) = t.active.iter().position(|x| *x == r) {
                t.active.swap_remove(j);
            }
            if let Some(tw) = t.all.get_mut(&r) {
                if tw.state != State::Paused {
                    tw.me = None;
                }
                // A paused tween keeps its Lua value until resumed or freed.
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    #[test]
    fn cancelled_prompt_fades_retain_goals_on_replay() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(rustudio_core::doc::Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let exec = |source: &str| rt.lua.load(source).exec().unwrap();
        exec(r#"
            label = Instance.new("TextLabel")
            label.TextTransparency = 0
            local ts = game:GetService("TweenService")
            local info = TweenInfo.new(0.2, Enum.EasingStyle.Linear)
            fadeOut = ts:Create(label, info, {TextTransparency = 1})
            fadeIn = ts:Create(label, info, {TextTransparency = 0})
        "#);
        for _ in 0..100 {
            // A short press is released before the fade-out completes.
            exec("fadeOut:Play()");
            step(&rt.lua, 0.05).unwrap();
            exec("assert(label.TextTransparency > 0 and label.TextTransparency < 1)");
            exec("fadeIn:Play()");
            step(&rt.lua, 0.05).unwrap();
            exec("assert(fadeOut.PlaybackState == Enum.PlaybackState.Cancelled)");
            // The next press must animate again, even though this very same
            // Tween instance lost its property to fadeIn on the previous run.
            exec("fadeOut:Play()");
            step(&rt.lua, 0.25).unwrap();
            exec("assert(label.TextTransparency == 1)");
            exec("assert(fadeIn.PlaybackState == Enum.PlaybackState.Cancelled)");
            exec("fadeIn:Play()");
            step(&rt.lua, 0.25).unwrap();
            exec("assert(label.TextTransparency == 0)");
        }
    }

    #[test]
    fn replay_restores_partially_overwritten_tween_properties() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(rustudio_core::doc::Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let exec = |source: &str| rt.lua.load(source).exec().unwrap();
        exec(r#"
            label = Instance.new("TextLabel")
            label.TextTransparency = 0
            label.BackgroundTransparency = 0
            local ts = game:GetService("TweenService")
            local info = TweenInfo.new(0.2, Enum.EasingStyle.Linear)
            both = ts:Create(label, info, {TextTransparency = 1, BackgroundTransparency = 1})
            textOnly = ts:Create(label, info, {TextTransparency = 0})
            both:Play()
        "#);
        step(&rt.lua, 0.05).unwrap();
        exec("textOnly:Play()");
        step(&rt.lua, 0.25).unwrap();
        exec("assert(label.TextTransparency == 0 and label.BackgroundTransparency == 1)");
        exec("assert(both.PlaybackState == Enum.PlaybackState.Completed)");
        exec("label.BackgroundTransparency = 0; both:Play()");
        step(&rt.lua, 0.25).unwrap();
        exec("assert(label.TextTransparency == 1 and label.BackgroundTransparency == 1)");
    }
}
