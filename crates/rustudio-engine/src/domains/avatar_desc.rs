//! HumanoidDescription accessories and emotes, as Studio keeps them
//! (behaviour read from a running Studio, checks/parity/avatar.md):
//! - One ordered list of accessories. The rigid string properties
//!   (HatAccessory "1,2" …) are views of its rigid entries; writing one moves
//!   that type's entries to the end. The full list (with layered clothing,
//!   Order, Puffiness, Position / Rotation / Scale) is kept in AccessoryBlob,
//!   so it survives Clone and replication.
//! - SetAccessories checks every entry first and, on a bad one, warns as
//!   Studio does and changes nothing.
//! - Emotes (name → asset ids) and equipped emotes ({Slot, Name}) are kept
//!   in EmotesDataInternal / EquippedEmotesDataInternal (JSON); every change
//!   fires EmotesChanged / EquippedEmotesChanged with the new table.

use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};
use serde_json::{json, Value as J};

use crate::runtime::*;

/// AccessoryType item name ↔ the rigid string property, in Studio's order.
pub const RIGID: &[(&str, &str)] = &[
    ("Hat", "HatAccessory"),
    ("Hair", "HairAccessory"),
    ("Face", "FaceAccessory"),
    ("Neck", "NeckAccessory"),
    ("Shoulder", "ShouldersAccessory"),
    ("Front", "FrontAccessory"),
    ("Back", "BackAccessory"),
    ("Waist", "WaistAccessory"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Acc {
    pub asset_id: i64,
    /// Enum.AccessoryType item name.
    pub ty: String,
    pub layered: bool,
    pub order: Option<i64>,
    pub puffiness: Option<f32>,
    pub pos: [f32; 3],
    pub rot: [f32; 3],
    pub scale: [f32; 3],
}

impl Acc {
    fn rigid(asset_id: i64, ty: &str) -> Acc {
        Acc {
            asset_id,
            ty: ty.to_string(),
            layered: false,
            order: None,
            puffiness: None,
            pos: [0.0; 3],
            rot: [0.0; 3],
            scale: [1.0; 3],
        }
    }

    pub(crate) fn to_json(&self) -> J {
        json!({
            "AssetId": self.asset_id, "AccessoryType": self.ty, "IsLayered": self.layered,
            "Order": self.order, "Puffiness": self.puffiness,
            "Position": self.pos, "Rotation": self.rot, "Scale": self.scale,
        })
    }

    fn from_json(v: &J) -> Option<Acc> {
        let v3 = |k: &str, d: f32| -> [f32; 3] {
            let a = v.get(k).and_then(|a| a.as_array());
            let at = |i: usize| a.and_then(|a| a.get(i)).and_then(|x| x.as_f64()).map(|x| x as f32).unwrap_or(d);
            [at(0), at(1), at(2)]
        };
        Some(Acc {
            asset_id: v.get("AssetId")?.as_i64()?,
            ty: v.get("AccessoryType")?.as_str()?.to_string(),
            layered: v.get("IsLayered").and_then(|b| b.as_bool()).unwrap_or(false),
            order: v.get("Order").and_then(|o| o.as_i64()),
            puffiness: v.get("Puffiness").and_then(|p| p.as_f64()).map(|p| p as f32),
            pos: v3("Position", 0.0),
            rot: v3("Rotation", 0.0),
            scale: v3("Scale", 1.0),
        })
    }
}

/// The ids a rigid property names ("13, 14,,abc" → [13, 14]).
pub fn parse_ids(s: &str) -> Vec<i64> {
    s.split(',')
        .filter_map(|p| p.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .collect()
}

/// Body part properties in Enum.BodyPart order (Head 0 … RightLeg 5).
pub const BODY_PARTS: [&str; 6] = ["Head", "Torso", "LeftArm", "RightArm", "LeftLeg", "RightLeg"];

/// A body part's asset id on description `desc`: the AssetId of its
/// BodyPartDescription child (how the avatar editor sets them, the
/// property left 0; Studio's description models carry all six), else the
/// `prop` property (avatar_apply.luau's `body_part_id`).
pub fn body_part_id(dom: &rbx_dom_weak::WeakDom, desc: Ref, prop: &str) -> i64 {
    let int = |v: Option<&Variant>| match v {
        Some(Variant::Int64(n)) => *n,
        Some(Variant::Int32(n)) => *n as i64,
        Some(Variant::Float64(n)) => *n as i64,
        Some(Variant::Float32(n)) => *n as i64,
        _ => 0,
    };
    let Some(inst) = dom.get_by_ref(desc) else { return 0 };
    let want = BODY_PARTS.iter().position(|p| *p == prop).map(|i| i as u32);
    let from_child = inst.children().iter().filter_map(|c| dom.get_by_ref(*c)).find_map(|c| {
        let part = match c.properties.get(&rbx_dom_weak::ustr("BodyPart")) {
            Some(Variant::Enum(e)) => e.to_u32(),
            _ => 0,
        };
        let id = int(c.properties.get(&rbx_dom_weak::ustr("AssetId")));
        (c.class == "BodyPartDescription" && Some(part) == want && id != 0).then_some(id)
    });
    from_child.unwrap_or_else(|| int(inst.properties.get(&rbx_dom_weak::ustr(prop))))
}

/// Writing one of a HumanoidDescription's body part properties (Head …
/// RightLeg) keeps the id in that part's BodyPartDescription child too,
/// made when the description has none for the part; the property itself is
/// written as usual. Roblox's engine keeps them so: the avatar editor's
/// CharacterManager zeroes the six properties of a new description, then
/// sets a dynamic head on the Head BodyPartDescription it expects to find
/// (applyHeadShapeFromAssetMetadata, without setting Head), and Studio's
/// description from a user id carries all six children while an untouched
/// Instance.new description has none (inferred from both).
pub fn note_body_part_write(lua: &Lua, desc: Ref, key: &str, value: &Value) -> mlua::Result<()> {
    use rbx_dom_weak::{types::Enum, ustr, InstanceBuilder};
    let Some(n) = BODY_PARTS.iter().position(|p| *p == key) else { return Ok(()) };
    let id = match value {
        Value::Integer(i) => *i as i64,
        Value::Number(f) if f.is_finite() => *f as i64,
        Value::String(s) => match s.to_str()?.trim().parse::<i64>() {
            Ok(v) => v,
            Err(_) => return Ok(()),
        },
        _ => return Ok(()),
    };
    let mut w = world(lua)?;
    let d = w.dm();
    let part_of = |i: &rbx_dom_weak::Instance| match i.properties.get(&ustr("BodyPart")) {
        Some(Variant::Enum(e)) => e.to_u32(),
        _ => 0,
    };
    let kids = d.dom.get_by_ref(desc).map(|i| i.children().to_vec()).unwrap_or_default();
    let existing = kids.into_iter().find(|c| {
        d.dom.get_by_ref(*c).is_some_and(|i| i.class == "BodyPartDescription" && part_of(i) == n as u32)
    });
    match existing {
        Some(b) => {
            if let Some(i) = d.dom.get_by_ref_mut(b) {
                i.properties.insert(ustr("AssetId"), Variant::Int64(id));
            }
            d.mark_prop(b, ustr("AssetId"));
        }
        None => {
            let mut b = InstanceBuilder::new("BodyPartDescription")
                .with_name("BodyPartDescription")
                .with_property("BodyPart", Enum::from_u32(n as u32))
                .with_property("AssetId", Variant::Int64(id));
            if let Some(c @ Variant::Color3(_)) = d.prop(desc, &format!("{key}Color")) {
                b = b.with_property("Color", c);
            }
            let b = d.dom.insert(desc, b);
            d.mark_tree(b);
        }
    }
    Ok(())
}

fn str_prop(lua: &Lua, r: Ref, name: &str) -> mlua::Result<String> {
    Ok(match world(lua)?.d().prop(r, name) {
        Some(Variant::String(s)) => s,
        Some(Variant::BinaryString(b)) => String::from_utf8_lossy(b.as_ref()).into_owned(),
        _ => String::new(),
    })
}

/// The description's accessory list (the blob reconciled with the rigid
/// string properties, which may have been written since).
pub fn accessories(lua: &Lua, r: Ref) -> mlua::Result<Vec<Acc>> {
    let blob = str_prop(lua, r, "AccessoryBlob")?;
    let mut list: Vec<Acc> = serde_json::from_str::<J>(&blob)
        .ok()
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Acc::from_json).collect()))
        .unwrap_or_default();
    for (ty, prop) in RIGID {
        let want = parse_ids(&str_prop(lua, r, prop)?);
        let have: Vec<i64> = list
            .iter()
            .filter(|a| !a.layered && a.ty == *ty)
            .map(|a| a.asset_id)
            .collect();
        if want != have {
            list.retain(|a| a.layered || a.ty != *ty);
            list.extend(want.into_iter().map(|id| Acc::rigid(id, ty)));
        }
    }
    // Also merge AccessoryDescription child instances (AssetId, AccessoryType,
    // Position, Rotation, Scale, IsLayered, Order, Puffiness) when present.
    let child_descs: Vec<Acc> = {
        let w = world(lua)?;
        let d = w.d();
        d.dom
            .get_by_ref(r)
            .map(|inst| {
                inst.children()
                    .iter()
                    .copied()
                    .filter_map(|c| {
                        let ci = d.dom.get_by_ref(c)?;
                        if ci.class != "AccessoryDescription" {
                            return None;
                        }
                        let asset_id = match d.prop(c, "AssetId") {
                            Some(Variant::Int64(n)) if n > 0 => n,
                            Some(Variant::Int32(n)) if n > 0 => n as i64,
                            _ => return None,
                        };
                        let ty = match d.prop(c, "AccessoryType") {
                            Some(Variant::Enum(e)) => crate::ltypes::LEnumItem::from_value("AccessoryType", e.to_u32())
                                .map(|i| i.name)
                                .unwrap_or_else(|| "Hat".to_string()),
                            _ => "Hat".to_string(),
                        };
                        let layered = matches!(d.prop(c, "IsLayered"), Some(Variant::Bool(true)));
                        let order = match d.prop(c, "Order") {
                            Some(Variant::Int32(n)) => Some(n as i64),
                            Some(Variant::Int64(n)) => Some(n),
                            _ => None,
                        };
                        let puffiness = match d.prop(c, "Puffiness") {
                            Some(Variant::Float32(f)) => Some(f),
                            Some(Variant::Float64(f)) => Some(f as f32),
                            _ => None,
                        };
                        let v3 = |prop: &str, def: [f32; 3]| match d.prop(c, prop) {
                            Some(Variant::Vector3(v)) => [v.x, v.y, v.z],
                            _ => def,
                        };
                        Some(Acc {
                            asset_id,
                            ty,
                            layered,
                            order,
                            puffiness,
                            pos: v3("Position", [0.0; 3]),
                            rot: v3("Rotation", [0.0; 3]),
                            scale: v3("Scale", [1.0; 3]),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    for cd in child_descs {
        if let Some(existing) = list.iter_mut().find(|a| a.asset_id == cd.asset_id && a.layered == cd.layered) {
            *existing = cd;
        } else {
            list.push(cd);
        }
    }
    Ok(list)
}

/// Stores a list: the blob and each rigid property.
pub fn set_accessories_list(lua: &Lua, r: Ref, list: &[Acc]) -> mlua::Result<()> {
    let blob = J::Array(list.iter().map(Acc::to_json).collect()).to_string();
    store_prop(lua, r, "AccessoryBlob", Variant::String(blob))?;
    for (ty, prop) in RIGID {
        let ids: Vec<String> = list
            .iter()
            .filter(|a| !a.layered && a.ty == *ty)
            .map(|a| a.asset_id.to_string())
            .collect();
        let s = ids.join(",");
        if str_prop(lua, r, prop)? != s {
            store_prop(lua, r, prop, Variant::String(s))?;
        }
    }
    Ok(())
}

fn v3(lua: &Lua, v: [f32; 3]) -> mlua::Result<Value> {
    Ok(crate::ltypes::LVector3(glam::Vec3::from(v)).into_value())
}

fn enum_item(lua: &Lua, ty: &str, name: &str) -> mlua::Result<Value> {
    match crate::ltypes::LEnumItem::from_name(ty, name) {
        Some(i) => crate::ltypes::enum_value(lua, i),
        None => Ok(Value::Nil),
    }
}

fn warn(lua: &Lua, msg: &str) -> mlua::Result<()> {
    world(lua)?.output.push((rustudio_core::log::Level::Warn, msg.to_string()));
    Ok(())
}

/// "Unable to cast X to T" for a value of the wrong type, as Studio's
/// argument conversion says.
pub fn cast_err(v: &Value, to: &str) -> mlua::Error {
    let from = match v {
        Value::Number(_) | Value::Integer(_) => "double",
        Value::Boolean(_) => "bool",
        Value::String(_) => "string",
        Value::Table(_) => "table",
        Value::Function(_) => "function",
        Value::Nil => "nil",
        _ => "userdata",
    };
    rt_err(format!("Unable to cast {from} to {to}"))
}

pub fn table_arg(args: &MultiValue, i: usize, to: &str) -> mlua::Result<Table> {
    match args.get(i) {
        Some(Value::Table(t)) => Ok(t.clone()),
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(v) => Err(cast_err(v, to)),
    }
}

pub fn int64_arg(args: &MultiValue, i: usize) -> mlua::Result<i64> {
    match args.get(i) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(Value::String(s)) => s
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|n| n as i64)
            .ok_or_else(|| rt_err("Unable to cast string to int64")),
        Some(v) => num(v).map(|n| n as i64).ok_or_else(|| cast_err(v, "int64")),
    }
}

pub fn string_arg(args: &MultiValue, i: usize) -> mlua::Result<String> {
    match args.get(i) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(Value::String(s)) => Ok(s.to_string_lossy()),
        Some(v @ (Value::Number(_) | Value::Integer(_))) => Ok(num(v).map(|n| {
            if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() }
        }).unwrap_or_default()),
        Some(v) => Err(cast_err(v, "string")),
    }
}

pub fn bool_arg(args: &MultiValue, i: usize) -> bool {
    !matches!(args.get(i), None | Some(Value::Nil) | Some(Value::Boolean(false)))
}

fn acc_table(lua: &Lua, a: &Acc) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("AssetId", a.asset_id)?;
    t.set("AccessoryType", enum_item(lua, "AccessoryType", &a.ty)?)?;
    t.set("IsLayered", a.layered)?;
    t.set("Position", v3(lua, a.pos)?)?;
    t.set("Rotation", v3(lua, a.rot)?)?;
    t.set("Scale", v3(lua, a.scale)?)?;
    if a.layered {
        t.set("Order", a.order.unwrap_or(0))?;
        t.set("Puffiness", a.puffiness.unwrap_or(1.0))?;
    }
    Ok(t)
}

fn read_v3(t: &Table, k: &str, d: f32) -> mlua::Result<[f32; 3]> {
    Ok(match t.get::<Value>(k)? {
        v @ (Value::UserData(_) | Value::Vector(_)) => opt_ud::<crate::ltypes::LVector3>(&v).map(|v| v.0.to_array()).unwrap_or([d; 3]),
        _ => [d; 3],
    })
}

fn set_accessories(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<()> {
    let t = table_arg(args, 1, "Array")?;
    let rigid_too = bool_arg(args, 2);
    let mut given = Vec::new();
    for e in t.sequence_values::<Value>() {
        let Value::Table(e) = e? else {
            warn(lua, "Input table contained an invalid entry!")?;
            return Ok(());
        };
        let id = match e.get::<Value>("AssetId")? {
            v @ (Value::Number(_) | Value::Integer(_)) => num(&v).unwrap_or(0.0) as i64,
            _ => 0,
        };
        if id <= 0 {
            warn(lua, "Input table contained an invalid asset id!")?;
            return Ok(());
        }
        let ty = match opt_ud::<crate::ltypes::LEnumItem>(&e.get::<Value>("AccessoryType")?) {
            Some(i) if i.enum_type == "AccessoryType" => i.name,
            _ => {
                warn(lua, "Input table contained an invalid accessory type!")?;
                return Ok(());
            }
        };
        let layered = matches!(e.get::<Value>("IsLayered")?, Value::Boolean(true));
        let order = num(&e.get::<Value>("Order")?).map(|n| n as i64);
        if layered && order.is_none() {
            warn(lua, "HumanoidDescription:SetAccessories Input table missing Order!")?;
            return Ok(());
        }
        given.push(Acc {
            asset_id: id,
            ty,
            layered,
            order: if layered { order } else { None },
            puffiness: if layered { Some(num(&e.get::<Value>("Puffiness")?).unwrap_or(1.0) as f32) } else { None },
            pos: read_v3(&e, "Position", 0.0)?,
            rot: read_v3(&e, "Rotation", 0.0)?,
            scale: read_v3(&e, "Scale", 1.0)?,
        });
    }
    let list = if rigid_too {
        given
    } else {
        let mut keep: Vec<Acc> = accessories(lua, r)?.into_iter().filter(|a| !a.layered).collect();
        keep.extend(given.into_iter().filter(|a| a.layered));
        keep
    };
    set_accessories_list(lua, r, &list)
}

// ------------------------------------------------------------------ emotes

/// Emotes in insertion order (name, ids).
pub fn emotes(lua: &Lua, r: Ref) -> mlua::Result<Vec<(String, Vec<i64>)>> {
    let s = str_prop(lua, r, "EmotesDataInternal")?;
    Ok(serde_json::from_str::<J>(&s)
        .ok()
        .and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let name = e.get(0)?.as_str()?.to_string();
                        let ids = e.get(1)?.as_array()?.iter().filter_map(|x| x.as_i64()).collect();
                        Some((name, ids))
                    })
                    .collect()
            })
        })
        .unwrap_or_default())
}

