//! Member routes: what answers `inst.Member` for a class, worked out once
//! per (class, member), as Studio's member descriptors are.
//!
//! Studio (Studio, static RE): Luau's `useratom` callback
//! gives every string that is a known member name a 16-bit atom (its index
//! in the global name table); the Instance `__index` / `__namecall`
//! take the key's atom, find the member's
//! descriptor in the class's table by atom (cached per call site), check
//! security, and call the descriptor's getter. Nothing is looked up by
//! string and nothing is allocated on that path.
//!
//! rustudio's members are answered by a chain of handlers (the engine
//! domains in src/domains, runtime_ext, then the generic reflected
//! property read) that each test the class and key. A `Route` records, per
//! (class, member), which of them can answer at all (their code names the
//! member, build.rs `member_claims`), the member's kind (`Disp`) and its
//! reflected property, so a read asks only those, with no string
//! interning, reflection walk or allocation.

use super::*;
use rustc_hash::FxHashMap;
use std::cell::{Cell, RefCell};
use std::sync::{LazyLock, Mutex, OnceLock};

/// Process-global interner for `sim_access::Deny` entries (replaces per-thread
/// `Box::leak` so repeated thread creation never leaks memory).
fn intern_deny(d: super::sim_access::Deny) -> &'static super::sim_access::Deny {
    static TABLE: OnceLock<Mutex<FxHashMap<(&'static str, &'static str), &'static super::sim_access::Deny>>> =
        OnceLock::new();
    let mut map = TABLE.get_or_init(|| Mutex::new(FxHashMap::default())).lock().unwrap();
    *map.entry((d.class, d.member)).or_insert_with(|| Box::leak(Box::new(d)))
}

// ------------------------------------------------------------- atoms

/// The global member-name table: every name of a reflected or API-dump
/// member, and every method / event the runtime itself implements.
struct Atoms {
    by_name: FxHashMap<Box<[u8]>, i16>,
    names: Vec<&'static str>,
}

static ATOMS: LazyLock<Atoms> = LazyLock::new(|| {
    let mut names: Vec<String> = Vec::new();
    let db = doc::db();
    for c in db.classes.values() {
        names.push(c.name.to_string());
        for p in c.properties.keys() {
            names.push(p.to_string());
        }
    }
    if let Some(api) = rustudio_core::api::get() {
        for (name, c) in &api.classes {
            names.push(name.clone());
            names.extend(c.members.keys().cloned());
        }
    }
    let dom_methods = domains::methods();
    let dom_lua_methods = domains::lua_methods();
    let dom_events = domains::events();
    let lists = METHODS
        .iter()
        .chain(LUA_METHODS)
        .chain(ext::METHODS)
        .chain(ext::LUA_METHODS)
        .chain(editable::METHODS)
        .chain(dom_methods)
        .chain(dom_lua_methods)
        .chain(dom_events);
    names.extend(lists.map(|(m, _)| m.to_string()));
    names.sort();
    names.dedup();
    let mut by_name = FxHashMap::default();
    let mut list = Vec::new();
    for (i, n) in names.into_iter().enumerate() {
        // Luau's atoms are int16; past that a name just has none (looked
        // up by its text instead).
        let Ok(a) = i16::try_from(i) else { break };
        let n: &'static str = ustr(&n).as_str();
        by_name.insert(n.as_bytes().into(), a);
        list.push(n);
    }
    Atoms { by_name, names: list }
});

/// Luau's `useratom`: called once per string (lazily, the first time its
/// atom is asked for) with the string's bytes.
unsafe extern "C-unwind" fn useratom(_l: *mut mlua::ffi::lua_State, s: *const std::ffi::c_char, len: usize) -> i16 {
    if s.is_null() || len >= 256 {
        return -1;
    }
    let b = unsafe { std::slice::from_raw_parts(s as *const u8, len) };
    ATOMS.by_name.get(b).copied().unwrap_or(-1)
}

/// Installs the atom callback on a new VM (before scripts make strings;
/// strings made earlier get their atom when it's first asked for).
pub(super) fn install_atoms(lua: &Lua) {
    LazyLock::force(&ATOMS);
    unsafe {
        let _ = lua.exec_raw::<()>((), |l| {
            (*mlua::ffi::lua_callbacks(l)).useratom = Some(useratom);
        });
    }
}

// ------------------------------------------------------------ routes

/// Members read before anything else (the class can't change them).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Special {
    None,
    Name,
    ClassName,
    Parent,
    /// A script's Enabled is the saved Disabled turned round (round 26).
    ScriptEnabled,
}

/// A reflected property: its canonical name (aliases resolved), interned
/// once, and its enum type.
#[derive(Clone, Copy)]
pub(super) struct PropInfo {
    pub canon: rbx_dom_weak::Ustr,
    pub enum_name: Option<&'static str>,
    pub enum_ustr: Option<rbx_dom_weak::Ustr>,
    /// `prop_hidden_from_scripts` for the instance's own class (a reflection
    /// lookup by name, once per route instead of on every read).
    pub hidden: bool,
}

/// Who answers a method call (`call_method`): the core runtime, the
/// extensions (runtime_ext / editable / domains' METHODS), and which
/// domains' `call` can (domains::call_claims bits).
#[derive(Clone, Copy)]
pub(super) struct MethodRoute {
    pub core: bool,
    pub extended: bool,
    pub domains: u16,
    /// Domains whose declaration a more derived core one shadows.
    pub shadowed: u16,
}

