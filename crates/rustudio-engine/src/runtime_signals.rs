//! When signal handlers run: Workspace.SignalBehavior.
//!
//! Studio's own docs (content/api_docs/en-us.json): `Default` is "currently
//! equivalent to Immediate"; `Immediate` resumes handlers when the event
//! occurs; `Deferred` resumes them at resumption points; `AncestryDeferred`
//! defers only events triggered by changes in ancestry. The property is
//! NotScriptable (scripts can't read or set it); place files save it as
//! `SignalBehavior2` (rbx-dom's database), so both names are read here.
//!
//! Immediate fires are queued in `World::now` by `World::fire` (it holds the
//! World borrow, so it can't call Lua) and run by `flush_immediate` at the
//! script API boundary: after the engine call (method, property read/write,
//! the Lua services' `__rs_fire`) has returned and dropped every engine
//! borrow, before control goes back to the calling script. So, as in
//! Studio, `x.Value = 1` has run every Changed handler when the next line
//! starts, CaptureFocus has run Focused, and Parent set has run ChildAdded /
//! DescendantAdded. A flush never starts while World, Signals, Sched or
//! Cache is borrowed further up the stack (Rust code calling into Lua while
//! holding one); those fires stay queued and run at the next boundary or at
//! `Runtime::dispatch`. Engine fires made outside scripts (frame steps,
//! input) run at the next `dispatch`, before deferred threads.
//!
//! Re-entrancy limits (Studio):
//! - Deferred: FInt `MaxDeferReentrancyDepth` (name, value
//! default 80); past it logs at error level
//! "Maximum event re-entrancy depth (%d) exceeded for %s.%s"
//!   and drops the invocation.
//! - Immediate: "Maximum event re-entrancy depth exceeded for {}.{} when
//! calling {} on line {} in {}". The
//!   depth constant for this path wasn't located; it uses the same 80.

use super::*;

/// Deferred and immediate re-entrancy limit (MaxDeferReentrancyDepth's default).
pub const MAX_REENTRANCY: u32 = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalMode {
    Immediate,
    Deferred,
    AncestryDeferred,
}

/// Events an ancestry change fires (AncestryDeferred defers only these).
const ANCESTRY_EVENTS: &[&str] = &[
    "AncestryChanged",
    "ChildAdded",
    "ChildRemoved",
    "DescendantAdded",
    "DescendantRemoving",
    "Changed:Parent",
];

impl SignalMode {
    /// Workspace.SignalBehavior of a loaded place (Default = Immediate).
    /// AuthorityMode Server plays Deferred whatever the file says
    /// (rustudio_core::authority).
    pub fn of(doc: &Document) -> Self {
        if rustudio_core::authority::mode(doc) == rustudio_core::authority::Mode::Server {
            return SignalMode::Deferred;
        }
        let dom = &doc.dom;
        let Some(ws) = doc.find_child(dom.root_ref(), "Workspace") else {
            return SignalMode::Immediate;
        };
        let Some(inst) = dom.get_by_ref(ws) else {
            return SignalMode::Immediate;
        };
        let v = ["SignalBehavior", "SignalBehavior2", "SignalBehaviorStorage"]
            .iter()
            .find_map(|k| match inst.properties.get(&ustr(k)) {
                Some(Variant::Enum(e)) => Some(e.to_u32()),
                _ => None,
            });
        Self::from_value(v.unwrap_or(0))
    }

    pub fn from_value(v: u32) -> Self {
        match v {
            2 => SignalMode::Deferred,
            3 => SignalMode::AncestryDeferred,
            _ => SignalMode::Immediate,
        }
    }

    /// Whether a fire of `name` waits for a resumption point.
    pub fn defers(self, name: &str, args: &[Value]) -> bool {
        match self {
            SignalMode::Immediate => false,
            SignalMode::Deferred => true,
            SignalMode::AncestryDeferred => {
                ANCESTRY_EVENTS.contains(&name)
                    || name == "Changed"
                        && matches!(args.first(), Some(Value::String(s)) if s.as_bytes() == b"Parent".as_slice())
            }
        }
    }
}

/// Immediate re-entrancy depth per (instance, event) while its handlers run.
#[derive(Default)]
pub struct Reentry {
    pub map: rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), u32>,
    pub inline: Option<((Ref, rbx_dom_weak::Ustr), u32)>,
}

impl Reentry {
    #[inline(always)]
    pub fn enter(&mut self, key: (Ref, rbx_dom_weak::Ustr)) -> u32 {
        match &mut self.inline {
            None if self.map.is_empty() => {
                self.inline = Some((key, 1));
                1
            }
            Some((k, d)) if *k == key => {
                *d += 1;
                *d
            }
            _ => {
                if let Some((ik, id)) = self.inline.take() {
                    *self.map.entry(ik).or_default() += id;
                }
                let d = self.map.entry(key).or_default();
                *d += 1;
                *d
            }
        }
    }

    #[inline(always)]
    pub fn leave(&mut self, key: &(Ref, rbx_dom_weak::Ustr)) {
        if let Some((k, d)) = &mut self.inline {
            if k == key {
                if *d <= 1 {
                    self.inline = None;
                } else {
                    *d -= 1;
                }
                return;
            }
        }
        if let Some(d) = self.map.get_mut(key) {
            *d = d.saturating_sub(1);
            if *d == 0 {
                self.map.remove(key);
            }
        }
    }
}

/// Whether every piece of runtime state a handler touches is free to borrow.
fn state_free(lua: &Lua) -> bool {
    fn free<T: 'static>(lua: &Lua) -> bool {
        matches!(lua.try_app_data_mut::<T>(), Ok(Some(_)))
    }
    free::<Signals>(lua) && free::<Sched>(lua) && free::<Cache>(lua) && free::<Reentry>(lua)
}

/// Runs the handlers of every immediate fire queued so far, in fire order.
/// Fires their handlers make run inside them (depth first), as in Studio.
pub fn flush_immediate(lua: &Lua) {
    loop {
        let batch = match lua.try_app_data_mut::<World>() {
            Ok(Some(mut w)) if !w.now.is_empty() => std::mem::take(&mut w.now),
            _ => return,
        };
        if !state_free(lua) {
            if let Ok(Some(mut w)) = lua.try_app_data_mut::<World>() {
                let later = std::mem::replace(&mut w.now, batch);
                w.now.extend(later);
            }
            return;
        }
        let mut it = batch.into_iter();
        while let Some((r, name, args, seq)) = it.next() {
            // A native frame step (domains::anim::hook_after) at its place.
            if name.as_str().starts_with('\0') {
                domains::anim::run_hook(lua, name.as_str(), &args);
                continue;
            }
            if !deliver_immediate(lua, r, name, args, seq) {
                // State got borrowed under us: keep the rest for later.
                if let Ok(Some(mut w)) = lua.try_app_data_mut::<World>() {
                    let later = std::mem::take(&mut w.now);
                    w.now.extend(it);
                    w.now.extend(later);
                }
                return;
            }
        }
    }
}

