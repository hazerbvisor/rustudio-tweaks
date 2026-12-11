//! An Actor owns its Lua state and all its suspended stacks. On native targets
//! each Actor runs on its own OS worker thread and only typed, owned engine
//! data crosses its channel; on wasm32 the worker executes in-process on the
//! main thread while preserving isolated VMs and parallel write isolation.
//!
//! A job that panics (an engine bug inside the Actor's VM) is caught on the
//! worker: the side's DataModel goes back to the coordinator, the worker
//! stops, and the coordinator reports the Actor and drops it
//! (actor_scheduler.rs). Dropping a worker joins its thread.
use super::*;
use actor_snapshot::Snapshot;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;

pub(super) type Resources = (crate::sharedtable::Realm, domains::assets_cloud::scene::Blocked);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase { Serial, Parallel }

pub(super) struct Local {
    pub actor: Ref,
    pub phase: Phase,
    wanted: Table,
    serial: Vec<(Thread, Vec<Value>)>,
    parallel: Vec<(Thread, Vec<Value>)>,
}

impl Local {
    pub fn retain(&mut self, mut keep: impl FnMut(&Thread) -> bool) {
        self.serial.retain(|(th, _)| keep(th));
        self.parallel.retain(|(th, _)| keep(th));
    }
}

#[derive(Clone)]
pub(super) struct Message {
    pub actor: Ref,
    pub topic: String,
    pub args: Vec<actor_value::Payload>,
}

pub(super) fn install(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    // Whether the running VM is Actor `r`'s (any Actor's for nil). The
    // side's own VM owns the Actors without a VM of their own.
    g.set("__rs_actor_owns", lua.create_function(|lua, r: Option<LInst>| {
        Ok(match lua.app_data_ref::<Local>() {
            Some(a) => r.is_none_or(|r| r.0 == a.actor),
            None => r.is_some_and(|r| !actor_scheduler::has_worker(lua, r.0)),
        })
    })?)?;
    // (The side's own VM has no phases: a script under an Actor that runs
    // there, past the Actor VM limit, switches nothing.)
    g.set("__rs_actor_phase", lua.create_function(|lua, (th, parallel): (Thread, bool)| {
        let Some(mut a) = lua.app_data_mut::<Local>() else { return Ok(false) };
        let phase = if parallel { Phase::Parallel } else { Phase::Serial };
        if a.phase == phase { return Ok(false); }
        a.wanted.raw_set(th.clone(), parallel)?;
        match phase {
            Phase::Parallel => a.parallel.push((th, Vec::new())),
            Phase::Serial => a.serial.push((th, Vec::new())),
        }
        Ok(true)
    })?)?;
    // (Tests: an engine bug inside an Actor's VM.)
    #[cfg(test)]
    g.set("__rs_actor_test_panic", lua.create_function(|_, ()| -> mlua::Result<()> { panic!("actor test panic") })?)?;
    // The running Actor VM's phase (nil in the side's own VM).
    g.set("__rs_actor_in_parallel", lua.create_function(|lua, ()| {
        Ok(lua.app_data_ref::<Local>().map(|a| a.phase == Phase::Parallel))
    })?)?;
    g.set("__rs_actor_send", lua.create_function(|lua, (actor, topic, args): (LInst, String, Variadic<Value>)| {
        let msg = Message { actor: actor.0, topic, args: args.iter().map(actor_value::Payload::pack).collect::<mlua::Result<_>>()? };
        world(lua)?.actor_messages.push(msg);
        Ok(())
    })?)
}

pub(super) fn inherit(lua: &Lua, th: &Thread) -> mlua::Result<()> {
    if let Some(a) = lua.app_data_ref::<Local>() {
        a.wanted.raw_set(th, a.phase == Phase::Parallel)?;
    }
    Ok(())
}

pub(super) fn set_parallel(lua: &Lua, th: &Thread, parallel: bool) -> mlua::Result<()> {
    if let Some(a) = lua.app_data_ref::<Local>() {
        a.wanted.raw_set(th, parallel)?;
    }
    Ok(())
}

pub(super) fn signal_thread(lua: &Lua, f: &Function, parallel: bool) -> mlua::Result<Thread> {
    let th = domains::assets_cloud::scene::create_thread(lua, f.clone())?;
    set_parallel(lua, &th, parallel)?;
    Ok(th)
}

