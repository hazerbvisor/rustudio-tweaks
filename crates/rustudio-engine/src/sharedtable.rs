//! SharedTable with Roblox's FNV-1a HAMT iteration order, collision-bucket
//! semantics, and `marked` copy-on-write ordering (adapted from
//! roblox-engine-emulator):
//! - userdata (`typeof` "SharedTable", tostring `SharedTable: 0x…`, locked
//!   metatable), indexable and assignable like a table, generalized iteration
//!   (`for k, v in st`), no `__namecall`, no operators, identity equality.
//! - Keys are strings (ordered by 5-bit-per-level LSB-first 64-bit FNV-1a HAMT,
//!   equal-hash collisions in a front-inserted list) or non-negative integer
//!   indices (ordered ascending).
//! - Unmarked, unshared collision buckets overwrite in place; marked tables
//!   (stored in SharedTableRegistry, nested in another SharedTable, passed to
//!   SetAttribute/Bindable, or source of deep clone) or shallow-shared buckets
//!   move overwritten/incremented keys to the front of their collision bucket,
//!   as `SharedTable.update` always does.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use mlua::{AnyUserData, Lua, MetaMethod, Table, UserData, UserDataMethods, Value};

use crate::cmeta::LOCATED;

fn err(msg: String) -> mlua::Error {
    mlua::Error::runtime(msg)
}

fn type_name(v: &Value) -> String {
    match v {
        Value::UserData(u) => crate::ltypes::userdata_type_name(u),
        Value::Integer(_) => "number".into(),
        Value::Vector(_) => "Vector3".into(),
        other => other.type_name().into(),
    }
}

#[inline]
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Clone)]
enum Key {
    Int(u32),
    Str(Rc<[u8]>),
}

/// FNV-1a HAMT node for string keys (5 bits per level from LSB; entries before subnodes).
#[derive(Clone, Default)]
struct StrNode {
    entry_slots: u32,
    node_slots: u32,
    entries: Vec<(Rc<[u8]>, Value)>,
    nodes: Vec<Rc<StrNode>>,
}

#[inline]
fn below(mask: u32, bit: u32) -> usize {
    (mask & (bit - 1)).count_ones() as usize
}

#[inline]
fn str_slot(bits: u64, level: u32) -> Option<u32> {
    (level * 5 < 64).then(|| ((bits >> (5 * level)) as u32) & 31)
}

impl StrNode {
    fn get(&self, key: &[u8], bits: u64, level: u32) -> Option<&Value> {
        let Some(slot) = str_slot(bits, level) else {
            return self.entries.iter().find(|(k, _)| k.as_ref() == key).map(|(_, v)| v);
        };
        let bit = 1u32 << slot;
        if self.entry_slots & bit != 0 {
            let at = below(self.entry_slots, bit);
            if self.entries[at].0.as_ref() == key {
                return Some(&self.entries[at].1);
            }
            return None;
        }
        if self.node_slots & bit != 0 {
            let at = below(self.node_slots, bit);
            return self.nodes[at].get(key, bits, level + 1);
        }
        None
    }

    fn collect_iter(&self, out: &mut Vec<(Rc<[u8]>, Value)>) {
        // Entries come before subnodes in Roblox's string HAMT.
        for (k, v) in &self.entries {
            out.push((k.clone(), v.clone()));
        }
        for child in &self.nodes {
            child.collect_iter(out);
        }
    }

    fn len(&self) -> usize {
        let mut n = self.entries.len();
        for c in &self.nodes {
            n += c.len();
        }
        n
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.nodes.is_empty()
    }
}

fn str_split(a: (Rc<[u8]>, u64, Value), b: (Rc<[u8]>, u64, Value), level: u32) -> Rc<StrNode> {
    let mut node = StrNode::default();
    let Some(sa) = str_slot(a.1, level) else {
        // Hash collision past the last level: newly added `b` goes first.
        node.entries.push((b.0, b.2));
        node.entries.push((a.0, a.2));
        return Rc::new(node);
    };
    let sb = str_slot(b.1, level).unwrap();
    if sa == sb {
        node.node_slots = 1u32 << sa;
        node.nodes.push(str_split(a, b, level + 1));
    } else if sa < sb {
        node.entry_slots = (1u32 << sa) | (1u32 << sb);
        node.entries.push((a.0, a.2));
        node.entries.push((b.0, b.2));
    } else {
        node.entry_slots = (1u32 << sa) | (1u32 << sb);
        node.entries.push((b.0, b.2));
        node.entries.push((a.0, a.2));
    }
    Rc::new(node)
}

