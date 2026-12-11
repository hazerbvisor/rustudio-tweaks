//! The read lease for one parallel phase. The coordinator moves the real
//! Document here; no thread owns a mutable reference until the barrier.
use super::*;
use std::sync::Arc;

macro_rules! snapshot_inputs {
    ($($field:ident: $ty:ty),* $(,)?) => {
        pub(super) struct Snapshot { pub doc: Arc<Document>, $($field: $ty,)* }
        impl Snapshot {
            pub fn capture(w: &mut World) -> Self {
                let doc = w.doc.take().expect("host owns document at phase boundary");
                Self { doc: Arc::new(doc), $($field: w.$field.clone(),)* }
            }
            pub fn view(&self, actor: Ref, seq: u64) -> World {
                let mut w = World::with_document(None, self.mode, self.signal_mode);
                w.read_view = Some(Arc::clone(&self.doc));
                w.actor_owner = Some(actor);
                w.conn_seq = seq;
                $(w.$field.clone_from(&self.$field);)*
                w
            }
        }
    };
}
snapshot_inputs! {
    mode: RunMode, side: Side, time: f64, input: ext::Inputs, realtime: bool,
    network_ping: f64, signal_mode: signal_timing::SignalMode, has_peer: bool,
    velocities: rustc_hash::FxHashMap<Ref, Vec3>, keys_down: HashSet<String>,
    humanoid_states: HashMap<Ref, &'static str>, states_disabled: HashMap<Ref, HashSet<String>>,
    groups: rustudio_core::collision_groups::Shared, core_gui_off: HashSet<String>,
    topbar_off: bool, topbar_inset: Option<LRect>,
    desc_rig: HashMap<Ref, bool>, persistent_players: HashMap<Ref, HashSet<Ref>>,
    destroyed: HashSet<Ref>, core_scripts: rustudio_core::core_scripts::Installed,
}
