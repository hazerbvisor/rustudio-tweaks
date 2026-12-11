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
//!
//! A side's Luau VM and every Actor's VM (runtime/actor_vm.rs) share its
//! SharedTables: the contents are owned, thread-safe values behind a mutex
//! (no Luau value crosses a VM), each VM has one userdata per table (a weak
//! cache), and the SharedTableRegistry is one per side (`Realm`).
//! `SharedTable.increment` and `update` are atomic across VMs: `update`
//! calls its function again when another VM wrote the table meanwhile.
//!
//! Estimated (no Studio row): functions, threads and coroutines are refused as
//! values; a plain table stored in a SharedTable becomes a SharedTable.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use mlua::{AnyUserData, Lua, MetaMethod, Table, UserData, UserDataMethods, Value};

use crate::cmeta::LOCATED;
use crate::runtime::{export, import, Xfer};

#[path = "shared_origin.rs"]
mod origin;
pub(crate) use origin::prune as prune_originals;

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

fn readonly() -> mlua::Error {
    err(format!("{LOCATED}attempt to modify a readonly table"))
}

#[inline]
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A stored value: owned data any VM rebuilds, a nested SharedTable, or a
/// userdata / buffer that keeps its identity in the VM that stored it.
#[derive(Clone)]
enum Elem {
    Plain(Xfer),
    Child(Arc<Shared>),
    Origin(origin::Origin),
}

#[derive(Clone)]
enum Key {
    Int(u32),
    Str(Arc<[u8]>),
}

