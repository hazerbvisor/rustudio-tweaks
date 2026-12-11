//! The global environment as Roblox game scripts observe it (Studio probes,
//! measured against Studio 0.744; anti-cheats such as an admin script probe these).
//!
//! * A script's environment holds exactly `_G`, `shared` and `script`; its
//!   metatable is locked ("The metatable is locked") and reads through to a
//!   public table: the host globals minus rustudio's own helpers
//!   (`__rs_*`, `__ac_*`, …), which stay in the real globals where the
//!   prelude, library.luau and the domains find them.
//! * `_G` is its own per-VM table (not the environment), `shared` another.
//! * Engine Lua (chunks named `=rustudio.*`) reads as C functions to
//!   scripts: the vendored Luau's `luaG_isengine` (debug.info, tracebacks,
//!   getfenv/setfenv, error positions). Threads keep the host globals (mlua's
//!   `Lua::globals` reads the running thread's), so getfenv never hands those
//!   out: it answers the environment of the nearest script frame instead
//!   (registry `rs_public_env` when there is none).
//! * tostring of address-bearing values prints Luau's encoded pointer
//!   (`lua_setpointerencodekey`, as Roblox does) with a random key per VM.
//! * collectgarbage/loadstring/version/require/task.cancel… as measured.

use mlua::{ffi, Function, Lua, Table, Thread, Value};
use std::ffi::CStr;
use std::os::raw::{c_char, c_int};

/// The compatibility version Studio reports.
pub const VERSION: &str = "0.744.0.7441077";
pub const LOCKED: &str = "The metatable is locked";

unsafe extern "C-unwind" {
    // vendor/luau0-src lapi.cpp (rustudio patch)
    fn lua_setcfunctionname(l: *mut ffi::lua_State, idx: c_int, name: *const c_char);
    // vendor/luau0-src lbaselib.cpp (rustudio patch)
    fn lua_rsthreadenv(l: *mut ffi::lua_State) -> c_int;
}

/// The running thread's Roblox-visible `getfenv(0)` table, without clearing
/// `safeenv` (so `RBXScriptSignal:Connect` can preserve the connector's
/// environment when invoking wrapper closures such as Roact's
/// `SingleEventManager`).
pub fn current_thread_env(lua: &Lua) -> Option<Table> {
    unsafe {
        lua.exec_raw::<Value>((), |l| {
            if lua_rsthreadenv(l) == 0 {
                ffi::lua_pushnil(l);
            }
        })
        .ok()
        .and_then(|v| match v {
            Value::Table(t) => Some(t),
            _ => None,
        })
    }
}

thread_local! {
    static MEM_CAT_NONEMPTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MEM_CATS: std::cell::RefCell<rustc_hash::FxHashMap<usize, String>> =
        std::cell::RefCell::new(rustc_hash::FxHashMap::default());
}

#[inline]
pub(crate) fn set_memory_category(thread_ptr: usize, tag: String) -> Option<String> {
    MEM_CAT_NONEMPTY.with(|f| f.set(true));
    MEM_CATS.with(|m| m.borrow_mut().insert(thread_ptr, tag))
}

#[inline]
pub(crate) fn get_memory_category(thread_ptr: usize) -> Option<String> {
    if !MEM_CAT_NONEMPTY.with(|f| f.get()) {
        return None;
    }
    MEM_CATS.with(|m| m.borrow().get(&thread_ptr).cloned())
}

#[inline]
pub(crate) fn inherit_memory_category(parent_ptr: usize, child_ptr: usize) {
    if !MEM_CAT_NONEMPTY.with(|f| f.get()) {
        return;
    }
    MEM_CATS.with(|m| {
        let mut map = m.borrow_mut();
        if let Some(tag) = map.get(&parent_ptr).cloned() {
            map.insert(child_ptr, tag);
        }
    });
}

#[inline]
pub(crate) fn forget_memory_category(thread_ptr: usize) {
    if !MEM_CAT_NONEMPTY.with(|f| f.get()) {
        return;
    }
    MEM_CATS.with(|m| {
        let mut map = m.borrow_mut();
        map.remove(&thread_ptr);
        if map.is_empty() {
            MEM_CAT_NONEMPTY.with(|f| f.set(false));
        }
    });
}

/// Zero-overhead raw-state version of `current_thread_env`: returns `None` when
/// the thread has no custom `setfenv(0, ...)` table OR when that table is already
/// `rawequal` to the handler function's own environment at `fn_idx` (in which case
/// Luau's `threadenv()` naturally returns that exact env from the handler's frame
/// without touching `rs_thread_envs` or holding a `Table` registry ref).
#[inline]
pub(crate) unsafe fn current_thread_env_at(
    lua: &Lua,
    l: *mut ffi::lua_State,
    fn_idx: std::ffi::c_int,
) -> Option<Table> {
    unsafe {
        if ffi::lua_checkstack(l, 2) == 0 || lua_rsthreadenv(l) == 0 {
            return None;
        }
        ffi::lua_getfenv(l, fn_idx);
        if ffi::lua_rawequal(l, -1, -2) != 0 {
            ffi::lua_pop(l, 2);
            return None;
        }
        ffi::lua_pop(l, 1);
        let v = lua.exec_raw_lua(|raw| {
            let cur = raw.state();
            if cur == l {
                let val = raw.rs_stack_value(-1).ok();
                ffi::lua_pop(l, 1);
                val
            } else {
                ffi::lua_xmove(l, cur, 1);
                let val = raw.rs_stack_value(-1).ok();
                ffi::lua_pop(cur, 1);
                val
            }
        });
        match v {
            Some(Value::Table(t)) => Some(t),
            _ => None,
        }
    }
}

/// Records (or clears) the Roblox-visible `getfenv(0)` environment for `th`
/// in registry `"rs_thread_envs"` (checked by `lbaselib.cpp:threadenv`).
pub fn set_thread_env(lua: &Lua, th: &Thread, env: Option<&Table>) {
    let Ok(tbl) = lua.named_registry_value::<Table>("rs_thread_envs") else { return };
    let val = match env {
        Some(t) => Value::Table(t.clone()),
        None => Value::Nil,
    };
    let _ = tbl.raw_set(th.clone(), val);
}

