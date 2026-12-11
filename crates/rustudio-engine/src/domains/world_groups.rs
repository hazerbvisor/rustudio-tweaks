//! Collision group registries and API for `PhysicsService` and `WorldRoot`
//! (`Workspace` + per-`WorldModel` registries).
//!
//! Adapted from `roblox-engine-emulator` (`src/services/physics.rs`) to match
//! Roblox's exact argument evaluation order, type casting, signed 32-bit
//! collision masks, slot reuse, client/server guards, and per-`WorldModel`
//! registries, while keeping `world(lua).groups` synchronized for physics and
//! spatial queries.

use std::collections::HashMap;

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;
use rustudio_core::collision_groups::{DEFAULT, MAX_GROUPS, MAX_NAME_LEN};
use rustudio_core::doc;

use crate::runtime::*;
use crate::runtime::ext::{cast_bytes_param, cast_type_name};

use super::util::{none, one};

#[derive(Clone)]
struct Registry {
    names: [Option<Vec<u8>>; MAX_GROUPS],
    masks: [u32; MAX_GROUPS],
}

impl Registry {
    fn new() -> Self {
        let mut names: [Option<Vec<u8>>; MAX_GROUPS] = std::array::from_fn(|_| None);
        names[0] = Some(DEFAULT.as_bytes().to_vec());
        Self { names, masks: [u32::MAX; MAX_GROUPS] }
    }

    fn id(&self, name: &[u8]) -> Option<usize> {
        self.names.iter().position(|n| n.as_deref() == Some(name))
    }

    fn full(&self) -> bool {
        self.names.iter().all(Option::is_some)
    }

    fn add(&mut self, name: &[u8]) -> usize {
        let id = self.names.iter().position(Option::is_none).expect("free collision group slot");
        self.names[id] = Some(name.to_vec());
        self.masks[id] = u32::MAX;
        id
    }

    fn remove(&mut self, id: usize) {
        self.names[id] = None;
        for m in &mut self.masks {
            *m |= 1u32 << id;
        }
    }

    fn set_collidable(&mut self, a: usize, b: usize, on: bool) {
        if on {
            self.masks[a] |= 1u32 << b;
            self.masks[b] |= 1u32 << a;
        } else {
            self.masks[a] &= !(1u32 << b);
            self.masks[b] &= !(1u32 << a);
        }
    }

    fn list(&self, lua: &Lua, with_id: bool) -> mlua::Result<mlua::Table> {
        let list = lua.create_table()?;
        for (id, name) in self.names.iter().enumerate() {
            let Some(name) = name else { continue };
            let entry = lua.create_table_with_capacity(0, 3)?;
            if with_id {
                entry.raw_set("id", id as f64)?;
            }
            entry.raw_set("mask", self.masks[id] as i32 as f64)?;
            entry.raw_set("name", lua.create_string(name)?)?;
            list.raw_push(entry)?;
        }
        Ok(list)
    }

    /// Encode this registry in Roblox's `CollisionGroupData` binary format (version 1).
    fn encode_data(&self) -> Vec<u8> {
        let count = self.names.iter().filter(|n| n.is_some()).count();
        let mut buf = Vec::with_capacity(2 + count * 16);
        buf.push(1u8);
        buf.push(count as u8);
        for (id, name) in self.names.iter().enumerate() {
            let Some(name) = name else { continue };
            buf.push(id as u8);
            buf.push(4u8);
            buf.extend_from_slice(&self.masks[id].to_le_bytes());
            let len = name.len().min(255);
            buf.push(len as u8);
            buf.extend_from_slice(&name[..len]);
        }
        buf
    }

    /// Build a registry from a `CollisionGroups` instance.
    fn from_cg(cg: &rustudio_core::collision_groups::CollisionGroups) -> Self {
        let mut reg = Self::new();
        let names = cg.names().to_vec();
        for (id, n) in names.iter().enumerate() {
            if id >= MAX_GROUPS || n.is_empty() {
                continue;
            }
            reg.names[id] = Some(n.as_bytes().to_vec());
            let (_, mask) = cg.bits(n);
            let mut full_mask = u32::MAX;
            for (other_id, other) in names.iter().enumerate() {
                if other_id < MAX_GROUPS && !other.is_empty() && (mask & (1u32 << other_id)) == 0 {
                    full_mask &= !(1u32 << other_id);
                }
            }
            reg.masks[id] = full_mask;
        }
        reg
    }

