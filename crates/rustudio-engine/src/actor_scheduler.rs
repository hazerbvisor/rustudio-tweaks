//! The side VM's coordinator for its Actors' VMs (actor_vm.rs): it hands
//! the serial DataModel to each Actor in turn, runs every runnable Actor's
//! parallel phase at once on a read-only lease of the DataModel, and routes
//! messages and the fires an Actor's VM listens to between VMs.
use super::*;
use actor_snapshot::Snapshot;
use actor_vm::{Serial, Worker};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::{cell::RefCell, rc::Rc};

#[derive(Default)]
pub(super) struct Scheduler {
    workers: Vec<(Ref, Worker)>,
    /// Actors whose scripts run in the side's own VM.
    fallback: HashSet<Ref>,
    parallel: BTreeSet<usize>,
    serial: BTreeSet<usize>,
}

pub(super) type Host = Rc<RefCell<Scheduler>>;

fn host(lua: &Lua) -> Option<Host> {
    lua.app_data_ref::<Host>().map(|h| Rc::clone(&h))
}

/// The most Actor VMs a side runs (each is a full Luau VM with the engine
/// installed, on its own OS thread). Scripts of further Actors run in the
/// side's own VM, as every Actor's did before Actors had VMs.
const MAX_ACTOR_VMS: usize = 64;

/// Starts `script` in `actor`'s VM (made on its first script). False: the
/// script runs in the side's own VM instead (the Actor VM limit, or a VM
/// that failed to start).
pub(super) fn start(rt: &Runtime, actor: Ref, script: Ref, ident: u8) -> bool {
    let Some(host) = host(&rt.lua) else { return false };
    first_actor(&rt.lua);
    let mut scheduler = host.borrow_mut();
    let id = match scheduler.workers.iter().position(|(id, _)| *id == actor) {
        Some(i) => i,
        None if scheduler.workers.len() >= MAX_ACTOR_VMS || scheduler.fallback.contains(&actor) => {
            scheduler.fallback.insert(actor);
            return false;
        }
        None => {
            let resources = (
                rt.lua.app_data_ref::<crate::sharedtable::Realm>().map(|r| r.clone()).unwrap_or_default(),
                rt.lua.app_data_ref::<domains::assets_cloud::scene::Blocked>().map(|b| b.clone()).unwrap_or_default(),
            );
            match Worker::new(actor, resources) {
                Ok(w) => {
                    scheduler.workers.push((actor, w));
                    scheduler.workers.len() - 1
                }
                Err(e) => {
                    if let Ok(mut w) = world(&rt.lua) {
                        let name = w.full_name(actor);
                        w.output.push((Level::Warn, format!("Actor {name}: {e}; its scripts run serially")));
                    }
                    scheduler.fallback.insert(actor);
                    return false;
                }
            }
        }
    };
    scheduler.run(&rt.lua, id, Serial::Start(script, ident));
    true
}

/// How many Actor VMs the side runs.
#[cfg(test)]
pub(super) fn workers(lua: &Lua) -> usize {
    host(lua).map_or(0, |h| h.borrow().workers.len())
}

/// Whether `actor` has its own VM.
pub(super) fn has_worker(lua: &Lua, actor: Ref) -> bool {
    host(lua).is_some_and(|h| h.try_borrow().is_ok_and(|s| s.workers.iter().any(|(a, _)| *a == actor)))
}

/// The side's first Actor: from now on every VM records what it listens to
/// (World::note_actor_listener); the side VM's earlier connections and
/// waiters are recorded here.
fn first_actor(lua: &Lua) {
    let Some(mut w) = lua.app_data_mut::<World>() else { return };
    if w.has_actors {
        return;
    }
    w.has_actors = true;
    let Some(s) = lua.app_data_ref::<Signals>() else { return };
    let seq = s.next_id;
    let keys = s.conns.iter().filter(|(_, v)| !v.is_empty()).map(|(k, _)| *k)
        .chain(s.waiters.iter().filter(|(_, v)| !v.is_empty()).map(|(k, _)| *k))
        .collect::<Vec<_>>();
    drop(s);
    for (r, name) in keys {
        let name = w.dyn_sigs.text(&name).to_owned();
        listen(&mut w, r, &name, seq);
    }
}

impl Scheduler {
    /// One serial job on worker `i`: the side's DataModel moves to its VM
    /// and back. A worker that died has its Actor's scripts stopped.
    fn run(&mut self, lua: &Lua, i: usize, action: Serial) {
        let w = lua.remove_app_data::<World>().expect("host owns serial DataModel");
        let (s, local) = w.split();
        let (s, pending) = self.workers[i].1.serial(s, action);
        lua.set_app_data(World::join(s, local));
        match pending {
            Some(pending) if pending.parallel => {
                self.parallel.insert(i);
            }
            Some(_) => {
                self.parallel.remove(&i);
            }
            None => {
                self.parallel.remove(&i);
                self.serial.remove(&i);
            }
        }
    }