/// Per-VM pointer-encoding key. Studio's addresses are 16 lowercase hex
/// digits, stable for a live object, different between its server and
/// client VMs and between runs; a freed object's address can come back
/// (two fresh buffers printed the same). Luau's own encoder (a 4-round
/// Feistel over SipHash) keyed at random gives all of that.
pub fn init_vm(lua: &Lua) {
    use std::hash::{BuildHasher, Hasher};
    let mut words = [0u64; 4];
    for (i, w) in words.iter_mut().enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_usize(lua as *const Lua as usize);
        h.write_u128(
            rustudio_core::time::SystemTime::now()
                .duration_since(rustudio_core::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        *w = h.finish() | 2; // never one of the identity keys (1,0,0,0)/(0,1,0,0)
    }
    unsafe {
        let _ = lua.exec_raw::<()>((), |l| {
            ffi::lua_setpointerencodekey(l, words[0], words[1], words[2], words[3]);
        });
    }
}

/// Globals that are rustudio's and absent in Studio (Studio probes
/// "Internal globals visible to game scripts" and the inventory rows Studio
/// reads as nil). `_G` and `shared` live in each script environment itself.
pub fn hidden(name: &str) -> bool {
    if TEST_INTERNALS.with(|t| t.get()) && name.starts_with("__") {
        return false;
    }
    name.starts_with("__")
        || matches!(
            name,
            "_G" | "shared" | "LoadLibrary" | "integer" | "dialog_ui" | "textgen_start" | "web_get"
        )
}

// Unit tests of engine domains drive internals (`__rs_pages_list`,
// `__ac_test_collect`…) from game scripts; this module's own tests turn
// that off to see what Studio's scripts see. Off by default outside a test
// build (and in the engine library as studio's or player's tests see it:
// they call `show_internals(true)`), so the shipped binary never shows them.
thread_local! {
    pub static TEST_INTERNALS: std::cell::Cell<bool> = const { std::cell::Cell::new(cfg!(test)) };
}

/// Shows (or hides) rustudio's `__…` internals to scripts in this thread's
/// VMs. Studio's plugin and animation tests drive internals from scripts and
/// call this; nothing in the shipped binary does.
#[doc(hidden)]
pub fn show_internals(on: bool) {
    TEST_INTERNALS.with(|t| t.set(on));
}

fn reg<T: mlua::FromLua>(lua: &Lua, key: &str) -> mlua::Result<T> {
    lua.named_registry_value(key)
}

/// A C function named `name` (debug.info "n", argument errors).
fn named_c(lua: &Lua, name: &str, f: ffi::lua_CFunction) -> mlua::Result<Function> {
    let name = std::ffi::CString::new(name).unwrap();
    unsafe {
        lua.exec_raw::<Function>((), |l| {
            ffi::lua_pushcclosurek(l, f, name.as_ptr(), 0, None);
        })
    }
}

/// Gives a C function (an mlua callback) its debug name if it has none.
fn name_function(lua: &Lua, f: &Function, name: &str) {
    let Ok(cname) = std::ffi::CString::new(name) else { return };
    unsafe {
        let _ = lua.exec_raw::<()>(f.clone(), |l| {
            let mut ar: ffi::lua_Debug = std::mem::zeroed();
            if ffi::lua_getinfo(l, -1, c"sn".as_ptr(), &mut ar) != 0
                && !ar.what.is_null()
                && CStr::from_ptr(ar.what).to_bytes() == b"C"
                && (ar.name.is_null() || *ar.name == 0)
            {
                lua_setcfunctionname(l, -1, cname.as_ptr());
            }
        });
    }
}

/// A distinct C function named `name` that forwards to `inner` (Studio's
/// `Spawn`/`Delay`/`ElapsedTime` are their own functions, not aliases).
unsafe extern "C-unwind" fn forward(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        let n = ffi::lua_gettop(l);
        ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
        ffi::lua_insert(l, 1);
        ffi::lua_call(l, n, ffi::LUA_MULTRET);
        ffi::lua_gettop(l)
    }
}

fn forwarder(lua: &Lua, name: &str, inner: Function) -> mlua::Result<Function> {
    let name = std::ffi::CString::new(name).unwrap();
    unsafe {
        lua.exec_raw::<Function>(inner, |l| {
            ffi::lua_pushcclosurek(l, forward, name.as_ptr(), 1, None);
        })
    }
}

/// Raises `msg` at the caller's position, as luaL_error from a C function.
unsafe fn raise_at_caller(l: *mut ffi::lua_State, msg: &CStr) -> ! {
    unsafe {
        ffi::lua_settop(l, 0);
        ffi::luaL_where(l, 1);
        ffi::lua_pushstring(l, msg.as_ptr());
        ffi::lua_concat(l, 2);
        ffi::lua_error(l)
    }
}

/// collectgarbage: only "count" (KiB, a whole number equal to gcinfo()).
unsafe extern "C-unwind" fn collectgarbage(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        let mut len = 0usize;
        let s = ffi::luaL_checklstring(l, 1, &mut len);
        if std::slice::from_raw_parts(s as *const u8, len) == b"count" {
            ffi::lua_pushnumber(l, ffi::lua_gc(l, ffi::LUA_GCCOUNT, 0) as f64);
            return 1;
        }
        raise_at_caller(l, c"collectgarbage must be called with 'count'; use gcinfo() instead")
    }
}

/// Roblox `loadstring(code, chunkname?)`: unavailable on clients and on servers
/// unless `ServerScriptService.LoadStringEnabled` is true. Compiles text-mode
/// Luau with C-string NUL termination and the caller's environment.
unsafe extern "C-unwind" fn loadstring(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        let lua = Lua::get_or_init_from_ptr(l);
        let enabled = lua
            .with_app_data_ref::<crate::runtime::World, _>(|w| {
                if w.side != crate::runtime::Side::Server {
                    return false;
                }
                let Some(d) = w.doc.as_ref() else { return false };
                let Some(sss) = d.find_child(d.dom.root_ref(), "ServerScriptService") else {
                    return false;
                };
                matches!(
                    d.prop(sss, "LoadStringEnabled"),
                    Some(rbx_dom_weak::types::Variant::Bool(true))
                )
            })
            .unwrap_or(false);
        if !enabled {
            ffi::lua_settop(l, 0);
            ffi::lua_pushstring(l, c"loadstring() is not available".as_ptr());
            ffi::lua_error(l);
        }
        if crate::runtime::security::is_sandboxed_state(l) {
            if let Err(e) = crate::runtime::security::sandbox_check_loadstring_state(&lua, l) {
                let msg = crate::runtime::error_message(&e);
                ffi::lua_settop(l, 0);
                ffi::lua_pushlstring(l, msg.as_ptr() as *const c_char, msg.len());
                drop(msg);
                ffi::lua_error(l);
            }
        }
        let n = ffi::lua_gettop(l);
        if n < 1 {
            ffi::luaL_where(l, 1);
            ffi::lua_pushstring(l, c"missing argument #1 to 'loadstring' (string expected)".as_ptr());
            ffi::lua_concat(l, 2);
            ffi::lua_error(l);
        }
        let ty1 = ffi::lua_type(l, 1);
        if ty1 != ffi::LUA_TSTRING && ty1 != ffi::LUA_TNUMBER {
            let got = crate::dtmeta::type_name_at_public(l, 1);
            let msg = format!("invalid argument #1 to 'loadstring' (string expected, got {got})");
            ffi::luaL_where(l, 1);
            ffi::lua_pushlstring(l, msg.as_ptr() as *const c_char, msg.len());
            drop(msg);
            ffi::lua_concat(l, 2);
            ffi::lua_error(l);
        }
        let mut src_len = 0usize;
        let src_ptr = ffi::lua_tolstring(l, 1, &mut src_len);
        let src_full = if src_ptr.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(src_ptr as *const u8, src_len)
        };
        // Roblox's loadstring uses luaL_checkstring (C-string truncated at first NUL).
        let src_bytes = match src_full.iter().position(|&b| b == 0) {
            Some(i) => &src_full[..i],
            None => src_full,
        };
        let chunk_bytes: Vec<u8> = if n >= 2 && ffi::lua_type(l, 2) != ffi::LUA_TNIL {
            let ty2 = ffi::lua_type(l, 2);
            if ty2 != ffi::LUA_TSTRING && ty2 != ffi::LUA_TNUMBER {
                let got = crate::dtmeta::type_name_at_public(l, 2);
                let msg = format!("invalid argument #2 to 'loadstring' (string expected, got {got})");
                ffi::luaL_where(l, 1);
                ffi::lua_pushlstring(l, msg.as_ptr() as *const c_char, msg.len());
                drop(msg);
                ffi::lua_concat(l, 2);
                ffi::lua_error(l);
            }
            let mut clen = 0usize;
            let cptr = ffi::lua_tolstring(l, 2, &mut clen);
            let cfull = if cptr.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(cptr as *const u8, clen)
            };
            match cfull.iter().position(|&b| b == 0) {
                Some(i) => cfull[..i].to_vec(),
                None => cfull.to_vec(),
            }
        } else {
            src_bytes.to_vec()
        };
        let chunk_name = String::from_utf8_lossy(&chunk_bytes).into_owned();
        // Capture the caller's environment before compiling.
        let mut ar: ffi::lua_Debug = std::mem::zeroed();
        let mut level = 1;
        let mut has_env = false;
        while ffi::lua_getinfo(l, level, c"sf".as_ptr(), &mut ar) != 0 {
            let lua_fn = !ar.what.is_null()
                && CStr::from_ptr(ar.what).to_bytes() != b"C"
                && !ar.source.is_null()
                && !CStr::from_ptr(ar.source).to_bytes().starts_with(b"=rustudio.");
            if lua_fn {
                ffi::lua_getfenv(l, -1);
                if ffi::lua_istable(l, -1) != 0 {
                    ffi::lua_remove(l, -2);
                    has_env = true;
                    break;
                }
                ffi::lua_pop(l, 1);
            }
            ffi::lua_pop(l, 1);
            level += 1;
        }
        if !has_env {
            ffi::lua_pushvalue(l, ffi::LUA_GLOBALSINDEX);
        }
        let env_idx = ffi::lua_gettop(l);
        let res = lua
            .load(src_bytes)
            .set_mode(mlua::chunk::ChunkMode::Text)
            .set_name(chunk_name)
            .into_function();
        match res {
            Ok(func) => {
                lua.exec_raw_lua(|raw| {
                    let cur = raw.state();
                    let _ = raw.push(&func);
                    if cur != l {
                        ffi::lua_xmove(cur, l, 1);
                    }
                });
                ffi::lua_pushvalue(l, env_idx);
                ffi::lua_setfenv(l, -2);
                ffi::lua_remove(l, env_idx);
                1
            }
            Err(e) => {
                ffi::lua_remove(l, env_idx);
                let raw_msg = match &e {
                    mlua::Error::SyntaxError { message, .. } => {
                        message.strip_prefix("syntax error: ").unwrap_or(message).to_string()
                    }
                    other => other.to_string(),
                };
                ffi::lua_pushnil(l);
                ffi::lua_pushlstring(l, raw_msg.as_ptr() as *const c_char, raw_msg.len());
                2
            }
        }
    }
}