fn str_insert(
    node_rc: &mut Rc<StrNode>,
    key: &[u8],
    bits: u64,
    value: Value,
    level: u32,
    force_move_front: bool,
) -> Option<Value> {
    let shared = Rc::strong_count(node_rc) > 1 || force_move_front;
    let node = Rc::make_mut(node_rc);
    let Some(slot) = str_slot(bits, level) else {
        // Collision bucket past level 12.
        if let Some(at) = node.entries.iter().position(|(k, _)| k.as_ref() == key) {
            if shared {
                let (kept, old) = node.entries.remove(at);
                node.entries.insert(0, (kept, value));
                return Some(old);
            }
            return Some(std::mem::replace(&mut node.entries[at].1, value));
        }
        node.entries.insert(0, (Rc::from(key), value));
        return None;
    };
    let bit = 1u32 << slot;
    if node.entry_slots & bit != 0 {
        let at = below(node.entry_slots, bit);
        if node.entries[at].0.as_ref() == key {
            return Some(std::mem::replace(&mut node.entries[at].1, value));
        }
        let (kept_k, kept_v) = node.entries.remove(at);
        node.entry_slots &= !bit;
        let kept_bits = fnv1a(&kept_k);
        let child = str_split((kept_k, kept_bits, kept_v), (Rc::from(key), bits, value), level + 1);
        node.nodes.insert(below(node.node_slots, bit), child);
        node.node_slots |= bit;
        return None;
    }
    if node.node_slots & bit != 0 {
        let at = below(node.node_slots, bit);
        return str_insert(&mut node.nodes[at], key, bits, value, level + 1, force_move_front);
    }
    let at = below(node.entry_slots, bit);
    node.entries.insert(at, (Rc::from(key), value));
    node.entry_slots |= bit;
    None
}

fn str_remove(node_rc: &mut Rc<StrNode>, key: &[u8], bits: u64, level: u32) -> Option<Value> {
    let node = Rc::make_mut(node_rc);
    let Some(slot) = str_slot(bits, level) else {
        let at = node.entries.iter().position(|(k, _)| k.as_ref() == key)?;
        return Some(node.entries.remove(at).1);
    };
    let bit = 1u32 << slot;
    if node.entry_slots & bit != 0 {
        let at = below(node.entry_slots, bit);
        if node.entries[at].0.as_ref() == key {
            node.entry_slots &= !bit;
            return Some(node.entries.remove(at).1);
        }
        return None;
    }
    if node.node_slots & bit != 0 {
        let at = below(node.node_slots, bit);
        let removed = str_remove(&mut node.nodes[at], key, bits, level + 1)?;
        // Collapse single-entry child back up into entry slot.
        if node.nodes[at].nodes.is_empty() && node.nodes[at].entries.len() == 1 {
            let child = Rc::make_mut(&mut node.nodes[at]);
            let single = child.entries.remove(0);
            node.nodes.remove(at);
            node.node_slots &= !bit;
            node.entries.insert(below(node.entry_slots, bit), single);
            node.entry_slots |= bit;
        } else if node.nodes[at].is_empty() {
            node.nodes.remove(at);
            node.node_slots &= !bit;
        }
        return Some(removed);
    }
    None
}

fn node_has_shared(node: &StrNode) -> bool {
    node.entries.iter().any(|(_, v)| {
        matches!(v, Value::UserData(u) if u.is::<LSharedTable>() || u.is::<crate::runtime::instance_handle::LInstanceHandle>())
    }) || node.nodes.iter().any(|c| node_has_shared(c))
}

fn str_deep_clone(lua: &Lua, node_rc: &Rc<StrNode>, freeze: bool) -> mlua::Result<Rc<StrNode>> {
    if !node_has_shared(node_rc) {
        return Ok(Rc::clone(node_rc));
    }
    let mut entries = Vec::with_capacity(node_rc.entries.len());
    for (k, v) in &node_rc.entries {
        let cv = deep_clone_val(lua, v, freeze)?;
        entries.push((k.clone(), cv));
    }
    let mut nodes = Vec::with_capacity(node_rc.nodes.len());
    for c in &node_rc.nodes {
        nodes.push(str_deep_clone(lua, c, freeze)?);
    }
    Ok(Rc::new(StrNode {
        entry_slots: node_rc.entry_slots,
        node_slots: node_rc.node_slots,
        entries,
        nodes,
    }))
}