    /// Decode a registry from `CollisionGroupData` binary bytes.
    fn decode_data(bytes: &[u8]) -> Option<Self> {
        let mut cg = rustudio_core::collision_groups::CollisionGroups::default();
        cg.load_data(bytes);
        Some(Self::from_cg(&cg))
    }

    /// Synchronize shared `rustudio_core::collision_groups::CollisionGroups`
    /// from this registry so physics and spatial queries observe the latest
    /// registered groups and masks.
    fn sync_to_core(&self, lua: &Lua) -> mlua::Result<()> {
        let shared = world(lua)?.groups.clone();
        let mut cg = shared.lock().map_err(|_| rt_err("collision groups poisoned"))?;
        let buf = self.encode_data();
        cg.load_data(&buf);
        Ok(())
    }

    /// Seed from `world(lua).groups` on first access so place-loaded
    /// `Workspace.CollisionGroupData` is preserved.
    fn from_core(lua: &Lua) -> mlua::Result<Self> {
        let shared = world(lua)?.groups.clone();
        let cg = shared.lock().map_err(|_| rt_err("collision groups poisoned"))?;
        Ok(Self::from_cg(&cg))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Shared,
    Model(Ref),
}

pub struct GroupState {
    last_root: Option<Ref>,
    shared: Option<Registry>,
    models: HashMap<Ref, Registry>,
    default_reg: Registry,
    warned_deprecated: u8,
    warned_models: std::collections::HashSet<Ref>,
}

impl Default for GroupState {
    fn default() -> Self {
        Self {
            last_root: None,
            shared: None,
            models: HashMap::new(),
            default_reg: Registry::new(),
            warned_deprecated: 0,
            warned_models: std::collections::HashSet::new(),
        }
    }
}

const WARN_CREATE: u8 = 1;
const WARN_GET_NAME: u8 = 2;
const WARN_SET_PART: u8 = 4;

/// Adapted from `roblox-engine-emulator` (`src/services/physics.rs`):
/// warning emitted once per WorldModel on its first collision-group call
/// while `UseWorkspaceCollisionGroups` is true.
const OWN_GROUPS_UNUSED: &str = "UseWorkspaceCollisionGroups is true, so this WorldModel's own collision groups are not the ones used for its simulation. If you meant to access or change the simulated groups, set UseWorkspaceCollisionGroups to false or edit them on the Workspace.";

fn warn_once(lua: &Lua, bit: u8, method: &str, replacement: &str) -> mlua::Result<()> {
    let mut st = lua.app_data_mut::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
    if st.warned_deprecated & bit != 0 {
        return Ok(());
    }
    st.warned_deprecated |= bit;
    drop(st);
    let msg = if replacement.is_empty() {
        format!("{method} is deprecated. More info: https://devforum.roblox.com/t/updates-to-collision-groups/1990215")
    } else {
        format!("{method} is deprecated, please use {replacement} instead. More info: https://devforum.roblox.com/t/updates-to-collision-groups/1990215")
    };
    world(lua)?.output.push((rustudio_core::log::Level::Warn, msg));
    Ok(())
}

fn warn_unused_world_groups(lua: &Lua, owner: Owner) -> mlua::Result<()> {
    let Owner::Model(id) = owner else {
        return Ok(());
    };
    let full = {
        let w = world(lua)?;
        let d = w.d();
        if !matches!(d.prop(id, "UseWorkspaceCollisionGroups"), Some(Variant::Bool(true))) {
            return Ok(());
        }
        let root = d.dom.root_ref();
        let mut names = Vec::new();
        let mut cur = id;
        while cur.is_some() && cur != root {
            let Some(inst) = d.dom.get_by_ref(cur) else { break };
            names.push(inst.name.clone());
            cur = inst.parent();
        }
        names.reverse();
        names.join(".")
    };
    {
        let mut st = lua.app_data_mut::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
        if !st.warned_models.insert(id) {
            return Ok(());
        }
    }
    world(lua)?.output.push((
        rustudio_core::log::Level::Warn,
        format!("{full}: {OWN_GROUPS_UNUSED}"),
    ));
    Ok(())
}

/// Compute a `BasePart`'s `CollisionGroupId` from its enclosing `WorldModel`
/// (when `UseWorkspaceCollisionGroups` is false) or `Workspace` (when inside
/// the `DataModel`). Detached parts return their stored `CollisionGroupId` or 0.
pub fn part_collision_group_id(lua: &Lua, part: Ref) -> mlua::Result<i32> {
    let (owner_opt, group_bytes, stored_id) = {
        let w = world(lua)?;
        let d = w.d();
        let root = d.dom.root_ref();
        let mut cur = d.dom.get_by_ref(part).map(|i| i.parent()).unwrap_or_else(Ref::none);
        let mut nearest_wm: Option<Ref> = None;
        let mut in_dm = false;
        while cur.is_some() {
            if cur == root {
                in_dm = true;
                break;
            }
            if nearest_wm.is_none() && d.class_of(cur).is_some_and(|c| c == "WorldModel") {
                nearest_wm = Some(cur);
            }
            cur = d.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or_else(Ref::none);
        }
        let stored = match d.prop(part, "CollisionGroupId") {
            Some(Variant::Int32(n)) => n,
            _ => 0,
        };
        if !in_dm {
            (None, Vec::new(), stored)
        } else {
            let owner = match nearest_wm {
                Some(wm) if !matches!(d.prop(wm, "UseWorkspaceCollisionGroups"), Some(Variant::Bool(true))) => {
                    Owner::Model(wm)
                }
                _ => Owner::Shared,
            };
            let group = match d.prop(part, "CollisionGroup") {
                Some(Variant::String(s)) => s.as_bytes().to_vec(),
                _ => DEFAULT.as_bytes().to_vec(),
            };
            (Some(owner), group, stored)
        }
    };
    let Some(owner) = owner_opt else {
        return Ok(stored_id);
    };
    read_reg(lua, owner, |r| match r.id(&group_bytes) {
        Some(id) => id as i32,
        None => -1,
    })
}
pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(GroupState::default());
    Ok(())
}