unsafe extern "C-unwind" fn version(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        ffi::lua_pushlstring(l, VERSION.as_ptr() as *const c_char, VERSION.len());
        1
    }
}

/// task.cancel(running thread) fails in Studio ("cannot cancel thread").
unsafe extern "C-unwind" fn task_cancel(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        if ffi::lua_type(l, 1) != ffi::LUA_TTHREAD {
            ffi::luaL_typeerror(l, 1, c"thread".as_ptr());
        }
        let co = ffi::lua_tothread(l, 1);
        let st = ffi::lua_costatus(l, co);
        if co == l || st == ffi::LUA_CORUN || st == ffi::LUA_CONOR {
            raise_at_caller(l, c"cannot cancel thread");
        }
        forward(l)
    }
}

/// Pushes the environment of the function that called require (level 2:
/// the C function asking, require, its caller), read without getfenv
/// (which would clear the caller's safeenv and with it Luau's fast paths);
/// with only C frames below (pcall(require, "./x")), the thread's globals.
unsafe fn push_caller_env(l: *mut ffi::lua_State) {
    unsafe {
        ffi::lua_settop(l, 0);
        let mut ar: ffi::lua_Debug = std::mem::zeroed();
        let mut level = 2;
        while ffi::lua_getinfo(l, level, c"sf".as_ptr(), &mut ar) != 0 {
            let lua_fn = !ar.what.is_null()
                && CStr::from_ptr(ar.what).to_bytes() != b"C"
                && !ar.source.is_null()
                && !CStr::from_ptr(ar.source).to_bytes().starts_with(b"=rustudio.");
            if lua_fn {
                ffi::lua_getfenv(l, -1);
                if ffi::lua_istable(l, -1) != 0 {
                    return;
                }
                ffi::lua_pop(l, 1);
            }
            ffi::lua_pop(l, 1);
            level += 1;
        }
        ffi::lua_pushvalue(l, ffi::LUA_GLOBALSINDEX);
    }
}

/// `__rs_caller_script()` for require-by-string: the `script` of the
/// function that called require.
unsafe extern "C-unwind" fn caller_script(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        push_caller_env(l);
        ffi::lua_pushstring(l, c"script".as_ptr());
        ffi::lua_rawget(l, -2);
        1
    }
}

/// `__rs_caller_vm()` for require: the Luau VM (`actor_vm`) of the function
/// that called require, nil for the main one.
unsafe extern "C-unwind" fn caller_vm(l: *mut ffi::lua_State) -> c_int {
    unsafe {
        push_caller_env(l);
        ffi::lua_pushstring(l, c"rs_env_vm".as_ptr());
        ffi::lua_rawget(l, ffi::LUA_REGISTRYINDEX);
        if ffi::lua_istable(l, -1) == 0 {
            ffi::lua_pushnil(l);
            return 1;
        }
        ffi::lua_pushvalue(l, -2);
        ffi::lua_rawget(l, -2);
        1
    }
}

/// Seconds east of UTC for the local zone now (Studio's tick() is local
/// time: it differs from os.time() by the zone offset).
fn local_offset() -> f64 {
    chrono::Local::now().offset().local_minus_utc() as f64
}

/// Combining marks / joiners that extend the previous grapheme (an
/// approximation of UAX #29 sufficient for Latin/Cyrillic/emoji text).
fn extends(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x0610..=0x061A | 0x064B..=0x065F
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
        | 0x200C | 0x200D | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F
        | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
}