#[derive(Clone, Default)]
struct Entries {
    ints: std::collections::BTreeMap<u32, Value>,
    strs: Option<Rc<StrNode>>,
}

impl Entries {
    fn get_int(&self, k: u32) -> Option<&Value> {
        self.ints.get(&k)
    }

    fn get_str(&self, k: &[u8]) -> Option<&Value> {
        self.strs.as_ref()?.get(k, fnv1a(k), 0)
    }

    fn insert_str(&mut self, k: &[u8], v: Value, force_move_front: bool) -> Option<Value> {
        let bits = fnv1a(k);
        let root = self.strs.get_or_insert_with(|| Rc::new(StrNode::default()));
        str_insert(root, k, bits, v, 0, force_move_front)
    }

    fn remove_str(&mut self, k: &[u8]) -> Option<Value> {
        let root = self.strs.as_mut()?;
        let out = str_remove(root, k, fnv1a(k), 0);
        if root.is_empty() {
            self.strs = None;
        }
        out
    }

    fn len(&self) -> usize {
        self.ints.len() + self.strs.as_ref().map_or(0, |s| s.len())
    }

    fn clear(&mut self) {
        self.ints.clear();
        self.strs = None;
    }
}

struct SharedInner {
    frozen: Cell<bool>,
    marked: Cell<bool>,
    entries: RefCell<Entries>,
}

#[derive(Clone)]
pub struct LSharedTable {
    inner: Rc<SharedInner>,
}

/// Marks a SharedTable (if `v` is one) so subsequent overwrites/increments
/// treat its collision buckets as shared (copy-on-write / move-to-front).
pub fn mark(v: &Value) {
    if let Value::UserData(u) = v {
        if let Ok(s) = u.borrow::<LSharedTable>() {
            s.inner.marked.set(true);
        }
    }
}

fn arg_shared(v: &Value, n: usize) -> mlua::Result<Rc<SharedInner>> {
    if let Value::UserData(u) = v {
        if let Ok(s) = u.borrow::<LSharedTable>() {
            return Ok(s.inner.clone());
        }
    }
    let what = if v.is_nil() { "missing" } else { "invalid" };
    let got = if v.is_nil() { String::new() } else { format!(", got {}", type_name(v)) };
    Err(err(format!("{LOCATED}{what} argument #{n} (SharedTable expected{got})")))
}

fn parse_key(k: &Value) -> mlua::Result<Key> {
    match k {
        Value::String(s) => Ok(Key::Str(Rc::from(&*s.as_bytes()))),
        Value::Integer(i) if *i >= 0 && (*i as u64) <= u32::MAX as u64 => Ok(Key::Int(*i as u32)),
        Value::Number(n) if n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64 && n.fract() == 0.0 => {
            Ok(Key::Int(*n as u32))
        }
        Value::Integer(i) => Ok(Key::Str(Rc::from(i.to_string().as_bytes()))),
        Value::Number(n) => Ok(Key::Str(Rc::from(n.to_string().as_bytes()))),
        other => Err(err(format!(
            "{LOCATED}invalid argument #2 (string or number expected, got {})",
            type_name(other)
        ))),
    }
}

fn store_value(lua: &Lua, v: Value) -> mlua::Result<Value> {
    match v {
        Value::Table(t) => {
            let ud = from_table(lua, &t)?;
            if let Ok(s) = ud.borrow::<LSharedTable>() {
                s.inner.marked.set(true);
            }
            Ok(Value::UserData(ud))
        }
        Value::UserData(u) if u.is::<LSharedTable>() => {
            if let Ok(s) = u.borrow::<LSharedTable>() {
                s.inner.marked.set(true);
            }
            Ok(Value::UserData(u))
        }
        Value::UserData(u) if u.is::<crate::runtime::instance_handle::LInstanceHandle>() => {
            crate::runtime::instance_handle::copy_handle(lua, &u)
        }
        Value::Function(_) | Value::Thread(_) => {
            Err(err(format!("{LOCATED}SharedTable cannot hold a {} value", v.type_name())))
        }
        other => Ok(other),
    }
}