pub fn on_enter(lua: &Lua) {
    let cur_root = lua
        .app_data_ref::<World>()
        .map(|w| w.d().dom.root_ref());
    if let Some(mut st) = lua.app_data_mut::<GroupState>() {
        if st.last_root != cur_root {
            st.last_root = cur_root;
            st.shared = None;
            st.models.clear();
            st.warned_deprecated = 0;
            st.warned_models.clear();
        }
    }
}

/// Notify `BasePart.CollisionGroupId` Changed signals for parts in `owner` whose
/// `CollisionGroup` name is in `affected_names`.
fn notify_parts_for_names(lua: &Lua, owner: Owner, affected_names: &[&[u8]]) -> mlua::Result<()> {
    if affected_names.is_empty() {
        return Ok(());
    }
    let parts: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        let root = d.dom.root_ref();
        let search_root = match owner {
            Owner::Model(id) => {
                if !d.is_ancestor(root, id)
                    || matches!(d.prop(id, "UseWorkspaceCollisionGroups"), Some(Variant::Bool(true)))
                {
                    return Ok(());
                }
                id
            }
            Owner::Shared => root,
        };
        let mut out = Vec::new();
        for inst in d.dom.descendants_of(search_root) {
            if !doc::is_a(&inst.class, "BasePart") {
                continue;
            }
            let r = inst.referent();
            let mut cur = inst.parent();
            let mut nearest_wm = None;
            while cur.is_some() && cur != root {
                if d.class_of(cur).is_some_and(|c| c == "WorldModel") {
                    nearest_wm = Some(cur);
                    break;
                }
                cur = d.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or_else(Ref::none);
            }
            let effective = match nearest_wm {
                Some(wm) if !matches!(d.prop(wm, "UseWorkspaceCollisionGroups"), Some(Variant::Bool(true))) => {
                    Owner::Model(wm)
                }
                _ => Owner::Shared,
            };
            if effective != owner {
                continue;
            }
            let matches = match d.prop(r, "CollisionGroup") {
                Some(Variant::String(s)) => affected_names.iter().any(|&n| n == s.as_bytes()),
                _ => affected_names.iter().any(|&n| n == DEFAULT.as_bytes()),
            };
            if matches {
                out.push(r);
            }
        }
        out
    };
    if !parts.is_empty() {
        let mut w = world(lua)?;
        for p in parts {
            w.fire(p, "Changed", vec![Value::String(lua.create_string("CollisionGroupId")?)]);
            w.fire(p, "Changed:CollisionGroupId", vec![]);
        }
    }
    Ok(())
}