pub fn equipped(lua: &Lua, r: Ref) -> mlua::Result<Vec<(i64, String)>> {
    let s = str_prop(lua, r, "EquippedEmotesDataInternal")?;
    Ok(serde_json::from_str::<J>(&s)
        .ok()
        .and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .filter_map(|e| Some((e.get(0)?.as_i64()?, e.get(1)?.as_str()?.to_string())))
                    .collect()
            })
        })
        .unwrap_or_default())
}

fn emotes_table(lua: &Lua, list: &[(String, Vec<i64>)]) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (name, ids) in list {
        t.set(name.as_str(), lua.create_sequence_from(ids.iter().copied())?)?;
    }
    Ok(t)
}

fn equipped_table(lua: &Lua, list: &[(i64, String)]) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (i, (slot, name)) in list.iter().enumerate() {
        let e = lua.create_table()?;
        e.set("Slot", *slot)?;
        e.set("Name", name.as_str())?;
        t.set(i + 1, e)?;
    }
    Ok(t)
}

fn store_emotes(lua: &Lua, r: Ref, list: &[(String, Vec<i64>)]) -> mlua::Result<()> {
    let j = J::Array(list.iter().map(|(n, ids)| json!([n, ids])).collect()).to_string();
    store_prop(lua, r, "EmotesDataInternal", Variant::String(j))?;
    let t = emotes_table(lua, list)?;
    world(lua)?.fire(r, "EmotesChanged", vec![Value::Table(t)]);
    Ok(())
}