/// Installs the script-visible globals. `public` is the table script
/// environments read through (the runtime's `rustudio_shared`).
pub fn install(lua: &Lua, public: &Table) -> mlua::Result<()> {
    let g = lua.globals();

    // _G: its own table per VM, shared by every script of the main VM on
    // this side; an Actor's scripts have their VM's (`actor_vm`), which
    // each of their environments maps to here (weakly).
    let script_g = lua.create_table()?;
    lua.set_named_registry_value("rs_script_G", script_g)?;
    lua.set_named_registry_value("rs_actor_vms", lua.create_table()?)?;
    let env_vm = lua.create_table()?;
    let weak_keys = lua.create_table()?;
    weak_keys.raw_set("__mode", "k")?;
    env_vm.set_metatable(Some(weak_keys))?;
    lua.set_named_registry_value("rs_env_vm", env_vm)?;

    // The environments' shared, locked metatable.
    let env_mt = lua.create_table()?;
    env_mt.raw_set("__index", public.clone())?;
    env_mt.raw_set("__metatable", LOCKED)?;
    lua.set_named_registry_value("rs_env_mt", env_mt)?;

    // Names set on the host globals after a sync still resolve (unless
    // they're rustudio's).
    let host = g.clone();
    let fallback = lua.create_function(move |_, (_t, k): (Value, Value)| {
        if let Value::String(s) = &k {
            if hidden(&s.to_string_lossy()) {
                return Ok(Value::Nil);
            }
        }
        host.raw_get::<Value>(k)
    })?;
    let pmt = lua.create_table()?;
    pmt.raw_set("__index", fallback)?;
    pmt.raw_set("__metatable", LOCKED)?;
    public.set_metatable(Some(pmt))?;

    // What getfenv answers in place of the host globals (vendor lbaselib).
    let default_env = new_env(lua, None)?;
    lua.set_named_registry_value("rs_public_env", default_env)?;

    // Weak-keyed map of thread -> Roblox-visible getfenv(0) environment
    // (inherited from the connecting thread by RBXScriptSignal handlers).
    let thread_envs = lua.create_table()?;
    let te_mt = lua.create_table()?;
    te_mt.raw_set("__mode", "k")?;
    thread_envs.set_metatable(Some(te_mt))?;
    lua.set_named_registry_value("rs_thread_envs", thread_envs)?;

    // The string metatable is locked as well.
    unsafe {
        lua.exec_raw::<()>((), |l| {
            ffi::lua_pushstring(l, c"".as_ptr());
            if ffi::lua_getmetatable(l, -1) != 0 {
                ffi::lua_pushstring(l, c"__metatable".as_ptr());
                ffi::lua_pushstring(l, c"The metatable is locked".as_ptr());
                ffi::lua_rawset(l, -3);
            }
        })?;
    }

    // require-by-string's context.
    g.raw_set("__rs_caller_script", named_c(lua, "", caller_script)?)?;
    g.raw_set("__rs_caller_vm", named_c(lua, "", caller_vm)?)?;

    // Studio's debug and utf8 extras. The dump hooks refuse game scripts
    // with Studio's messages; dumpcodesize answers the command bar.
    let debug: Table = g.raw_get("debug")?;
    for (name, refusal) in [
        ("dumpcodesize", "dumpcodesize can only be called from CommandBar"),
        ("dumpheap", "debug.dumpheap is not enabled."),
        ("dumprefs", "debug.dumprefs is not enabled."),
        ("tracerefs", "debug.tracerefs is not enabled."),
    ] {
        if debug.raw_get::<Value>(name)?.is_nil() {
            let inner = lua.create_function(move |lua, ()| {
                use crate::runtime::security;
                if name == "dumpcodesize" && security::current(lua) == security::COMMAND {
                    return Ok(());
                }
                Err(mlua::Error::RuntimeError(refusal.to_owned()))
            })?;
            debug.raw_set(name, crate::cmeta::wrap_named(lua, name, inner)?)?;
        }
    }
    let loadmodule = lua.create_function(crate::runtime::load_module_for_debug)?;
    debug.raw_set("loadmodule", crate::cmeta::wrap_named(lua, "loadmodule", loadmodule)?)?;
    let default_cat = |lua: &Lua| -> String {
        let st = lua.exec_raw_lua(|raw| raw.state());
        let Some(owner) = (unsafe { crate::runtime::security::script_of_state(lua, st) }) else {
            return String::new();
        };
        lua.app_data_ref::<crate::runtime::World>()
            .and_then(|w| w.doc.as_ref().and_then(|d| d.dom.get_by_ref(owner)).map(|i| i.name.clone()))
            .unwrap_or_default()
    };
    let setmem = lua.create_function(move |lua, tag: String| {
        let k = lua.exec_raw_lua(|raw| raw.state() as usize);
        let prev = set_memory_category(k, tag).unwrap_or_else(|| default_cat(lua));
        Ok(prev)
    })?;
    debug.raw_set("setmemorycategory", crate::cmeta::wrap_named(lua, "setmemorycategory", setmem)?)?;
    debug.raw_set(
        "resetmemorycategory",
        lua.create_function(|lua, ()| {
            let k = lua.exec_raw_lua(|raw| raw.state() as usize);
            forget_memory_category(k);
            Ok(())
        })?,
    )?;
    debug.raw_set(
        "getmemorycategory",
        lua.create_function(move |lua, ()| {
            let k = lua.exec_raw_lua(|raw| raw.state() as usize);
            Ok(get_memory_category(k).unwrap_or_else(|| default_cat(lua)))
        })?,
    )?;
    let utf8: Table = g.raw_get("utf8")?;
    let graphemes = lua.create_function(|lua, (s, i, j): (mlua::LuaString, Option<i64>, Option<i64>)| {
        let bytes = s.as_bytes();
        let len = bytes.len() as i64;
        let norm = |v: i64| if v < 0 { len + v + 1 } else { v };
        let start = norm(i.unwrap_or(1));
        // j = 0 clamps up to the first byte, as in Lua: Studio returns the
        // first cluster for utf8.graphemes(s, 1, 0).
        let end = norm(j.unwrap_or(len)).min(len).max(if len > 0 { 1 } else { 0 });
        let mut spans: Vec<(usize, usize)> = Vec::new();
        if start >= 0 && end >= 1 && start <= end {
            // Studio returns whole clusters intersecting the byte range.
            // Segment before applying it: a bound can cut a code point
            // or fall inside a cluster without creating a new boundary.
            let text = String::from_utf8_lossy(&bytes);
            for (off, c) in text.char_indices() {
                let a = off + 1;
                let b = off + c.len_utf8();
                match spans.last_mut() {
                    Some(last) if extends(c) || text[..off].ends_with('\u{200D}') => last.1 = b,
                    _ if a as i64 > end => break,
                    _ => spans.push((a, b)),
                }
            }
        }
        let mut it = spans.into_iter().skip_while(move |&(_, b)| (b as i64) < start);
        lua.create_function_mut(move |_, ()| {
            Ok(match it.next() {
                Some((a, b)) => (Some(a as i64), Some(b as i64)),
                None => (None, None),
            })
        })
    })?;
    utf8.raw_set("graphemes", crate::cmeta::wrap_named(lua, "graphemes", graphemes)?)?;
    // (No Unicode tables in rustudio: text passes through unchanged.)
    let nfc = lua.create_function(|_, s: mlua::LuaString| Ok(s))?;
    let nfd = lua.create_function(|_, s: mlua::LuaString| Ok(s))?;
    utf8.raw_set("nfcnormalize", crate::cmeta::wrap_named(lua, "nfcnormalize", nfc)?)?;
    utf8.raw_set("nfdnormalize", crate::cmeta::wrap_named(lua, "nfdnormalize", nfd)?)?;
    // task.cancel refuses the running thread.
    let task: Table = g.raw_get("task")?;
    if let Ok(inner) = task.raw_get::<Function>("cancel") {
        let f = unsafe {
            lua.exec_raw::<Function>(inner, |l| {
                ffi::lua_pushcclosurek(l, task_cancel, c"cancel".as_ptr(), 1, None);
            })
        }?;
        task.raw_set("cancel", f)?;
    }

    sync(lua)
}

/// Copies the host globals scripts may see into the public table and puts
/// Studio's own versions of the measured globals over them. Call again
/// after the host globals change (bind_globals).
pub fn sync(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    let public: Table = reg(lua, "rustudio_shared")?;
    // Aliases (ypcall = pcall, Spawn = spawn…) must not name the original.
    for n in ["spawn", "delay", "elapsedTime", "pcall", "typeof"] {
        if let Ok(f) = g.raw_get::<Function>(n) {
            name_function(lua, &f, n);
        }
    }
    for pair in g.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let Value::String(name) = &k else { continue };
        let name = name.to_string_lossy();
        if hidden(&name) {
            continue;
        }
        if let Value::Function(f) = &v {
            name_function(lua, f, &name);
        }
        public.raw_set(k, v)?;
    }
    // Library functions keep their own names (task.spawn → "spawn", os.clock).
    for lib in ["task", "os", "debug", "coroutine", "string", "math", "table", "utf8", "buffer", "bit32", "vector", "Instance"] {
        if let Ok(t) = g.raw_get::<Table>(lib) {
            for pair in t.pairs::<Value, Value>() {
                let (k, v) = pair?;
                if let (Value::String(n), Value::Function(f)) = (&k, &v) {
                    name_function(lua, f, &n.to_string_lossy());
                }
            }
        }
    }
    public.raw_set("_VERSION", "Luau")?;
    public.raw_set("collectgarbage", named_c(lua, "collectgarbage", collectgarbage)?)?;
    public.raw_set("loadstring", named_c(lua, "loadstring", loadstring)?)?;
    public.raw_set("version", named_c(lua, "version", version)?)?;
    public.raw_set("Version", named_c(lua, "Version", version)?)?;
    // elapsedTime: seconds since the process started (Studio's includes its
    // whole session), not game time; tick(): local wall time.
    let since = crate::runtime::process_start();
    // (--fixed-dt: both on the simulated clock, crates/rustudio-core/src/sim_clock.rs)
    let elapsed = lua.create_function(move |_, ()| {
        Ok(rustudio_core::sim_clock::seconds().unwrap_or_else(|| since.elapsed().as_secs_f64()))
    })?;
    name_function(lua, &elapsed, "elapsedTime");
    public.raw_set("ElapsedTime", forwarder(lua, "ElapsedTime", elapsed.clone())?)?;
    public.raw_set("elapsedTime", elapsed)?;
    let tick = lua.create_function(|_, ()| Ok(rustudio_core::sim_clock::epoch_secs() + local_offset()))?;
    name_function(lua, &tick, "tick");
    public.raw_set("tick", tick)?;
    for (alias, of) in [("Spawn", "spawn"), ("Delay", "delay"), ("Wait", "wait"), ("Stats", "stats")] {
        if let Ok(f) = g.raw_get::<Function>(of) {
            public.raw_set(alias, forwarder(lua, alias, f)?)?;
        }
    }
    Ok(())
}