/// A reflected property as a write sees it.
#[derive(Clone, Copy)]
pub(super) struct SetInfo {
    pub canon: rbx_dom_weak::Ustr,
    /// The value type to convert to (and the enum's name); None: a type
    /// scripts can't assign.
    pub ty: Option<(VariantType, Option<&'static str>)>,
    pub read_only: bool,
    /// The runtime or a domain acts on a plain write of it (write_acts).
    pub acts: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Route {
    pub special: Special,
    pub disp: Disp,
    /// A capability rule covers this member on this class (security.rs
    /// `rule`): the gate runs, as Studio's check before the lookup.
    pub restricted: bool,
    /// A *Async method another domain may replace per VM (Cache.overrides).
    pub overridable: bool,
    pub method: MethodRoute,
    /// Engine domains whose prop_get can answer (domains::claims bits).
    pub domains: u16,
    /// runtime_ext's prop_get can answer.
    pub ext: bool,
    /// One of core prop_get's own computed members (Bone / Attachment /
    /// BasePart frames, BrickColor, velocities).
    pub core_special: bool,
    pub prop: Option<PropInfo>,
    /// Engine domains whose newindex can take a write (newindex_claims).
    pub ni_domains: u16,
    /// runtime_ext's newindex can take it.
    pub ni_ext: bool,
    /// newindex's own Attachment / BasePart frame members.
    pub set_attachment: bool,
    pub set_part: bool,
    pub set: Option<SetInfo>,
    /// A read no handler takes part in: the name, class name or parent, or
    /// a reflected property no domain / runtime_ext / core getter computes
    /// (answered from the stored value when there is one), no gate.
    pub plain: bool,
    /// A read that runs no handler (plain, or a method / event / callback
    /// member): nothing can have been fired, no signal flush after it.
    pub quiet: bool,
    /// Not a member at all for the class (no property, method, event, stub,
    /// handler or capitalised spelling): `inst.key` is the child named key.
    pub child_only: bool,
    /// The member writes Parent, runtime_ext doesn't take it and no gate
    /// applies (claiming domains are still asked first).
    pub plain_parent_write: bool,
    /// Inside a simulation callback (sim_access.rs): a write of this
    /// property, or a call of this method, is refused (Some: the member as
    /// the message names it).
    /// (A reference: Route is copied on every member access, so it stays
    /// small.)
    pub sim_write: Option<&'static super::sim_access::Deny>,
    pub sim_call: Option<&'static super::sim_access::Deny>,
}

fn compute(class: rbx_dom_weak::Ustr, key: &str) -> Route {
    // Every class is an Instance: one the reflection database and the API
    // dump don't list (a place from a newer Studio, an internal class) still
    // has IsA, FindFirstChild, … [Roblox docs: Instance].
    let known = rustudio_core::doc::db().classes.contains_key(class.as_str())
        || rustudio_core::api::get().is_some_and(|a| a.classes.contains_key(class.as_str()))
        || class.as_str() == "FeatureMatchingService";
    let hidden = prop_hidden_from_scripts(class.as_str(), key);
    let class = if known { class } else { ustr("Instance") };
    let c = class.as_str();
    let special = match key {
        "Name" => Special::Name,
        "name" if c != "Terrain" => Special::Name,
        "ClassName" | "className" => Special::ClassName,
        "Parent" | "parent" => Special::Parent,
        "Enabled" if matches!(c, "Script" | "LocalScript") => Special::ScriptEnabled,
        _ => Special::None,
    };
    let core_special = (c == "Bone" && matches!(key, "TransformedCFrame" | "TransformedWorldCFrame"))
        || (key == "Font" && crate::font_enum::has_font_view(c))
        || (doc::is_a(c, "Attachment")
            && matches!(
                key,
                "WorldCFrame" | "WorldPosition" | "WorldOrientation" | "Position" | "Orientation"
                    | "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis"
            ))
        || (doc::is_a(c, "BasePart")
            && matches!(
                key,
                "Position" | "Orientation" | "Rotation" | "BrickColor" | "AssemblyLinearVelocity" | "Velocity"
            ))
        || (doc::is_a(c, "GuiObject")
            && (matches!(key, "BackgroundColor" | "BorderColor")
                || (key == "TextColor" && matches!(c, "TextLabel" | "TextButton" | "TextBox"))));
    let prop = prop_desc(c, key).map(|(canon, dt, _)| PropInfo {
        canon: ustr(canon),
        enum_name: match &dt {
            DataType::Enum(e) => Some(ustr(e).as_str()),
            _ => None,
        },
        enum_ustr: match &dt {
            DataType::Enum(e) => Some(ustr(e)),
            _ => None,
        },
        hidden,
    });
    let set = prop_desc(c, key).map(|(canon, dt, read_only)| SetInfo {
        canon: ustr(canon),
        ty: match &dt {
            DataType::Value(t) => Some((*t, None)),
            DataType::Enum(e) => Some((VariantType::Enum, Some(ustr(e).as_str()))),
            _ => None,
        },
        read_only,
        acts: ext::write_acts(c, canon) || domains::write_acts(c, canon),
    });
    let mut domains_bits = domains::claims(c, key);
    let restricted = security::restricted_names().is_some_and(|n| n.contains(key)) && security::rule(c, key).is_some();
    // Exclude verified false-positive literal matches from build.rs member_claims
    // (plain reflected properties that no domain/ext `prop_get` or `newindex` answers).
    let plain_basepart_read = c != "Terrain" && doc::is_a(c, "BasePart")
        && matches!(
            key,
            "Anchored"
                | "Size"
                | "Color"
                | "Material"
                | "Transparency"
                | "CFrame"
                | "CanCollide"
                | "CanTouch"
                | "CanQuery"
                | "CastShadow"
                | "Reflectance"
                | "Locked"
        );
    let plain_gui_read = matches!(
        c,
        "Frame" | "TextLabel" | "TextButton" | "ImageLabel" | "ImageButton" | "ScrollingFrame" | "CanvasGroup"
    ) && (matches!(
        key,
        "Size"
            | "Position"
            | "Visible"
            | "BackgroundTransparency"
            | "BackgroundColor3"
            | "BorderSizePixel"
            | "LayoutOrder"
            | "ZIndex"
            | "AnchorPoint"
            | "Rotation"
            | "ClipsDescendants"
            | "Active"
    ) || (matches!(c, "TextLabel" | "TextButton")
        && matches!(key, "Text" | "TextColor3" | "TextTransparency" | "TextSize" | "TextScaled" | "TextWrapped")));
    if plain_basepart_read || plain_gui_read {
        domains_bits = 0;
    }
    let ext_claims = domains::ext_claims(c, key) && !plain_basepart_read && !plain_gui_read;
    let d = disp(class, key);
    let plain = match special {
        Special::Name | Special::ClassName | Special::Parent => true,
        Special::ScriptEnabled => false,
        Special::None => {
            matches!(d, Disp::Other)
                && domains_bits == 0
                && !ext_claims
                && !core_special
                && prop.is_some_and(|p| !matches!(p.canon.as_str(), "OnInvoke" | "OnServerInvoke" | "OnClientInvoke"))
        }
    };
    let quiet = plain
        || (special == Special::None && !matches!(d, Disp::Other))
        // (a child lookup, or the member error)
        || (special == Special::None && domains_bits == 0 && !ext_claims && !core_special && prop.is_none());
    let mut ni_domains = domains::newindex_claims(c, key);
    // Exclude verified false-positive literal matches for newindex claims:
    // BasePart CFrame/Size(non-TrussPart)/Anchored/Transparency/Color/Material and plain GuiObject writes.
    if (key == "CFrame" && c != "Terrain" && doc::is_a(c, "BasePart"))
        || (plain_basepart_read && !(c == "TrussPart" && key == "Size"))
        || plain_gui_read
    {
        ni_domains = 0;
    } else if key == "Name" && c != "Terrain" {
        // Clear services bit (index 9 in NEWINDEXES) which only excludes Name on Lighting.
        ni_domains &= !(1 << 9);
    }
    let ni_ext = domains::ext_newindex_claims(c, key) && !plain_gui_read;
    let mname = match d {
        Disp::Method(m, _) => m,
        _ => key,
    };
    let sim_write = match special {
        Special::Name => super::sim_access::deny_write(c, "Name"),
        Special::Parent => super::sim_access::deny_write(c, "Parent"),
        _ => super::sim_access::deny_write(c, key),
    }
    .map(intern_deny);
    let sim_call = match d {
        Disp::Method(m, _) | Disp::LuaMethod(m, _) => super::sim_access::deny_call(c, m),
        _ => None,
    }
    .map(intern_deny);
    Route {
        special,
        disp: d,
        restricted,
        overridable: mname.ends_with("Async"),
        method: method_route(class, mname),
        domains: domains_bits,
        ext: ext_claims,
        core_special,
        prop,
        ni_domains,
        ni_ext,
        set_attachment: doc::is_a(c, "Attachment")
            && matches!(
                key,
                "CFrame" | "WorldCFrame" | "WorldPosition" | "WorldOrientation" | "Position"
                    | "Orientation" | "Rotation" | "WorldRotation"
                    | "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis"
            ),
        set_part: doc::is_a(c, "BasePart")
            && matches!(key, "Position" | "Orientation" | "Rotation" | "BrickColor" | "brickColor" | "AssemblyLinearVelocity" | "Velocity"),
        set,
        // (a script-hidden property may yield to a child: the full path)
        plain: plain && !restricted && !prop_hidden_from_scripts(c, key),
        child_only: special == Special::None
            && matches!(d, Disp::Other)
            && domains_bits == 0
            && !ext_claims
            && !core_special
            && prop.is_none()
            && !restricted
            && crate::runtime::stubs::lookup(c, key).is_none()
            && !capitalized(key).is_some_and(|k| real_member(c, &k)),
        quiet: quiet && !restricted,
        plain_parent_write: special == Special::Parent && !ni_ext && !restricted,
        sim_write,
        sim_call,
    }
}

/// The route of the method `name` of `class`.
pub(super) fn method_route(class: rbx_dom_weak::Ustr, name: &str) -> MethodRoute {
    let (core, extended) = method_owner(class, name);
    let core_base = core
        .then(|| METHODS.iter().find(|(m, b)| *m == name && doc::is_a(class.as_str(), b)).map(|(_, b)| *b))
        .flatten();
    let (mut domains, shadowed) = domains::call_claims_shadow(class.as_str(), name, core, core_base);
    // services::call only handles FindFirstChildOfClass on DataModel and
    // GetPropertyChangedSignal on IntConstrainedValue / DoubleConstrainedValue.
    let c = class.as_str();
    if name == "FindFirstChildOfClass" && c != "DataModel" {
        domains &= !(1 << 9);
    } else if name == "GetPropertyChangedSignal" && !matches!(c, "IntConstrainedValue" | "DoubleConstrainedValue") {
        domains &= !(1 << 9);
    }
    MethodRoute { core, extended, domains, shadowed }
}

const ROUTE_SLOTS: usize = 128;
const ISA_SLOTS: usize = 64;
const TRAVERSAL_SLOTS: usize = 64;

/// Lightweight Copy handle to a cached `Route` owned by the thread-local route maps
/// (zero `Rc` refcount traffic, zero `Box::leak`, freed cleanly on thread exit).
#[derive(Clone, Copy)]
pub(super) struct RouteRef(*const Route);

impl std::ops::Deref for RouteRef {
    type Target = Route;
    #[inline(always)]
    fn deref(&self) -> &Route {
        // SAFETY: points into a `Box<Route>` owned by this thread's TLS `BY_ATOM` / `BY_NAME`,
        // which never removes entries while the thread is alive.
        unsafe { &*self.0 }
    }
}

thread_local! {
    static RECENT: [Cell<(usize, i32, *const Route)>; ROUTE_SLOTS] = const { [const { Cell::new((0, -1, std::ptr::null())) }; ROUTE_SLOTS] };
    static BY_ATOM: RefCell<FxHashMap<(usize, i32), Box<Route>>> = RefCell::new(FxHashMap::default());
    static BY_NAME: RefCell<FxHashMap<usize, FxHashMap<Box<str>, Box<Route>>>> = RefCell::new(FxHashMap::default());
    static ISA: RefCell<FxHashMap<(usize, i32), bool>> = RefCell::new(FxHashMap::default());
    static ISA_RECENT: [Cell<(usize, i32, bool)>; ISA_SLOTS] = const { [const { Cell::new((0, -1, false)) }; ISA_SLOTS] };
    static TRAVERSAL_ROUTES: RefCell<FxHashMap<rbx_dom_weak::Ustr, TraversalRoutes>> =
        RefCell::new(FxHashMap::default());
    static TRAVERSAL_RECENT: [Cell<(usize, TraversalRoutes)>; TRAVERSAL_SLOTS] =
        const { [const { Cell::new((0, TraversalRoutes::EMPTY)) }; TRAVERSAL_SLOTS] };
}
/// Class arguments use the same VM atoms as members. Keep the result by
/// interned class and atom in a 64-slot direct-mapped cache so mixed-class
/// Workspace walks stay out of `RefCell<FxHashMap>`.
pub(super) fn is_a(class: rbx_dom_weak::Ustr, base: &str, base_atom: i32) -> bool {
    if base_atom < 0 {
        return doc::is_a(class.as_str(), base);
    }
    let cid = class.as_str().as_ptr() as usize;
    let slot = ((cid >> 4) ^ (base_atom as usize).wrapping_mul(0x9E37)) & (ISA_SLOTS - 1);
    if let Some(hit) = ISA_RECENT.with(|cache| {
        let (k, a, v) = cache[slot].get();
        (k == cid && a == base_atom).then_some(v)
    }) {
        return hit;
    }
    let result = ISA.with(|cache| {
        *cache.borrow_mut().entry((cid, base_atom)).or_insert_with(|| doc::is_a(class.as_str(), base))
    });
    ISA_RECENT.with(|cache| cache[slot].set((cid, base_atom, result)));
    result
}

#[derive(Clone, Copy)]
struct TraversalRoutes {
    is_a: bool,
    get_children: bool,
    find_first_child: bool,
    class_name: bool,
}

impl TraversalRoutes {
    const EMPTY: Self = Self { is_a: false, get_children: false, find_first_child: false, class_name: false };
}

/// Cache the core traversal route decisions together in a 64-slot direct-mapped
/// table so mixed-class recursive walks don't thrash a 1-entry cache.
fn traversal_routes(class: rbx_dom_weak::Ustr) -> TraversalRoutes {
    let cid = class.as_str().as_ptr() as usize;
    let slot = (cid >> 4) & (TRAVERSAL_SLOTS - 1);
    if let Some(hit) = TRAVERSAL_RECENT.with(|cache| {
        let (k, v) = cache[slot].get();
        (k == cid).then_some(v)
    }) {
        return hit;
    }
    let flags = TRAVERSAL_ROUTES.with(|cache| {
        *cache.borrow_mut().entry(class).or_insert_with(|| {
            let core = |name: &str| {
                let atom = ATOMS.by_name.get(name.as_bytes()).copied().unwrap_or(-1);
                let rt = route(class, name, i32::from(atom));
                matches!(rt.disp, Disp::Method(method, _) if method == name)
                    && rt.method.core
                    && rt.method.domains == 0
                    && !rt.restricted
                    && !rt.overridable
            };
            let class_name = {
                let atom = ATOMS.by_name.get(b"ClassName".as_slice()).copied().unwrap_or(-1);
                let rt = route(class, "ClassName", i32::from(atom));
                !rt.restricted && rt.plain && matches!(rt.special, Special::ClassName) && is_instance_class(class)
            };
            TraversalRoutes {
                is_a: core("IsA"),
                get_children: core("GetChildren"),
                find_first_child: core("FindFirstChild"),
                class_name,
            }
        })
    });
    TRAVERSAL_RECENT.with(|cache| cache[slot].set((cid, flags)));
    flags
}

/// Whether `class`'s FindFirstChild is the core one (no domain, override
/// or gate): what the Lua WaitForChild's first lookup reaches.
pub(super) fn find_first_child_core(class: rbx_dom_weak::Ustr) -> bool {
    traversal_routes(class).find_first_child
}

/// The route for `class.key`; `atom` is the key's Luau atom (or negative:
/// none, looked up by its text).
#[inline]
pub(super) fn route(class: rbx_dom_weak::Ustr, key: &str, atom: i32) -> RouteRef {
    let cid = class.as_str().as_ptr() as usize;
    if atom >= 0 {
        let slot = ((cid >> 4) ^ (atom as usize).wrapping_mul(0x9E37)) & (ROUTE_SLOTS - 1);
        let hit = RECENT.with(|c| {
            let (k, a, ptr) = c[slot].get();
            if k == cid && a == atom && !ptr.is_null() {
                Some(RouteRef(ptr))
            } else {
                None
            }
        });
        if let Some(r) = hit {
            return r;
        }
        let ptr: *const Route = BY_ATOM.with(|m| {
            let mut map = m.borrow_mut();
            let boxed = map.entry((cid, atom)).or_insert_with(|| Box::new(compute(class, key)));
            &**boxed as *const Route
        });
        RECENT.with(|c| c[slot].set((cid, atom, ptr)));
        return RouteRef(ptr);
    }
    let ptr: *const Route = BY_NAME.with(|m| {
        let mut outer = m.borrow_mut();
        let inner = outer.entry(cid).or_default();
        if let Some(boxed) = inner.get(key) {
            return &**boxed as *const Route;
        }
        let boxed = Box::new(compute(class, key));
        let p = &*boxed as *const Route;
        inner.insert(key.into(), boxed);
        p
    });
    RouteRef(ptr)
}

/// Returns the LInst and LObj metatables for the fast paths (instances are
/// inline tagged Luau userdata `INST_TAG` / `OBJ_TAG`, so no layout probe is needed).
fn probe_layout(lua: &Lua) -> Option<[Value; 2]> {
    use mlua::ffi;
    let mut mts = Vec::with_capacity(2);
    for tag in [crate::ltypes::INST_TAG, crate::ltypes::OBJ_TAG] {
        let mt = unsafe {
            lua.exec_raw::<Value>((), |l| {
                ffi::lua_getuserdatametatable(l, tag);
            })
            .ok()?
        };
        if !matches!(mt, Value::Table(_)) {
            return None;
        }
        mts.push(mt);
    }
    let b = mts.pop()?;
    let a = mts.pop()?;
    Some([a, b])
}

thread_local! {
    static PROBE: std::cell::Cell<Option<(u64, Ref, rbx_dom_weak::Ustr)>> = const { std::cell::Cell::new(None) };
}

/// The Instance `__index` fast path (cmeta `Fast`) and its data: the
/// LInst / LObj metatables and a registry slot for handing results back.
/// None (the full path only) when the userdata layout didn't match.
pub(super) fn fast_index_fn(lua: &Lua) -> Option<(crate::cmeta::Fast, [Value; 4])> {
    if std::env::var_os("RUSTUDIO_NO_FAST_INDEX").is_some() {
        return None;
    }
    let [a, b] = probe_layout(lua)?;
    // A registry slot mlua owns (its registry accessors take no protected
    // call), for moving values between mlua and the calling thread's
    // stack. Kept for the VM's life.
    let key: &'static mut mlua::RegistryKey = Box::leak(Box::new(lua.create_registry_value(true).ok()?));
    let slot = Value::LightUserData(mlua::LightUserData(key as *mut mlua::RegistryKey as *mut std::ffi::c_void));
    // The instance cache's weak table: cached Instance userdata pushed
    // straight from it.
    let weak = lua.app_data_ref::<Cache>().and_then(|c| c.weak.clone()).map(Value::Table).unwrap_or(Value::Nil);
    Some((fast_index as crate::cmeta::Fast, [a, b, slot, weak]))
}

/// The registry slot in upvalue `up` (see `fast_index_fn`). (A pointer:
/// a nested call uses the same slot, each use complete before Lua runs.)
unsafe fn slot_key(l: *mut mlua::ffi::lua_State, up: std::ffi::c_int) -> *mut mlua::RegistryKey {
    unsafe { mlua::ffi::lua_touserdata(l, mlua::ffi::lua_upvalueindex(up)) as *mut mlua::RegistryKey }
}

/// Pushes `v` onto `l`: plain values directly, the rest through the
/// registry slot (mlua puts values on its own current stack).
unsafe fn push_value(lua: &Lua, l: *mut mlua::ffi::lua_State, key: *mut mlua::RegistryKey, v: Value) -> bool {
    use mlua::ffi;
    unsafe {
        let key = &mut *key;
        match v {
            Value::Nil => ffi::lua_pushnil(l),
            Value::Boolean(b) => ffi::lua_pushboolean(l, b as _),
            Value::Integer(i) => ffi::lua_pushnumber(l, i as f64),
            Value::Number(n) => ffi::lua_pushnumber(l, n),
            Value::Vector(v) => ffi::lua_pushvector(l, v.x(), v.y(), v.z()),
            other => {
                if lua.replace_registry_value(key, other).is_err() {
                    return false;
                }
                let id = key.id() as _;
                ffi::lua_rawgeti(l, ffi::LUA_REGISTRYINDEX, id);
                ffi::lua_pushboolean(l, 1);
                ffi::lua_rawseti(l, ffi::LUA_REGISTRYINDEX, id);
            }
        }
        true
    }
}

/// Pushes a fast read's answer: an instance from the cache's weak table
/// (upvalue `weak`) when it is there, else through `inst_value`.
unsafe fn push_fv(
    lua: &Lua,
    l: *mut mlua::ffi::lua_State,
    key: *mut mlua::RegistryKey,
    weak: std::ffi::c_int,
    v: Fv,
) -> mlua::Result<bool> {
    use mlua::ffi;
    unsafe {
        match v {
            Fv::V(v) => Ok(push_value(lua, l, key, v)),
            Fv::Str(t) => {
                ffi::lua_pushlstring(l, t.as_ptr() as *const _, t.len());
                Ok(true)
            }
            Fv::Bytes(b) => {
                ffi::lua_pushlstring(l, b.as_ptr() as *const _, b.len());
                Ok(true)
            }
            Fv::Static(t) => {
                ffi::lua_pushlstring(l, t.as_ptr() as *const _, t.len());
                Ok(true)
            }
            Fv::CFrame(x) => {
                ffi::luaL_checkstack(l, 3, std::ptr::null());
                if crate::ltypes::cframe_ready(l) {
                    crate::ltypes::cframe_push(l, x);
                    return Ok(true);
                }
                let v = crate::ltypes::LCFrame(x).into_lua(lua)?;
                Ok(push_value(lua, l, key, v))
            }
            Fv::Insts(refs) => push_instances(lua, l, key, weak, &refs),
            Fv::OneChild(r) => push_instances(lua, l, key, weak, &[r]),
            Fv::NoChildren => {
                // The caller can mutate the result, even when it is empty.
                ffi::lua_createtable(l, 0, 0);
                Ok(true)
            }
            Fv::Inst(r) if r.is_none() => {
                ffi::lua_pushnil(l);
                Ok(true)
            }
            Fv::Inst(r) => {
                if ffi::lua_type(l, ffi::lua_upvalueindex(weak)) == ffi::LUA_TTABLE {
                    if let Some(slot) = cached_inst_slot(lua, r) {
                        if ffi::lua_rawgeti(l, ffi::lua_upvalueindex(weak), slot as _) == ffi::LUA_TUSERDATA {
                            return Ok(true);
                        }
                        ffi::lua_settop(l, -2);
                    }
                }
                let v = inst_value(lua, r)?;
                Ok(push_value(lua, l, key, v))
            }
        }
    }
}

unsafe fn push_instances(
    lua: &Lua,
    l: *mut mlua::ffi::lua_State,
    key: *mut mlua::RegistryKey,
    weak: std::ffi::c_int,
    refs: &[Ref],
) -> mlua::Result<bool> {
    use mlua::ffi;
    unsafe {
        ffi::lua_createtable(l, refs.len() as _, 0);
        ffi::luaL_checkstack(l, 4, std::ptr::null());
        let weak_table = ffi::lua_upvalueindex(weak);
        // A restricted child needs the normal access error from inst_value.
        // For the usual unrestricted array, check the whole list together.
        let has_cache = ffi::lua_type(l, weak_table) == ffi::LUA_TTABLE
            && !domains::assets_cloud::scene::any_access_blocked(lua, refs);
        // Every child's slot under one borrow of the cache, using a stack
        // buffer for small child lists (<= 16) to avoid heap allocations.
        let mut stack_slots = [0i64; 16];
        let mut heap_slots = Vec::new();
        let slots: &[i64] = if has_cache {
            let mut c = cache(lua)?;
            if refs.len() <= stack_slots.len() {
                for (slot, &r) in stack_slots.iter_mut().zip(refs.iter()) {
                    *slot = c.instance_slot(r);
                }
                &stack_slots[..refs.len()]
            } else {
                heap_slots.reserve(refs.len());
                heap_slots.extend(refs.iter().map(|&r| c.instance_slot(r)));
                &heap_slots
            }
        } else {
            &[]
        };
        let mut fresh: Vec<Ref> = Vec::new();
        // Lazily borrow World at most once across all weak-table misses in
        // this list so cold scans don't re-borrow World per child.
        let mut world_ref: Option<mlua::AppDataRef<'_, World>> = None;
        let mut world_checked = false;
        let mut ok = true;
        for (i, &r) in refs.iter().enumerate() {
            if has_cache {
                let id = slots[i] as _;
                if ffi::lua_rawgeti(l, weak_table, id) == ffi::LUA_TUSERDATA {
                    ffi::lua_rawseti(l, -2, (i + 1) as _);
                    continue;
                }
                ffi::lua_pop(l, 1);
                if !world_checked {
                    world_checked = true;
                    world_ref = lua.app_data_ref::<World>();
                }
                let class = world_ref
                    .as_ref()
                    .and_then(|w| w.doc.as_ref().and_then(|d| d.class_any(r)))
                    .unwrap_or_default();
                // Create the same userdata as inst_value on the caller's
                // stack and update the weak table and orphan collector.
                let pushed = if !class.is_empty() && !is_instance_class(class) {
                    lua.push_userdata_unref(l, LObj(r, class))
                } else {
                    lua.push_userdata_unref(l, LInst(r, class))
                };
                let pushed = match pushed {
                    Ok(p) => p,
                    Err(e) => {
                        drop(world_ref);
                        if !fresh.is_empty() {
                            cache(lua)?.fresh.extend(fresh);
                        }
                        return Err(e);
                    }
                };
                if pushed {
                    fresh.push(r);
                    ffi::lua_pushvalue(l, -1);
                    ffi::lua_rawseti(l, weak_table, id);
                    ffi::lua_rawseti(l, -2, (i + 1) as _);
                    continue;
                }
            }
            drop(world_ref.take());
            world_checked = false;
            if !fresh.is_empty() {
                // (inst_value records its own wrapper: keep the order)
                cache(lua)?.fresh.extend(fresh.drain(..));
            }
            if !push_value(lua, l, key, inst_value(lua, r)?) {
                ok = false;
                break;
            }
            ffi::lua_rawseti(l, -2, (i + 1) as _);
        }
        drop(world_ref);
        if !fresh.is_empty() {
            cache(lua)?.fresh.extend(fresh);
        }
        Ok(ok)
    }
}

/// Studio's Instance `__index`:
/// the C function goes straight to the member by the key's atom. Here:
/// the routed `index_entry` called directly from the C `__index`, without
/// the protected call into an mlua function, its argument conversion and
/// result tables; the value comes back through the registry slot (upvalue
/// 9). Same gates, handlers, signal flush and failures as the full path,
/// which still answers keys with no atom, scripts' own userdata
/// (`newproxy`), and runs with per-call diagnostics on.
/// Pushes a cached Instance userdata from the weak table upvalue `weak_upv` directly
/// without taking `ReentrantMutex` or allocating a `Value`. Returns `true` on hit.
#[inline]
unsafe fn push_cached_inst_direct(
    l: *mut mlua::ffi::lua_State,
    weak_upv: std::ffi::c_int,
    r: Ref,
) -> bool {
    use mlua::ffi;
    if r.is_none() {
        unsafe { ffi::lua_pushnil(l) };
        return true;
    }
    let lua = unsafe { Lua::get_or_init_from_ptr(l) };
    if domains::assets_cloud::scene::access_blocked(lua, r) {
        return false;
    }
    let slot = unsafe { Lua::rs_fast_app_ref::<SLOT_CACHE, Cache, _>(l, |c| c.slots.get(&r).copied()).flatten() };
    if let Some(slot) = slot {
        unsafe {
            if ffi::lua_rawgeti(l, ffi::lua_upvalueindex(weak_upv), slot as _) == ffi::LUA_TUSERDATA {
                return true;
            }
            ffi::lua_settop(l, -2);
        }
    }
    false
}

/// Pushes a `Variant` directly onto `l` with zero cloning and zero mlua boxing.
/// Returns `true` if handled directly, `false` to fall back to `variant_to_lua`.
#[inline]
unsafe fn push_variant_direct(
    l: *mut mlua::ffi::lua_State,
    weak_upv: std::ffi::c_int,
    v: &Variant,
    enum_ustr: Option<rbx_dom_weak::Ustr>,
) -> bool {
    use crate::ltypes::*;
    use mlua::ffi;
    unsafe {
        match v {
            Variant::Float32(x) => {
                ffi::lua_pushnumber(l, *x as f64);
                true
            }
            Variant::Float64(x) => {
                ffi::lua_pushnumber(l, *x);
                true
            }
            Variant::Int32(x) => {
                ffi::lua_pushnumber(l, *x as f64);
                true
            }
            Variant::Int64(x) => {
                ffi::lua_pushnumber(l, *x as f64);
                true
            }
            Variant::Bool(b) => {
                ffi::lua_pushboolean(l, *b as _);
                true
            }
            Variant::String(s) => {
                ffi::lua_pushlstring(l, s.as_ptr() as *const _, s.len());
                true
            }
            Variant::Vector3(v) => {
                ffi::lua_pushvector(l, v.x, v.y, v.z);
                true
            }
            Variant::CFrame(cf) => {
                cframe_push(l, Xform::from_cframe(cf));
                true
            }
            Variant::Color3(c) => {
                color3_push(l, LColor3([c.r, c.g, c.b]));
                true
            }
            Variant::Color3uint8(c) => {
                color3_push(l, LColor3([f32::from(c.r) / 255.0, f32::from(c.g) / 255.0, f32::from(c.b) / 255.0]));
                true
            }
            Variant::Vector2(v) => {
                vector2_push(l, LVector2(glam::Vec2::new(v.x, v.y)));
                true
            }
            Variant::UDim(u) => {
                udim_push(l, LUDim { scale: u.scale, offset: u.offset });
                true
            }
            Variant::UDim2(u) => {
                udim2_push(
                    l,
                    LUDim2 {
                        x: LUDim { scale: u.x.scale, offset: u.x.offset },
                        y: LUDim { scale: u.y.scale, offset: u.y.offset },
                    },
                );
                true
            }
            Variant::BrickColor(b) => {
                brickcolor_push(l, LBrickColor(*b));
                true
            }
            Variant::Rect(rc) => {
                rect_push(
                    l,
                    LRect {
                        min: glam::Vec2::new(rc.min.x, rc.min.y),
                        max: glam::Vec2::new(rc.max.x, rc.max.y),
                    },
                );
                true
            }
            Variant::NumberRange(nr) => {
                numberrange_push(l, LNumberRange { min: nr.min, max: nr.max });
                true
            }
            Variant::Ref(x) if !x.is_none() => push_cached_inst_direct(l, weak_upv, *x),
            Variant::Enum(e) => match enum_ustr {
                Some(en) => enum_push_cached_ustr(Lua::get_or_init_from_ptr(l), l, en, e.to_u32()),
                None => false,
            },
            _ => false,
        }
    }
}

/// Zero-lock direct-to-stack fast path for Instance `__index`: handles Name, ClassName,
/// Parent, BasePart.Position, plain reflected properties (stored & default), and small
/// child lookups without `with_current_state`, `ReentrantMutex`, `Arc`, `Variant::clone`,
/// `String::clone`, or `RegistryKey` roundtrips.
unsafe fn fast_index(l: *mut mlua::ffi::lua_State, atom: std::ffi::c_int) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        let Some((r, class)) = self_ref_class(l, 7) else { return -1 };
        if rustudio_core::bench::call_probes_on() || security::is_sandboxed_state(l) {
            return -1;
        }
        let key: &str = if atom >= 0 {
            let Some(&key) = ATOMS.names.get(atom as usize) else { return -1 };
            key
        } else {
            let mut len = 0usize;
            let p = ffi::lua_tolstring(l, 2, &mut len);
            if p.is_null() {
                return -1;
            }
            match std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                Ok(k) => k,
                Err(_) => return -1,
            }
        };
        let check_routes = domains::route_check_on();
        if key == "ClassName"
            && !class.is_empty()
            && !check_routes
            && traversal_routes(class).class_name
        {
            if rustudio_core::telemetry::on() {
                rustudio_core::telemetry::touch(class.as_str(), key);
            }
            let s = class.as_str();
            ffi::lua_pushlstring(l, s.as_ptr() as *const _, s.len());
            return 1;
        }
        if !class.is_empty() && !check_routes && !rustudio_core::telemetry::on() {
            let rt = route(class, key, atom);
            if matches!(rt.disp, Disp::Event) && rt.domains == 0 && !rt.ext && !rt.restricted && !security::is_restricted_event(key) {
                let alive = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| w.d().dom.get_by_ref(r).is_some())
                    .unwrap_or(false);
                if alive {
                    crate::ltypes::inst_signal_push(l, r, ustr(key));
                    return 1;
                }
            }
            if matches!(key, "AbsoluteSize" | "AbsolutePosition" | "AbsoluteRotation")
                && !rt.restricted
                && matches!(
                    class.as_str(),
                    "Frame"
                        | "TextLabel"
                        | "TextButton"
                        | "TextBox"
                        | "ImageLabel"
                        | "ImageButton"
                        | "ScrollingFrame"
                        | "CanvasGroup"
                        | "ScreenGui"
                        | "ViewportFrame"
                )
            {
                let abs_box = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                    let _ = w.d().dom.get_by_ref(r)?;
                    let offline_cacheable = w.input.gui_layout_gen == 0 && w.input.gui_layout.is_empty();
                    let b = if offline_cacheable {
                        let rev = w.d().revision;
                        let vs = w.input.view_size.map(f32::to_bits);
                        let dev = w.input.device;
                        let tg = crate::gui::text_measure_gen();
                        match w.abs_fast_cache {
                            Some((cr, crev, cvs, cdev, ctg, cb))
                                if cr == r && crev == rev && cvs == vs && cdev == dev && ctg == tg =>
                            {
                                cb
                            }
                            _ => {
                                let cb = ext::abs_now(w, r);
                                w.abs_fast_cache = Some((r, rev, vs, dev, tg, cb));
                                cb
                            }
                        }
                    } else {
                        ext::abs_now(w, r)
                    };
                    let keep_zero = !w.gui_listening.is_empty()
                        && w.gui_listening.contains(&r)
                        && !w.input.gui_layout.contains_key(&r)
                        && w.abs_seen
                            .get(&r)
                            .is_some_and(|s| s.size == [0.0; 2] && s.pos == [0.0; 2]);
                    if !keep_zero && w.abs_seen.get(&r) != Some(&b) {
                        w.abs_seen.insert(r, b);
                    }
                    Some(b)
                })
                .flatten();
                if let Some(b) = abs_box {
                    match key {
                        "AbsoluteSize" => {
                            crate::ltypes::vector2_push(l, crate::ltypes::LVector2(glam::Vec2::new(b.size[0], b.size[1])));
                        }
                        "AbsolutePosition" => {
                            crate::ltypes::vector2_push(l, crate::ltypes::LVector2(glam::Vec2::new(b.pos[0], b.pos[1])));
                        }
                        _ => ffi::lua_pushnumber(l, b.rot as f64),
                    }
                    return 1;
                }
            }
            if rt.plain || rt.child_only || (key == "Position" && rt.core_special && rt.domains == 0 && !rt.ext && !rt.restricted && doc::is_a(class.as_str(), "BasePart")) {
                let direct_ok = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                    let d = w.d();
                    let i = d.dom.get_by_ref(r)?;
                    if rt.child_only {
                        if i.children().len() >= CHILD_INDEX_MIN
                            || d.dom.root_ref() == r
                            || rbx_dom_weak::Ustr::from_existing(key).is_some_and(|k| i.properties.contains_key(&k))
                        {
                            return None;
                        }
                        let child = i.children().iter().copied().find(|c| {
                            d.dom.get_by_ref(*c).is_some_and(|ch| ch.name == key)
                        })?;
                        return push_cached_inst_direct(l, 10, child).then_some(());
                    }
                    if key == "Position" && !rt.plain {
                        static CFRAME_KEY: LazyLock<rbx_dom_weak::Ustr> = LazyLock::new(|| ustr("CFrame"));
                        let cf_key = *CFRAME_KEY;
                        match i.properties.get(&cf_key) {
                            Some(Variant::CFrame(cf)) => {
                                ffi::lua_pushvector(l, cf.position.x, cf.position.y, cf.position.z);
                                return Some(());
                            }
                            _ => match d.prop_key(r, cf_key) {
                                Some(Variant::CFrame(cf)) => {
                                    ffi::lua_pushvector(l, cf.position.x, cf.position.y, cf.position.z);
                                    return Some(());
                                }
                                _ => {
                                    ffi::lua_pushvector(l, 0.0, 0.0, 0.0);
                                    return Some(());
                                }
                            },
                        }
                    }
                    match rt.special {
                        Special::Name => {
                            let bytes = w.name_bytes(r, i.name.as_bytes());
                            ffi::lua_pushlstring(l, bytes.as_ptr() as *const _, bytes.len());
                            Some(())
                        }
                        Special::ClassName => {
                            let s = i.class.as_str();
                            ffi::lua_pushlstring(l, s.as_ptr() as *const _, s.len());
                            Some(())
                        }
                        Special::Parent => push_cached_inst_direct(l, 10, i.parent()).then_some(()),
                        _ => {
                            let p = rt.prop?;
                            match i.properties.get(&p.canon) {
                                Some(Variant::Ref(x)) if x.is_none() => None,
                                Some(v) => push_variant_direct(l, 10, v, p.enum_ustr).then_some(()),
                                None => match d.prop_key(r, p.canon) {
                                    Some(v) if !matches!(v, Variant::Ref(_)) => {
                                        push_variant_direct(l, 10, &v, p.enum_ustr).then_some(())
                                    }
                                    _ => None,
                                },
                            }
                        }
                    }
                }).flatten();
                if direct_ok.is_some() {
                    return 1;
                }
            }
        }
        let lua = Lua::get_or_init_from_ptr(l);
        let slot = slot_key(l, 9);
        // (mlua's current thread: the caller, as in its own callbacks)
        lua.with_current_state(l, || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if class.is_empty() {
                    if let Err(e) = check_instance_access(lua, r) {
                        return Err(e);
                    }
                }
                let (v, quiet) = rustudio_core::bench::api_timed("index", key, || index_entry_fast(lua, r, key, atom));
                if !quiet {
                    signal_timing::flush_immediate(lua);
                }
                v
            }));
            match r {
                Ok(Ok(v)) => match push_fv(lua, l, slot, 10, v) {
                    Ok(true) => 1,
                    Ok(false) => {
                        ffi::lua_pushstring(l, c"internal error (stack)".as_ptr());
                        -2
                    }
                    Err(e) => {
                        let m = raw_error_message(&e);
                        ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                        -2
                    }
                },
                Ok(Err(e)) => {
                    let m = raw_error_message(&e);
                    ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                    -2
                }
                // A panic: the full path runs it again under mlua's handler.
                Err(_) => -1,
            }
        })
    }
}