fn store_equipped(lua: &Lua, r: Ref, list: &[(i64, String)]) -> mlua::Result<()> {
    let j = J::Array(list.iter().map(|(s, n)| json!([s, n])).collect()).to_string();
    store_prop(lua, r, "EquippedEmotesDataInternal", Variant::String(j))?;
    let t = equipped_table(lua, list)?;
    world(lua)?.fire(r, "EquippedEmotesChanged", vec![Value::Table(t)]);
    Ok(())
}

fn ids_of(v: &Value) -> Option<Vec<i64>> {
    match v {
        Value::Table(t) => {
            let mut ids = Vec::new();
            for pair in t.clone().pairs::<Value, Value>() {
                let Ok((k, val)) = pair else { continue };
                // Only positive integer keys contribute (allows holes like {1, nil, 3}).
                let is_idx = match k {
                    Value::Integer(i) => i >= 1,
                    Value::Number(f) => f >= 1.0 && f.fract() == 0.0,
                    _ => false,
                };
                if !is_idx {
                    continue;
                }
                let id = match val {
                    Value::Integer(i) => Some(i as i64),
                    Value::Number(f) if f.is_finite() => Some(f.round() as i64),
                    _ => None,
                };
                if let Some(id) = id {
                    ids.push(id);
                }
            }
            ids.sort_unstable();
            ids.dedup();
            (!ids.is_empty()).then_some(ids)
        }
        _ => None,
    }
}