/// Whether `th` runs now (its args back) or waits for the phase it wants.
pub(super) fn route(lua: &Lua, th: &Thread, args: Vec<Value>) -> mlua::Result<Option<Vec<Value>>> {
    let Some(mut a) = lua.app_data_mut::<Local>() else { return Ok(Some(args)) };
    let desired: Option<bool> = a.wanted.raw_get(th)?;
    match (a.phase, desired) {
        (Phase::Serial, Some(true)) => a.parallel.push((th.clone(), args)),
        (Phase::Parallel, Some(false)) => a.serial.push((th.clone(), args)),
        (phase, None) => {
            a.wanted.raw_set(th, phase == Phase::Parallel)?;
            return Ok(Some(args));
        }
        _ => return Ok(Some(args)),
    }
    Ok(None)
}

pub(super) fn parallel(lua: &Lua) -> bool {
    in_actor_vm(lua) && lua.app_data_ref::<Local>().is_some_and(|a| a.phase == Phase::Parallel)
}

pub(crate) fn require_serial(lua: &Lua) -> mlua::Result<()> {
    if parallel(lua) { return Err(rt_err("rustudio: DataModel write requires the serial Actor phase")); }
    Ok(())
}

pub(super) fn check_method(lua: &Lua, class: &str, name: &str) -> mlua::Result<()> {
    if parallel(lua) && !rustudio_core::api::get()
        .and_then(|api| api.lookup(class, name)).is_some_and(|(_, m)| m.thread_safety == rustudio_core::api::ThreadSafety::Safe) {
        return Err(rt_err(format!("rustudio: {class}.{name} requires the serial Actor phase")));
    }
    Ok(())
}

pub(super) fn check_read(lua: &Lua, class: &str, name: &str) -> mlua::Result<()> {
    if parallel(lua) && rustudio_core::api::get().and_then(|api| api.lookup(class, name))
        .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property && m.thread_safety == rustudio_core::api::ThreadSafety::Unsafe) {
        return Err(rt_err(format!("rustudio: reading {class}.{name} requires the serial Actor phase")));
    }
    Ok(())
}

/// RBXScriptConnections handed to another VM (actor_datatype.rs), by
/// (signal, id): their shared Connected flag, cleared once the connection
/// is gone here.
#[derive(Default)]
pub(super) struct Exported(HashMap<((Ref, rbx_dom_weak::Ustr), u64), Arc<AtomicBool>>);

/// The flag another VM's copy of connection `(key, id)` reads.
pub(super) fn export_connection(lua: &Lua, key: (Ref, rbx_dom_weak::Ustr), id: u64) -> Arc<AtomicBool> {
    if lua.app_data_ref::<Exported>().is_none() {
        lua.set_app_data(Exported::default());
    }
    let live = lua.app_data_ref::<Signals>().is_some_and(|s| s.conns.get(&key).is_some_and(|v| v.iter().any(|c| c.id == id)));
    let mut e = lua.app_data_mut::<Exported>().expect("export table installed");
    e.0.entry((key, id)).or_insert_with(|| Arc::new(AtomicBool::new(live))).clone()
}

/// Drops this VM's connections another VM disconnected, and clears the
/// Connected flag other VMs read for connections gone here.
pub(super) fn drain_foreign_disconnects(lua: &Lua) {
    let mine: Vec<((Ref, rbx_dom_weak::Ustr), u64)> = {
        let Some(mut w) = lua.app_data_mut::<World>() else { return };
        if w.actor_disconnects.is_empty() {
            Vec::new()
        } else {
            let owner = w.actor_owner;
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut w.actor_disconnects).into_iter().partition(|(o, _, _)| *o == owner);
            w.actor_disconnects = rest;
            mine.into_iter().map(|(_, key, id)| (key, id)).collect()
        }
    };
    for (key, id) in mine {
        let empty = signals(lua).is_ok_and(|mut s| {
            let mut e = s.remove_conn_by_id(&key, id);
            if key.1 == rustudio_core::ukey!("AncestryChanged") {
                e |= s.remove_connections(&key, true, |c| c.id == id);
            }
            e
        });
        if empty {
            actor_scheduler::forget(lua, &key);
            prune_listener(lua, key.0);
        }
    }
    let Some(mut e) = lua.app_data_mut::<Exported>() else { return };
    let Some(s) = lua.app_data_ref::<Signals>() else { return };
    e.0.retain(|(key, id), live| {
        let alive = Arc::strong_count(live) > 1 && s.conns.get(key).is_some_and(|v| v.iter().any(|c| c.id == *id));
        if !alive {
            live.store(false, Ordering::Release);
        }
        alive
    });
}