fn read_value(lua: &Lua, v: &Value) -> mlua::Result<Value> {
    match v {
        Value::UserData(u) if u.is::<crate::runtime::instance_handle::LInstanceHandle>() => {
            crate::runtime::instance_handle::copy_handle(lua, u)
        }
        other => Ok(other.clone()),
    }
}

fn deep_clone_val(lua: &Lua, v: &Value, freeze: bool) -> mlua::Result<Value> {
    match v {
        Value::UserData(u) if u.is::<LSharedTable>() => {
            let inner = u.borrow::<LSharedTable>()?.inner.clone();
            let copied = copy_inner(lua, &inner, true, freeze)?;
            if let Ok(s) = copied.borrow::<LSharedTable>() {
                s.inner.marked.set(true);
            }
            Ok(Value::UserData(copied))
        }
        Value::UserData(u) if u.is::<crate::runtime::instance_handle::LInstanceHandle>() => {
            crate::runtime::instance_handle::copy_handle(lua, u)
        }
        other => Ok(other.clone()),
    }
}

fn set_entry(
    lua: &Lua,
    inner: &SharedInner,
    k: Value,
    v: Value,
    force_move_front: bool,
) -> mlua::Result<()> {
    let key = parse_key(&k)?;
    if inner.frozen.get() {
        return Err(err(format!("{LOCATED}attempt to modify a readonly table")));
    }
    let stored = if v.is_nil() { None } else { Some(store_value(lua, v)?) };
    let move_front = force_move_front || inner.marked.get();
    let mut entries = inner.entries.borrow_mut();
    match (key, stored) {
        (Key::Int(i), Some(val)) => {
            entries.ints.insert(i, val);
        }
        (Key::Int(i), None) => {
            entries.ints.remove(&i);
        }
        (Key::Str(s), Some(val)) => {
            entries.insert_str(&s, val, move_front);
        }
        (Key::Str(s), None) => {
            entries.remove_str(&s);
        }
    }
    Ok(())
}

fn get_entry(lua: &Lua, inner: &SharedInner, k: &Value) -> mlua::Result<Value> {
    let key = parse_key(k)?;
    let entries = inner.entries.borrow();
    let val = match key {
        Key::Int(i) => entries.get_int(i),
        Key::Str(s) => entries.get_str(&s),
    };
    match val {
        Some(v) => read_value(lua, v),
        None => Ok(Value::Nil),
    }
}

fn make_ud(lua: &Lua, inner: Rc<SharedInner>) -> mlua::Result<AnyUserData> {
    lua.create_userdata(LSharedTable { inner })
}

fn make_empty(lua: &Lua) -> mlua::Result<AnyUserData> {
    make_ud(
        lua,
        Rc::new(SharedInner {
            frozen: Cell::new(false),
            marked: Cell::new(false),
            entries: RefCell::new(Entries::default()),
        }),
    )
}

fn from_table(lua: &Lua, src: &Table) -> mlua::Result<AnyUserData> {
    let inner = Rc::new(SharedInner {
        frozen: Cell::new(false),
        marked: Cell::new(false),
        entries: RefCell::new(Entries::default()),
    });
    for pair in src.pairs::<Value, Value>() {
        let (k, v) = pair?;
        set_entry(lua, &inner, k, v, false)?;
    }
    make_ud(lua, inner)
}

fn copy_inner(lua: &Lua, src: &SharedInner, deep: bool, freeze: bool) -> mlua::Result<AnyUserData> {
    let new_entries = if deep {
        // Source of a deep copy is marked; top returned copy is unmarked.
        src.marked.set(true);
        let e = src.entries.borrow();
        let mut ints = std::collections::BTreeMap::new();
        for (&k, v) in &e.ints {
            ints.insert(k, deep_clone_val(lua, v, freeze)?);
        }
        let strs = match &e.strs {
            Some(root) => Some(str_deep_clone(lua, root, freeze)?),
            None => None,
        };
        Entries { ints, strs }
    } else {
        // Shallow copy shares Rc<StrNode> directly so Rc::strong_count > 1 triggers COW.
        src.entries.borrow().clone()
    };
    make_ud(
        lua,
        Rc::new(SharedInner {
            frozen: Cell::new(freeze),
            marked: Cell::new(false),
            entries: RefCell::new(new_entries),
        }),
    )
}