/// The value at `i` on `l` as an mlua value: plain values directly, the
/// rest through the registry slot.
unsafe fn stack_value(
    lua: &Lua,
    l: *mut mlua::ffi::lua_State,
    i: std::ffi::c_int,
    key: *mut mlua::RegistryKey,
) -> mlua::Result<Value> {
    use mlua::ffi;
    unsafe {
        let key = &*key;
        Ok(match ffi::lua_type(l, i) {
            ffi::LUA_TNIL => Value::Nil,
            ffi::LUA_TBOOLEAN => Value::Boolean(ffi::lua_toboolean(l, i) != 0),
            ffi::LUA_TNUMBER => Value::Number(ffi::lua_tonumber(l, i)),
            ffi::LUA_TVECTOR => {
                let v = ffi::lua_tovector(l, i);
                Value::Vector(mlua::Vector::new(*v, *v.add(1), *v.add(2)))
            }
            _ => {
                let id = key.id() as _;
                ffi::lua_pushvalue(l, i);
                ffi::lua_rawseti(l, ffi::LUA_REGISTRYINDEX, id);
                let v = lua.registry_value::<Value>(key);
                ffi::lua_pushboolean(l, 1);
                ffi::lua_rawseti(l, ffi::LUA_REGISTRYINDEX, id);
                v?
            }
        })
    }
}