fn cast_kind_name(v: &Value) -> &'static str {
    if opt_inst(v).is_some() {
        return "Instance";
    }
    match v {
        Value::Nil => "nil",
        Value::Boolean(_) => "bool",
        Value::Integer(_) | Value::Number(_) => "double",
        Value::String(_) => "string",
        Value::Table(_) => "table",
        Value::Function(_) => "function",
        Value::Thread(_) => "thread",
        _ => "userdata",
    }
}

fn check_dict_arg(args: &MultiValue, i: usize) -> mlua::Result<Table> {
    match args.get(i) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(Value::Table(t)) => {
            if t.raw_len() > 0 {
                return Err(rt_err("Unable to cast Array to Dictionary"));
            }
            Ok(t.clone())
        }
        Some(v) => Err(rt_err(format!("Unable to cast {} to Dictionary", cast_kind_name(v)))),
    }
}

fn check_array_arg(args: &MultiValue, i: usize) -> mlua::Result<Table> {
    match args.get(i) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(Value::Table(t)) => {
            for pair in t.clone().pairs::<Value, Value>() {
                let (k, _) = pair?;
                let is_num = matches!(k, Value::Integer(_) | Value::Number(_));
                if !is_num {
                    return Err(rt_err("Unable to cast Dictionary to Array"));
                }
            }
            Ok(t.clone())
        }
        Some(v) => Err(rt_err(format!("Unable to cast {} to Array", cast_kind_name(v)))),
    }
}