/// The event's name as Studio prints it ("Changed:Value" → "Changed").
fn event_name(key: &str) -> &str {
    key.split(':').next().unwrap_or(key)
}

fn class_of(lua: &Lua, r: Ref) -> String {
    world(lua)
        .ok()
        .and_then(|w| w.d().dom.get_by_ref(r).map(|i| i.class.to_string()))
        .unwrap_or_default()
}

fn deliver_immediate(lua: &Lua, r: Ref, name: rbx_dom_weak::Ustr, args: Vec<Value>, seq: u64) -> bool {
    let key = (r, name);
    let depth = match unsafe { lua.with_fast_slot_mut::<SLOT_REENTRY, Reentry, _>(|re| re.enter(key)) } {
        Some(d) => d,
        None => return false,
    };
    if depth > MAX_REENTRANCY && has_handlers(lua, &key, seq) {
        let (func, line, src) = signals(lua)
            .ok()
            .and_then(|s| s.conns.get(&key).and_then(|v| v.first().map(|c| c.func.info())))
            .map(|i| {
                (
                    i.name.unwrap_or_default(),
                    i.line_defined.unwrap_or(0),
                    i.short_src.or(i.source).unwrap_or_default().trim_start_matches('=').to_string(),
                )
            })
            .unwrap_or_default();
        let msg = format!(
            "Maximum event re-entrancy depth exceeded for {}.{} when calling {} on line {} in {}",
            class_of(lua, r),
            event_name(&super::sig_text(lua, key.1.as_str())),
            func,
            line,
            src
        );
        if let Ok(mut w) = world(lua) {
            w.output.push((Level::Error, msg));
        }
    } else {
        deliver(lua, &key, args, seq);
    }
    unsafe {
        lua.with_fast_slot_mut::<SLOT_REENTRY, Reentry, _>(|re| re.leave(&key));
    }
    true
}

/// Runs a deferred fire's handlers at a resumption point; fires they make
/// are one level deeper.
pub fn deliver_deferred(lua: &Lua, r: Ref, name: rbx_dom_weak::Ustr, args: Vec<Value>, seq: u64, depth: u32) {
    let key = (r, name);
    if depth >= MAX_REENTRANCY {
        if !has_handlers(lua, &key, seq) {
            return;
        }
        let msg = format!(
            "Maximum event re-entrancy depth ({MAX_REENTRANCY}) exceeded for {}.{}",
            class_of(lua, r),
            event_name(&super::sig_text(lua, key.1.as_str()))
        );
        if let Ok(mut w) = world(lua) {
            w.output.push((Level::Error, msg));
        }
        return;
    }
    let prev = world(lua).map(|mut w| std::mem::replace(&mut w.defer_depth, depth + 1)).ok();
    deliver(lua, &key, args, seq);
    if let (Some(p), Ok(mut w)) = (prev, world(lua)) {
        w.defer_depth = p;
    }
}

/// Whether anything is connected to (or waiting on) the event.
fn has_handlers(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), seq: u64) -> bool {
    signals(lua).is_ok_and(|s| {
        s.conns.get(key).is_some_and(|v| !v.is_empty())
            || s.waiters.get(key).is_some_and(|v| !v.is_empty())
            || key.1 == rustudio_core::ukey!("AncestryChanged")
                && s.destroyed_ancestry
                    .get(&key.0)
                    .is_some_and(|(cutoff, v)| seq <= *cutoff && !v.is_empty())
    })
}

/// Whether any event in `names` has a live connection or waiter on `r`.
pub(crate) fn has_any_handler(lua: &Lua, r: Ref, names: &[&str]) -> bool {
    if !world(lua).is_ok_and(|w| w.listening.contains(&r)) {
        return false;
    }
    signals(lua).is_ok_and(|s| {
        names.iter().any(|&name| {
            let key = (r, rbx_dom_weak::ustr(name));
            s.conns.get(&key).is_some_and(|v| !v.is_empty())
                || s.waiters.get(&key).is_some_and(|v| !v.is_empty())
        })
    })
}

/// Delivers an event immediately to either non-CORE (`core_only = false`) or
/// CORE (`core_only = true`) connections. Used by TextChatService so game
/// listeners on MessageReceived / BubbleDisplayed run in Studio's exact order
/// before OnChatWindowAdded / OnBubbleAdded populate message properties for
/// CoreScripts (ExpChat).
pub(crate) fn deliver_filtered(lua: &Lua, r: Ref, name: &str, args: &[Value], core_only: bool) {
    let seq = world(lua).map(|w| w.conn_seq).unwrap_or(u64::MAX);
    let key = (r, rbx_dom_weak::ustr(name));
    let (funcs, waiters, removed) = {
        let Ok(mut s) = signals(lua) else { return };
        let funcs: Vec<(Function, u8, Option<Ref>, Option<Table>, bool)> = s
            .conns
            .get(&key)
            .map(|v| {
                v.iter()
                    .filter(|c| c.id <= seq && ((c.ident >= super::security::CORE) == core_only))
                    .map(|c| (c.func.clone(), c.ident, c.owner, c.env.clone(), c.parallel))
                    .collect()
            })
            .unwrap_or_default();
        let mut removed = s.remove_connections(&key, false, |c| {
            c.once && c.id <= seq && ((c.ident >= super::security::CORE) == core_only)
        });
        let waiters = if !core_only {
            let all = s.waiters.remove(&key).unwrap_or_default();
            let (now, later): (Vec<(u64, Thread)>, Vec<(u64, Thread)>) =
                all.into_iter().partition(|(id, _)| *id <= seq);
            if !later.is_empty() {
                s.waiters.insert(key.clone(), later);
            } else {
                removed |= !now.is_empty();
            }
            now.into_iter().map(|(_, t)| t).collect::<Vec<Thread>>()
        } else {
            Vec::new()
        };
        (funcs, waiters, removed)
    };
    if removed {
        actor_scheduler::forget(lua, &key);
        super::prune_listener(lua, key.0);
    }
    for (f, ident, owner, env, parallel) in funcs {
        let th = actor_vm::signal_thread(lua, &f, parallel).inspect(|th| {
            super::security::set(th, ident);
            super::security::set_script(lua, th, owner);
            crate::globals_parity::set_thread_env(lua, th, env.as_ref());
        });
        match th {
            Ok(th) => resume(lua, &th, args.to_vec()),
            Err(e) => report(lua, &e),
        }
    }
    for th in waiters {
        resume(lua, &th, args.to_vec());
    }
}