/// The Instance / Object of this VM at `i`: its Ref (O(1) tag check).
#[inline]
unsafe fn arg_ref(l: *mut mlua::ffi::lua_State, i: std::ffi::c_int, _mt: std::ffi::c_int) -> Option<Ref> {
    use mlua::ffi;
    unsafe {
        let p = ffi::lua_touserdatatagged(l, i, crate::ltypes::INST_TAG) as *const LInst;
        if !p.is_null() {
            return Some(p.read_unaligned().0);
        }
        let p = ffi::lua_touserdatatagged(l, i, crate::ltypes::OBJ_TAG) as *const LObj;
        if !p.is_null() {
            return Some(p.read_unaligned().0);
        }
        None
    }
}

/// Self at 1 is an Instance / Object of this VM: its `(Ref, class)` (O(1) tag check).
#[inline]
unsafe fn self_ref_class(l: *mut mlua::ffi::lua_State, _mt: std::ffi::c_int) -> Option<(Ref, rbx_dom_weak::Ustr)> {
    use mlua::ffi;
    unsafe {
        let p = ffi::lua_touserdatatagged(l, 1, crate::ltypes::INST_TAG) as *const LInst;
        if !p.is_null() {
            let x = p.read_unaligned();
            return Some((x.0, x.1));
        }
        let p = ffi::lua_touserdatatagged(l, 1, crate::ltypes::OBJ_TAG) as *const LObj;
        if !p.is_null() {
            let x = p.read_unaligned();
            return Some((x.0, x.1));
        }
        None
    }
}

/// The Instance / Object at `i` when it is unprotected (non-empty inline class).
/// Protected targets (`CoreGui`, `CorePackages`, descendants, `RobloxLocked`)
/// return `None` so callers fall through to `set_parent_opts` security checks.
#[inline]
unsafe fn arg_ref_unprotected(l: *mut mlua::ffi::lua_State, i: std::ffi::c_int) -> Option<Ref> {
    use mlua::ffi;
    unsafe {
        let p = ffi::lua_touserdatatagged(l, i, crate::ltypes::INST_TAG) as *const LInst;
        if !p.is_null() {
            let x = p.read_unaligned();
            return (!x.1.is_empty()).then_some(x.0);
        }
        let p = ffi::lua_touserdatatagged(l, i, crate::ltypes::OBJ_TAG) as *const LObj;
        if !p.is_null() {
            let x = p.read_unaligned();
            return (!x.1.is_empty()).then_some(x.0);
        }
        None
    }
}