impl UserData for LSharedTable {
    fn add_fields<F: mlua::UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "SharedTable");
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // Snapshot in Roblox's exact iteration order: integer keys ascending, then string HAMT order.
        m.add_meta_method(MetaMethod::Iter, |lua, s, ()| {
            let snapshot: Vec<(Value, Value)> = {
                let entries = s.inner.entries.borrow();
                let mut out = Vec::with_capacity(entries.len());
                for (&k, v) in &entries.ints {
                    out.push((Value::Integer(k as mlua::Integer), read_value(lua, v)?));
                }
                if let Some(root) = &entries.strs {
                    let mut strs = Vec::new();
                    root.collect_iter(&mut strs);
                    for (k, v) in strs {
                        out.push((Value::String(lua.create_string(&*k)?), read_value(lua, &v)?));
                    }
                }
                out
            };
            let mut i = 0usize;
            let next = lua.create_function_mut(move |_, _: mlua::MultiValue| {
                let r = snapshot.get(i).cloned();
                i += 1;
                Ok(match r {
                    Some((k, v)) => (k, v),
                    None => (Value::Nil, Value::Nil),
                })
            })?;
            Ok((next, Value::Nil, Value::Nil))
        });
    }
}

/// The `SharedTable` global (dtmeta's constructor pass names, wraps and freezes it).
pub fn install(lua: &Lua, g: &Table) -> mlua::Result<()> {
    let st = lua.create_table()?;
    st.set(
        "new",
        lua.create_function(|lua, a: mlua::Variadic<Value>| match a.first() {
            None | Some(Value::Nil) => make_empty(lua),
            Some(Value::Table(t)) => from_table(lua, t),
            Some(other) => Err(err(format!(
                "{LOCATED}invalid argument #1 (table expected, got {})",
                type_name(other)
            ))),
        })?,
    )?;
    st.set(
        "clone",
        lua.create_function(|lua, (s, deep): (Value, Option<bool>)| {
            let inner = arg_shared(&s, 1)?;
            copy_inner(lua, &inner, deep.unwrap_or(false), false)
        })?,
    )?;
    st.set(
        "cloneAndFreeze",
        lua.create_function(|lua, (s, deep): (Value, Option<bool>)| {
            let inner = arg_shared(&s, 1)?;
            copy_inner(lua, &inner, deep.unwrap_or(false), true)
        })?,
    )?;
    st.set(
        "isFrozen",
        lua.create_function(|_, s: Value| Ok(arg_shared(&s, 1)?.frozen.get()))?,
    )?;
    st.set(
        "size",
        lua.create_function(|_, s: Value| Ok(arg_shared(&s, 1)?.entries.borrow().len() as i64))?,
    )?;
    st.set(
        "clear",
        lua.create_function(|_, s: Value| {
            let inner = arg_shared(&s, 1)?;
            if inner.frozen.get() {
                return Err(err(format!("{LOCATED}attempt to modify a readonly table")));
            }
            inner.entries.borrow_mut().clear();
            Ok(())
        })?,
    )?;
    st.set(
        "increment",
        lua.create_function(|lua, (s, k, d): (Value, Value, Value)| {
            let inner = arg_shared(&s, 1)?;
            let _ = parse_key(&k)?;
            let delta = match d {
                Value::Integer(i) => i as f64,
                Value::Number(n) => n,
                other => {
                    return Err(err(format!(
                        "{LOCATED}invalid argument #3 (number expected, got {})",
                        type_name(&other)
                    )))
                }
            };
            let old = match get_entry(lua, &inner, &k)? {
                Value::Nil => 0.0,
                Value::Integer(i) => i as f64,
                Value::Number(n) => n,
                other => {
                    return Err(err(format!(
                        "{LOCATED}SharedTable.increment: value is a {}, not a number",
                        type_name(&other)
                    )))
                }
            };
            set_entry(lua, &inner, k, Value::Number(old + delta), false)?;
            Ok(old)
        })?,
    )?;
    st.set(
        "update",
        lua.create_function(|lua, (s, k, f): (Value, Value, mlua::Function)| {
            let inner = arg_shared(&s, 1)?;
            let _ = parse_key(&k)?;
            if inner.frozen.get() {
                return Err(err(format!("{LOCATED}attempt to modify a readonly table")));
            }
            inner.marked.set(true);
            let old = get_entry(lua, &inner, &k)?;
            let new: Value = f.call(old)?;
            // `update` holds a snapshot during callback, so its write always moves a colliding key first.
            set_entry(lua, &inner, k, new, true)
        })?,
    )?;
    g.set("SharedTable", st)?;
    Ok(())
}