    fn pump(&mut self, lua: &Lua) -> bool {
        let (messages, events, stops) = {
            let Some(mut w) = lua.app_data_mut::<World>() else { return false };
            (std::mem::take(&mut w.actor_messages), std::mem::take(&mut w.actor_events), std::mem::take(&mut w.actor_stops))
        };
        let work = !(messages.is_empty()
            && events.is_empty()
            && stops.is_empty()
            && self.parallel.is_empty()
            && self.serial.is_empty());
        for (source, ids, retired) in stops {
            for i in 0..self.workers.len() {
                self.run(lua, i, Serial::Stop(ids.clone(), retired));
            }
            if source.is_some() {
                stop_script_callbacks(lua, &ids.into_iter().collect(), retired);
            }
        }
        for event in events {
            if let Some(i) = self.workers.iter().position(|(a, _)| Some(*a) == event.target) {
                self.run(lua, i, Serial::Event(event.r, event.name, event.args, event.seq));
            } else if event.target.is_none() {
                let args = event.args.iter().map(|x| x.unpack(lua)).collect::<mlua::Result<Vec<_>>>();
                match args {
                    Ok(args) => {
                        let key = sig_key_name(lua, &event.name);
                        signal_timing::deliver_deferred(lua, event.r, key, args, event.seq, 0)
                    }
                    Err(e) => report(lua, &e),
                }
            }
        }
        for m in messages {
            if let Some(i) = self.workers.iter().position(|(r, _)| *r == m.actor) {
                self.run(lua, i, Serial::Message(m));
            } else {
                // (An Actor whose scripts run in this VM.)
                let args = m.args.iter().map(|x| x.unpack(lua)).collect::<mlua::Result<Vec<_>>>();
                match args {
                    Ok(args) => {
                        let seq = world(lua).map(|w| w.conn_seq).unwrap_or(0);
                        let key = sig_key_name(lua, &format!("ActorMessage:{}", m.topic));
                        signal_timing::deliver_deferred(lua, m.actor, key, args, seq, 0);
                    }
                    Err(e) => report(lua, &e),
                }
            }
        }
        self.retire_destroyed(lua);
        for i in std::mem::take(&mut self.serial) {
            self.run(lua, i, Serial::Resume);
        }
        if !self.parallel.is_empty() {
            let snapshot = {
                let mut w = lua.app_data_mut::<World>().expect("host world");
                Arc::new(Snapshot::capture(&mut w))
            };
            // Up to one runnable Actor per core at once, each batch sent
            // before waiting for any one of them.
            let width = std::thread::available_parallelism().map_or(2, |n| n.get()).max(2);
            let runnable: Vec<usize> = std::mem::take(&mut self.parallel).into_iter().collect();
            for batch in runnable.chunks(width) {
            let pending: Vec<_> = batch
                .iter()
                .map(|&i| (i, self.workers[i].1.parallel(Arc::clone(&snapshot))))
                .collect();
            for (i, rx) in pending {
                // (A worker that died answers nothing: its Actor just stops.)
                let Some(result) = rx.recv() else { continue };
                let mut w = lua.app_data_mut::<World>().expect("host world");
                w.output.extend(result.output);
                w.actor_messages.extend(result.messages);
                w.actor_disconnects.extend(result.disconnects);
                for ((r, name), listeners) in result.listeners {
                    w.note_touch_interest(r, &name);
                    w.listening.insert(r);
                    w.actor_listeners.entry((r, name)).or_default().extend(listeners);
                }
                if result.serial {
                    self.serial.insert(i);
                }
            }
            }
            // Every job has replied or its worker is gone (its sender
            // dropped with the snapshot), so the lease is back.
            let doc = Arc::into_inner(snapshot).and_then(|s| Arc::into_inner(s.doc));
            let mut w = lua.app_data_mut::<World>().expect("host world");
            w.doc = Some(doc.expect("all Actor read leases released"));
        }
        self.retire_destroyed(lua);
        work
    }