/// The Instance `__newindex` as `fast_index`: the routed
/// `newindex_entry` straight from the C function.
/// Reads a typed value off Luau stack index `idx` without boxing an `mlua::Value`.
#[inline]
unsafe fn fast_val_at<'a>(l: *mut mlua::ffi::lua_State, idx: std::ffi::c_int) -> Option<FastVal<'a>> {
    use mlua::ffi;
    unsafe {
        match ffi::lua_type(l, idx) {
            ffi::LUA_TNUMBER => Some(FastVal::Num(ffi::lua_tonumber(l, idx))),
            ffi::LUA_TBOOLEAN => Some(FastVal::Bool(ffi::lua_toboolean(l, idx) != 0)),
            ffi::LUA_TSTRING => {
                let mut len = 0usize;
                let p = ffi::lua_tolstring(l, idx, &mut len);
                Some(FastVal::Str(std::slice::from_raw_parts(p as *const u8, len)))
            }
            ffi::LUA_TVECTOR => {
                let v = ffi::lua_tovector(l, idx);
                Some(FastVal::Vec3(glam::Vec3::new(*v, *v.add(1), *v.add(2))))
            }
            ffi::LUA_TUSERDATA => {
                use crate::ltypes::*;
                match ffi::lua_userdatatag(l, idx) {
                    CFRAME_TAG => cframe_at(l, idx).map(FastVal::CFrame),
                    COLOR3_TAG => color3_at(l, idx).map(|c| FastVal::Color3(c.0)),
                    UDIM2_TAG => udim2_at(l, idx).map(FastVal::UDim2),
                    UDIM_TAG => udim_at(l, idx).map(FastVal::UDim),
                    VECTOR2_TAG => vector2_at(l, idx).map(|v| FastVal::Vec2(v.0)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// The Instance `__newindex` fast path: handles quiet plain writes & Name writes
/// directly via `with_app_data_mut` without `with_current_state` / `ReentrantMutex` / `catch_unwind`.
unsafe fn fast_newindex(l: *mut mlua::ffi::lua_State, atom: std::ffi::c_int) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        let Some((r, class)) = self_ref_class(l, 7) else { return -1 };
        if rustudio_core::bench::call_probes_on() || security::is_sandboxed_state(l) {
            return -1;
        }
        let Some(&key) = ATOMS.names.get(atom as usize) else { return -1 };
        let check_routes = domains::route_check_on();
        // Direct zero-lock quiet write path (no with_current_state, no catch_unwind, no mlua::Value)
        if !check_routes && !rustudio_core::telemetry::on() && !class.is_empty() {
            if key == "Name" && ffi::lua_type(l, 3) == ffi::LUA_TSTRING {
                let mut len = 0usize;
                let p = ffi::lua_tolstring(l, 3, &mut len);
                let bytes = std::slice::from_raw_parts(p as *const u8, len);
                let rt = route(class, key, atom);
                if !rt.restricted && rt.ni_domains == 0 && !rt.ni_ext {
                    let done = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                        if !w.now.is_empty() || w.mode == RunMode::Edit {
                            return false;
                        }
                        let Some(inst) = w.d().dom.get_by_ref(r) else { return false };
                        let capped = &bytes[..bytes.len().min(100)];
                        if w.name_bytes(r, inst.name.as_bytes()) == capped {
                            return true;
                        }
                        let parent = inst.parent();
                        if w.listening.contains(&r)
                            || w.item_changed
                            || (w.side == Side::Server && w.has_peer)
                            || w.watches_class(class)
                        {
                            return false;
                        }
                        let has_child_index = Lua::rs_fast_app_ref::<SLOT_CHILD_INDEX, ChildIndex, _>(l, |ix| {
                            !ix.by_parent.is_empty() && ix.by_parent.contains_key(&parent)
                        })
                        .unwrap_or(false);
                        if has_child_index {
                            return false;
                        }
                        let text = match std::str::from_utf8(capped) {
                            Ok(t) => t,
                            Err(_) => return false,
                        };
                        if !w.raw_names.is_empty() {
                            w.raw_names.remove(&r);
                        }
                        if let Some(inst_mut) = w.dm().dom.get_by_ref_mut(r) {
                            inst_mut.name.clear();
                            inst_mut.name.push_str(text);
                            w.dm().mark_prop(r, rustudio_core::ukey!("Name"));
                            return true;
                        }
                        false
                    });
                    if done == Some(true) {
                        return 0;
                    }
                }
            } else if key == "Parent"
                && matches!(
                    class.as_str(),
                    "Frame"
                        | "TextLabel"
                        | "TextButton"
                        | "ImageLabel"
                        | "ImageButton"
                        | "ScrollingFrame"
                        | "CanvasGroup"
                        | "Folder"
                        | "UIListLayout"
                        | "UIGridLayout"
                        | "UIPadding"
                        | "UICorner"
                        | "UIStroke"
                        | "UIAspectRatioConstraint"
                        | "UISizeConstraint"
                        | "UIScale"
                        | "StringValue"
                        | "IntValue"
                        | "NumberValue"
                        | "BoolValue"
                        | "ObjectValue"
                        | "Color3Value"
                        | "Vector3Value"
                        | "CFrameValue"
                        | "Configuration"
                        | "BindableEvent"
                )
            {
                let ty = ffi::lua_type(l, 3);
                let target = if ty == ffi::LUA_TNIL {
                    Some(Ref::none())
                } else if ty == ffi::LUA_TUSERDATA {
                    arg_ref_unprotected(l, 3)
                } else {
                    None
                };
                if let Some(new_parent) = target {
                    let done = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                        if !w.now.is_empty()
                            || w.mode == RunMode::Edit
                            || w.item_changed
                            || (w.side == Side::Server && w.has_peer)
                            || w.authority.next_gen_replication
                            || w.destroyed.contains(&r)
                            || w.listening.contains(&r)
                            || w.watches_class(class)
                        {
                            return false;
                        }
                        let d = w.d();
                        let root = d.dom.root_ref();
                        if new_parent == r || new_parent == root {
                            return false;
                        }
                        let Some(inst) = d.dom.get_by_ref(r) else { return false };
                        if !inst.children().is_empty() {
                            return false;
                        }
                        let old_parent = inst.parent();
                        if old_parent == new_parent {
                            return true;
                        }
                        if new_parent.is_some() {
                            let Some(pinst) = d.dom.get_by_ref(new_parent) else { return false };
                            if w.destroyed.contains(&new_parent)
                                || matches!(pinst.class.as_str(), "StyleSheet" | "StyleRule" | "StyleLink")
                            {
                                return false;
                            }
                        }
                        // Ensure no ancestor of old_parent or new_parent has active ancestry listeners
                        // (ChildAdded/ChildRemoved on direct parent, DescendantAdded/DescendantRemoving on any ancestor).
                        if !w.listening.is_empty() {
                            let has_ancestry = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
                                let mut cur = old_parent;
                                let mut direct = true;
                                while cur.is_some() {
                                    if w.listening.contains(&cur) && s.has_ancestry_listeners(cur, direct) {
                                        return true;
                                    }
                                    direct = false;
                                    cur = match d.dom.get_by_ref(cur) {
                                        Some(ci) => ci.parent(),
                                        None => Ref::none(),
                                    };
                                }
                                let mut cur = new_parent;
                                let mut direct = true;
                                while cur.is_some() {
                                    if w.listening.contains(&cur) && s.has_ancestry_listeners(cur, direct) {
                                        return true;
                                    }
                                    direct = false;
                                    cur = match d.dom.get_by_ref(cur) {
                                        Some(ci) => ci.parent(),
                                        None => Ref::none(),
                                    };
                                }
                                false
                            })
                            .unwrap_or(true);
                            if has_ancestry {
                                return false;
                            }
                        }
                        // Ensure ChildIndex does not index old_parent or new_parent.
                        let indexed = Lua::rs_fast_app_ref::<SLOT_CHILD_INDEX, ChildIndex, _>(l, |ix| {
                            !ix.by_parent.is_empty()
                                && ((old_parent.is_some() && ix.by_parent.contains_key(&old_parent))
                                    || (new_parent.is_some() && ix.by_parent.contains_key(&new_parent)))
                        })
                        .unwrap_or(false);
                        if indexed {
                            return false;
                        }
                        let d = w.dm();
                        d.dom.transfer_within(r, new_parent);
                        d.mark_tree(r);
                        w.structure_changed = true;
                        true
                    });
                    if done == Some(true) {
                        return 0;
                    }
                }
            } else if key != "Parent" && key != "Brightness" {
                if let Some(val) = fast_val_at(l, 3) {
                    let done = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                        typed_write_direct(w, r, class, key, atom, val)
                    });
                    if done == Some(true) {
                        return 0;
                    }
                }
            }
        }
        let lua = Lua::get_or_init_from_ptr(l);
        let slot = slot_key(l, 9);
        // (mlua's current thread: the caller, as in its own callbacks)
        lua.with_current_state(l, || {
            if class.is_empty() {
                if let Err(e) = check_instance_access(lua, r) {
                    let m = raw_error_message(&e);
                    ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                    return -2;
                }
            }
            if matches!(key, "Parent" | "Brightness") && !check_routes {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let ty = ffi::lua_type(l, 3);
                    rustudio_core::bench::api_timed("newindex", key, || match (key, ty) {
                        ("Parent", ffi::LUA_TNIL) => parent_write(lua, r, key, atom, Ref::none()),
                        ("Parent", ffi::LUA_TUSERDATA) => parent_write(lua, r, key, atom, arg_ref(l, 3, 7)?),
                        ("Brightness", ffi::LUA_TNUMBER) => brightness_write(lua, r, atom, ffi::lua_tonumber(l, 3) as f32),
                        _ => None,
                    })
                }));
                match res {
                    Ok(None) => {}
                    Ok(Some(Ok(quiet))) => {
                        if !quiet {
                            signal_timing::flush_immediate(lua);
                        }
                        return 0;
                    }
                    Ok(Some(Err(e))) => {
                        signal_timing::flush_immediate(lua);
                        let m = raw_error_message(&e);
                        ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                        return -2;
                    }
                    Err(_) => {
                        ffi::lua_pushstring(l, c"internal error".as_ptr());
                        return -2;
                    }
                }
            }
            if !check_routes {
                if let Some(val) = fast_val_at(l, 3).filter(|_| key != "Name") {
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        rustudio_core::bench::api_timed("newindex", key, || typed_write(lua, r, key, atom, val))
                    }));
                    match res {
                        Ok(None) => {}
                        Ok(Some(Ok(quiet))) => {
                            if !quiet {
                                signal_timing::flush_immediate(lua);
                            }
                            return 0;
                        }
                        Ok(Some(Err(e))) => {
                            signal_timing::flush_immediate(lua);
                            let m = raw_error_message(&e);
                            ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                            return -2;
                        }
                        Err(_) => {
                            ffi::lua_pushstring(l, c"internal error".as_ptr());
                            return -2;
                        }
                    }
                }
            }
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let value = stack_value(lua, l, 3, slot)?;
                let v = rustudio_core::bench::api_timed("newindex", key, || newindex_entry(lua, r, key, value, atom));
                signal_timing::flush_immediate(lua);
                v
            }));
            match res {
                Ok(Ok(())) => 0,
                Ok(Err(e)) => {
                    let m = raw_error_message(&e);
                    ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                    -2
                }
                Err(_) => {
                    ffi::lua_pushstring(l, c"internal error".as_ptr());
                    -2
                }
            }
        })
    }
}

/// The member write and method call fast paths, turned off while
/// simulation callbacks run (`Runtime::sim_binds`) so every write and call
/// takes the full path, which checks simulation access (sim_access.rs).
/// Switching them off and on is a few upvalue writes per call of
/// `sim_binds`; the fast paths themselves never test for it, so classic
/// places pay nothing (a test of the flag in them cost ~4 % of a
/// write-and-call loop).
pub(super) struct FastPaths {
    newindex: Value,
    namecall: Value,
}

impl FastPaths {
    /// Upvalue of the `__newindex` trampoline holding its `Fast`
    /// (cmeta::set_fast) and of `__namecall` holding its `FastCall`
    /// (cmeta::set_fast_call).
    const NEWINDEX_SLOT: std::ffi::c_int = 6;
    const NAMECALL_SLOT: std::ffi::c_int = 3;

    pub(super) fn off(lua: &Lua) -> Option<FastPaths> {
        let ni: Function = lua.named_registry_value("rs_inst_newindex").ok()?;
        let nc: Function = lua.named_registry_value("rs_inst_namecall").ok()?;
        let newindex = crate::cmeta::swap_upvalue(lua, &ni, Self::NEWINDEX_SLOT, Value::Nil).ok()?;
        let namecall = match crate::cmeta::swap_upvalue(lua, &nc, Self::NAMECALL_SLOT, Value::Nil) {
            Ok(v) => v,
            Err(_) => {
                let _ = crate::cmeta::swap_upvalue(lua, &ni, Self::NEWINDEX_SLOT, newindex);
                return None;
            }
        };
        Some(FastPaths { newindex, namecall })
    }