/// A script environment: `_G`, `shared`, `script` and nothing else, locked,
/// reading through to the public globals. Flagged safe for Luau's fast
/// paths (Luau clears it if the script calls getfenv/setfenv).
pub fn new_env(lua: &Lua, script: Option<Value>) -> mlua::Result<Table> {
    new_env_in(lua, script, None)
}

/// Gives a privileged environment (a CoreScript's, a plugin's) its own `_G`
/// and `shared`, apart from the game scripts' ones, so a game script can't
/// leave a value there for privileged code to call at its identity.
pub fn use_privileged_globals(lua: &Lua, env: &Table) -> mlua::Result<()> {
    let table = |key: &str| -> mlua::Result<Table> {
        match lua.named_registry_value::<Option<Table>>(key)? {
            Some(t) => Ok(t),
            None => {
                let t = lua.create_table()?;
                lua.set_named_registry_value(key, t.clone())?;
                Ok(t)
            }
        }
    };
    env.raw_set("_G", table("rs_privileged_G")?)?;
    env.raw_set("shared", table("rs_privileged_shared")?)?;
    Ok(())
}

/// A privileged environment (CoreScripts, plugins): as `new_env`, with its
/// own `_G` and `shared`.
pub fn new_privileged_env(lua: &Lua, script: Option<Value>) -> mlua::Result<Table> {
    let env = new_env(lua, script)?;
    use_privileged_globals(lua, &env)?;
    Ok(env)
}

/// `new_env` in a given Luau VM: `vm` (`actor_vm`) for a script under an
/// Actor or a module it requires, None for the main one.
pub fn new_env_in(lua: &Lua, script: Option<Value>, vm: Option<&Table>) -> mlua::Result<Table> {
    let env = lua.create_table_with_capacity(0, 4)?;
    match vm {
        Some(vm) => {
            env.raw_set("_G", vm.raw_get::<Table>("G")?)?;
            env.raw_set("shared", vm.raw_get::<Table>("shared")?)?;
            reg::<Table>(lua, "rs_env_vm")?.raw_set(&env, vm)?;
        }
        None => {
            env.raw_set("_G", reg::<Table>(lua, "rs_script_G")?)?;
            env.raw_set("shared", lua.globals().raw_get::<Value>("shared")?)?;
        }
    }
    if let Some(s) = script {
        env.raw_set("script", s)?;
    }
    env.set_metatable(Some(reg::<Table>(lua, "rs_env_mt")?))?;
    env.set_safeenv(true);
    Ok(env)
}

/// The Luau VM the scripts under `actor` run in: its own `_G`, `shared`
/// and module cache (`loaded_by` / `loading_by`, runtime.rs require), made
/// on first use. Roblox runs Actors' scripts in Luau VMs apart from the
/// main one: a script there sees neither the main VM's `_G` and `shared`
/// nor its module results, and a module it requires runs again there.
/// [verified: Roblox engineers on the DevForum, "Insufficient documentation
/// about actors" (2619278) and "Data stored in Roblox global `shared` seems
/// to cross actor boundaries" (2746571): `shared` and `_G` belong to a VM;
/// several Actors may share one, as many as the CPU has cores. Each Actor
/// getting a VM to itself is an estimate of that assignment, which the
/// engine picks and scripts can't observe]
pub fn actor_vm(lua: &Lua, actor: rbx_dom_weak::types::Ref) -> mlua::Result<Table> {
    let vms = reg::<Table>(lua, "rs_actor_vms")?;
    let key = actor.to_string();
    if let Some(vm) = vms.raw_get::<Option<Table>>(key.as_str())? {
        return Ok(vm);
    }
    let vm = lua.create_table_with_capacity(0, 4)?;
    vm.raw_set("G", lua.create_table()?)?;
    vm.raw_set("shared", lua.create_table()?)?;
    vm.raw_set("loaded_by", lua.create_table()?)?;
    vm.raw_set("loading_by", lua.create_table()?)?;
    vms.raw_set(key, &vm)?;
    Ok(vm)
}

/// The test harness's environment: scripts' `_G` and `shared`, and every
/// host global (internals included). Flagged safe like a script's, so a
/// harness chunk gets the same import and builtin fast paths (per-call
/// costs measured from it are a script's).
pub fn harness_env(lua: &Lua) -> mlua::Result<Table> {
    let env = lua.create_table()?;
    env.raw_set("_G", reg::<Table>(lua, "rs_script_G")?)?;
    env.raw_set("shared", lua.globals().raw_get::<Value>("shared")?)?;
    if let Ok(public) = reg::<Table>(lua, "rustudio_shared") {
        for name in [
            "loadstring",
            "collectgarbage",
            "version",
            "Version",
            "ElapsedTime",
            "elapsedTime",
            "tick",
            "Spawn",
            "Delay",
            "Wait",
            "Stats",
        ] {
            if let Ok(v) = public.raw_get::<Value>(name) {
                if !v.is_nil() {
                    env.raw_set(name, v)?;
                }
            }
        }
    }
    let mt = lua.create_table()?;
    mt.raw_set("__index", lua.globals())?;
    env.set_metatable(Some(mt))?;
    env.set_safeenv(true);
    Ok(env)
}

#[cfg(test)]
mod tests {
    use rustudio_core::doc::Document;
    use crate::runtime::{RunMode, Runtime, Side, World};
    use rbx_dom_weak::InstanceBuilder;

    /// Runs Scripts (server) or LocalScripts (client) for a second of game
    /// time; Output lines without their " — source" suffix.
    fn run(side: Side, scripts: &[(&str, &str)], modules: &[(&str, &str)]) -> Vec<String> {
        super::TEST_INTERNALS.with(|t| t.set(false));
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let parent = match side {
            Side::Server => d.find_child(root, "ServerScriptService").unwrap(),
            _ => {
                let sp = d.find_child(root, "StarterPlayer").unwrap();
                d.find_child(sp, "StarterPlayerScripts").unwrap()
            }
        };
        let class = if matches!(side, Side::Server) { "Script" } else { "LocalScript" };
        let refs: Vec<_> = scripts
            .iter()
            .map(|(name, src)| {
                d.dom.insert(parent, InstanceBuilder::new(class).with_name(*name).with_property("Source", src.to_string()))
            })
            .collect();
        for (name, src) in modules {
            d.dom.insert(
                refs[0],
                InstanceBuilder::new("ModuleScript").with_name(*name).with_property("Source", src.to_string()),
            );
        }
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.side = side;
        rt.enter(w);
        rt.bind_globals().unwrap();
        for r in refs {
            rt.run_script(r);
        }
        for _ in 0..60 {
            rt.step(1.0 / 60.0);
        }
        rt.leave().output.iter().map(|(_, t)| t.lines().next().unwrap_or("").split("  —").next().unwrap_or("").to_string()).collect()
    }

    fn expect(out: &[String], wants: &[&str]) {
        for want in wants {
            assert!(out.iter().any(|t| t == want), "missing {want:?} in {out:#?}");
        }
    }