/// FNV-1a HAMT node for string keys (5 bits per level from LSB; entries before subnodes).
#[derive(Clone, Default)]
struct StrNode {
    entry_slots: u32,
    node_slots: u32,
    entries: Vec<(Arc<[u8]>, Elem)>,
    nodes: Vec<Arc<StrNode>>,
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
    fn get(&self, key: &[u8], bits: u64, level: u32) -> Option<&Elem> {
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

    fn collect_iter(&self, out: &mut Vec<(Arc<[u8]>, Elem)>) {
        // Entries come before subnodes in Roblox's string HAMT.
        for (k, v) in &self.entries {
            out.push((k.clone(), v.clone()));
        }
        for child in &self.nodes {
            child.collect_iter(out);
        }
    }

    fn len(&self) -> usize {
        self.entries.len() + self.nodes.iter().map(|c| c.len()).sum::<usize>()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.nodes.is_empty()
    }

    fn has_child(&self) -> bool {
        self.entries.iter().any(|(_, v)| matches!(v, Elem::Child(_))) || self.nodes.iter().any(|c| c.has_child())
    }
}

fn str_split(a: (Arc<[u8]>, u64, Elem), b: (Arc<[u8]>, u64, Elem), level: u32) -> Arc<StrNode> {
    let mut node = StrNode::default();
    let Some(sa) = str_slot(a.1, level) else {
        // Hash collision past the last level: newly added `b` goes first.
        node.entries.push((b.0, b.2));
        node.entries.push((a.0, a.2));
        return Arc::new(node);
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
    Arc::new(node)
}

fn str_insert(node_rc: &mut Arc<StrNode>, key: &[u8], bits: u64, value: Elem, level: u32, force_move_front: bool) {
    let shared = Arc::strong_count(node_rc) > 1 || force_move_front;
    let node = Arc::make_mut(node_rc);
    let Some(slot) = str_slot(bits, level) else {
        // Collision bucket past level 12.
        if let Some(at) = node.entries.iter().position(|(k, _)| k.as_ref() == key) {
            if shared {
                let (kept, _) = node.entries.remove(at);
                node.entries.insert(0, (kept, value));
            } else {
                node.entries[at].1 = value;
            }
            return;
        }
        node.entries.insert(0, (Arc::from(key), value));
        return;
    };
    let bit = 1u32 << slot;
    if node.entry_slots & bit != 0 {
        let at = below(node.entry_slots, bit);
        if node.entries[at].0.as_ref() == key {
            node.entries[at].1 = value;
            return;
        }
        let (kept_k, kept_v) = node.entries.remove(at);
        node.entry_slots &= !bit;
        let kept_bits = fnv1a(&kept_k);
        let child = str_split((kept_k, kept_bits, kept_v), (Arc::from(key), bits, value), level + 1);
        node.nodes.insert(below(node.node_slots, bit), child);
        node.node_slots |= bit;
        return;
    }
    if node.node_slots & bit != 0 {
        let at = below(node.node_slots, bit);
        return str_insert(&mut node.nodes[at], key, bits, value, level + 1, force_move_front);
    }
    let at = below(node.entry_slots, bit);
    node.entries.insert(at, (Arc::from(key), value));
    node.entry_slots |= bit;
}

fn str_remove(node_rc: &mut Arc<StrNode>, key: &[u8], bits: u64, level: u32) -> Option<Elem> {
    let node = Arc::make_mut(node_rc);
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
            let child = Arc::make_mut(&mut node.nodes[at]);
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

/// Deep copies of the nested SharedTables in `node` (by source id, so an
/// alias or a cycle copies once).
fn str_deep_clone(node_rc: &Arc<StrNode>, freeze: bool, copies: &mut HashMap<u64, Arc<Shared>>) -> Arc<StrNode> {
    if !node_rc.has_child() {
        return Arc::clone(node_rc);
    }
    Arc::new(StrNode {
        entry_slots: node_rc.entry_slots,
        node_slots: node_rc.node_slots,
        entries: node_rc.entries.iter().map(|(k, v)| (k.clone(), deep_clone_elem(v, freeze, copies))).collect(),
        nodes: node_rc.nodes.iter().map(|c| str_deep_clone(c, freeze, copies)).collect(),
    })
}

#[derive(Clone, Default)]
struct Entries {
    ints: BTreeMap<u32, Elem>,
    strs: Option<Arc<StrNode>>,
}

impl Entries {
    fn get(&self, key: &Key) -> Option<&Elem> {
        match key {
            Key::Int(i) => self.ints.get(i),
            Key::Str(s) => self.strs.as_ref()?.get(s, fnv1a(s), 0),
        }
    }

    fn set(&mut self, key: Key, v: Option<Elem>, move_front: bool) {
        match (key, v) {
            (Key::Int(i), Some(v)) => {
                self.ints.insert(i, v);
            }
            (Key::Int(i), None) => {
                self.ints.remove(&i);
            }
            (Key::Str(s), Some(v)) => {
                let root = self.strs.get_or_insert_with(|| Arc::new(StrNode::default()));
                str_insert(root, &s, fnv1a(&s), v, 0, move_front);
            }
            (Key::Str(s), None) => {
                if let Some(root) = self.strs.as_mut() {
                    str_remove(root, &s, fnv1a(&s), 0);
                    if root.is_empty() {
                        self.strs = None;
                    }
                }
            }
        }
    }

    fn len(&self) -> usize {
        self.ints.len() + self.strs.as_ref().map_or(0, |s| s.len())
    }
}

/// Ids for the per-VM userdata cache: unique for the process.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) struct Shared {
    id: u64,
    frozen: AtomicBool,
    marked: AtomicBool,
    /// Bumped on every write (`update` retries when it moved).
    revision: AtomicU64,
    entries: Mutex<Entries>,
}

impl Shared {
    fn new(entries: Entries, frozen: bool) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            frozen: AtomicBool::new(frozen),
            marked: AtomicBool::new(false),
            revision: AtomicU64::new(0),
            entries: Mutex::new(entries),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        // (A panic while holding it leaves whole entries behind.)
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mark(&self) {
        self.marked.store(true, Ordering::Relaxed);
    }

    fn frozen(&self) -> bool {
        self.frozen.load(Ordering::Acquire)
    }

    /// Writes `key` (a removal for None) under the lock.
    fn write(&self, entries: &mut Entries, key: Key, v: Option<Elem>, force_move_front: bool) -> mlua::Result<()> {
        if self.frozen() {
            return Err(readonly());
        }
        let move_front = force_move_front || self.marked.load(Ordering::Relaxed);
        entries.set(key, v, move_front);
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

#[derive(Clone)]
pub struct LSharedTable {
    inner: Arc<Shared>,
}

/// The side's SharedTableRegistry, shared by its Luau VM and its Actors'.
#[derive(Clone, Default)]
pub(crate) struct Realm(Arc<Mutex<HashMap<Vec<u8>, Arc<Shared>>>>);

impl Realm {
    fn lock(&self) -> MutexGuard<'_, HashMap<Vec<u8>, Arc<Shared>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn realm(lua: &Lua) -> Realm {
    lua.app_data_ref::<Realm>().map(|r| r.clone()).unwrap_or_default()
}

/// Marks a SharedTable (if `v` is one) so subsequent overwrites/increments
/// treat its collision buckets as shared (copy-on-write / move-to-front).
pub fn mark(v: &Value) {
    if let Some(s) = handle(v) {
        s.mark();
    }
}

/// The table behind a SharedTable value.
pub(crate) fn handle(v: &Value) -> Option<Arc<Shared>> {
    v.as_userdata()?.borrow::<LSharedTable>().ok().map(|s| s.inner.clone())
}

/// This VM's userdata for `inner` (one per table, so identity holds).
pub(crate) fn wrap(lua: &Lua, inner: Arc<Shared>) -> mlua::Result<AnyUserData> {
    let cache: Option<Table> = lua.named_registry_value("rs_shared_proxies")?;
    if let Some(ud) = cache.as_ref().map(|c| c.raw_get::<Option<AnyUserData>>(inner.id)).transpose()?.flatten() {
        return Ok(ud);
    }
    let id = inner.id;
    let ud = lua.create_userdata(LSharedTable { inner })?;
    if let Some(cache) = cache {
        cache.raw_set(id, ud.clone())?;
    }
    Ok(ud)
}

fn arg_shared(v: &Value, n: usize) -> mlua::Result<Arc<Shared>> {
    if let Some(s) = handle(v) {
        return Ok(s);
    }
    let what = if v.is_nil() { "missing" } else { "invalid" };
    let got = if v.is_nil() { String::new() } else { format!(", got {}", type_name(v)) };
    Err(err(format!("{LOCATED}{what} argument #{n} (SharedTable expected{got})")))
}

fn parse_key(k: &Value) -> mlua::Result<Key> {
    match k {
        Value::String(s) => Ok(Key::Str(Arc::from(&*s.as_bytes()))),
        Value::Integer(i) if *i >= 0 && (*i as u64) <= u32::MAX as u64 => Ok(Key::Int(*i as u32)),
        Value::Number(n) if n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64 && n.fract() == 0.0 => {
            Ok(Key::Int(*n as u32))
        }
        Value::Integer(i) => Ok(Key::Str(Arc::from(i.to_string().as_bytes()))),
        Value::Number(n) => Ok(Key::Str(Arc::from(n.to_string().as_bytes()))),
        other => Err(err(format!(
            "{LOCATED}invalid argument #2 (string or number expected, got {})",
            type_name(other)
        ))),
    }
}

/// A value as stored: tables become (marked) SharedTables, functions and
/// threads are refused.
fn store_value(lua: &Lua, v: Value) -> mlua::Result<Option<Elem>> {
    Ok(Some(match v {
        Value::Nil => return Ok(None),
        Value::Table(t) => {
            let inner = from_table(lua, &t)?;
            inner.mark();
            Elem::Child(inner)
        }
        Value::Function(_) | Value::Thread(_) => {
            return Err(err(format!("{LOCATED}SharedTable cannot hold a {} value", v.type_name())))
        }
        Value::UserData(u) => {
            if let Ok(s) = u.borrow::<LSharedTable>() {
                s.inner.mark();
                Elem::Child(s.inner.clone())
            } else if u.is::<crate::runtime::instance_handle::LInstanceHandle>() {
                Elem::Origin(origin::Origin::store(lua, crate::runtime::instance_handle::copy_handle(lua, &u)?))
            } else {
                Elem::Origin(origin::Origin::store(lua, Value::UserData(u)))
            }
        }
        Value::Buffer(_) => Elem::Origin(origin::Origin::store(lua, v)),
        other => match export(&other)? {
            Xfer::Nil => Elem::Origin(origin::Origin::store(lua, other)),
            x => Elem::Plain(x),
        },
    }))
}

/// A stored value as this VM reads it.
fn load(lua: &Lua, v: &Elem) -> mlua::Result<Value> {
    match v {
        Elem::Plain(Xfer::EnumItem(e)) => crate::ltypes::enum_value(lua, (**e).clone()),
        Elem::Plain(x) => import(lua, x, &Some),
        Elem::Child(inner) => Ok(Value::UserData(wrap(lua, inner.clone())?)),
        Elem::Origin(o) => match o.load(lua)? {
            // (A handle is copied on each read, as on each store.)
            Value::UserData(u) if u.is::<crate::runtime::instance_handle::LInstanceHandle>() => {
                crate::runtime::instance_handle::copy_handle(lua, &u)
            }
            other => Ok(other),
        },
    }
}

fn deep_clone_elem(v: &Elem, freeze: bool, copies: &mut HashMap<u64, Arc<Shared>>) -> Elem {
    match v {
        Elem::Child(inner) => Elem::Child(copy_inner(inner, true, freeze, copies)),
        other => other.clone(),
    }
}

fn set_entry(lua: &Lua, inner: &Shared, k: Value, v: Value, force_move_front: bool) -> mlua::Result<()> {
    let key = parse_key(&k)?;
    if inner.frozen() {
        return Err(readonly());
    }
    let stored = store_value(lua, v)?;
    let mut entries = inner.lock();
    inner.write(&mut entries, key, stored, force_move_front)
}

fn get_entry(lua: &Lua, inner: &Shared, k: &Value) -> mlua::Result<Value> {
    let key = parse_key(k)?;
    let v = inner.lock().get(&key).cloned();
    match v {
        Some(v) => load(lua, &v),
        None => Ok(Value::Nil),
    }
}

fn from_table(lua: &Lua, src: &Table) -> mlua::Result<Arc<Shared>> {
    let inner = Shared::new(Entries::default(), false);
    for pair in src.pairs::<Value, Value>() {
        let (k, v) = pair?;
        set_entry(lua, &inner, k, v, false)?;
    }
    Ok(inner)
}

fn copy_inner(src: &Arc<Shared>, deep: bool, freeze: bool, copies: &mut HashMap<u64, Arc<Shared>>) -> Arc<Shared> {
    if let Some(done) = copies.get(&src.id) {
        return done.clone();
    }
    // (The source's entries are copied out first: no two tables are locked
    // at once.)
    let snapshot = src.lock().clone();
    if !deep {
        // A shallow copy shares the Arc<StrNode>s, so Arc::strong_count > 1
        // triggers copy-on-write.
        return Shared::new(snapshot, freeze);
    }
    // Source of a deep copy is marked; top returned copy is unmarked.
    src.mark();
    let copy = Shared::new(Entries::default(), freeze);
    copies.insert(src.id, copy.clone());
    let entries = Entries {
        ints: snapshot.ints.iter().map(|(&k, v)| (k, deep_clone_elem(v, freeze, copies))).collect(),
        strs: snapshot.strs.as_ref().map(|root| str_deep_clone(root, freeze, copies)),
    };
    *copy.lock() = entries;
    // Nested copies are marked (they are held by another SharedTable).
    copy
}

fn deep_copy(src: &Arc<Shared>, deep: bool, freeze: bool) -> Arc<Shared> {
    let mut copies = HashMap::new();
    let copy = copy_inner(src, deep, freeze, &mut copies);
    for (_, nested) in copies {
        if !Arc::ptr_eq(&nested, &copy) {
            nested.mark();
        }
    }
    copy
}

impl UserData for LSharedTable {
    fn add_fields<F: mlua::UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "SharedTable");
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // Snapshot in Roblox's exact iteration order: integer keys ascending, then string HAMT order.
        m.add_meta_method(MetaMethod::Iter, |lua, s, ()| {
            let (ints, strs) = {
                let entries = s.inner.lock();
                let ints: Vec<(u32, Elem)> = entries.ints.iter().map(|(&k, v)| (k, v.clone())).collect();
                let mut strs = Vec::new();
                if let Some(root) = &entries.strs {
                    root.collect_iter(&mut strs);
                }
                (ints, strs)
            };
            let mut snapshot: Vec<(Value, Value)> = Vec::with_capacity(ints.len() + strs.len());
            for (k, v) in ints {
                snapshot.push((Value::Integer(k as mlua::Integer), load(lua, &v)?));
            }
            for (k, v) in strs {
                snapshot.push((Value::String(lua.create_string(&*k)?), load(lua, &v)?));
            }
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

/// The `SharedTable` global (dtmeta's constructor pass names, wraps and
/// freezes it), and the SharedTableRegistry's natives.
pub fn install(lua: &Lua, g: &Table) -> mlua::Result<()> {
    origin::install(lua);
    if lua.app_data_ref::<Realm>().is_none() {
        lua.set_app_data(Realm::default());
    }
    let cache = lua.create_table()?;
    let mt = lua.create_table()?;
    mt.raw_set("__mode", "v")?;
    cache.set_metatable(Some(mt))?;
    lua.set_named_registry_value("rs_shared_proxies", cache)?;
    g.set(
        "__rs_get_shared",
        lua.create_function(|lua, name: mlua::LuaString| {
            let inner = realm(lua)
                .lock()
                .entry(name.as_bytes().to_vec())
                .or_insert_with(|| Shared::new(Entries::default(), false))
                .clone();
            wrap(lua, inner)
        })?,
    )?;
    g.set(
        "__rs_set_shared",
        lua.create_function(|lua, (name, value): (mlua::LuaString, Value)| {
            let name = name.as_bytes().to_vec();
            if value.is_nil() {
                realm(lua).lock().remove(&name);
            } else {
                let inner = arg_shared(&value, 2)?;
                realm(lua).lock().insert(name, inner);
            }
            Ok(())
        })?,
    )?;
    let st = lua.create_table()?;
    st.set(
        "new",
        lua.create_function(|lua, a: mlua::Variadic<Value>| match a.first() {
            None | Some(Value::Nil) => wrap(lua, Shared::new(Entries::default(), false)),
            Some(Value::Table(t)) => wrap(lua, from_table(lua, t)?),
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
            wrap(lua, deep_copy(&inner, deep.unwrap_or(false), false))
        })?,
    )?;
    st.set(
        "cloneAndFreeze",
        lua.create_function(|lua, (s, deep): (Value, Option<bool>)| {
            let inner = arg_shared(&s, 1)?;
            wrap(lua, deep_copy(&inner, deep.unwrap_or(false), true))
        })?,
    )?;
    st.set("isFrozen", lua.create_function(|_, s: Value| Ok(arg_shared(&s, 1)?.frozen()))?)?;
    st.set("size", lua.create_function(|_, s: Value| Ok(arg_shared(&s, 1)?.lock().len() as i64))?)?;
    st.set(
        "clear",
        lua.create_function(|_, s: Value| {
            let inner = arg_shared(&s, 1)?;
            if inner.frozen() {
                return Err(readonly());
            }
            *inner.lock() = Entries::default();
            inner.revision.fetch_add(1, Ordering::Release);
            Ok(())
        })?,
    )?;
    st.set(
        "increment",
        lua.create_function(|lua, (s, k, d): (Value, Value, Value)| {
            let inner = arg_shared(&s, 1)?;
            let key = parse_key(&k)?;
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
            // (One lock: atomic across VMs.)
            let mut entries = inner.lock();
            let old = match entries.get(&key) {
                None => 0.0,
                Some(Elem::Plain(Xfer::Num(n))) => *n,
                Some(other) => {
                    let other = other.clone();
                    drop(entries);
                    return Err(err(format!(
                        "{LOCATED}SharedTable.increment: value is a {}, not a number",
                        type_name(&load(lua, &other)?)
                    )));
                }
            };
            inner.write(&mut entries, key, Some(Elem::Plain(Xfer::Num(old + delta))), false)?;
            Ok(old)
        })?,
    )?;
    st.set(
        "update",
        lua.create_function(|lua, (s, k, f): (Value, Value, mlua::Function)| {
            let inner = arg_shared(&s, 1)?;
            let key = parse_key(&k)?;
            if inner.frozen() {
                return Err(readonly());
            }
            inner.mark();
            loop {
                let (revision, old) = {
                    let entries = inner.lock();
                    (inner.revision.load(Ordering::Acquire), entries.get(&key).cloned())
                };
                let old = match old {
                    Some(v) => load(lua, &v)?,
                    None => Value::Nil,
                };
                let new: Value = f.call(old)?;
                let stored = store_value(lua, new)?;
                let mut entries = inner.lock();
                // Another VM wrote meanwhile: call `f` again on what it wrote.
                if inner.revision.load(Ordering::Acquire) != revision {
                    continue;
                }
                // `update` holds a snapshot during callback, so its write always moves a colliding key first.
                return inner.write(&mut entries, key, stored, true);
            }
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
    let ud = lua.create_userdata(LSharedTable { inner: Shared::new(Entries::default(), false) })?;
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

    /// A table nested in itself, or twice in one table, deep-copies once
    /// (the copy keeps the cycle and the alias), and the same table reads
    /// back as the same userdata.
    #[test]
    fn shared_table_deep_clone_keeps_cycles_and_identity() {
        let out = run(r#"
local st = SharedTable.new()
st.self = st
st.inner = SharedTable.new({ v = 3 })
st.alias = st.inner
assert(rawequal(st.self, st) and rawequal(st.inner, st.alias))
local c = SharedTable.clone(st, true)
assert(rawequal(c.self, c) and rawequal(c.inner, c.alias) and not rawequal(c.inner, st.inner))
assert(c.inner.v == 3)
print("OK")
"#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("OK")), "{out:?}");
    }
}