/// Pooled reset handler threads keyed by `(f_script, owner, ident)` so repeated
/// fires (Heartbeat, RenderStepped, BindableEvent, Changed) reuse a thread that
/// already has the exact memory category, script owner, identity, and clean globals
/// without `exec_raw` protected calls or per-fire `script_of` lookups.
#[derive(Default)]
struct FastHandlerPool {
    last: Option<((Option<Ref>, Option<Ref>, u8), Thread)>,
    map: rustc_hash::FxHashMap<(Option<Ref>, Option<Ref>, u8), Vec<Thread>>,
}

impl FastHandlerPool {
    #[inline(always)]
    fn pop(&mut self, key: (Option<Ref>, Option<Ref>, u8)) -> Option<Thread> {
        if self.last.as_ref().is_some_and(|(k, _)| *k == key) {
            return self.last.take().map(|(_, th)| th);
        }
        self.map.get_mut(&key).and_then(Vec::pop)
    }

    #[inline(always)]
    fn push(&mut self, key: (Option<Ref>, Option<Ref>, u8), th: Thread) {
        if self.last.is_none() {
            self.last = Some((key, th));
            return;
        }
        let v = self.map.entry(key).or_default();
        if v.len() < rustudio_core::mech::HANDLER_SPARE_THREADS {
            v.push(th);
        }
    }
}

/// Pushes `args` directly onto Luau thread stack `co` (fast primitive C pushes,
/// zero `MultiValue` / `VecDeque` allocation).
#[inline]
unsafe fn push_args_raw(raw: &mlua::state::RawLua, cur: *mut mlua::ffi::lua_State, co: *mut mlua::ffi::lua_State, args: &[Value]) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        let n = args.len() as std::ffi::c_int;
        if n == 0 {
            return 0;
        }
        ffi::luaL_checkstack(co, n + 2, std::ptr::null());
        for v in args {
            match v {
                Value::Nil => ffi::lua_pushnil(co),
                Value::Boolean(b) => ffi::lua_pushboolean(co, *b as _),
                Value::Integer(i) => ffi::lua_pushnumber(co, *i as f64),
                Value::Number(x) => ffi::lua_pushnumber(co, *x),
                Value::Vector(vec) => ffi::lua_pushvector(co, vec.x(), vec.y(), vec.z()),
                other => {
                    let _ = raw.push_value(other);
                    ffi::lua_xmove(cur, co, 1);
                }
            }
        }
        n
    }
}

/// Runs one handler `f` on an already-prepared reset thread `th` using direct `ffi::lua_resume`.
/// Returns `true` if `th` finished cleanly without being exposed and was reset for immediate reuse.
#[inline]
fn run_handler_direct(lua: &Lua, th: &Thread, f: &Function, args: &[Value], need_globals: bool) -> bool {
    use mlua::ffi;
    let co = th.state();
    let status = unsafe {
        lua.exec_raw_lua(|raw| {
            let cur = raw.state();
            let ref_thread = Lua::rs_ref_thread(cur);
            ffi::luaL_checkstack(co, args.len() as std::ffi::c_int + 4, std::ptr::null());
            ffi::lua_xpush(ref_thread, co, f.rs_ref_index());
            if need_globals {
                ffi::luaL_checkstack(cur, 2, std::ptr::null());
                ffi::lua_pushvalue(cur, ffi::LUA_GLOBALSINDEX);
                ffi::lua_xmove(cur, co, 1);
                ffi::lua_replace(co, ffi::LUA_GLOBALSINDEX);
            }
            let nargs = push_args_raw(raw, cur, co, args);
            let mut nres: std::ffi::c_int = 0;
            let st = ffi::lua_resume(co, cur, nargs, &mut nres);
            if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                ffi::lua_settop(co, 0);
            }
            st
        })
    };
    if status == ffi::LUA_OK {
        return !unsafe { super::security::exposed_state(co) };
    }
    if status == ffi::LUA_YIELD {
        return false;
    }
    let err = unsafe { lua.exec_raw_lua(|raw| raw.rs_pop_error(co, status)) };
    report_frames(lua, &err, thread_frames(lua, th));
    false
}

#[inline(always)]
fn pop_pool_thread(lua: &Lua, pool_key: (Option<Ref>, Option<Ref>, u8)) -> Option<Thread> {
    unsafe { lua.with_fast_slot_mut::<SLOT_FAST_POOL, FastHandlerPool, _>(|p| p.pop(pool_key)) }.flatten()
}

#[inline(always)]
unsafe fn pop_pool_thread_raw(
    l: *mut mlua::ffi::lua_State,
    pool_key: (Option<Ref>, Option<Ref>, u8),
) -> Option<Thread> {
    Lua::rs_fast_app_mut::<SLOT_FAST_POOL, FastHandlerPool, _>(l, |p| p.pop(pool_key)).flatten()
}

#[inline(always)]
fn push_pool_thread(lua: &Lua, pool_key: (Option<Ref>, Option<Ref>, u8), th: Thread) {
    let mut slot = Some(th);
    let pushed = unsafe {
        lua.with_fast_slot_mut::<SLOT_FAST_POOL, FastHandlerPool, _>(|p| {
            if let Some(t) = slot.take() {
                p.push(pool_key, t);
            }
        })
    };
    if pushed.is_none() {
        if let Some(t) = slot {
            let mut pool = FastHandlerPool::default();
            pool.push(pool_key, t);
            lua.set_app_data(pool);
        }
    }
}

#[inline(always)]
unsafe fn push_pool_thread_raw(
    l: *mut mlua::ffi::lua_State,
    pool_key: (Option<Ref>, Option<Ref>, u8),
    th: Thread,
) {
    let mut slot = Some(th);
    let pushed = Lua::rs_fast_app_mut::<SLOT_FAST_POOL, FastHandlerPool, _>(l, |p| {
        if let Some(t) = slot.take() {
            p.push(pool_key, t);
        }
    });
    if pushed.is_none() {
        if let Some(t) = slot {
            let lua = Lua::get_or_init_from_ptr(l);
            let mut pool = FastHandlerPool::default();
            pool.push(pool_key, t);
            lua.set_app_data(pool);
        }
    }
}