    #[test]
    fn environment_is_studios() {
        let a = r#"
            local env = getfenv()
            local keys = {}
            for k in pairs(env) do table.insert(keys, tostring(k)) end
            table.sort(keys)
            print("keys", table.concat(keys, " "))
            print("mt", getmetatable(env))
            print("internals", __rs_new_signal, __ac_is_server, __rs_lua_methods, __rs_caller_script, LoadLibrary, integer)
            print("fenv", getfenv(0) == env, getfenv(print) == env, getfenv(require) == env, select(2, pcall(getfenv, 2)) == env)
            print("setfenv", pcall(setfenv, print, {}))
            _G.marker = 42
            print("G", marker, _G == env, shared == _G, rawget(env, "script") == script)
            print("version", _VERSION, version(), Version(), version ~= Version)
            shared.req = require
            task.wait(0.1)
            print("same require", rawequal(shared.req2, require))
            local ok, e = pcall(loadstring, "return 1")
            print("loadstring", ok, e)
            print("strmt", getmetatable(""))
            print("strmt set", pcall(setmetatable, "", {}))
            local cb
            workspace.ChildAdded:Connect(function() cb = getfenv(0) == env end)
            Instance.new("Part", workspace)
            task.wait(0.1)
            print("callback env", cb)
        "#;
        let b = "shared.req2 = require";
        let out = run(Side::Server, &[("A", a), ("B", b)], &[]);
        expect(
            &out,
            &[
                "keys _G script shared",
                "mt The metatable is locked",
                "internals nil nil nil nil nil nil",
                "fenv true true true true",
                "setfenv false 'setfenv' cannot change environment of given object",
                "G nil false false true",
                &format!("version Luau {v} {v} true", v = super::VERSION),
                "same require true",
                "loadstring false loadstring() is not available",
                "strmt The metatable is locked",
                "callback env true",
            ],
        );
        expect(&out, &["strmt set false invalid argument #1 to 'setmetatable' (table expected, got string)"]);
    }

    #[test]
    fn engine_functions_read_as_native() {
        let src = r#"
            local function meta(f)
                local s, l, n, a, v = debug.info(f, "slna")
                return string.format("%s %d %s %d %s", s, l, n, a, tostring(v))
            end
            for _, name in {"print", "warn", "require", "wait", "spawn", "delay", "Spawn", "Delay", "tick", "time",
                    "elapsedTime", "ElapsedTime", "collectgarbage", "loadstring", "version", "Version", "settings",
                    "stats", "UserSettings", "printidentity"} do
                print("meta", name, meta(getfenv()[name]))
            end
            for _, name in {"wait", "spawn", "defer", "delay", "cancel", "synchronize", "desynchronize"} do
                print("task", name, meta(task[name]))
            end
            print("debug", meta(debug.profilebegin), meta(os.clock))
            for _, name in {"dumpheap", "loadmodule", "setmemorycategory", "resetmemorycategory"} do
                print("debugx", name, meta(debug[name]))
            end
            print("utf8", meta(utf8.graphemes), meta(utf8.nfcnormalize))
            local tb = debug.traceback()
            print("tb clean", not tb:find("rustudio"), tb:find("ServerScriptService.T:") ~= nil)
        "#;
        let out = run(Side::Server, &[("T", src)], &[]);
        for name in [
            "print", "warn", "require", "wait", "spawn", "delay", "Spawn", "Delay", "tick", "time", "elapsedTime",
            "ElapsedTime", "collectgarbage", "loadstring", "version", "Version", "settings", "stats",
            "UserSettings", "printidentity",
        ] {
            expect(&out, &[&format!("meta {name} [C] -1 {name} 0 true")]);
        }
        for name in ["wait", "spawn", "defer", "delay", "cancel", "synchronize", "desynchronize"] {
            expect(&out, &[&format!("task {name} [C] -1 {name} 0 true")]);
        }
        expect(
            &out,
            &[
                "debug [C] -1 profilebegin 0 true [C] -1 clock 0 true",
                "debugx dumpheap [C] -1 dumpheap 0 true",
                "debugx loadmodule [C] -1 loadmodule 0 true",
                "debugx setmemorycategory [C] -1 setmemorycategory 0 true",
                "debugx resetmemorycategory [C] -1 resetmemorycategory 0 true",
                "utf8 [C] -1 graphemes 0 true [C] -1 nfcnormalize 0 true",
                "tb clean true true",
            ],
        );
    }