    pub(super) fn on(self, lua: &Lua) {
        if let Ok(ni) = lua.named_registry_value::<Function>("rs_inst_newindex") {
            let _ = crate::cmeta::swap_upvalue(lua, &ni, Self::NEWINDEX_SLOT, self.newindex);
        }
        if let Ok(nc) = lua.named_registry_value::<Function>("rs_inst_namecall") {
            let _ = crate::cmeta::swap_upvalue(lua, &nc, Self::NAMECALL_SLOT, self.namecall);
        }
    }
}

/// The Instance `__newindex` fast path and its data (see `fast_index_fn`).
pub(super) fn fast_newindex_fn(lua: &Lua) -> Option<(crate::cmeta::Fast, [Value; 4])> {
    let (_, data) = fast_index_fn(lua)?;
    Some((fast_newindex as crate::cmeta::Fast, data))
}

/// The Instance `__namecall`: the method by the name's atom,
/// dispatched (`namecall`) straight from the C function, its arguments
/// converted without an mlua call. Typed methods return the result count,
/// and general calls push the dispatcher's response after the arguments
/// ((true, results…), (false, message) or a Lua method's function).
/// Data starts at upvalue 4.
unsafe fn fast_namecall(
    l: *mut mlua::ffi::lua_State,
    _name: *const std::ffi::c_char,
    atom: std::ffi::c_int,
    n: std::ffi::c_int,
) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        if n < 1 {
            return -1;
        }
        let Some((r, inline_class)) = self_ref_class(l, 4) else { return -1 };
        if rustudio_core::bench::call_probes_on() || security::is_sandboxed_state(l) {
            return -1;
        }
        let Some(&name) = ATOMS.names.get(atom as usize) else { return -1 };
        let check_routes = domains::route_check_on();
        // Fast zero-lock inline methods: IsA, FindFirstChild, FindFirstChildOfClass,
        // WaitForChild (present), GetService (existing), GetAttribute, SetAttribute,
        // GetPivot, GetChildren, EditableMesh:SetColor.
        if !check_routes && !inline_class.is_empty() {
            if name == "IsA" && n == 2 {
                let mut base_atom = -1;
                ffi::lua_tostringatom(l, 2, &mut base_atom);
                if let Some(&base) = ATOMS.names.get(base_atom as usize) {
                    if traversal_routes(inline_class).is_a {
                        if rustudio_core::telemetry::on() {
                            rustudio_core::telemetry::touch(inline_class.as_str(), name);
                        }
                        let value = is_a(inline_class, base, base_atom);
                        ffi::lua_pushboolean(l, value as _);
                        return 1;
                    }
                }
            } else if !rustudio_core::telemetry::on() {
                match (name, n) {
                    ("FindFirstChild", 2) | ("FindFirstChild", 3)
                        if ffi::lua_type(l, 2) == ffi::LUA_TSTRING
                            && (n == 2
                                || ffi::lua_type(l, 3) == ffi::LUA_TNIL
                                || (ffi::lua_type(l, 3) == ffi::LUA_TBOOLEAN && ffi::lua_toboolean(l, 3) == 0)) =>
                    {
                        if traversal_routes(inline_class).find_first_child {
                            let mut len = 0usize;
                            let p = ffi::lua_tolstring(l, 2, &mut len);
                            if let Ok(child_name) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                let found = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                    let d = w.d();
                                    if d.dom.root_ref() == r {
                                        return None;
                                    }
                                    let inst = d.dom.get_by_ref(r)?;
                                    if inst.children().len() >= CHILD_INDEX_MIN {
                                        return None;
                                    }
                                    let found = inst.children().iter().copied().find(|c| {
                                        d.dom.get_by_ref(*c).is_some_and(|ch| ch.name == child_name)
                                    });
                                    Some(found.unwrap_or_else(Ref::none))
                                }).flatten();
                                if let Some(ch) = found {
                                    if push_cached_inst_direct(l, 7, ch) {
                                        return 1;
                                    }
                                }
                            }
                        }
                    }
                    ("WaitForChild", 2) | ("WaitForChild", 3) if ffi::lua_type(l, 2) == ffi::LUA_TSTRING => {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::LuaMethod("WaitForChild", _))
                            && !rt.restricted
                            && traversal_routes(inline_class).find_first_child
                        {
                            let mut len = 0usize;
                            let p = ffi::lua_tolstring(l, 2, &mut len);
                            if let Ok(child_name) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                let found = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                    let d = w.d();
                                    if d.dom.root_ref() == r {
                                        return None;
                                    }
                                    let inst = d.dom.get_by_ref(r)?;
                                    if inst.children().len() >= CHILD_INDEX_MIN {
                                        return None;
                                    }
                                    inst.children().iter().copied().find(|c| {
                                        d.dom.get_by_ref(*c).is_some_and(|ch| ch.name == child_name)
                                    })
                                }).flatten();
                                if let Some(ch) = found {
                                    if push_cached_inst_direct(l, 7, ch) {
                                        return 1;
                                    }
                                }
                            }
                        }
                    }
                    ("FindFirstChildOfClass", 2) if ffi::lua_type(l, 2) == ffi::LUA_TSTRING => {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::Method("FindFirstChildOfClass", _))
                            && rt.method.core
                            && rt.method.domains == 0
                            && !rt.restricted
                            && !rt.overridable
                        {
                            let mut len = 0usize;
                            let p = ffi::lua_tolstring(l, 2, &mut len);
                            if let Ok(want_cls) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                let found = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                    let d = w.d();
                                    if d.dom.root_ref() == r {
                                        return None;
                                    }
                                    let inst = d.dom.get_by_ref(r)?;
                                    let found = inst.children().iter().copied().find(|c| {
                                        d.dom.get_by_ref(*c).is_some_and(|ch| ch.class == want_cls)
                                    });
                                    Some(found.unwrap_or_else(Ref::none))
                                }).flatten();
                                if let Some(ch) = found {
                                    if push_cached_inst_direct(l, 7, ch) {
                                        return 1;
                                    }
                                }
                            }
                        }
                    }
                    ("GetService" | "FindService", 2)
                        if inline_class == "DataModel" && ffi::lua_type(l, 2) == ffi::LUA_TSTRING =>
                    {
                        let mut len = 0usize;
                        let p = ffi::lua_tolstring(l, 2, &mut len);
                        if let Ok(svc_raw) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                            let svc = svc_raw.split('\0').next().unwrap_or(svc_raw);
                            let lua = Lua::get_or_init_from_ptr(l);
                            if !security::service_hidden(lua, svc) && !service_studio_only(lua, svc) {
                                let existing = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                    let d = w.d();
                                    d.find_child(d.dom.root_ref(), svc)
                                }).flatten();
                                if let Some(ch) = existing {
                                    if push_cached_inst_direct(l, 7, ch) {
                                        return 1;
                                    }
                                }
                            }
                        }
                    }
                    ("GetPropertyChangedSignal", 2) if ffi::lua_type(l, 2) == ffi::LUA_TSTRING => {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::Method("GetPropertyChangedSignal", _))
                            && rt.method.core
                            && rt.method.domains == 0
                            && !rt.restricted
                        {
                            let mut len = 0usize;
                            let p = ffi::lua_tolstring(l, 2, &mut len);
                            if let Ok(prop_raw) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                let prop = prop_raw.split('\0').next().unwrap_or(prop_raw);
                                thread_local! {
                                    static PROP_SIG_CACHE: std::cell::RefCell<FxHashMap<(rbx_dom_weak::Ustr, rbx_dom_weak::Ustr), Option<rbx_dom_weak::Ustr>>> =
                                        std::cell::RefCell::new(FxHashMap::default());
                                }
                                let prop_u = ustr(prop);
                                let changed_u = PROP_SIG_CACHE.with(|c| {
                                    let mut map = c.borrow_mut();
                                    *map.entry((inline_class, prop_u)).or_insert_with(|| {
                                        let cls = inline_class.as_str();
                                        if prop_hidden_from_scripts(cls, prop)
                                            || matches!(prop, "name" | "parent" | "className")
                                            || route(inline_class, prop, -1).restricted
                                        {
                                            return None;
                                        }
                                        let desc = prop_desc(cls, prop);
                                        let is_prop = desc.is_some()
                                            || matches!(prop, "Name" | "Parent" | "ClassName")
                                            || rustudio_core::api::get()
                                                .and_then(|a| a.lookup(cls, prop))
                                                .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property);
                                        if !is_prop {
                                            return None;
                                        }
                                        let canon = desc.map_or(prop, |(c, _, _)| c);
                                        let mut buf = String::with_capacity(8 + canon.len());
                                        buf.push_str("Changed:");
                                        buf.push_str(canon);
                                        Some(ustr(&buf))
                                    })
                                });
                                if let Some(uname) = changed_u {
                                    let alive = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                        w.d().dom.get_by_ref(r).is_some()
                                    })
                                    .unwrap_or(false);
                                    if alive {
                                        crate::ltypes::inst_signal_push(l, r, uname);
                                        return 1;
                                    }
                                }
                            }
                        }
                    }
                    ("GetAttribute", 2) if ffi::lua_type(l, 2) == ffi::LUA_TSTRING => {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::Method("GetAttribute", _))
                            && rt.method.core
                            && rt.method.domains == 0
                            && !rt.restricted
                        {
                            let mut len = 0usize;
                            let p = ffi::lua_tolstring(l, 2, &mut len);
                            if let Ok(attr_name) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                static ATTRS: LazyLock<rbx_dom_weak::Ustr> = LazyLock::new(|| ustr("Attributes"));
                                let pushed = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                    let inst = w.d().dom.get_by_ref(r)?;
                                    match inst.properties.get(&*ATTRS) {
                                        Some(Variant::Attributes(a)) => match a.get(attr_name) {
                                            None => {
                                                ffi::lua_pushnil(l);
                                                Some(())
                                            }
                                            Some(v) => push_variant_direct(l, 7, v, None).then_some(()),
                                        },
                                        _ => {
                                            ffi::lua_pushnil(l);
                                            Some(())
                                        }
                                    }
                                }).flatten();
                                if pushed.is_some() {
                                    return 1;
                                }
                            }
                        }
                    }
                    ("SetAttribute", 3) if ffi::lua_type(l, 2) == ffi::LUA_TSTRING => {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::Method("SetAttribute", _))
                            && rt.method.core
                            && rt.method.domains == 0
                            && !rt.restricted
                        {
                            let mut len = 0usize;
                            let p = ffi::lua_tolstring(l, 2, &mut len);
                            if let Ok(attr_name) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                if check_attribute_name(attr_name).is_ok() {
                                    let attr_var = match ffi::lua_type(l, 3) {
                                        ffi::LUA_TNUMBER => Some(Variant::Float64(ffi::lua_tonumber(l, 3))),
                                        ffi::LUA_TBOOLEAN => Some(Variant::Bool(ffi::lua_toboolean(l, 3) != 0)),
                                        ffi::LUA_TVECTOR => {
                                            let v = ffi::lua_tovector(l, 3);
                                            Some(Variant::Vector3(rbx_dom_weak::types::Vector3::new(*v, *v.add(1), *v.add(2))))
                                        }
                                        ffi::LUA_TUSERDATA => {
                                            use crate::ltypes::*;
                                            match ffi::lua_userdatatag(l, 3) {
                                                CFRAME_TAG => cframe_at(l, 3).map(|x| Variant::CFrame(x.to_cframe())),
                                                COLOR3_TAG => color3_at(l, 3).map(|c| Variant::Color3(rbx_dom_weak::types::Color3::new(c.0[0], c.0[1], c.0[2]))),
                                                VECTOR2_TAG => vector2_at(l, 3).map(|v| Variant::Vector2(rbx_dom_weak::types::Vector2::new(v.0.x, v.0.y))),
                                                UDIM_TAG => udim_at(l, 3).map(|u| Variant::UDim(rbx_dom_weak::types::UDim::new(u.scale, u.offset))),
                                                UDIM2_TAG => udim2_at(l, 3).map(|u| Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                                                    rbx_dom_weak::types::UDim::new(u.x.scale, u.x.offset),
                                                    rbx_dom_weak::types::UDim::new(u.y.scale, u.y.offset),
                                                ))),
                                                BRICKCOLOR_TAG => brickcolor_at(l, 3).map(|b| Variant::BrickColor(b.0)),
                                                RECT_TAG => rect_at(l, 3).map(|rc| Variant::Rect(rbx_dom_weak::types::Rect::new(
                                                    rbx_dom_weak::types::Vector2::new(rc.min.x, rc.min.y),
                                                    rbx_dom_weak::types::Vector2::new(rc.max.x, rc.max.y),
                                                ))),
                                                NUMBERRANGE_TAG => numberrange_at(l, 3).map(|nr| Variant::NumberRange(rbx_dom_weak::types::NumberRange::new(nr.min, nr.max))),
                                                _ => None,
                                            }
                                        }
                                        _ => None,
                                    };
                                    if let Some(var) = attr_var {
                                        let done = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                                            if !w.now.is_empty()
                                                || w.mode == RunMode::Edit
                                                || w.authority.next_gen_replication
                                                || w.listening.contains(&r)
                                                || w.item_changed
                                                || (w.side == Side::Server && w.has_peer)
                                            {
                                                return false;
                                            }
                                            let key = rustudio_core::ukey!("Attributes");
                                            let Some(inst) = w.dm().dom.get_by_ref_mut(r) else { return false };
                                            match inst.properties.get_mut(&key) {
                                                Some(Variant::Attributes(attrs)) => {
                                                    if attrs.get(attr_name) == Some(&var) {
                                                        return true;
                                                    }
                                                    attrs.insert(attr_name.to_string(), var);
                                                }
                                                _ => {
                                                    let mut attrs = rbx_dom_weak::types::Attributes::new();
                                                    attrs.insert(attr_name.to_string(), var);
                                                    inst.properties.insert(key, Variant::Attributes(attrs));
                                                }
                                            }
                                            w.dm().mark_prop(r, key);
                                            true
                                        });
                                        if done == Some(true) {
                                            return -3;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ("GetPivot", 1) => {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::Method("GetPivot", _))
                            && rt.method.core
                            && rt.method.domains == 0
                            && !rt.restricted
                        {
                            let xf = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                let _ = w.d().dom.get_by_ref(r)?;
                                Some(if inline_class == "Part" || doc::is_a(inline_class.as_str(), "BasePart") {
                                    part_pivot(w.d(), r).unwrap_or(Xform {
                                        pos: Vec3::ZERO,
                                        rot: glam::Mat3::IDENTITY,
                                    })
                                } else {
                                    model_pivot(w, r)
                                })
                            }).flatten();
                            if let Some(xf) = xf {
                                crate::ltypes::cframe_push(l, xf);
                                return 1;
                            }
                        }
                    }
                    ("SetColor", 3) if ffi::lua_type(l, 2) == ffi::LUA_TNUMBER => {
                        if let Some(c) = crate::ltypes::color3_at(l, 3) {
                            if editable::set_color_fast(r, ffi::lua_tonumber(l, 2), c.0) {
                                return -3;
                            }
                        }
                    }
                    ("Fire", _) if inline_class == "BindableEvent" => {
                        if signal_timing::fire_bindable_direct(l, r, n) {
                            return -3;
                        }
                    }
                    ("GetDescendants", 1) => {
                        let rt = route(inline_class, name, atom);
                        // Note: `services.rs` claims `("GetDescendants", "Instance")` solely
                        // to skip hidden core services when `r == root_ref()`; for non-root
                        // instances DFS pre-order is identical.
                        if matches!(rt.disp, Disp::Method("GetDescendants", _)) && !rt.restricted {
                            let mut out = [Ref::none(); 64];
                            let desc_len = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                let d = w.d();
                                if d.dom.root_ref() == r {
                                    return None;
                                }
                                let inst = d.dom.get_by_ref(r)?;
                                let mut stack = [Ref::none(); 64];
                                let mut sp = 0usize;
                                for &c in inst.children().iter().rev() {
                                    if sp >= 64 {
                                        return None;
                                    }
                                    stack[sp] = c;
                                    sp += 1;
                                }
                                let mut len = 0usize;
                                while sp > 0 {
                                    sp -= 1;
                                    let cur = stack[sp];
                                    if len >= 64 {
                                        return None;
                                    }
                                    out[len] = cur;
                                    len += 1;
                                    if let Some(ci) = d.dom.get_by_ref(cur) {
                                        for &ch in ci.children().iter().rev() {
                                            if sp >= 64 {
                                                return None;
                                            }
                                            stack[sp] = ch;
                                            sp += 1;
                                        }
                                    }
                                }
                                Some(len)
                            })
                            .flatten();
                            if let Some(len) = desc_len {
                                if len == 0 {
                                    ffi::lua_createtable(l, 0, 0);
                                    return 1;
                                }
                                let slice = &out[..len];
                                let lua = Lua::get_or_init_from_ptr(l);
                                if !domains::assets_cloud::scene::any_access_blocked(lua, slice) {
                                    let mut slots = [0i64; 64];
                                    let all_slots = Lua::rs_fast_app_ref::<SLOT_CACHE, Cache, _>(l, |c| {
                                        for (slot, &kr) in slots[..len].iter_mut().zip(slice.iter()) {
                                            match c.slots.get(&kr) {
                                                Some(&s) => *slot = s,
                                                None => return false,
                                            }
                                        }
                                        true
                                    })
                                    .unwrap_or(false);
                                    if all_slots {
                                        let weak_table = ffi::lua_upvalueindex(7);
                                        ffi::lua_createtable(l, len as _, 0);
                                        ffi::luaL_checkstack(l, 2, std::ptr::null());
                                        let mut all_hit = true;
                                        for (i, &id) in slots[..len].iter().enumerate() {
                                            if ffi::lua_rawgeti(l, weak_table, id as _) == ffi::LUA_TUSERDATA {
                                                ffi::lua_rawseti(l, -2, (i + 1) as _);
                                            } else {
                                                ffi::lua_pop(l, 2);
                                                all_hit = false;
                                                break;
                                            }
                                        }
                                        if all_hit {
                                            return 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ("Destroy", 1)
                        if inline_class != "DataModel"
                            && inline_class != "Terrain"
                            && inline_class != "MeshPart"
                            && !matches!(inline_class.as_str(), "PlayerGui" | "PlayerScripts" | "Translator") =>
                    {
                        let rt = route(inline_class, name, atom);
                        if matches!(rt.disp, Disp::Method("Destroy", _))
                            && rt.method.core
                            && rt.method.domains == 0
                            && !rt.restricted
                        {
                            let fast_ok = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                                if !w.now.is_empty()
                                    || w.mode == RunMode::Edit
                                    || (w.side == Side::Server && w.has_peer)
                                    || w.authority.next_gen_replication
                                    || w.listening.contains(&r)
                                    || w.started.contains(&r)
                                {
                                    return false;
                                }
                                if w.destroyed.contains(&r) {
                                    return true;
                                }
                                let d = w.d();
                                let Some(inst) = d.dom.get_by_ref(r) else { return false };
                                if !inst.children().is_empty() {
                                    return false;
                                }
                                let parent = inst.parent();
                                if parent.is_some() {
                                    // Parented leaf Destroy: only for safe leaf classes when no
                                    // ancestor has active ancestry listeners, no matching class watch,
                                    // no item_changed, and parent is not in ChildIndex.
                                    if w.item_changed
                                        || !matches!(
                                            inline_class.as_str(),
                                            "Frame"
                                                | "TextLabel"
                                                | "TextButton"
                                                | "ImageLabel"
                                                | "ImageButton"
                                                | "ScrollingFrame"
                                                | "CanvasGroup"
                                                | "Folder"
                                                | "UIListLayout"
                                                | "UIGridLayout"
                                                | "UIPadding"
                                                | "UICorner"
                                                | "UIStroke"
                                                | "UIAspectRatioConstraint"
                                                | "UISizeConstraint"
                                                | "UIScale"
                                                | "StringValue"
                                                | "IntValue"
                                                | "NumberValue"
                                                | "BoolValue"
                                                | "ObjectValue"
                                                | "Color3Value"
                                                | "Vector3Value"
                                                | "CFrameValue"
                                                | "Configuration"
                                                | "BindableEvent"
                                        )
                                        || w.watches_class(inline_class)
                                    {
                                        return false;
                                    }
                                    let d = w.d();
                                    if !w.listening.is_empty() {
                                        let has_ancestry = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
                                            let mut cur = parent;
                                            let mut direct = true;
                                            while cur.is_some() {
                                                if w.listening.contains(&cur) && s.has_ancestry_listeners(cur, direct) {
                                                    return true;
                                                }
                                                direct = false;
                                                cur = match d.dom.get_by_ref(cur) {
                                                    Some(ci) => ci.parent(),
                                                    None => Ref::none(),
                                                };
                                            }
                                            false
                                        })
                                        .unwrap_or(true);
                                        if has_ancestry {
                                            return false;
                                        }
                                    }
                                    let indexed = Lua::rs_fast_app_ref::<SLOT_CHILD_INDEX, ChildIndex, _>(l, |ix| {
                                        !ix.by_parent.is_empty() && ix.by_parent.contains_key(&parent)
                                    })
                                    .unwrap_or(false);
                                    if indexed {
                                        return false;
                                    }
                                }
                                if !Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
                                    s.remote_queue.is_empty() && s.remote_queue_warned.is_empty()
                                })
                                .unwrap_or(false)
                                {
                                    return false;
                                }
                                if !Lua::rs_fast_app_ref::<SLOT_CACHE, Cache, _>(l, |c| c.callbacks.is_empty())
                                    .unwrap_or(false)
                                {
                                    return false;
                                }
                                if parent.is_some() {
                                    let d = w.dm();
                                    d.dom.transfer_within(r, Ref::none());
                                    d.mark_tree(r);
                                    w.structure_changed = true;
                                }
                                w.destroyed.insert(r);
                                true
                            });
                            if fast_ok == Some(true) {
                                return -3;
                            }
                        }
                    }
                    ("PivotTo", 2) => {
                        if let Some(target) = crate::ltypes::cframe_at(l, 2) {
                            let rt = route(inline_class, name, atom);
                            if matches!(rt.disp, Disp::Method("PivotTo", _))
                                && rt.method.core
                                && rt.method.domains == 0
                                && !rt.restricted
                                && doc::is_a(inline_class.as_str(), "Model")
                            {
                                // Fast Model:PivotTo(cf) updating all parts + WorldPivotData in ONE World borrow
                                // when no listeners, replication, or Edit-mode hooks apply.
                                let lua = Lua::get_or_init_from_ptr(l);
                                if let Ok(part_list) = model_parts(lua, r) {
                                    let done = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                                        if !w.now.is_empty()
                                            || w.mode == RunMode::Edit
                                            || w.authority.next_gen_replication
                                            || w.item_changed
                                            || (w.side == Side::Server && w.has_peer)
                                            || w.listening.contains(&r)
                                        {
                                            return false;
                                        }
                                        let d = w.d();
                                        for &(p, parent) in part_list.iter() {
                                            if w.listening.contains(&p)
                                                || !d.dom.get_by_ref(p).is_some_and(|i| i.parent() == parent)
                                            {
                                                return false;
                                            }
                                        }
                                        let pivot = model_pivot(w, r);
                                        let delta = cf_mul(&target, &cf_inv(&pivot));
                                        let k_cf = rustudio_core::ukey!("CFrame");
                                        let k_pp = rustudio_core::ukey!("PrimaryPart");
                                        let k_wp = rustudio_core::ukey!("WorldPivotData");
                                        let primary_info = match w.d().prop_key(r, k_pp) {
                                            Some(Variant::Ref(pp))
                                                if pp.is_some() && matches!(w.d().prop_key(pp, k_cf), Some(Variant::CFrame(_))) =>
                                            {
                                                let off = match w.d().prop(pp, "PivotOffset") {
                                                    Some(Variant::CFrame(o)) => {
                                                        let xf = Xform::from_cframe(&o);
                                                        (xf.pos != Vec3::ZERO || xf.rot != glam::Mat3::IDENTITY).then_some(xf)
                                                    }
                                                    _ => None,
                                                };
                                                Some((pp, off))
                                            }
                                            _ => None,
                                        };
                                        let primary_moves = primary_info.is_some();
                                        let doc = w.dm();
                                        for &(p, _) in part_list.iter() {
                                            let cur_cf = match doc.dom.get_by_ref(p).and_then(|i| i.properties.get(&k_cf)) {
                                                Some(Variant::CFrame(cf)) => Xform::from_cframe(cf),
                                                _ => match doc.prop_key(p, k_cf) {
                                                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                                                    _ => continue,
                                                },
                                            };
                                            let moved = if let Some((_, off)) = primary_info.filter(|(pp, _)| *pp == p) {
                                                rustudio_core::math::cf32::stored_part(
                                                    off.map_or(target, |o| cf_mul(&target, &cf_inv(&o))),
                                                )
                                            } else {
                                                rustudio_core::math::cf32::stored_part(cf_mul(&delta, &cur_cf))
                                            };
                                            if let Some(inst) = doc.dom.get_by_ref_mut(p) {
                                                inst.properties.insert(k_cf, Variant::CFrame(moved.to_cframe()));
                                            }
                                            doc.mark_prop(p, k_cf);
                                        }
                                        if !primary_moves {
                                            if let Some(inst) = doc.dom.get_by_ref_mut(r) {
                                                inst.properties.insert(k_wp, Variant::OptionalCFrame(Some(target.to_cframe())));
                                            }
                                            doc.mark_prop(r, k_wp);
                                        }
                                        true
                                    });
                                    if done == Some(true) {
                                        ffi::lua_pushboolean(l, 1);
                                        return 0;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        // These methods read native data first. An IsA boolean and an
        // empty array can be pushed without switching mlua's current
        // state to the caller. A populated array uses a stack buffer for
        // small child lists (<= 16) to avoid heap allocations.
        enum FastChildren {
            Empty,
            Small([Ref; 16], usize),
            Many(Vec<Ref>),
        }
        let mut children: Option<FastChildren> = None;
        if !check_routes && !inline_class.is_empty() {
            if name == "IsA" && n == 2 {
                let mut base_atom = -1;
                ffi::lua_tostringatom(l, 2, &mut base_atom);
                if let Some(&base) = ATOMS.names.get(base_atom as usize) {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        rustudio_core::bench::api_timed("call", name, || {
                            let lua = Lua::get_or_init_from_ptr(l);
                            let w = lua.app_data_ref::<World>()?;
                            let class = w.d().class_of(r)?;
                            if !traversal_routes(class).is_a {
                                return None;
                            }
                            rustudio_core::telemetry::touch(class.as_str(), name);
                            Some(is_a(class, base, base_atom))
                        })
                    }));
                    match result {
                        Ok(Some(value)) => {
                            ffi::lua_pushboolean(l, value as _);
                            return 1;
                        }
                        Err(_) => return -1,
                        _ => {}
                    }
                }
            } else if name == "GetChildren" && n == 1 {
                let fast_kids = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                    let d = w.d();
                    if d.dom.root_ref() == r {
                        return None;
                    }
                    let instance = d.dom.get_by_ref(r)?;
                    if !traversal_routes(instance.class).get_children {
                        return None;
                    }
                    if rustudio_core::telemetry::on() {
                        rustudio_core::telemetry::touch(instance.class.as_str(), name);
                    }
                    let kids = instance.children();
                    Some(if kids.is_empty() {
                        FastChildren::Empty
                    } else if kids.len() <= 16 {
                        let mut buf = [Ref::none(); 16];
                        buf[..kids.len()].copy_from_slice(kids);
                        FastChildren::Small(buf, kids.len())
                    } else {
                        FastChildren::Many(kids.to_vec())
                    })
                }).flatten();
                match fast_kids {
                    Some(FastChildren::Empty) => {
                        ffi::lua_createtable(l, 0, 0);
                        return 1;
                    }
                    Some(FastChildren::Small(buf, len)) => {
                        // Try pushing all cached children directly without with_current_state!
                        let slice = &buf[..len];
                        let lua = Lua::get_or_init_from_ptr(l);
                        if !domains::assets_cloud::scene::any_access_blocked(lua, slice) {
                            let mut slots = [0i64; 16];
                            let all_have_slots = Lua::rs_fast_app_ref::<SLOT_CACHE, Cache, _>(l, |c| {
                                for (slot, &kr) in slots[..len].iter_mut().zip(slice.iter()) {
                                    match c.slots.get(&kr) {
                                        Some(&s) => *slot = s,
                                        None => return false,
                                    }
                                }
                                true
                            }).unwrap_or(false);
                            if all_have_slots {
                                let weak_table = ffi::lua_upvalueindex(7);
                                ffi::lua_createtable(l, len as _, 0);
                                ffi::luaL_checkstack(l, 2, std::ptr::null());
                                let mut all_hit = true;
                                for (i, &id) in slots[..len].iter().enumerate() {
                                    if ffi::lua_rawgeti(l, weak_table, id as _) == ffi::LUA_TUSERDATA {
                                        ffi::lua_rawseti(l, -2, (i + 1) as _);
                                    } else {
                                        ffi::lua_pop(l, 2); // pop non-userdata + table
                                        all_hit = false;
                                        break;
                                    }
                                }
                                if all_hit {
                                    return 1;
                                }
                            }
                        }
                        children = Some(FastChildren::Small(buf, len));
                    }
                    other => children = other,
                }
            }
        }
        let lua = Lua::get_or_init_from_ptr(l);
        let slot = slot_key(l, 6);
        lua.with_current_state(l, || {
            if inline_class.is_empty() {
                if let Err(e) = check_instance_access(lua, r) {
                    let m = raw_error_message(&e);
                    ffi::lua_pushboolean(l, 0);
                    ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                    return 0;
                }
            }
            if let Some(fast_kids) = children {
                let slice: &[Ref] = match &fast_kids {
                    FastChildren::Empty => &[],
                    FastChildren::Small(buf, len) => &buf[..*len],
                    FastChildren::Many(v) => v.as_slice(),
                };
                return match push_instances(lua, l, slot, 7, slice) {
                    Ok(true) => 1,
                    Ok(false) => {
                        ffi::lua_settop(l, n);
                        ffi::lua_pushboolean(l, 0);
                        ffi::lua_pushstring(l, c"internal error (stack)".as_ptr());
                        0
                    }
                    Err(e) => {
                        let m = raw_error_message(&e);
                        ffi::lua_settop(l, n);
                        ffi::lua_pushboolean(l, 0);
                        ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                        0
                    }
                };
            }
            if n <= 4 && !check_routes {
                let mut nargs: [NArg; 3] = [NArg::Other, NArg::Other, NArg::Other];
                for i in 2..=n {
                    nargs[(i - 2) as usize] = match ffi::lua_type(l, i) {
                        ffi::LUA_TNIL => NArg::Nil,
                        ffi::LUA_TBOOLEAN => NArg::Bool(ffi::lua_toboolean(l, i) != 0),
                        ffi::LUA_TSTRING => {
                            let mut arg_atom = -1;
                            if name == "IsA" && i == 2 {
                                ffi::lua_tostringatom(l, i, &mut arg_atom);
                            }
                            if let Some(&s) = ATOMS.names.get(arg_atom as usize) {
                                NArg::Str(s, arg_atom)
                            } else {
                                let mut len = 0usize;
                                let p = ffi::lua_tolstring(l, i, &mut len);
                                match std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                                    Ok(s) => NArg::Str(s, -1),
                                    Err(_) => NArg::Other,
                                }
                            }
                        }
                        ffi::LUA_TUSERDATA => match arg_ref(l, i, 4) {
                            Some(o) => NArg::Inst(o),
                            None => NArg::Other,
                        },
                        _ => NArg::Other,
                    };
                }
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    rustudio_core::bench::api_timed("call", name, || native_call(lua, r, name, atom, &nargs[..(n - 1) as usize]))
                }));
                match res {
                    Ok(None) => {}
                    Ok(Some(Ok((v, quiet)))) => {
                        if !quiet {
                            signal_timing::flush_immediate(lua);
                        }
                        match push_fv(lua, l, slot, 7, v) {
                            Ok(true) => return 1,
                            Ok(false) => {}
                            Err(e) => {
                                let m = raw_error_message(&e);
                                ffi::lua_settop(l, n);
                                ffi::lua_pushboolean(l, 0);
                                ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                                return 0;
                            }
                        }
                        ffi::lua_settop(l, n);
                        ffi::lua_pushboolean(l, 0);
                        ffi::lua_pushstring(l, c"internal error (stack)".as_ptr());
                        return 0;
                    }
                    Ok(Some(Err(e))) => {
                        signal_timing::flush_immediate(lua);
                        // (as `checked` words a method's failure)
                        let m = raw_error_message(&e);
                        ffi::lua_pushboolean(l, 0);
                        ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                        return 0;
                    }
                    Err(_) => return -1,
                }
            }
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut args = MultiValue::with_capacity(n as usize);
                for i in 1..=n {
                    args.push_back(stack_value(lua, l, i, slot)?);
                }
                namecall(lua, name, atom, args)
            }));
            let out = match res {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => {
                    let m = describe_error(&e);
                    ffi::lua_pushboolean(l, 0);
                    ffi::lua_pushlstring(l, m.as_ptr() as *const _, m.len());
                    return 0;
                }
                Err(_) => {
                    ffi::lua_pushboolean(l, 0);
                    ffi::lua_pushstring(l, c"internal error".as_ptr());
                    return 0;
                }
            };
            ffi::luaL_checkstack(l, out.len() as std::ffi::c_int + 2, std::ptr::null());
            for v in out {
                if !push_value(lua, l, slot, v) {
                    ffi::lua_settop(l, n);
                    ffi::lua_pushboolean(l, 0);
                    ffi::lua_pushstring(l, c"internal error (stack)".as_ptr());
                    return 0;
                }
            }
            0
        })
    }
}