pub(super) enum Serial {
    Start(Ref, u8),
    Message(Message),
    Event(Ref, String, Vec<actor_value::Payload>, u64),
    Resume,
    Timers(f64),
    Stop(Vec<Ref>, bool),
}

pub(super) struct Pending { pub parallel: bool }

pub(super) struct ParallelResult {
    pub output: Vec<(Level, String)>,
    pub messages: Vec<Message>,
    pub disconnects: Vec<(Option<Ref>, (Ref, rbx_dom_weak::Ustr), u64)>,
    pub serial: bool,
    pub listeners: actor_scheduler::Listeners,
}

fn init_actor_rt(actor: Ref, resources: Resources) -> Result<Runtime, String> {
    let rt = Runtime::new_vm(Some(resources))?;
    let wanted = rt.lua.create_table().and_then(|t| {
        let mt = rt.lua.create_table()?;
        mt.raw_set("__mode", "k")?;
        t.set_metatable(Some(mt))?;
        Ok(t)
    }).map_err(|e| e.to_string())?;
    rt.lua.set_app_data(Local { actor, phase: Phase::Serial, wanted, serial: vec![], parallel: vec![] });
    Ok(rt)
}

fn exec_roots(rt: &Runtime) -> (Vec<Ref>, Vec<Ref>) {
    crate::sharedtable::prune_originals(&rt.lua);
    let Some(mut c) = rt.lua.app_data_mut::<Cache>() else { return (Vec::new(), Vec::new()) };
    let Cache { weak, slots, fresh, .. } = &mut *c;
    slots.retain(|_, slot| weak.as_ref().is_some_and(|t| t.raw_get::<bool>(*slot).unwrap_or(true)));
    let roots = slots.keys().copied().collect();
    (roots, std::mem::take(fresh))
}

fn exec_serial(
    rt: &Runtime,
    bound: &mut bool,
    queues: &mut LocalQueues,
    s: Box<SideState>,
    action: Serial,
) -> (Box<SideState>, Pending) {
    let q = std::mem::take(queues);
    rt.lua.set_app_data(World::join(s, q));
    if !*bound {
        // (What Runtime::enter does for the side's VM.)
        domains::services::on_enter(&rt.lua);
        match rt.bind_globals() {
            Ok(()) => *bound = true,
            Err(e) => report(&rt.lua, &e),
        }
    }
    if *bound {
        if let Err(e) = serial(rt, action) { report(&rt.lua, &e); }
    }
    let w = rt.lua.remove_app_data::<World>().expect("worker owns serial world");
    let (s, q) = w.split();
    *queues = q;
    let pending = Pending {
        parallel: rt.lua.app_data_ref::<Local>().is_some_and(|a| !a.parallel.is_empty()),
    };
    (s, pending)
}

fn exec_parallel(
    rt: &Runtime,
    actor: Ref,
    queues: &mut LocalQueues,
    snapshot: Arc<Snapshot>,
) -> ParallelResult {
    let world = snapshot.view(actor, queues.conn_seq);
    drop(snapshot);
    rt.lua.set_app_data(world);
    let waiting = {
        let mut a = rt.lua.app_data_mut::<Local>().expect("Actor Local");
        a.phase = Phase::Parallel;
        std::mem::take(&mut a.parallel)
    };
    for (th, args) in waiting { resume(&rt.lua, &th, args); }
    let mut a = rt.lua.app_data_mut::<Local>().expect("Actor Local");
    a.phase = Phase::Serial;
    let serial = !a.serial.is_empty();
    drop(a);
    let mut w = rt.lua.remove_app_data::<World>().expect("worker owns parallel snapshot");
    queues.conn_seq = w.conn_seq;
    let result = ParallelResult {
        output: std::mem::take(&mut w.output),
        messages: std::mem::take(&mut w.actor_messages),
        disconnects: std::mem::take(&mut w.actor_disconnects),
        serial,
        listeners: std::mem::take(&mut w.actor_listeners),
    };
    drop(w); // release the read lease before acknowledging the barrier
    result
}

/// After a job panicked: the side's DataModel back out of the VM (still in
/// its app data: World is set first and taken out last).
fn recover_side(rt: &Runtime) -> Option<Box<SideState>> {
    if let Some(mut a) = rt.lua.try_app_data_mut::<Local>().ok().flatten() {
        a.phase = Phase::Serial;
    }
    rt.lua.try_app_data_mut::<World>().ok()?;
    rt.lua.remove_app_data::<World>().filter(|w| w.read_view.is_none()).map(|w| w.split().0)
}

/// A job's reply that may never come (its worker died).
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct PendingResult<T>(mpsc::Receiver<T>);