    #[test]
    fn tostring_scrambles_addresses() {
        let src = r#"
            local t, f, co, u, b = {}, function() end, coroutine.create(function() end), newproxy(), buffer.create(1)
            for _, v in {t, f, co, u, b} do
                local s = tostring(v)
                local hex = s:match("^%a+: 0x(%x+)$")
                print("fmt", typeof(v), hex ~= nil and #hex == 16 and hex == hex:lower(), s == tostring(v), hex:sub(1, 5) ~= "00005")
            end
            print("native", tostring(print) == tostring(print), tostring(game))
        "#;
        let out = run(Side::Server, &[("T", src)], &[]);
        for ty in ["table", "function", "thread", "userdata", "buffer"] {
            expect(&out, &[&format!("fmt {ty} true true true")]);
        }
        expect(&out, &["native true Game"]);
    }

    #[test]
    fn gc_options_are_studios() {
        let src = r#"
            print("count", collectgarbage("count") == gcinfo(), math.floor(collectgarbage("count")) == collectgarbage("count"))
            print("types", type(gcinfo()), type(collectgarbage("count")))
            for _, opt in {"collect", "stop", "step", "isrunning", "setpause", "bad"} do
                print("opt", opt, pcall(collectgarbage, opt))
            end
            print("none", pcall(collectgarbage))
            print("bool", pcall(function() return collectgarbage(true) end))
            print("num", pcall(function() return collectgarbage(23) end))
        "#;
        let out = run(Side::Server, &[("T", src)], &[]);
        let refuse = "collectgarbage must be called with 'count'; use gcinfo() instead";
        expect(&out, &["count true true", "types number number"]);
        for opt in ["collect", "stop", "step", "isrunning", "setpause", "bad"] {
            assert!(
                out.iter().any(|t| t.starts_with(&format!("opt {opt} false ")) && t.ends_with(refuse)),
                "{opt}: {out:#?}"
            );
        }
        expect(
            &out,
            &[
                "none false missing argument #1 to 'collectgarbage' (string expected)",
                "bool false ServerScriptService.T:8: invalid argument #1 to 'collectgarbage' (string expected, got boolean)",
                &format!("num false ServerScriptService.T:9: {refuse}"),
            ],
        );
    }

    /// A module still loading on another thread (it yielded) is waited for
    /// and run once, not reported as a cycle: Roblox's cycle check covers only
    /// the requires on the caller's own stack (runtime.rs `require_impl`).
    #[test]
    fn a_require_waits_for_another_threads_load() {
        let src = r#"
            local got = {}
            task.spawn(function() got[1] = require(script.Slow) end)
            task.spawn(function() got[2] = require(script.Slow) end)
            task.wait(0.5)
            print("both", got[1], got[2], _G.slow_loads)
        "#;
        let out = run(Side::Server, &[("T", src)], &[("Slow", "_G.slow_loads = (_G.slow_loads or 0) + 1 task.wait(0.1) return 'slow'")]);
        expect(&out, &["both slow slow 1"]);
    }

    #[test]
    fn require_and_scheduler_messages() {
        let src = r##"
            local function p(k, f) print(k, pcall(f)) end
            p("nil", function() return require(nil) end)
            p("table", function() return require({}) end)
            p("script", function() return require(script) end)
            p("bad path", function() return require("bad") end)
            p("cycle", function() return require(script.Cycle) end)
            p("cycle again", function() return require(script.Cycle) end)
            p("none", function() return require(script.NoResult) end)
            p("two", function() return require(script.TwoResults) end)
            p("path", function() return require("./T/Ok") end)
            p("self", function() return require("@self/Ok") end)
            p("cancel", function() return task.cancel(coroutine.running()) end)
            print("spawn", select("#", spawn(function() end)), select("#", delay(0, function() end)))
            print("task.spawn", typeof(task.spawn(function() end)), typeof(task.defer(function() end)), typeof(task.delay(0, function() end)))
            print("tick", math.abs(tick() - os.time() - (tick() - os.time())) < 1)
        "##;
        let out = run(
            Side::Server,
            &[("T", src)],
            &[
                ("Cycle", "return require(script)"),
                ("NoResult", "local x = 1"),
                ("TwoResults", "return 1, 2"),
                ("Ok", "return 'ok'"),
            ],
        );
        expect(
            &out,
            &[
                "nil false Attempted to call require with invalid argument(s).",
                "table false Attempted to call require with invalid argument(s).",
                "script false Attempted to call require with invalid argument(s).",
                "bad path false error requiring \"bad\": require path must start with a valid prefix: ./, ../, or @",
                "cycle false Requested module experienced an error while loading",
                "cycle again false Requested module experienced an error while loading",
                "none false Module code did not return exactly one value",
                "two false Module code did not return exactly one value",
                "path true ok",
                "self true ok",
                "cancel false ServerScriptService.T:13: cannot cancel thread",
                "spawn 0 0",
                "task.spawn thread thread thread",
                "Requested module was required recursively",
            ],
        );
        let client = r#"
            print("client", pcall(require, 123))
            print("client false", pcall(require, false))
        "#;
        let out = run(Side::Client, &[("C", client)], &[]);
        expect(
            &out,
            &[
                "client false require(assetId) cannot be called from a client.  assetId = 123",
                "client false false require(assetId) cannot be called from a client.  assetId = 0",
            ],
        );
    }

    #[test]
    fn ael_conformance_parity() {
        let src = r#"
            local function info_ok(fn, want_name)
                local s, l, n, pc, va = debug.info(fn, "slna")
                return s == "[C]" and l == -1 and n == want_name and pc == 0 and va == true
            end
            local function cap_idx(v)
                local f
                xpcall(function() return (v :: any).____ end, function() f = debug.info(2, "f") end)
                return f
            end
            local function cap_nc(v)
                local f
                xpcall(function() return (v :: any):____() end, function() f = debug.info(2, "f") end)
                return f
            end

            -- Missing / unregistered datatypes + debug.info + locked metatables
            local dw = DockWidgetPluginGuiInfo.new()
            assert(typeof(dw) == "DockWidgetPluginGuiInfo" and info_ok(DockWidgetPluginGuiInfo.new, "new"))
            assert(getmetatable(dw) == "The metatable is locked")

            assert(info_ok(CFrame.fromRotationBetweenVectors, "fromRotationBetweenVectors"))
            local rot = CFrame.fromRotationBetweenVectors(Vector3.xAxis, Vector3.yAxis)
            assert(typeof(rot) == "CFrame" and (rot:VectorToWorldSpace(Vector3.xAxis) - Vector3.yAxis).Magnitude < 1e-4)
            assert(pcall(CFrame.fromRotationBetweenVectors, Vector3.zero, Vector3.zero))

            for _, item in {
                { Path2DControlPoint, Path2DControlPoint.new(), true },
                { RotationCurveKey, RotationCurveKey.new(1, CFrame.new()), true },
                { FloatCurveKey, FloatCurveKey.new(1, 1, Enum.KeyInterpolationMode.Linear), true },
                { ValueCurveKey, ValueCurveKey.new(1, 1), true },
                { SecurityCapabilities, SecurityCapabilities.fromCurrent(), false },
            } do
                local ctor, v, same_nc = item[1], item[2], item[3]
                assert(info_ok(ctor.new, "new"), typeof(v) .. " ctor name")
                assert(getmetatable(v) == "The metatable is locked", typeof(v) .. " mt")
                local idx, nc = cap_idx(v), cap_nc(v)
                assert(info_ok(idx, "") and info_ok(nc, ""), typeof(v) .. " meta")
                assert((idx == nc) == same_nc, typeof(v) .. " nc/idx")
            end
            assert(info_ok(SecurityCapabilities.fromCurrent, "fromCurrent"))
            assert(info_ok(Instance.new, "new"))

            -- Distinct deprecated Instance method closures vs auto-lowercased aliases
            local idx = cap_idx(game)
            assert(idx(workspace, "GetChildren") == idx(game, "GetChildren"))
            assert(idx(workspace, "GetChildren") ~= idx(game, "getChildren"))
            assert(idx(workspace, "FindFirstChild") ~= idx(game, "findFirstChild"))
            assert(idx(workspace, "FindFirstChildWhichIsA") == idx(game, "findFirstChildWhichIsA"))
            assert(idx(workspace, "IsA") ~= idx(game, "isA"))
            assert(idx(game, "getService") ~= idx(game, "GetService"))
            assert(idx(workspace, "GetAttribute") == idx(game, "getAttribute"))

            -- Embedded NUL-byte truncation in Instance.new, __index errors, QueryDescendants, GetService, Signals, Enums
            local s, e = pcall(idx, game, "GetChildren" .. string.rep("\0", 245))
            assert(not s and string.find(e, "GetChildren is not a valid member of DataModel", 1, true))
            local part = Instance.new("Part\0trailing")
            assert(typeof(part) == "Instance" and part.ClassName == "Part")
            assert(part.Elasticity == 0.5 and math.abs(part.Friction - 0.3) < 1e-6)
            assert(part.CurrentPhysicalProperties == PhysicalProperties.new(0.7, 0.3, 0.5, 1, 1, 0.3))

            -- Lowercase __newindex rules & brickColor sync
            local ni
            xpcall(function() (game :: any)[nil] = nil end, function() ni = debug.info(2, "f") end)
            s, e = pcall(ni, part, "position", Vector3.new(1, 2, 3))
            assert(not s and e == 'position is not a valid member of Part "Part"')
            local red = BrickColor.Red()
            s, e = pcall(ni, part, "brickColor", red)
            assert(s and part.BrickColor == red and not rawequal(part.BrickColor, red))

            -- Random __namecall self-check (real Instance + spoofed __type proxy) and NextUnitVector
            local rnc = cap_nc(Random.new(1))
            local proxy = newproxy(true)
            getmetatable(proxy).__namecall = function() return true end
            proxy:NextInteger()
            s, e = pcall(rnc, part)
            assert(not s and e == "invalid argument #1 (Random expected, got Instance)")
            local proxy2 = newproxy(true)
            getmetatable(proxy2).__type = "Random"
            s, e = pcall(rnc, proxy2)
            assert(not s and e == "invalid argument #1 (Random expected, got userdata)")
            local uv = Random.new(67):NextUnitVector()
            assert(uv == vector.create(-0.6120325922966003, 0.7562759518623352, -0.23122042417526245))

            -- Service names, GetService NUL truncation & capability checks, QueryDescendants
            assert(game:GetService("RunService").Name == "Run Service")
            assert(game:GetService("TeleportService").Name == "Teleport Service")
            assert(game:GetService("ScriptContext").Name == "Script Context")
            assert(game:GetService("Players\0x") == game:GetService("Players"))
            s, e = pcall(function() return game:GetService("NetworkClient\0x") end)
            assert(not s and e == "The current thread cannot create 'NetworkClient' (lacking capability Plugin)")
            s, e = pcall(function() return game:GetService("Player\0x") end)
            assert(not s and e == "The current thread cannot create 'Player' (lacking capability WritePlayer)")
            s, e = pcall(function() return game:GetService("AuroraScript\0x") end)
            assert(not s and e == "This type can not be instantiated")
            assert(game:QueryDescendants(">ReplicatedFirst\0x")[1] == game:GetService("ReplicatedFirst"))

            -- Read-only Ref property checks type before read-only
            local players = game:GetService("Players")
            s, e = pcall(ni, players, "localPlayer", 1)
            assert(not s and e == "Unable to assign property localPlayer. Player expected, got number")
            s, e = pcall(ni, players, "localPlayer", players.LocalPlayer)
            assert(not s and e == "Unable to assign property localPlayer. Property is read only")

            -- GetPropertyChangedSignal rejects non-properties
            s, e = pcall(function() return part:GetPropertyChangedSignal("Changed") end)
            assert(not s and e == "Changed is not a valid property name.")

            -- Color3 NaN ToHSV/ToHex & fromHex NUL truncation/length
            local c1, c2 = Color3.new(0/0, 0, 0), Color3.new(0, 0/0, 0/0)
            local h1, s1, v1 = c1:ToHSV()
            local h2, s2, v2 = c2:ToHSV()
            assert(h1 ~= h1 and s1 ~= s1 and v1 ~= v1)
            assert(h2 == h2 and s2 == s2 and v2 == v2)
            s, e = pcall(function() return c1:ToHex() end)
            assert(not s and e == "Unable to convert color to valid hex code")
            assert(pcall(Color3.fromHex, "000\0hello"))
            s, e = pcall(Color3.fromHex, "00000\0hello")
            assert(not s and e == "Unable to convert characters to hex value")

            -- DateTime bounds & overflow (no Rust panic)
            local lim = DateTime.fromUnixTimestamp(253402300799.99997)
            assert(lim.UnixTimestampMillis == 253402300799000)
            s, e = pcall(DateTime.fromUnixTimestamp, 253402300800)
            assert(not s and e == "Error interpreting timestamp as a precise point in time. Fields out of range. UnixTimestamp should be between -17987443200 and 253402300799.")
            s, e = pcall(DateTime.fromUnixTimestampMillis, 253402300800000)
            assert(not s and e == "Error interpreting timestampMillis as a precise point in time. Fields out of range. UnixTimestampMillis should be between -17987443200000 and 253402300799999.")
            s, e = pcall(DateTime.fromUniversalTime, 1399.9)
            assert(not s and e == "Error interpreting year, month, day, hour, minute, second as a precise point in time. Fields out of range.")
            s, e = pcall(DateTime.fromUniversalTime, 5848, 11, 20, 4, -math.huge, 0/0, 0/0)
            assert(not s)

            -- task.spawn refuses already-waiting thread with plain string error
            local main = coroutine.running()
            local spawn_err
            task.defer(function()
                local _, err = pcall(task.spawn, main)
                spawn_err = err
            end)
            task.wait()
            assert(spawn_err == "Cannot call task.spawn on a thread that is already 'waiting' in the task library")

            print("ALL_OK")
        "#;
        let out = run(Side::Server, &[("AEL", src)], &[]);
        expect(&out, &["ALL_OK"]);
        assert_eq!(out, vec!["ALL_OK"], "unexpected output: {out:#?}");
    }

    #[test]
    fn signal_wrapper_preserves_connector_fenv() {
        // Mirrors Roact's SingleEventManager connecting an event on behalf of
        // F3X's Core ModuleScript: inside the callback, getfenv(0) must be the
        // connecting thread's environment (Core), not the wrapper module's,
        // while requiring a nested ModuleScript inside the callback still gives
        // that module its own getfenv(0).
        let main = r#"
            local Core = require(script.Core)
            Core.Fire()
            task.wait(0.05)
            print("DONE", Core.Result)
        "#;
        let wrapper = r#"
            local W = {}
            function W.connect(ev, fn)
                return ev:Connect(function(...)
                    fn(...)
                end)
            end
            return W
        "#;
        let inner = r#"
            return { own = getfenv(0) == getfenv(1), script = getfenv(0).script == script }
        "#;
        let core = r#"
            local Core = getfenv(0)
            Scope = "Workspace"
            local W = require(script.Parent.Wrapper)
            local ev = Instance.new("BindableEvent")
            W.connect(ev.Event, function()
                local e0 = getfenv(0)
                local nested = require(script.Parent.Inner)
                Core.Result = tostring(e0 == Core) .. "/" .. tostring(e0.Scope) .. "/" .. tostring(nested.own) .. "/" .. tostring(nested.script)
            end)
            function Core.Fire()
                ev:Fire()
            end
            return Core
        "#;
        let out = run(
            Side::Server,
            &[("Main", main)],
            &[("Wrapper", wrapper), ("Inner", inner), ("Core", core)],
        );
        expect(&out, &["DONE true/Workspace/true/true"]);
    }

    #[test]
    fn task_phase_changes_require_an_actor_ancestor() {
        let src = r#"
            print(pcall(task.synchronize))
            print(pcall(task.desynchronize))
        "#;
        for side in [Side::Server, Side::Client] {
            assert_eq!(
                run(side, &[("T", src)], &[]),
                [
                    "false task.synchronize() may only be called from a script that is a descendant of an Actor",
                    "false task.desynchronize() may only be called from a script that is a descendant of an Actor",
                ]
            );
        }
        // A script that runs under an Actor changes phase.
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let actor = d.dom.insert(sss, InstanceBuilder::new("Actor").with_name("A"));
        let src = r#"
            print("in Actor", pcall(task.desynchronize))
            print("in Actor", pcall(task.synchronize))
        "#;
        let script = d.dom.insert(actor, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        for _ in 0..10 {
            rt.step(1.0 / 60.0);
        }
        let out: Vec<String> = rt.leave().output.iter().map(|(_, t)| t.lines().next().unwrap_or("").split("  —").next().unwrap_or("").to_string()).collect();
        assert_eq!(out, ["in Actor true", "in Actor true"]);
    }

    #[test]
    fn debug_dump_hooks_refuse_game_scripts() {
        let src = r#"
            for _, name in {"dumpcodesize", "dumpheap", "dumprefs", "tracerefs"} do
                print(pcall(debug[name]))
            end
        "#;
        for side in [Side::Server, Side::Client] {
            assert_eq!(
                run(side, &[("T", src)], &[]),
                [
                    "false dumpcodesize can only be called from CommandBar",
                    "false debug.dumpheap is not enabled.",
                    "false debug.dumprefs is not enabled.",
                    "false debug.tracerefs is not enabled.",
                ]
            );
        }
    }

    #[test]
    fn utf8_grapheme_region_keeps_clusters_at_both_boundaries() {
        let src = r#"
            local text = "a\u{0301}bc"
            local function spans(i, j)
                local out = {}
                for a, b in utf8.graphemes(text, i, j) do
                    table.insert(out, a .. ":" .. b)
                end
                return table.concat(out, ",")
            end
            print("end", spans(1, 2))
            print("start", spans(3, 4))
            print("negative", spans(-4, -3))
            print("empty", spans(4, 3) == "", spans(6, 6) == "", spans(-99, 2) == "")
            print("zero", spans(1, 0), spans(0, 0))
        "#;
        for side in [Side::Server, Side::Client] {
            assert_eq!(
                run(side, &[("T", src)], &[]),
                ["end 1:3", "start 1:3,4:4", "negative 1:3", "empty true true true", "zero 1:3 1:3"]
            );
        }
    }

    /// CoreScripts and plugins get their own `_G` and `shared`: a value a
    /// game script leaves there never reaches privileged code.
    #[test]
    fn privileged_globals_are_separate() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        let game = super::new_env(lua, None).unwrap();
        lua.load("_G.planted = print; shared.planted = print").set_environment(game.clone()).exec().unwrap();
        let core = super::new_privileged_env(lua, None).unwrap();
        let seen: (bool, bool) = lua
            .load("return _G.planted == nil, shared.planted == nil")
            .set_environment(core)
            .eval()
            .unwrap();
        assert_eq!(seen, (true, true));
        let other_game = super::new_env(lua, None).unwrap();
        let same: bool = lua.load("return _G.planted == print").set_environment(other_game).eval().unwrap();
        assert!(same, "game scripts still share _G with each other");
    }

    #[test]
    fn libraries_are_read_only() {
        let a = r#"
            local orig = string.sub
            for _, lib in {"string", "table", "math", "task", "coroutine", "os", "debug", "utf8", "buffer", "bit32"} do
                local t = getfenv()[lib]
                local ok, e = pcall(function() t.sub = print end)
                print(lib, ok, e, table.isfrozen(t))
            end
            print("same", rawequal(string.sub, orig), ("abc"):sub(2) == "bc")
        "#;
        let out = run(Side::Server, &[("A", a)], &[]);
        for lib in ["string", "table", "math", "task", "coroutine", "os", "debug", "utf8", "buffer", "bit32"] {
            let ok = out.iter().any(|l| {
                l.starts_with(&format!("{lib} false "))
                    && l.contains("attempt to modify a readonly table")
                    && l.ends_with(" true")
            });
            assert!(ok, "{lib}: {out:#?}");
        }
        expect(&out, &["same true true"]);
    }
}