fn round_int64_arg(args: &MultiValue, i: usize) -> mlua::Result<i64> {
    match args.get(i) {
        None | Some(Value::Nil) => Err(rt_err(format!("Argument {i} missing or nil"))),
        Some(Value::Integer(n)) => Ok(*n as i64),
        Some(Value::Number(f)) if f.is_finite() => Ok(f.round() as i64),
        Some(Value::String(s)) => s
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|f| f.is_finite())
            .map(|f| f.round() as i64)
            .ok_or_else(|| rt_err("Unable to cast string to int64")),
        Some(v) => Err(rt_err(format!("Unable to cast {} to int64", cast_kind_name(v)))),
    }
}

pub const METHODS: &[(&str, &str)] = &[
    ("GetAccessories", "HumanoidDescription"),
    ("SetAccessories", "HumanoidDescription"),
    ("AddEmote", "HumanoidDescription"),
    ("RemoveEmote", "HumanoidDescription"),
    ("GetEmotes", "HumanoidDescription"),
    ("SetEmotes", "HumanoidDescription"),
    ("GetEquippedEmotes", "HumanoidDescription"),
    ("SetEquippedEmotes", "HumanoidDescription"),
];


pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let one = |v: Value| Ok(MultiValue::from_iter([v]));
    match name {
        "GetAccessories" => {
            let rigid_too = match args.get(1) {
                None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
                Some(v) => !matches!(v, Value::Boolean(false)),
            };
            let t = lua.create_table()?;
            let mut n = 0;
            for a in accessories(lua, this)?.iter().filter(|a| rigid_too || a.layered) {
                n += 1;
                t.set(n, acc_table(lua, a)?)?;
            }
            one(Value::Table(t))
        }
        "SetAccessories" => {
            set_accessories(lua, this, args)?;
            Ok(MultiValue::new())
        }
        "GetEmotes" => one(Value::Table(emotes_table(lua, &emotes(lua, this)?)?)),
        "GetEquippedEmotes" => one(Value::Table(equipped_table(lua, &equipped(lua, this)?)?)),
        "AddEmote" => {
            let name = string_arg(args, 1)?;
            let id = round_int64_arg(args, 2)?;
            let mut list = emotes(lua, this)?;
            match list.iter_mut().find(|(n, _)| *n == name) {
                Some((_, ids)) => {
                    if !ids.contains(&id) {
                        ids.push(id);
                        ids.sort_unstable();
                    }
                }
                None => {
                    list.push((name, vec![id]));
                    list.sort_by(|a, b| a.0.cmp(&b.0));
                }
            }
            store_emotes(lua, this, &list)?;
            Ok(MultiValue::new())
        }
        "RemoveEmote" => {
            let name = string_arg(args, 1)?;
            let mut list = emotes(lua, this)?;
            let before = list.len();
            list.retain(|(n, _)| *n != name);
            if list.len() != before {
                store_emotes(lua, this, &list)?;
            }
            Ok(MultiValue::new())
        }
        "SetEmotes" => {
            let t = check_dict_arg(args, 1)?;
            let mut list = Vec::new();
            for pair in t.pairs::<Value, Value>() {
                let (k, v) = pair?;
                let key_str = match k {
                    Value::String(s) => s.to_string_lossy(),
                    Value::Integer(n) => n.to_string(),
                    Value::Number(f) if f.is_finite() => {
                        if f.fract() == 0.0 { (f as i64).to_string() } else { f.to_string() }
                    }
                    _ => continue,
                };
                if let Some(ids) = ids_of(&v) {
                    list.push((key_str, ids));
                }
            }
            list.sort_by(|a, b| a.0.cmp(&b.0));
            store_emotes(lua, this, &list)?;
            Ok(MultiValue::new())
        }
        "SetEquippedEmotes" => {
            let t = check_array_arg(args, 1)?;
            let mut entries: Vec<(i64, Value)> = Vec::new();
            for pair in t.pairs::<Value, Value>() {
                let (k, v) = pair?;
                let idx = match k {
                    Value::Integer(i) if i >= 1 => i as i64,
                    Value::Number(f) if f >= 1.0 && f.fract() == 0.0 => f as i64,
                    _ => continue,
                };
                entries.push((idx, v));
            }
            entries.sort_by_key(|(idx, _)| *idx);
            let mut by_slot: std::collections::BTreeMap<i64, String> = std::collections::BTreeMap::new();
            for (idx, v) in entries {
                match v {
                    Value::String(s) => {
                        by_slot.insert(idx, s.to_string_lossy());
                    }
                    Value::Table(e) => {
                        let slot = match e.get::<Value>("Slot")? {
                            Value::Integer(i) => Some(i as i64),
                            Value::Number(f) if f.is_finite() => Some(f.round() as i64),
                            _ => None,
                        };
                        if let (Some(slot), Value::String(n)) = (slot, e.get::<Value>("Name")?) {
                            by_slot.insert(slot, n.to_string_lossy());
                        }
                    }
                    _ => {}
                }
            }
            let list: Vec<(i64, String)> = by_slot.into_iter().collect();
            store_equipped(lua, this, &list)?;
            Ok(MultiValue::new())
        }
        _ => Err(rt_err(format!("{name} is not a valid member of HumanoidDescription"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigid_ids_parse_like_studio() {
        assert_eq!(parse_ids("13, 14,,abc"), vec![13, 14]);
        assert_eq!(parse_ids(""), Vec::<i64>::new());
    }

    #[test]
    fn accessory_json_round_trips() {
        let a = Acc { order: Some(3), puffiness: Some(0.5), layered: true, ..Acc::rigid(11, "Shirt") };
        assert_eq!(Acc::from_json(&a.to_json()), Some(a));
    }
}