fn ensure_shared(lua: &Lua) -> mlua::Result<()> {
    let need = lua.app_data_ref::<GroupState>().is_some_and(|s| s.shared.is_none());
    if need {
        let reg = Registry::from_core(lua)?;
        if let Some(mut st) = lua.app_data_mut::<GroupState>() {
            st.shared = Some(reg);
        }
    }
    Ok(())
}

fn read_reg<R>(lua: &Lua, owner: Owner, f: impl FnOnce(&Registry) -> R) -> mlua::Result<R> {
    match owner {
        Owner::Shared => {
            ensure_shared(lua)?;
            let st = lua.app_data_ref::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
            Ok(f(st.shared.as_ref().unwrap_or(&st.default_reg)))
        }
        Owner::Model(id) => {
            // If replicated CollisionGroupData exists on the WorldModel (e.g. client side), decode it.
            let dom_bytes: Option<Vec<u8>> = world(lua).ok().and_then(|w| {
                match w.d().prop(id, "CollisionGroupData") {
                    Some(Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(&b).is_empty() => {
                        Some(AsRef::<[u8]>::as_ref(&b).to_vec())
                    }
                    _ => None,
                }
            });
            if let Some(bytes) = dom_bytes {
                if let Some(decoded) = Registry::decode_data(&bytes) {
                    return Ok(f(&decoded));
                }
            }
            let st = lua.app_data_ref::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
            Ok(f(st.models.get(&id).unwrap_or(&st.default_reg)))
        }
    }
}

fn write_reg<R>(lua: &Lua, owner: Owner, f: impl FnOnce(&mut Registry) -> mlua::Result<R>) -> mlua::Result<R> {
    if owner == Owner::Shared {
        ensure_shared(lua)?;
    }
    let seed_model = match owner {
        Owner::Model(id) => {
            let missing = lua.app_data_ref::<GroupState>().is_some_and(|s| !s.models.contains_key(&id));
            if missing {
                world(lua).ok().and_then(|w| match w.d().prop(id, "CollisionGroupData") {
                    Some(Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(&b).is_empty() => {
                        Registry::decode_data(AsRef::<[u8]>::as_ref(&b))
                    }
                    _ => None,
                })
            } else {
                None
            }
        }
        Owner::Shared => None,
    };
    let (res, sync_shared, model_bytes) = {
        let mut st = lua.app_data_mut::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
        match owner {
            Owner::Shared => {
                let reg = st.shared.get_or_insert_with(Registry::new);
                (f(reg)?, true, None)
            }
            Owner::Model(id) => {
                let reg = st.models.entry(id).or_insert_with(|| seed_model.unwrap_or_else(Registry::new));
                let out = f(reg)?;
                (out, false, Some((id, reg.encode_data())))
            }
        }
    };
    if sync_shared {
        let reg_clone = lua.app_data_ref::<GroupState>().and_then(|s| s.shared.clone());
        if let Some(r) = reg_clone {
            r.sync_to_core(lua)?;
        }
    }
    if let Some((id, bytes)) = model_bytes {
        let mut w = world(lua)?;
        if let Some(inst) = w.dm().dom.get_by_ref_mut(id) {
            inst.properties.insert(ustr("CollisionGroupData"), Variant::BinaryString(bytes.into()));
        }
        w.dm().mark_prop(id, ustr("CollisionGroupData"));
        w.record(RepOp::Prop(id, "CollisionGroupData".into()));
    }
    Ok(res)
}

fn owner_of(class: &str, this: Ref) -> Owner {
    if doc::is_a(class, "WorldModel") {
        Owner::Model(this)
    } else {
        Owner::Shared
    }
}

fn check_server_only(lua: &Lua, owner: Owner) -> mlua::Result<()> {
    let w = world(lua)?;
    if w.side == Side::Client && w.mode != RunMode::Edit {
        match owner {
            Owner::Shared => return Err(rt_err("This API can only be used on the server!")),
            Owner::Model(id) => {
                let d = w.d();
                if d.is_ancestor(d.dom.root_ref(), id) {
                    return Err(rt_err("This API can only be used on the server!"));
                }
            }
        }
    }
    Ok(())
}
fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

fn name_arg(lua: &Lua, args: &MultiValue, index: usize) -> mlua::Result<Vec<u8>> {
    let v = arg(args, index);
    if matches!(v, Value::Nil) {
        return Err(rt_err(format!("Argument {index} missing or nil")));
    }
    cast_bytes_param(lua, &v, index, true)
}

fn bool_arg(args: &MultiValue, index: usize) -> mlua::Result<bool> {
    let v = arg(args, index);
    match &v {
        Value::Nil => Err(rt_err(format!("Argument {index} missing or nil"))),
        Value::Boolean(b) => Ok(*b),
        Value::Number(n) => Ok(*n != 0.0),
        Value::Integer(n) => Ok(*n != 0),
        Value::String(s) if s.as_bytes().eq_ignore_ascii_case(b"true") => Ok(true),
        Value::String(s) if s.as_bytes().eq_ignore_ascii_case(b"false") => Ok(false),
        other => Err(rt_err(format!("Unable to cast {} to bool", cast_type_name(other)))),
    }
}

fn id_arg(lua: &Lua, args: &MultiValue, index: usize) -> mlua::Result<Option<usize>> {
    let v = arg(args, index);
    let number = match &v {
        Value::Nil => return Err(rt_err(format!("Argument {index} missing or nil"))),
        Value::Number(n) => *n,
        Value::Integer(n) => *n as f64,
        Value::Boolean(b) => *b as u8 as f64,
        Value::String(_) => match lua.coerce_number(v.clone()).ok().flatten() {
            Some(n) => n,
            None => return Err(rt_err("Unable to cast string to int")),
        },
        other => return Err(rt_err(format!("Unable to cast {} to int", cast_type_name(other)))),
    };
    let rounded = number.round();
    Ok((0.0..MAX_GROUPS as f64).contains(&rounded).then_some(rounded as usize))
}

fn instance_arg(args: &MultiValue, index: usize) -> mlua::Result<Option<Ref>> {
    let v = arg(args, index);
    if matches!(v, Value::Nil) {
        return Ok(None);
    }
    match opt_inst(&v) {
        Some(r) => Ok(Some(r)),
        None => Err(rt_err("Unable to cast value to Object")),
    }
}

fn check_name(name: &[u8]) -> mlua::Result<()> {
    if name.is_empty() {
        Err(rt_err("Collision group requires a valid name."))
    } else if name == DEFAULT.as_bytes() {
        Err(rt_err("Can not use/change the Default collision group."))
    } else if name.len() > MAX_NAME_LEN {
        Err(rt_err(format!("Collision group name length cannot exceed {MAX_NAME_LEN} chars")))
    } else {
        Ok(())
    }
}

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let is_ps = class == "PhysicsService";
    let is_wr = doc::is_a(class, "WorldRoot");
    if !is_ps && !is_wr {
        return None;
    }
    Some(match name {
        "GetMaxCollisionGroups" => (|| {
            warn_unused_world_groups(lua, owner_of(class, this))?;
            one(Value::Number(MAX_GROUPS as f64))
        })(),
        "GetRegisteredCollisionGroups" => (|| {
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            let t = read_reg(lua, owner, |r| r.list(lua, false))??;
            one(Value::Table(t))
        })(),
        "GetCollisionGroups" if is_ps => {
            read_reg(lua, Owner::Shared, |r| r.list(lua, true))
                .and_then(|res| res)
                .and_then(|t| one(Value::Table(t)))
        }
        "IsCollisionGroupRegistered" => (|| {
            let group = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            let has = read_reg(lua, owner, |r| r.id(&group).is_some())?;
            one(Value::Boolean(has))
        })(),
        "CollisionGroupsAreCollidable" => (|| {
            let second = name_arg(lua, args, 2)?;
            let first = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            let on = read_reg(lua, owner, |r| match (r.id(&first), r.id(&second)) {
                (Some(a), Some(b)) => r.masks[a] & (1u32 << b) != 0,
                _ => true,
            })?;
            one(Value::Boolean(on))
        })(),
        "GetCollisionGroupId" if is_ps => (|| {
            let group = name_arg(lua, args, 1)?;
            let id = read_reg(lua, Owner::Shared, |r| r.id(&group))?;
            match id {
                Some(i) => one(Value::Number(i as f64)),
                None => Err(rt_err("Collision group not found.")),
            }
        })(),
        "GetCollisionGroupName" if is_ps => (|| {
            warn_once(lua, WARN_GET_NAME, "GetCollisionGroupName", "")?;
            let Some(id) = id_arg(lua, args, 1)? else {
                return Err(rt_err("The Collision group Id must be between 0 and 32"));
            };
            let bytes = read_reg(lua, Owner::Shared, |r| r.names[id].clone().unwrap_or_default())?;
            one(Value::String(lua.create_string(&bytes)?))
        })(),
        "RegisterCollisionGroup" => (|| {
            let group = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            check_name(&group)?;
            let added = write_reg(lua, owner, |r| {
                if r.full() {
                    return Err(rt_err("Cannot register more than 32 collision groups in this world."));
                }
                if r.id(&group).is_none() {
                    r.add(&group);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            if added {
                notify_parts_for_names(lua, owner, &[&group])?;
            }
            none()
        })(),
        "CreateCollisionGroup" if is_ps => (|| {
            warn_once(lua, WARN_CREATE, "CreateCollisionGroup", "RegisterCollisionGroup")?;
            let group = name_arg(lua, args, 1)?;
            check_name(&group)?;
            check_server_only(lua, Owner::Shared)?;
            let id = write_reg(lua, Owner::Shared, |r| {
                if r.full() {
                    return Err(rt_err("Cannot register more than 32 collision groups."));
                }
                if r.id(&group).is_some() {
                    return Err(rt_err("Could not register collision group, the name already exists."));
                }
                Ok(r.add(&group))
            })?;
            one(Value::Number(id as f64))
        })(),
        "UnregisterCollisionGroup" => (|| {
            let group = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            check_name(&group)?;
            let removed = write_reg(lua, owner, |r| {
                if let Some(id) = r.id(&group) {
                    r.remove(id);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            if removed {
                notify_parts_for_names(lua, owner, &[&group])?;
            }
            none()
        })(),
        "RemoveCollisionGroup" if is_ps => (|| {
            let group = name_arg(lua, args, 1)?;
            check_name(&group)?;
            check_server_only(lua, Owner::Shared)?;
            write_reg(lua, Owner::Shared, |r| {
                if let Some(id) = r.id(&group) {
                    r.remove(id);
                }
                Ok(())
            })?;
            none()
        })(),
        "RenameCollisionGroup" => (|| {
            let to = name_arg(lua, args, 2)?;
            let from = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            check_name(&from)?;
            check_name(&to)?;
            let renamed = write_reg(lua, owner, |r| {
                if let (Some(id), None) = (r.id(&from), r.id(&to)) {
                    r.names[id] = Some(to.clone());
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            if renamed {
                notify_parts_for_names(lua, owner, &[&from, &to])?;
            }
            none()
        })(),
        "CollisionGroupSetCollidable" => (|| {
            let on = bool_arg(args, 3)?;
            let second = name_arg(lua, args, 2)?;
            let first = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            write_reg(lua, owner, |r| {
                let (Some(a), Some(b)) = (r.id(&first), r.id(&second)) else {
                    return Err(rt_err("Both collision groups must be registered."));
                };
                r.set_collidable(a, b, on);
                Ok(())
            })?;
            none()
        })(),
        "CollisionGroupContainsPart" if is_ps => (|| {
            let part = instance_arg(args, 2)?;
            let group = name_arg(lua, args, 1)?;
            let w = world(lua)?;
            let d = w.d();
            let Some(part) = part.filter(|&p| d.class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart"))) else {
                return Err(rt_err("Parameter 2 must be BasePart in CollisionGroupContainsPart."));
            };
            let held = match d.prop(part, "CollisionGroup") {
                Some(Variant::String(s)) => s.as_bytes() == group.as_slice(),
                _ => DEFAULT.as_bytes() == group.as_slice(),
            };
            one(Value::Boolean(held))
        })(),
        "SetPartCollisionGroup" if is_ps => (|| {
            warn_once(lua, WARN_SET_PART, "SetPartCollisionGroup", "BasePart.CollisionGroup")?;
            let group = name_arg(lua, args, 2)?;
            let part = instance_arg(args, 1)?;
            let is_part = {
                let w = world(lua)?;
                part.is_some_and(|p| w.d().class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart")))
            };
            let Some(part) = part.filter(|_| is_part) else {
                return Err(rt_err("Parameter 1 must be BasePart in SetPartCollisionGroup."));
            };
            let s = String::from_utf8_lossy(&group).into_owned();
            if !s.is_empty() {
                let mut w = world(lua)?;
                if let Some(inst) = w.dm().dom.get_by_ref_mut(part) {
                    inst.properties.insert(ustr("CollisionGroup"), Variant::String(s));
                }
                w.dm().mark_prop(part, ustr("CollisionGroup"));
                w.record(RepOp::Prop(part, "CollisionGroup".into()));
            }
            none()
        })(),
        _ => return None,
    })
}