#[cfg(not(target_arch = "wasm32"))]
impl<T> PendingResult<T> {
    pub fn recv(self) -> Option<T> {
        self.0.recv().ok()
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) struct PendingResult<T>(Option<T>);

#[cfg(target_arch = "wasm32")]
impl<T> PendingResult<T> {
    pub fn recv(self) -> Option<T> {
        self.0
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum Job {
    Serial(Box<SideState>, Serial, mpsc::Sender<(Option<Box<SideState>>, Option<Pending>)>),
    Parallel(Arc<Snapshot>, mpsc::Sender<ParallelResult>),
    Roots(mpsc::Sender<(Vec<Ref>, Vec<Ref>)>),
}

/// How a worker ended: `dead` once a job panicked (it takes no more jobs);
/// `failed` until the coordinator reported it.
#[derive(Default)]
struct Health {
    dead: AtomicBool,
    failed: AtomicBool,
}

impl Health {
    fn fail(&self) {
        self.dead.store(true, Ordering::Release);
        self.failed.store(true, Ordering::Release);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Worker {
    tx: Option<mpsc::Sender<Job>>,
    join: Option<std::thread::JoinHandle<()>>,
    health: Arc<Health>,
}

/// An Actor VM's thread stack: the engine's deepest Rust recursion (nested
/// requires, deep table copies) runs on it as on the main thread.
#[cfg(not(target_arch = "wasm32"))]
const WORKER_STACK: usize = 8 << 20;

#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    pub fn new(actor: Ref, resources: Resources) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready, started) = mpsc::channel();
        let health = Arc::new(Health::default());
        let thread_health = Arc::clone(&health);
        let join = std::thread::Builder::new().name("luau-actor".into()).stack_size(WORKER_STACK).spawn(move || {
            use std::panic::{catch_unwind, AssertUnwindSafe};
            let rt = match catch_unwind(AssertUnwindSafe(|| init_actor_rt(actor, resources))) {
                Ok(Ok(rt)) => rt,
                Ok(Err(e)) => { let _ = ready.send(Err(e)); return }
                Err(_) => { let _ = ready.send(Err("its Luau VM failed to start".to_string())); return }
            };
            if ready.send(Ok(())).is_err() { return; }
            let mut queues = LocalQueues { actor_owner: Some(actor), ..Default::default() };
            let mut bound = false;
            for job in rx {
                match job {
                    Job::Roots(reply) => {
                        match catch_unwind(AssertUnwindSafe(|| exec_roots(&rt))) {
                            Ok(roots) => { let _ = reply.send(roots); }
                            Err(_) => { thread_health.fail(); break; }
                        }
                    }
                    Job::Serial(s, action, reply) => {
                        match catch_unwind(AssertUnwindSafe(|| exec_serial(&rt, &mut bound, &mut queues, s, action))) {
                            Ok((s, pending)) => { let _ = reply.send((Some(s), Some(pending))); }
                            Err(_) => {
                                thread_health.fail();
                                let _ = reply.send((recover_side(&rt), None));
                                break;
                            }
                        }
                    }
                    Job::Parallel(snapshot, reply) => {
                        match catch_unwind(AssertUnwindSafe(|| exec_parallel(&rt, actor, &mut queues, snapshot))) {
                            Ok(result) => { let _ = reply.send(result); }
                            Err(_) => {
                                thread_health.fail();
                                // (The read lease goes with the view; no reply.)
                                let _ = recover_side(&rt);
                                break;
                            }
                        }
                    }
                }
            }
            // A worker that failed may hold a broken VM: dropping it could
            // panic again, so it is leaked (once, with its thread's end).
            if thread_health.dead.load(Ordering::Acquire) {
                std::mem::forget(rt);
            }
        }).map_err(|e| e.to_string())?;
        match started.recv() {
            Ok(Ok(())) => Ok(Self { tx: Some(tx), join: Some(join), health }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err("its Luau VM failed to start".to_string())
            }
        }
    }

    pub fn is_dead(&self) -> bool {
        self.health.dead.load(Ordering::Acquire)
    }

    /// Whether this worker failed since the last ask.
    pub fn take_failure(&self) -> bool {
        self.health.failed.swap(false, Ordering::AcqRel)
    }

    fn send(&self, job: Job) -> Result<(), Job> {
        if self.is_dead() {
            return Err(job);
        }
        match &self.tx {
            Some(tx) => tx.send(job).map_err(|e| e.0),
            None => Err(job),
        }
    }

    /// Runs a serial job; the side's state always comes back. None for the
    /// pending phase: the worker is dead (its job may not have run).
    pub fn serial(&self, s: Box<SideState>, job: Serial) -> (Box<SideState>, Option<Pending>) {
        let (tx, rx) = mpsc::channel();
        if let Err(Job::Serial(s, ..)) = self.send(Job::Serial(s, job, tx)) {
            return (s, None);
        }
        match rx.recv() {
            Ok((Some(s), pending)) => (s, pending),
            // (Unreachable short of an abort: a job's panic is caught on the
            // worker, which hands the state back first.)
            Ok((None, _)) | Err(_) => {
                self.health.fail();
                panic!("Actor worker lost the side's DataModel");
            }
        }
    }

    pub fn parallel(&self, s: Arc<Snapshot>) -> PendingResult<ParallelResult> {
        let (tx, rx) = mpsc::channel();
        // (A dead worker drops the job, its lease and reply sender with it.)
        let _ = self.send(Job::Parallel(s, tx));
        PendingResult(rx)
    }

    pub fn roots(&self) -> PendingResult<(Vec<Ref>, Vec<Ref>)> {
        let (tx, rx) = mpsc::channel();
        let _ = self.send(Job::Roots(tx));
        PendingResult(rx)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Worker {
    fn drop(&mut self) {
        // The worker's loop ends with its channel; joining waits for its
        // VM to be dropped on its own thread.
        self.tx.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) struct Worker {
    actor: Ref,
    rt: Runtime,
    queues: std::cell::RefCell<LocalQueues>,
    bound: std::cell::Cell<bool>,
    health: Health,
}

#[cfg(target_arch = "wasm32")]
impl Worker {
    pub fn new(actor: Ref, resources: Resources) -> Result<Self, String> {
        let rt = init_actor_rt(actor, resources)?;
        let queues = LocalQueues { actor_owner: Some(actor), ..Default::default() };
        Ok(Self {
            actor,
            rt,
            queues: std::cell::RefCell::new(queues),
            bound: std::cell::Cell::new(false),
            health: Health::default(),
        })
    }

    pub fn is_dead(&self) -> bool {
        self.health.dead.load(Ordering::Acquire)
    }

    pub fn take_failure(&self) -> bool {
        self.health.failed.swap(false, Ordering::AcqRel)
    }

    pub fn serial(&self, s: Box<SideState>, job: Serial) -> (Box<SideState>, Option<Pending>) {
        let mut bound = self.bound.get();
        let mut queues = self.queues.borrow_mut();
        let (s, pending) = exec_serial(&self.rt, &mut bound, &mut queues, s, job);
        self.bound.set(bound);
        (s, Some(pending))
    }

    pub fn parallel(&self, s: Arc<Snapshot>) -> PendingResult<ParallelResult> {
        let mut queues = self.queues.borrow_mut();
        PendingResult(Some(exec_parallel(&self.rt, self.actor, &mut queues, s)))
    }

    pub fn roots(&self) -> PendingResult<(Vec<Ref>, Vec<Ref>)> {
        PendingResult(Some(exec_roots(&self.rt)))
    }
}

fn serial(rt: &Runtime, action: Serial) -> mlua::Result<()> {
    let lua = &rt.lua;
    drain_foreign_disconnects(lua);
    match action {
        Serial::Start(r, ident) => rt.run_script_as(r, ident),
        Serial::Resume => {
            let threads = std::mem::take(&mut lua.app_data_mut::<Local>().expect("Actor Local").serial);
            for (th, args) in threads { resume(lua, &th, args); }
        }
        Serial::Message(m) => {
            let seq = world(lua)?.conn_seq;
            let args = m.args.iter().map(|x| x.unpack(lua)).collect::<mlua::Result<Vec<_>>>()?;
            let key = sig_key_name(lua, &format!("ActorMessage:{}", m.topic));
            signal_timing::deliver_deferred(lua, m.actor, key, args, seq, 0);
        }
        Serial::Event(r, name, args, seq) => {
            let args = args.iter().map(|x| x.unpack(lua)).collect::<mlua::Result<Vec<_>>>()?;
            let key = sig_key_name(lua, &name);
            signal_timing::deliver_deferred(lua, r, key, args, seq, 0);
        }
        Serial::Timers(dt) => rt.step_actor_timers(dt),
        Serial::Stop(ids, retired) => {
            stop_script_callbacks(lua, &ids.into_iter().collect(), retired);
        }
    }
    native_drain(lua);
    rt.dispatch();
    Ok(())
}