/// Invokes a single event handler on a pooled thread with profiling hooks.
#[inline]
fn invoke_handler(
    lua: &Lua,
    event: &str,
    f: Function,
    f_script: Option<Ref>,
    ident: u8,
    owner: Option<Ref>,
    env: Option<Table>,
    call_args: Vec<Value>,
    parallel: bool,
) {
    // (An Actor's VM routes each resumption by phase: actor_vm::route.)
    let can_pool = env.is_none()
        && !parallel
        && !super::in_actor_vm(lua)
        && !rustudio_core::bench::lua_prof_on()
        && !crate::script_profiler::on()
        && !rustudio_core::bench::hitch_on()
        && (f_script.is_some()
            || unsafe { lua.exec_raw_lua(|raw| super::security::script_slot_of_state(raw.state())) } == 0);
    if can_pool {
        let pool_key = (f_script, owner, ident);
        let outermost = super::begin_budget(lua);
        if let Some(th) = pop_pool_thread(lua, pool_key) {
            let reuse = run_handler_direct(lua, &th, &f, &call_args, true);
            if outermost {
                super::end_budget(lua);
            }
            if reuse {
                push_pool_thread(lua, pool_key, th);
            }
            return;
        }
        match domains::assets_cloud::scene::handler_thread(lua, f.clone(), ident) {
            Ok((th, _)) => {
                super::security::set_script(lua, &th, owner);
                if outermost {
                    super::end_budget(lua);
                }
                resume(lua, &th, call_args);
                if th.status() == ThreadStatus::Finished && !super::security::exposed(&th) {
                    push_pool_thread(lua, pool_key, th);
                }
            }
            Err(e) => {
                if outermost {
                    super::end_budget(lua);
                }
                report(lua, &e);
            }
        }
        return;
    }
    let th = domains::assets_cloud::scene::handler_thread(lua, f.clone(), ident).and_then(|(th, reusable)| {
        actor_vm::set_parallel(lua, &th, parallel)?;
        super::security::set_script(lua, &th, owner);
        crate::globals_parity::set_thread_env(lua, &th, env.as_ref());
        Ok((th, reusable))
    });
    match th {
        Ok((th, reusable)) => {
            if rustudio_core::bench::lua_prof_on() {
                rustudio_core::bench::lua_timed(
                    f.to_pointer() as usize ^ name_key(event),
                    || format!("{} {}", function_label(&f), super::sig_text(lua, event)),
                    || resume(lua, &th, call_args),
                )
            } else {
                crate::script_profiler::with_entry(
                    crate::script_profiler::EntryKind::Event,
                    || (Some(function_label(&f)), Some(super::sig_text(lua, event))),
                    || resume(lua, &th, call_args),
                )
            }
            if reusable {
                domains::assets_cloud::scene::recycle(lua, th);
            }
        }
        Err(e) => report(lua, &e),
    }
}

/// Zero-allocation direct C fast path for `BindableEvent:Fire(...)`:
/// reads args `2..=n` straight off Luau stack `l`, clones only `Arc<Vec<Conn>>`,
/// and resumes all handlers in one tight C loop on a single reused `FastHandlerPool` thread.
/// Returns `true` if handled completely, `false` to fall back to standard `World::fire`.
pub(crate) unsafe fn fire_bindable_direct(
    l: *mut mlua::ffi::lua_State,
    r: Ref,
    n: std::ffi::c_int,
) -> bool {
    use mlua::ffi;
    use std::sync::atomic::Ordering;
    if rustudio_core::bench::lua_prof_on()
        || crate::script_profiler::on()
        || rustudio_core::bench::hitch_on()
    {
        return false;
    }
    unsafe {
        for i in 2..=n {
            if matches!(ffi::lua_type(l, i), ffi::LUA_TTABLE | ffi::LUA_TBUFFER) {
                return false;
            }
        }
        let Some((immediate, seq)) = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
            (w.signal_mode != SignalMode::Deferred && w.now.is_empty() && w.actor_owner.is_none() && !w.has_actors, w.conn_seq)
        }) else {
            return false;
        };
        if !immediate {
            return false;
        }
        let key = (r, rustudio_core::ukey!("Event"));
        let cur_script_slot = super::security::script_slot_of_state(l);
        let snap = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
            if !s.waiters.is_empty() && s.waiters.get(&key).is_some_and(|w| !w.is_empty()) {
                return None;
            }
            let Some(arc) = s.conns.get(&key) else {
                return Some(None);
            };
            if arc.is_empty() {
                return Some(None);
            }
            for c in arc.iter() {
                if c.id <= seq
                    && (c.once || c.env.is_some() || (c.f_script.is_none() && cur_script_slot != 0))
                {
                    return None;
                }
            }
            let gen_arc = s.disconnect_gen.clone();
            let init_gen = gen_arc.load(Ordering::Relaxed);
            Some(Some((arc.clone(), gen_arc, init_gen)))
        });
        let Some(Some(opt)) = snap else { return false };
        let Some((conns, gen_arc, init_gen)) = opt else {
            // No listeners and no waiters: Fire is a complete no-op.
            return true;
        };
        let depth = match Lua::rs_fast_app_mut::<SLOT_REENTRY, Reentry, _>(l, |re| re.enter(key)) {
            Some(d) => d,
            None => return false,
        };
        if depth > MAX_REENTRANCY {
            Lua::rs_fast_app_mut::<SLOT_REENTRY, Reentry, _>(l, |re| re.leave(&key));
            return false;
        }
        let nargs = n - 1;
        let outermost = super::begin_budget_raw(l);
        let ref_thread = Lua::rs_ref_thread(l);
        let mut held: Option<((Option<Ref>, Option<Ref>, u8), Thread)> = None;
        let mut i = conns.len();
        while i > 0 {
            i -= 1;
            let c = &conns[i];
            if c.id > seq {
                continue;
            }
            if gen_arc.load(Ordering::Relaxed) != init_gen {
                let live = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
                    s.conns
                        .get(&key)
                        .is_some_and(|v| v.binary_search_by_key(&c.id, |x| x.id).is_ok())
                })
                .unwrap_or(false);
                if !live {
                    continue;
                }
            }
            let pool_key = (c.f_script, c.owner, c.ident);
            let mut need_globals = false;
            let th = match held.take() {
                Some((hk, th)) if hk == pool_key => Some(th),
                Some((hk, old_th)) => {
                    push_pool_thread_raw(l, hk, old_th);
                    need_globals = c.f_script.is_none();
                    pop_pool_thread_raw(l, pool_key)
                }
                None => {
                    need_globals = c.f_script.is_none();
                    pop_pool_thread_raw(l, pool_key)
                }
            };
            let th = match th {
                Some(th) => th,
                None => {
                    let lua = Lua::get_or_init_from_ptr(l);
                    match domains::assets_cloud::scene::handler_thread(lua, c.func.clone(), c.ident) {
                        Ok((th, _)) => {
                            super::security::set_script(lua, &th, c.owner);
                            let co = th.state();
                            ffi::luaL_checkstack(co, nargs + 4, std::ptr::null());
                            for a in 2..=n {
                                ffi::lua_xpush(l, co, a);
                            }
                            let mut nres: std::ffi::c_int = 0;
                            let st = ffi::lua_resume(co, l, nargs, &mut nres);
                            if st == ffi::LUA_OK {
                                ffi::lua_settop(co, 0);
                                if !super::security::exposed_state(co) {
                                    held = Some((pool_key, th));
                                }
                            } else if st == ffi::LUA_YIELD {
                                ffi::lua_settop(co, 0);
                            } else {
                                let err = lua.exec_raw_lua(|raw| raw.rs_pop_error(co, st));
                                report_frames(lua, &err, thread_frames(lua, &th));
                            }
                            continue;
                        }
                        Err(e) => {
                            report(lua, &e);
                            continue;
                        }
                    }
                }
            };
            // Zero-lock direct C batch loop: pushes each handler straight from `ref_thread`
            // onto `co` via `lua_xpush`, avoiding `exec_raw_lua` / `ReentrantMutex` entirely!
            let co = th.state();
            let mut batch_err: Option<std::ffi::c_int> = None;
            let mut keep_held = true;
            ffi::luaL_checkstack(co, nargs + 4, std::ptr::null());
            if need_globals {
                ffi::luaL_checkstack(l, 2, std::ptr::null());
                ffi::lua_pushvalue(l, ffi::LUA_GLOBALSINDEX);
                ffi::lua_xmove(l, co, 1);
                ffi::lua_replace(co, ffi::LUA_GLOBALSINDEX);
            }
            loop {
                let hc = &conns[i];
                ffi::lua_xpush(ref_thread, co, hc.func.rs_ref_index());
                for a in 2..=n {
                    ffi::lua_xpush(l, co, a);
                }
                let mut nres: std::ffi::c_int = 0;
                let st = ffi::lua_resume(co, l, nargs, &mut nres);
                if st == ffi::LUA_OK {
                    ffi::lua_settop(co, 0);
                    if super::security::exposed_state(co) {
                        keep_held = false;
                        break;
                    }
                } else if st == ffi::LUA_YIELD {
                    ffi::lua_settop(co, 0);
                    keep_held = false;
                    break;
                } else {
                    batch_err = Some(st);
                    keep_held = false;
                    break;
                }
                if i == 0 || gen_arc.load(Ordering::Relaxed) != init_gen {
                    break;
                }
                let next_c = &conns[i - 1];
                if next_c.id <= seq && (next_c.f_script, next_c.owner, next_c.ident) == pool_key {
                    i -= 1;
                } else {
                    break;
                }
            }
            if let Some(st) = batch_err {
                let lua = Lua::get_or_init_from_ptr(l);
                let err = lua.exec_raw_lua(|raw| raw.rs_pop_error(co, st));
                report_frames(lua, &err, thread_frames(lua, &th));
            } else if keep_held {
                held = Some((pool_key, th));
            }
        }
        if let Some((hk, th)) = held {
            push_pool_thread_raw(l, hk, th);
        }
        if outermost {
            super::end_budget_raw(l);
        }
        Lua::rs_fast_app_mut::<SLOT_REENTRY, Reentry, _>(l, |re| re.leave(&key));
        if Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| !w.now.is_empty()).unwrap_or(false) {
            let lua = Lua::get_or_init_from_ptr(l);
            flush_immediate(lua);
        }
        true
    }
}