/// The type's metatable as Studio's: no `__namecall`, no `__tostring`
/// (Luau's default prints `SharedTable: 0x…`), locked.
pub fn seal(lua: &Lua) -> mlua::Result<()> {
    fn answer(lua: &Lua, r: mlua::Result<Value>) -> mlua::Result<mlua::MultiValue> {
        Ok(match r {
            Ok(v) => mlua::MultiValue::from_vec(vec![Value::Boolean(true), v]),
            Err(e) => {
                let msg = crate::dtmeta::studio_text(&e);
                mlua::MultiValue::from_vec(vec![Value::Boolean(false), Value::String(lua.create_string(msg)?)])
            }
        })
    }
    let index = lua.create_function(|lua, (s, k): (Value, Value)| {
        let r = arg_shared(&s, 1).and_then(|inner| get_entry(lua, &inner, &k));
        answer(lua, r)
    })?;
    let newindex = lua.create_function(|lua, (s, k, v): (Value, Value, Value)| {
        let r = arg_shared(&s, 1)
            .and_then(|inner| set_entry(lua, &inner, k, v, false))
            .map(|_| Value::Nil);
        answer(lua, r)
    })?;
    let index = crate::cmeta::wrap(lua, index, true)?;
    let newindex = crate::cmeta::wrap(lua, newindex, true)?;
    let ud = make_empty(lua)?;
    unsafe {
        lua.exec_raw::<()>((ud, index, newindex), |l| {
            use mlua::ffi;
            if ffi::lua_getmetatable(l, 1) != 0 {
                ffi::lua_pushstring(l, c"__index".as_ptr());
                ffi::lua_pushvalue(l, 2);
                ffi::lua_rawset(l, -3);
                ffi::lua_pushstring(l, c"__newindex".as_ptr());
                ffi::lua_pushvalue(l, 3);
                ffi::lua_rawset(l, -3);
                for k in [c"__namecall", c"__tostring", c"__eq", c"__len"] {
                    ffi::lua_pushstring(l, k.as_ptr());
                    ffi::lua_pushnil(l);
                    ffi::lua_rawset(l, -3);
                }
                ffi::lua_pushstring(l, c"__metatable".as_ptr());
                ffi::lua_pushstring(l, c"The metatable is locked".as_ptr());
                ffi::lua_rawset(l, -3);
            }
            ffi::lua_settop(l, 0);
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::{RunMode, Runtime};
    use rustudio_core::doc::Document;
    use rustudio_core::log::Level;

    fn run(src: &str) -> Vec<(Level, String)> {
        let rt = Runtime::new().unwrap();
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let s = d.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src.to_string()),
        );
        rt.enter(crate::runtime::World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.dispatch();
        rt.leave().output
    }

    #[test]
    fn shared_table_basics_and_freeze() {
        let out = run(r#"
local st = SharedTable.new({ a = 1, b = { x = 2 } })
assert(typeof(st) == "SharedTable")
assert(tostring(st):sub(1, 15) == "SharedTable: 0x")
assert(st.a == 1 and st.b.x == 2 and SharedTable.size(st) == 2)
assert(SharedTable.increment(st, "a", 4) == 1 and st.a == 5)
SharedTable.update(st, "a", function(v) return v * 2 end)
assert(st.a == 10)
local f = SharedTable.cloneAndFreeze(st, true)
assert(SharedTable.isFrozen(f) and SharedTable.isFrozen(f.b))
local ok = pcall(function() f.a = 99 end)
assert(not ok)
local keys = {}
for k, v in st do keys[k] = v end
assert(keys.a == 10 and keys.b.x == 2)
SharedTable.clear(st)
assert(SharedTable.size(st) == 0)
print("OK")
"#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("OK")), "{out:?}");
    }
}