/// The Instance `__namecall` fast path and its data.
pub(super) fn fast_namecall_fn(lua: &Lua) -> Option<(crate::cmeta::FastCall, [Value; 4])> {
    let (_, data) = fast_index_fn(lua)?;
    Some((fast_namecall as crate::cmeta::FastCall, data))
}

#[cfg(test)]
mod fast_traversal_tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::{doc::Document, log::Level};

    #[test]
    fn inline_class_probe_and_fast_traversal_match_studio() {
        let mut d = Document::new_place();
        let ws = d.workspace().expect("Workspace");
        // Small parent (<= 16 children, stack path) and large parent (> 16, heap path).
        let small = d.insert(ws, InstanceBuilder::new("Folder").with_name("Small"));
        for i in 0..5 {
            let m = d.insert(small, InstanceBuilder::new("Model").with_name(format!("M{i}")));
            d.insert(m, InstanceBuilder::new("Humanoid"));
            d.insert(m, InstanceBuilder::new("Part"));
            d.insert(m, InstanceBuilder::new("Weld"));
        }
        let large = d.insert(ws, InstanceBuilder::new("Folder").with_name("Large"));
        for i in 0..24 {
            d.insert(large, InstanceBuilder::new(if i % 3 == 0 { "Part" } else { "IntValue" }));
        }
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.insert(
            sss,
            InstanceBuilder::new("Script").with_property(
                "Source",
                r#"
                    local hums, parts, total = 0, 0, 0
                    local function walk(obj)
                        total += 1
                        assert(type(obj.ClassName) == "string" and #obj.ClassName > 0)
                        if obj:IsA("Humanoid") then
                            hums += 1
                            assert(obj.ClassName == "Humanoid")
                        elseif obj:IsA("BasePart") then
                            parts += 1
                        end
                        for _, child in pairs(obj:GetChildren()) do
                            walk(child)
                        end
                    end
                    walk(workspace.Small)
                    assert(hums == 5 and parts == 5 and total == 21, string.format("small %d %d %d", hums, parts, total))
                    local lk = workspace.Large:GetChildren()
                    assert(#lk == 24)
                    local lp = 0
                    for i = 1, #lk do
                        if lk[i]:IsA("BasePart") then lp += 1 end
                    end
                    assert(lp == 8)
                    -- Destroyed instance keeps its immutable ClassName / IsA.
                    local tmp = Instance.new("Part", workspace)
                    tmp:Destroy()
                    assert(tmp.ClassName == "Part" and tmp:IsA("BasePart") and not tmp:IsA("Humanoid"))
                    print("fast traversal ok")
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        assert!(probe_layout(&rt.lua).is_some(), "LInst/LObj inline class userdata layout must match probe_layout");
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().all(|(lvl, _)| *lvl != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("fast traversal ok")), "{out:?}");
    }
}