/// Resumes the handlers connected (and waiters waiting) when the event fired.
fn deliver(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), args: Vec<Value>, seq: u64) {
    // Fast path: no waiters and no retired AncestryChanged handlers (the 99% case:
    // Heartbeat, RenderStepped, Changed, BindableEvent:Fire, etc.).
    enum FastPlan {
        Empty,
        One {
            func: Function,
            f_script: Option<Ref>,
            ident: u8,
            owner: Option<Ref>,
            env: Option<Table>,
            removed: bool,
        },
        Many {
            conns: std::sync::Arc<Vec<Conn>>,
            gen_arc: std::sync::Arc<std::sync::atomic::AtomicU64>,
            init_gen: u64,
            count: usize,
        },
        Fallback,
    }
    let ancestry = rustudio_core::ukey!("AncestryChanged");
    let has_sent = args.iter().any(super::table_copy::is_sent_arg);
    // An Actor's VM takes the general path: each handler thread carries its
    // phase (ConnectParallel) and resumes through actor_vm::route.
    let in_actor = super::in_actor_vm(lua);
    let plan = match unsafe {
        lua.with_fast_slot_mut::<SLOT_SIGNALS, Signals, _>(|s| {
            let has_waiters = !s.waiters.is_empty() && s.waiters.get(key).is_some_and(|w| !w.is_empty());
            let has_retired = key.1 == ancestry
                && !s.destroyed_ancestry.is_empty()
                && s.destroyed_ancestry
                    .get(&key.0)
                    .is_some_and(|(cutoff, v)| seq <= *cutoff && !v.is_empty());
            if has_sent || has_waiters || has_retired || in_actor {
                FastPlan::Fallback
            } else {
                let Some(v) = s.conns.get(key) else {
                    return FastPlan::Empty;
                };
                let count = if v.last().is_some_and(|c| c.id <= seq) {
                    v.len()
                } else {
                    v.iter().filter(|c| c.id <= seq).count()
                };
                if count == 0 {
                    FastPlan::Empty
                } else if count == 1 {
                    let (id, func, f_script, ident, owner, env, once) = {
                        let c = v.iter().find(|c| c.id <= seq).unwrap();
                        (c.id, c.func.clone(), c.f_script, c.ident, c.owner, c.env.clone(), c.once)
                    };
                    let removed = if once {
                        s.remove_conn_by_id(key, id)
                    } else {
                        false
                    };
                    FastPlan::One { func, f_script, ident, owner, env, removed }
                } else {
                    let gen_arc = s.disconnect_gen.clone();
                    let init_gen = gen_arc.load(std::sync::atomic::Ordering::Relaxed);
                    let conns = v.clone();
                    FastPlan::Many { conns, gen_arc, init_gen, count }
                }
            }
        })
    } {
        Some(p) => p,
        None => return,
    };

    match plan {
        FastPlan::Empty => return,
        FastPlan::One { func, f_script, ident, owner, env, removed } => {
            rustudio_core::bench::add("dis_resumes", 0.0, 1);
            let call_args = super::table_copy::materialize_args_owned(lua, args);
            invoke_handler(lua, &key.1, func, f_script, ident, owner, env, call_args, false);
            if removed {
                actor_scheduler::forget(lua, key);
                super::prune_listener(lua, key.0);
            }
            return;
        }
        FastPlan::Many { conns, gen_arc, init_gen, count } => {
            use std::sync::atomic::Ordering;
            rustudio_core::bench::add("dis_resumes", 0.0, count as u64);
            let fast_mode = !rustudio_core::bench::lua_prof_on()
                && !crate::script_profiler::on()
                && !rustudio_core::bench::hitch_on();
            let has_tables = args.iter().any(|v| matches!(v, Value::Table(_)));
            let mut removed = false;
            let mut args_opt = Some(args);
            let outermost = if fast_mode { super::begin_budget(lua) } else { false };
            let cur_script_slot = if fast_mode {
                unsafe { lua.exec_raw_lua(|raw| super::security::script_slot_of_state(raw.state())) }
            } else {
                1
            };
            // Keep one pooled reset thread across consecutive handlers with the same
            // `(f_script, owner, ident)` and run consecutive matching handlers inside ONE
            // `exec_raw_lua` call with `lua_settop(co, 0)` between handlers (and one
            // `lua_resetthread(co)` when returning to the pool at the end).
            let mut held: Option<((Option<Ref>, Option<Ref>, u8), Thread)> = None;
            let mut seen = 0usize;
            let mut i = conns.len();
            while i > 0 {
                i -= 1;
                let c = &conns[i];
                if c.id > seq {
                    continue;
                }
                let idx = seen;
                seen += 1;
                let gen_changed = idx > 0 && gen_arc.load(Ordering::Relaxed) != init_gen;
                if gen_changed || c.once {
                    let still_live = {
                        let Ok(mut s) = signals(lua) else { continue };
                        let live = s
                            .conns
                            .get(key)
                            .is_some_and(|l| l.binary_search_by_key(&c.id, |x| x.id).is_ok());
                        if live && c.once {
                            removed |= s.remove_conn_by_id(key, c.id);
                        }
                        live
                    };
                    if !still_live {
                        continue;
                    }
                }
                if fast_mode
                    && c.env.is_none()
                    && (c.f_script.is_some() || cur_script_slot == 0)
                    && !has_tables
                {
                    let pool_key = (c.f_script, c.owner, c.ident);
                    let mut need_globals = false;
                    let th = match held.take() {
                        Some((hk, th)) if hk == pool_key => Some(th),
                        Some((hk, old_th)) => {
                            push_pool_thread(lua, hk, old_th);
                            need_globals = c.f_script.is_none();
                            pop_pool_thread(lua, pool_key)
                        }
                        None => {
                            need_globals = c.f_script.is_none();
                            pop_pool_thread(lua, pool_key)
                        }
                    };
                    let th = match th {
                        Some(th) => th,
                        None => match domains::assets_cloud::scene::handler_thread(lua, c.func.clone(), c.ident) {
                            Ok((th, _)) => {
                                super::security::set_script(lua, &th, c.owner);
                                let co = th.state();
                                let st = unsafe {
                                    lua.exec_raw_lua(|raw| {
                                        let cur = raw.state();
                                        let nargs = push_args_raw(raw, cur, co, args_opt.as_deref().unwrap());
                                        let mut nres: std::ffi::c_int = 0;
                                        let st = mlua::ffi::lua_resume(co, cur, nargs, &mut nres);
                                        if st == mlua::ffi::LUA_OK || st == mlua::ffi::LUA_YIELD {
                                            mlua::ffi::lua_settop(co, 0);
                                        }
                                        st
                                    })
                                };
                                if st == mlua::ffi::LUA_OK {
                                    if !unsafe { super::security::exposed_state(co) } {
                                        held = Some((pool_key, th));
                                    }
                                } else if st != mlua::ffi::LUA_YIELD {
                                    let err = unsafe { lua.exec_raw_lua(|raw| raw.rs_pop_error(co, st)) };
                                    report_frames(lua, &err, thread_frames(lua, &th));
                                }
                                continue;
                            }
                            Err(e) => {
                                report(lua, &e);
                                continue;
                            }
                        },
                    };
                    let co = th.state();
                    let args_slice = args_opt.as_deref().unwrap();
                    let mut batch_err: Option<mlua::Error> = None;
                    let mut keep_held = true;
                    // Pre-classify 0-arg and 1-f64-arg (Heartbeat/RenderStepped/Changed) outside loop.
                    let single_num: Option<f64> = match args_slice {
                        [Value::Number(x)] => Some(*x),
                        [Value::Integer(x)] => Some(*x as f64),
                        _ => None,
                    };
                    let empty_args = args_slice.is_empty();
                    unsafe {
                        lua.exec_raw_lua(|raw| {
                            use mlua::ffi;
                            let cur = raw.state();
                            let ref_thread = Lua::rs_ref_thread(cur);
                            ffi::luaL_checkstack(co, args_slice.len() as std::ffi::c_int + 4, std::ptr::null());
                            if need_globals {
                                ffi::luaL_checkstack(cur, 2, std::ptr::null());
                                ffi::lua_pushvalue(cur, ffi::LUA_GLOBALSINDEX);
                                ffi::lua_xmove(cur, co, 1);
                                ffi::lua_replace(co, ffi::LUA_GLOBALSINDEX);
                            }
                            loop {
                                let hc = &conns[i];
                                ffi::lua_xpush(ref_thread, co, hc.func.rs_ref_index());
                                let nargs = if empty_args {
                                    0
                                } else if let Some(x) = single_num {
                                    ffi::lua_pushnumber(co, x);
                                    1
                                } else {
                                    push_args_raw(raw, cur, co, args_slice)
                                };
                                let mut nres: std::ffi::c_int = 0;
                                let st = ffi::lua_resume(co, cur, nargs, &mut nres);
                                if st == ffi::LUA_OK {
                                    ffi::lua_settop(co, 0);
                                    if super::security::exposed_state(co) {
                                        keep_held = false;
                                        break;
                                    }
                                } else if st == ffi::LUA_YIELD {
                                    ffi::lua_settop(co, 0);
                                    keep_held = false;
                                    break;
                                } else {
                                    batch_err = Some(raw.rs_pop_error(co, st));
                                    keep_held = false;
                                    break;
                                }
                                if i == 0 || gen_arc.load(Ordering::Relaxed) != init_gen {
                                    break;
                                }
                                let next_c = &conns[i - 1];
                                if next_c.id <= seq
                                    && !next_c.once
                                    && next_c.env.is_none()
                                    && (next_c.f_script, next_c.owner, next_c.ident) == pool_key
                                {
                                    i -= 1;
                                    seen += 1;
                                } else {
                                    break;
                                }
                            }
                        });
                    }
                    if let Some(err) = batch_err {
                        report_frames(lua, &err, thread_frames(lua, &th));
                    } else if keep_held {
                        held = Some((pool_key, th));
                    }
                    continue;
                }
                let call_args = if seen == count {
                    super::table_copy::materialize_args_owned(lua, args_opt.take().unwrap())
                } else {
                    super::table_copy::materialize_args(lua, args_opt.as_deref().unwrap())
                };
                invoke_handler(
                    lua,
                    &key.1,
                    c.func.clone(),
                    c.f_script,
                    c.ident,
                    c.owner,
                    c.env.clone(),
                    call_args,
                    false,
                );
            }
            if let Some((hk, th)) = held {
                push_pool_thread(lua, hk, th);
            }
            if outermost {
                super::end_budget(lua);
            }
            if removed {
                actor_scheduler::forget(lua, key);
                super::prune_listener(lua, key.0);
            }
            return;
        }
        FastPlan::Fallback => {}
    }

    // General path: handlers + waiters and/or retired AncestryChanged handlers,
    // interleaved in LIFO (newest-connected first) order.
    enum Target {
        Handler {
            id: u64,
            func: Function,
            f_script: Option<Ref>,
            ident: u8,
            owner: Option<Ref>,
            env: Option<Table>,
            once: bool,
            retired: bool,
            parallel: bool,
        },
        Waiter {
            id: u64,
            th: Thread,
        },
    }
    let (mut targets, mut removed) = {
        let Ok(mut s) = signals(lua) else { return };
        let mut targets: Vec<Target> = Vec::new();
        if let Some(v) = s.conns.get(key) {
            for c in v.iter().filter(|c| c.id <= seq) {
                targets.push(Target::Handler {
                    id: c.id,
                    func: c.func.clone(),
                    f_script: c.f_script,
                    ident: c.ident,
                    owner: c.owner,
                    env: c.env.clone(),
                    once: c.once,
                    retired: false,
                    parallel: c.parallel,
                });
            }
        }
        if key.1 == ancestry {
            if let Some((cutoff, v)) = s.destroyed_ancestry.get(&key.0) {
                if seq <= *cutoff {
                    for c in v.iter().filter(|c| c.id <= seq) {
                        targets.push(Target::Handler {
                            id: c.id,
                            func: c.func.clone(),
                            f_script: c.f_script,
                            ident: c.ident,
                            owner: c.owner,
                            env: c.env.clone(),
                            once: c.once,
                            retired: true,
                            parallel: c.parallel,
                        });
                    }
                }
            }
        }
        let all = s.waiters.remove(key).unwrap_or_default();
        let (now, later): (Vec<(u64, Thread)>, Vec<(u64, Thread)>) =
            all.into_iter().partition(|(id, _)| *id <= seq);
        let mut removed = false;
        if !later.is_empty() {
            s.waiters.insert(*key, later);
        } else {
            removed |= !now.is_empty();
        }
        for (id, th) in now {
            s.waiter_threads.remove(&(th.to_pointer() as usize));
            targets.push(Target::Waiter { id, th });
        }
        (targets, removed)
    };
    // Sort descending by connection/waiter id (LIFO).
    targets.sort_by(|a, b| {
        let id_of = |t: &Target| match t {
            Target::Handler { id, .. } | Target::Waiter { id, .. } => *id,
        };
        id_of(b).cmp(&id_of(a))
    });
    let len = targets.len();
    rustudio_core::bench::add("dis_resumes", 0.0, len as u64);

    let mut args_opt = Some(args);
    for (idx, target) in targets.into_iter().enumerate() {
        match target {
            Target::Handler { id, func: f, f_script, ident, owner, env, once, retired, parallel } => {
                // Verify connection was not disconnected by an earlier handler in this fire,
                // and consume `Once` connections atomically before invoking them.
                let still_live = {
                    let Ok(mut s) = signals(lua) else { continue };
                    let list = if retired {
                        s.destroyed_ancestry.get(&key.0).map(|(_, l)| l)
                    } else {
                        s.conns.get(key).map(|v| &**v)
                    };
                    let live = list.is_some_and(|l| l.iter().any(|c| c.id == id));
                    if live && once {
                        removed |= s.remove_connections(key, retired, |c| c.id == id);
                    }
                    live
                };
                if !still_live {
                    continue;
                }
                let call_args = if idx + 1 == len {
                    super::table_copy::materialize_args_owned(lua, args_opt.take().unwrap())
                } else {
                    super::table_copy::materialize_args(lua, args_opt.as_deref().unwrap())
                };
                invoke_handler(lua, &key.1, f, f_script, ident, owner, env, call_args, parallel);
            }
            Target::Waiter { th, .. } => {
                let call_args = if idx + 1 == len {
                    super::table_copy::materialize_args_owned(lua, args_opt.take().unwrap())
                } else {
                    super::table_copy::materialize_args(lua, args_opt.as_deref().unwrap())
                };
                if rustudio_core::bench::lua_prof_on() {
                    rustudio_core::bench::lua_timed(
                        name_key(&key.1),
                        || format!("(Wait) {}", key.1),
                        || resume(lua, &th, call_args),
                    )
                } else {
                    crate::script_profiler::with_entry(
                        crate::script_profiler::EntryKind::Wait,
                        || (None, Some(key.1.to_string())),
                        || resume(lua, &th, call_args),
                    );
                }
            }
        }
    }
    if removed {
        actor_scheduler::forget(lua, key);
        super::prune_listener(lua, key.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Enum as DomEnum;

    /// Runs `src` as a server Script in a place whose Workspace has
    /// SignalBehavior2 = `mode` (None: not saved, i.e. Default).
    fn run(mode: Option<u32>, src: &str) -> Vec<(Level, String)> {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        if let Some(m) = mode {
            let ws = d.find_child(root, "Workspace").unwrap();
            d.dom
                .get_by_ref_mut(ws)
                .unwrap()
                .properties
                .insert(ustr("SignalBehavior2"), Variant::Enum(DomEnum::from_u32(m)));
        }
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..30 {
            rt.step(1.0 / 60.0);
        }
        rt.leave().output
    }

    fn line(out: &[(Level, String)], tag: &str) -> String {
        out.iter()
            .find_map(|(_, s)| s.strip_prefix(tag).map(|r| r.split("  —  ").next().unwrap_or(r).trim().to_string()))
            .unwrap_or_else(|| panic!("no {tag} in {out:?}"))
    }

    const ORDER: &str = r#"
        local log = {}
        local v = Instance.new("IntValue")
        v.Changed:Connect(function(x) table.insert(log, "changed" .. x) end)
        v:GetPropertyChangedSignal("Value"):Connect(function() table.insert(log, "prop") end)
        v.Value = 5
        table.insert(log, "a")
        local f = Instance.new("Folder")
        f.ChildAdded:Connect(function(c) table.insert(log, "child" .. c.Name) end)
        f.DescendantAdded:Connect(function(c) table.insert(log, "desc" .. c.Name) end)
        local p = Instance.new("Part")
        p.Name = "P"
        p.Parent = f
        table.insert(log, "b")
        local b = Instance.new("BindableEvent")
        b.Event:Connect(function(n)
            table.insert(log, "bind" .. n)
            if n == 1 then b:Fire(2) table.insert(log, "inner") end
        end)
        b:Fire(1)
        table.insert(log, "c")
        print("SYNC", table.concat(log, ","))
        task.wait()
        print("LATER", table.concat(log, ","))
    "#;

    #[test]
    fn default_place_is_immediate() {
        let out = run(None, ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(
            line(&out, "SYNC"),
            "changed5,prop,a,childP,descP,b,bind1,bind2,inner,c",
            "{out:?}"
        );
    }

    #[test]
    fn signal_behavior_storage_property_is_recognized() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        d.dom
            .get_by_ref_mut(ws)
            .unwrap()
            .properties
            .insert("SignalBehaviorStorage".into(), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)));
        assert_eq!(SignalMode::of(&d), SignalMode::Deferred);
        d.dom
            .get_by_ref_mut(ws)
            .unwrap()
            .properties
            .insert("SignalBehaviorStorage".into(), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)));
        assert_eq!(SignalMode::of(&d), SignalMode::Immediate);
    }

    #[test]
    fn immediate_runs_handlers_before_the_call_returns() {
        let out = run(Some(1), ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SYNC"), "changed5,prop,a,childP,descP,b,bind1,bind2,inner,c");
        assert_eq!(line(&out, "LATER"), "changed5,prop,a,childP,descP,b,bind1,bind2,inner,c");
    }

    #[test]
    fn deferred_runs_handlers_at_the_next_resumption_point() {
        let out = run(Some(2), ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SYNC"), "a,b,c");
        assert_eq!(line(&out, "LATER"), "a,b,c,changed5,prop,childP,descP,bind1,inner,bind2");
    }

    #[test]
    fn ancestry_deferred_defers_only_ancestry_events() {
        let out = run(Some(3), ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SYNC"), "changed5,prop,a,b,bind1,bind2,inner,c");
        assert_eq!(line(&out, "LATER"), "changed5,prop,a,b,bind1,bind2,inner,c,childP,descP");
    }

    #[test]
    fn ancestry_changed_reports_the_moved_instance_through_destroy() {
        let src = r#"
            local function subtree()
                local f = Instance.new("Folder", workspace)
                local m = Instance.new("Model", f)
                local p = Instance.new("Part", m)
                return f, m, p
            end
            local log = {}
            local function watch(label, inst)
                return inst.AncestryChanged:Connect(function(child, parent)
                    table.insert(log, label .. ":" .. child.Name .. "->" .. tostring(parent))
                end)
            end
            local f, m, p = subtree()
            local conn = watch("model", m)
            watch("part", p)
            local parents = {}
            p.AncestryChanged:Connect(function()
                table.insert(parents, tostring(p.Parent))
            end)
            m.AncestryChanged:Once(function(child)
                print("ONCE", child == f)
            end)
            f:Destroy()
            assert(not conn.Connected)
            print("SYNC", #log)
            task.wait()
            print("TREE", table.concat(log, " | "))
            print("PARENTS", table.concat(parents, ","))

            table.clear(log)
            f, m = subtree()
            local target = Instance.new("Folder", workspace)
            target.Name = "Target"
            watch("model", m)
            f.Parent = target
            f.Parent = nil
            task.wait()
            print("MOVE", table.concat(log, " | "))

            table.clear(log)
            m = Instance.new("Model", workspace)
            watch("self", m)
            local cancelled = watch("cancelled", m)
            m:Destroy()
            cancelled:Disconnect()
            task.wait()
            print("SELF", table.concat(log, " | "))
        "#;
        for mode in [1, 2, 3] {
            let out = run(Some(mode), src);
            assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
            assert_eq!(line(&out, "SYNC"), if mode == 1 { "5" } else { "0" });
            assert_eq!(
                line(&out, "TREE"),
                "part:Folder->nil | model:Folder->nil | part:Model->nil | model:Model->nil | part:Part->nil"
            );
            assert_eq!(line(&out, "PARENTS"), if mode == 1 { "Model,Model,nil" } else { "nil,nil,nil" });
            assert_eq!(line(&out, "MOVE"), "model:Folder->Target | model:Folder->nil");
            let expected_self = if mode == 1 { "cancelled:Model->nil | self:Model->nil" } else { "self:Model->nil" };
            assert_eq!(line(&out, "SELF"), expected_self);
            assert_eq!(line(&out, "ONCE"), "true");
            assert_eq!(out.iter().filter(|(_, s)| s.starts_with("ONCE ")).count(), 1);
        }
    }

    const RECURSE: &str = r#"
        local v = Instance.new("IntValue")
        v.Changed:Connect(function() v.Value += 1 end)
        v.Value = 1
        task.wait(0.2)
        print("VALUE", v.Value)
    "#;

    #[test]
    fn immediate_reentrancy_stops_at_the_limit() {
        let out = run(Some(1), RECURSE);
        assert_eq!(line(&out, "VALUE"), (MAX_REENTRANCY + 1).to_string(), "{out:?}");
        let errs: Vec<_> = out.iter().filter(|(l, _)| *l == Level::Error).collect();
        assert_eq!(errs.len(), 1, "{out:?}");
        assert!(
            errs[0].1.starts_with("Maximum event re-entrancy depth exceeded for IntValue.Changed when calling "),
            "{out:?}"
        );
    }

    #[test]
    fn deferred_reentrancy_stops_at_the_limit() {
        let out = run(Some(2), RECURSE);
        assert_eq!(line(&out, "VALUE"), (MAX_REENTRANCY + 1).to_string(), "{out:?}");
        let errs: Vec<_> = out.iter().filter(|(l, _)| *l == Level::Error).collect();
        assert_eq!(errs.len(), 1, "{out:?}");
        assert_eq!(errs[0].1, "Maximum event re-entrancy depth (80) exceeded for IntValue.Changed");
    }
}