    /// Actors destroyed or whose VM failed: their workers end (joined),
    /// their listeners go.
    fn retire_destroyed(&mut self, lua: &Lua) {
        let Some(mut w) = lua.app_data_mut::<World>() else { return };
        for i in (0..self.workers.len()).rev() {
            let actor = self.workers[i].0;
            if self.workers[i].1.take_failure() {
                let name = w.full_name(actor);
                w.output.push((Level::Error, format!("Actor {name}: its Luau VM stopped after an internal error; its scripts no longer run")));
            }
            if w.destroyed.contains(&actor) || self.workers[i].1.is_dead() {
                let last = self.workers.len() - 1;
                self.workers.swap_remove(i);
                for pending in [&mut self.parallel, &mut self.serial] {
                    pending.remove(&i);
                    if pending.remove(&last) {
                        pending.insert(i);
                    }
                }
                w.actor_listeners.retain(|_, targets| {
                    targets.remove(&Some(actor));
                    !targets.is_empty()
                });
            }
        }
    }
}

/// Runs the Actors' pending work (the side VM's dispatch); whether any ran.
pub(super) fn pump(lua: &Lua) -> bool {
    if !lua.app_data_ref::<World>().is_some_and(|w| w.has_actors && w.actor_owner.is_none()) {
        return false;
    }
    host(lua).is_some_and(|s| s.borrow_mut().pump(lua))
}

/// Each Actor's due waits and delays (the side VM's frame).
pub(super) fn timers(lua: &Lua, dt: f64) {
    if !lua.app_data_ref::<World>().is_some_and(|w| w.has_actors && w.actor_owner.is_none()) {
        return;
    }
    if let Some(host) = host(lua) {
        let mut s = host.borrow_mut();
        for i in 0..s.workers.len() {
            s.run(lua, i, Serial::Timers(dt));
        }
    }
}

/// The instances the Actors' VMs hold, and those they made (for the side
/// VM's collector).
pub(super) fn roots(lua: &Lua) -> (HashSet<Ref>, Vec<Ref>) {
    let mut roots = HashSet::new();
    let mut fresh = Vec::new();
    if let Some(host) = host(lua) {
        let pending: Vec<_> = host.borrow().workers.iter().map(|(_, w)| w.roots()).collect();
        for rx in pending {
            if let Some((r, f)) = rx.recv() {
                roots.extend(r);
                fresh.extend(f);
            }
        }
    }
    (roots, fresh)
}

/// A fire for another VM: its arguments packed, its target's connection
/// cutoff.
pub(super) struct Event {
    target: Option<Ref>,
    r: Ref,
    name: String,
    args: Vec<actor_value::Payload>,
    seq: u64,
}

/// (instance, event name) → the VMs listening (None: the side's own) and
/// the newest connection each had.
pub(super) type Listeners = HashMap<(Ref, String), HashMap<Option<Ref>, u64>>;

pub(super) fn listen(w: &mut World, r: Ref, name: &str, seq: u64) {
    let owner = w.actor_owner;
    w.actor_listeners.entry((r, name.to_owned())).or_default().insert(owner, seq);
}

/// Whether a VM other than this one listens to `(r, event)`.
pub(super) fn heard_elsewhere(w: &World, r: Ref, event: &str) -> bool {
    w.actor_listeners
        .get(&(r, event.to_owned()))
        .is_some_and(|targets| targets.keys().any(|a| *a != w.actor_owner))
}

/// This VM stopped listening to `key` (its last connection or waiter there
/// went).
pub(super) fn forget(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr)) {
    let Some(signals) = lua.app_data_ref::<Signals>() else { return };
    if signals.conns.get(key).is_some_and(|v| !v.is_empty()) || signals.waiters.get(key).is_some_and(|v| !v.is_empty()) {
        return;
    }
    drop(signals);
    let Some(mut w) = lua.app_data_mut::<World>() else { return };
    if !w.has_actors {
        return;
    }
    let actor = w.actor_owner;
    let name = w.dyn_sigs.text(&key.1).to_owned();
    if let Some(targets) = w.actor_listeners.get_mut(&(key.0, name.clone())) {
        targets.remove(&actor);
        if targets.is_empty() {
            w.actor_listeners.remove(&(key.0, name));
        }
    }
}

/// A fire in this VM, queued for every other VM listening to it.
pub(super) fn multicast(w: &mut World, r: Ref, name: &str, args: &[Value]) {
    if !w.has_actors {
        return;
    }
    let Some(list) = w.actor_listeners.get(&(r, name.to_owned())) else { return };
    if !list.keys().any(|&target| target != w.actor_owner) {
        return;
    }
    let args = match args.iter().map(actor_value::Payload::pack).collect::<mlua::Result<Vec<_>>>() {
        Ok(args) => args,
        Err(e) => {
            w.output.push((Level::Error, describe_error(&e)));
            return;
        }
    };
    let events: Vec<Event> = list
        .iter()
        .filter(|(target, _)| **target != w.actor_owner)
        .map(|(&target, &seq)| Event { target, r, name: name.into(), args: args.clone(), seq })
        .collect();
    w.actor_events.extend(events);
}
