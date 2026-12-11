//! The Luau runtime: runs Script / LocalScript / ModuleScript sources against
//! the play DataModel. Behaviour follows Roblox's public engine reference
//! (create.roblox.com/docs/reference/engine); estimates are listed in
//! docs/MECHANICS.md.
//!
//! The play `Document` lives inside [`World`] (Lua app data) while Lua runs
//! and is handed back to the editor between frames. Scripts run as Luau
//! coroutines; `task.wait`, `Signal:Wait` and `WaitForChild` yield the running
//! coroutine and the scheduler here resumes it later.

use std::collections::{HashMap, HashSet, VecDeque};
use rustudio_core::time::{Duration, Instant};

use glam::Vec3;
use mlua::thread::ThreadStatus;
use mlua::{
    AnyUserData, FromLua, Function, Lua, MetaMethod, MultiValue, Table, Thread, UserData,
    UserDataFields, UserDataMethods, Value, Variadic,
};
use rbx_dom_weak::types::{
    Attributes, Color3, Color3uint8, Content, ContentId, Enum, Ref, UDim, UDim2, Variant,
    VariantType, Vector2, Vector3,
};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rbx_reflection::{DataType, PropertyKind, PropertyTag, Scriptability};

use rustudio_core::log::Level;
use rustudio_core::doc::{self, Document};
use crate::ltypes::*;
use rustudio_core::math::Xform;
use rustudio_core::mech;

#[path = "runtime_signals.rs"]
pub mod signal_timing;
#[path = "actor_vm.rs"]
pub(crate) mod actor_vm;
#[path = "actor_snapshot.rs"]
mod actor_snapshot;
#[path = "actor_value.rs"]
pub(crate) mod actor_value;
#[path = "actor_datatype.rs"]
mod actor_datatype;
#[path = "actor_scheduler.rs"]
mod actor_scheduler;

#[path = "runtime_ext.rs"]
pub mod ext;
#[path = "stubs.rs"]
pub mod stubs;
#[path = "editable.rs"]
pub mod editable;
#[path = "domains/mod.rs"]
pub mod domains;
#[path = "security.rs"]
pub mod security;
#[path = "runtime_routes.rs"]
mod routes;
#[path = "sim_access.rs"]
pub mod sim_access;
#[path = "instance_handle.rs"]
pub mod instance_handle;
#[path = "remote_xfer.rs"]
pub mod remote_xfer;
pub use remote_xfer::{
    Xfer, XferContent, export, export_args, import, wire_tuple_bytes, wire_xfer_bytes,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// F5: player, character, LocalScripts.
    Play,
    /// F8: server scripts and physics only.
    Run,
    /// The edit DataModel: only plugins run (src/plugin_host); RunService
    /// answers Studio's edit values (IsEdit, IsClient and IsServer true).
    Edit,
}

/// Which DataModel a runtime drives in a Play session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Server,
    Client,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::Server => "Server",
            Side::Client => "Client",
        }
    }
}

/// A server-side change the client copy must receive.
#[derive(Debug, Clone, PartialEq)]
pub enum RepOp {
    Prop(Ref, String),
    /// One attribute changed or cleared on the server: replicated by name so
    /// client-local attributes survive server attribute changes.
    Attr(Ref, String),
    /// One CollectionService tag added or removed on the server: replicated by
    /// tag so client-local tags survive server tag changes.
    Tag(Ref, String),
    Name(Ref),
    Parent(Ref),
    /// Physics moved a part: its CFrame is copied without Changed events
    /// (Roblox doesn't fire Changed for physics movement).
    Moved(Ref),
    /// Instance:Destroy() of the instance and its subtree, sent once (Studio's
    /// DestroyInstance item); the client destroys its copy.
    Destroy(Ref),
    Persistence(Ref, Ref, bool),
}

#[derive(Debug, Clone)]
pub enum RemoteKind {
    /// FireServer (→ OnServerEvent) or FireClient/FireAllClients (→ OnClientEvent).
    Event,
    /// UnreliableRemoteEvent FireServer / FireClient / FireAllClients (obeys
    /// simulated latency but never stalls behind reliable replication backlog).
    UnreliableEvent,
    /// InvokeServer with a reply id.
    Invoke(u64),
    /// The server's answer to an invoke: (id, ok).
    Reply(u64, bool),
    /// Client-side Tool:Activate() / Tool:Deactivate() replicated to the server.
    ToolEvent(&'static str),
}

/// A remote call waiting to be delivered to the other side.
#[derive(Debug, Clone)]
pub struct RemoteMsg {
    /// The remote instance, as a ref in the sender's DataModel.
    pub inst: Ref,
    /// Server → client recipient (`Some(player_ref)` for `FireClient`, `InvokeClient`,
    /// and server `Reply` to `InvokeServer`; `None` for `FireAllClients` or client → server).
    pub target: Option<Ref>,
    pub kind: RemoteKind,
    pub args: Vec<Xfer>,
}

/// Everything Lua callbacks touch, stored as Lua app data.
/// Fixed simulation on this side (Workspace.UseFixedSimulation, AuthorityMode
/// Server: rustudio_core::fixed_sim): whether it is on and the simulation
/// frame now running (or, between frames, the frames run so far). `time()`
/// is `frame / 60` while it is on (measured in Studio 0.749). Whether a simulation callback
/// is running is `in_simulation()`, a thread-local flag.
#[derive(Clone, Copy, Default, Debug)]
pub struct SimState {
    pub fixed: bool,
    pub frame: u64,
}

/// Which callbacks `Runtime::sim_binds` runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BindKind {
    /// RunService:BindToAnimation.
    Animation,
    /// RunService:BindToSimulation.
    Simulation,
}

thread_local! {
    static IN_SIMULATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Callbacks running on any thread: `in_simulation` reads this plain
/// atomic first, and the thread-local only when some thread is inside a
/// callback (the full member write and call paths ask it every time).
static SIM_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a BindToSimulation / BindToAnimation callback is running on this
/// thread (set around `Runtime::sim_binds`).
#[inline]
pub fn in_simulation() -> bool {
    SIM_RUNNING.load(std::sync::atomic::Ordering::Relaxed) != 0 && IN_SIMULATION.with(|c| c.get())
}

// Keep the engine's single field inventory. A new field must belong to the
// movable side state or to exactly one VM; channels type-check that split.
macro_rules! world_fields {
    (local { $($(#[$la:meta])* $lv:vis $l:ident: $lt:ty,)* } side { $($(#[$a:meta])* $v:vis $f:ident: $t:ty,)* }) => {
        /// Everything Lua callbacks touch, stored as Lua app data.
        pub struct World {
            $($(#[$la])* $lv $l: $lt,)*
            $($(#[$a])* $v $f: $t,)*
        }
        /// The fields that stay with one Luau VM (an Actor's worker keeps
        /// its own between jobs).
        #[derive(Default)]
        struct LocalQueues { $($l: $lt,)* }
        /// The fields that move with the serial DataModel between VMs.
        struct SideState { $($f: $t,)* }
        impl World {
            fn split(self) -> (Box<SideState>, LocalQueues) where SideState: Send {
                (Box::new(SideState { $($f: self.$f,)* }), LocalQueues { $($l: self.$l,)* })
            }
            fn join(s: Box<SideState>, q: LocalQueues) -> Self {
                Self { $($f: s.$f,)* $($l: q.$l,)* }
            }
        }
    }
}

world_fields! {
local {
    /// The Actor whose VM this World is in (None: the side's own VM).
    actor_owner: Option<Ref>,
    /// The DataModel an Actor reads in its parallel phase.
    read_view: Option<std::sync::Arc<Document>>,
    /// Re-entrancy depth fires made now get (set while a deferred event's
    /// handlers run).
    defer_depth: u32,
    /// Id of the newest connection / waiter.
    conn_seq: u64,
    /// Signal fires waiting to be dispatched: (instance, event, args, last
    /// connection id at fire time, deferred re-entrancy depth). Handlers
    /// connected later don't get it.
    events: Vec<(Ref, rbx_dom_weak::Ustr, Vec<Value>, u64, u32)>,
    /// Fires whose handlers run before the triggering engine call returns
    /// (Workspace.SignalBehavior Immediate): see `signal_timing`.
    now: Vec<(Ref, rbx_dom_weak::Ustr, Vec<Value>, u64)>,
    /// game:BindToClose callbacks (server), with their registrant's identity.
    pub close_callbacks: Vec<(Function, u8)>,
    /// The BindToClose threads begin_close started.
    pub close_threads: Vec<Thread>,
}
side {
    /// Some script runs under an Actor (its own VM).
    has_actors: bool,
    actor_listeners: actor_scheduler::Listeners,
    actor_events: Vec<actor_scheduler::Event>,
    actor_messages: Vec<actor_vm::Message>,
    actor_stops: Vec<(Option<Ref>, Vec<Ref>, bool)>,
    /// RBXScriptConnections disconnected from another VM than their
    /// owner's: (owner Actor, signal, connection id), for the owner to drop.
    actor_disconnects: Vec<(Option<Ref>, (Ref, rbx_dom_weak::Ustr), u64)>,
    /// A privileged DataModel:Shutdown call asks the host to end Play.
    pub shutdown_requested: bool,
    pub doc: Option<Document>,
    pub mode: RunMode,
    pub side: Side,
    /// True when a separate client exists (Play); remotes are delivered.
    pub has_peer: bool,
    /// Server changes waiting to replicate to the client.
    pub rep: Vec<RepOp>,
    pub stream_requests: Vec<crate::replicate::StreamRequest>,
    pub persistent_players: HashMap<Ref, HashSet<Ref>>,
    /// Remote calls waiting to cross to the other side.
    pub outbox: Vec<RemoteMsg>,
    /// Per-peer `UnreliableRemoteEvent` rate limiter (6000 events / 10 s).
    pub(crate) unreliable_rate: remote_xfer::UnreliableRateTracker,
    pub time: f64,
    /// Waits and delays also come due by wall time, as Roblox's scheduler
    /// counts them: Roblox caps the game's frame step at 1/15 s (time(),
    /// animations) but not waits (Studio 0.746 at 4 fps: delay(1) fired at
    /// time() +0.27). Play sets it; off for fixed-step (deterministic) runs.
    pub realtime: bool,
    /// Simulated one-way network latency in seconds (Player:GetNetworkPing()).
    pub network_ping: f64,
    /// The place's Workspace.SignalBehavior, read when the world is made.
    pub signal_mode: signal_timing::SignalMode,
    /// The settings Play runs with (Workspace.AuthorityMode Server forces
    /// its five on: rustudio_core::authority), set at Play start.
    pub authority: rustudio_core::authority::Effective,
    /// The fixed simulation's state on this side (Play sets it).
    pub sim: SimState,
    /// Server Authority, server: each Player's camera as its client last
    /// sent it (input_stream.rs; `Player:GetCameraState`).
    pub camera_states: HashMap<Ref, crate::input_stream::CameraState>,
    /// Server Authority, client: what it predicts (`RunService:
    /// GetPredictionStatus` / `SetPredictionMode`, sim_access.rs).
    pub predicted: crate::prediction::Predicted,
    /// Server Authority: instances made inside simulation callbacks and
    /// their stitch keys (stitch.rs), taken by Play each frame.
    pub stitch: crate::stitch::Stitch,
    /// Instances were reparented, created or destroyed.
    pub structure_changed: bool,
    pub destroyed: HashSet<Ref>,
    pub output: Vec<(Level, String)>,
    /// Velocities read from physics (AssemblyLinearVelocity).
    pub velocities: rustc_hash::FxHashMap<Ref, Vec3>,
    /// Velocities scripts asked for.
    pub velocity_requests: Vec<(Ref, Vec3)>,
    /// Humanoids that died this frame.
    pub died: Vec<Ref>,
    /// Players that asked for a new character (Player:LoadCharacter).
    pub load_character: Vec<Ref>,
    /// `Player:Kick` requests `(player_ref, message)` from this VM's scripts.
    /// Per VM, so a kick from a stopping session (e.g. `PlayerRemoving` ->
    /// session end -> `Kick`) or a parallel test VM can never leak into
    /// another session.
    pub kicks: Vec<(Option<Ref>, String)>,
    /// The DataModel is closing (Stop): BindToClose callbacks are running.
    pub closing: bool,
    /// KeyCode names held down (UserInputService:IsKeyDown).
    pub keys_down: HashSet<String>,
    /// Enum.CoreGuiType names turned off by StarterGui:SetCoreGuiEnabled.
    pub core_gui_off: HashSet<String>,
    /// StarterGui:SetCore("TopbarEnabled", false) hid Roblox's top bar
    /// (the menu button and the chat button over the game view).
    pub topbar_off: bool,
    /// The free area published by the active top-bar CoreScript.
    pub topbar_inset: Option<LRect>,
    /// Current Enum.HumanoidStateType name per Humanoid (Humanoid:GetState).
    pub humanoid_states: HashMap<Ref, &'static str>,
    /// Humanoid:SetStateEnabled(state, false) per Humanoid (state names).
    pub states_disabled: HashMap<Ref, HashSet<String>>,
    /// PhysicsService collision groups: one table per Play session, shared
    /// by the server and client runtimes and the physics (replicated in Roblox).
    pub groups: rustudio_core::collision_groups::Shared,
    /// The signed-in person's avatar (Players:GetHumanoidDescriptionFromUserId
    /// for their user id, as a signed-in Studio answers).
    pub avatar: Option<crate::avatar::AvatarLook>,
    /// The avatar type of each HumanoidDescription made by
    /// GetHumanoidDescriptionFromUserId (true R15): the rig
    /// CreateHumanoidModelFromUserId builds.
    pub desc_rig: HashMap<Ref, bool>,
    /// Humanoids the server made and replicated to this client
    /// (replicate::note_server_humanoids): their ApplyDescription is the
    /// server's (Studio's `Humanoid::setupApplyDescription`).
    pub server_humanoids: rustc_hash::FxHashSet<Ref>,
    /// Instances with at least one connection or waiter (fires on others are dropped early).
    pub listening: rustc_hash::FxHashSet<Ref>,
    /// Signals with a `Once` connection (zero cost for others); a key goes
    /// with the instance's last listener (`prune_listener`) or the instance.
    pub has_once: rustc_hash::FxHashSet<(Ref, rbx_dom_weak::Ustr)>,
    /// Highest `conn_seq` at which `(r, event)` was fired while in `has_once`,
    /// so `RBXScriptConnection.Connected` immediately reads `false` after `Fire()`.
    pub once_fired: rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), u64>,
    /// Slot names for the signals named by a script's string.
    pub dyn_sigs: DynSigNames,
    /// Instances something ever connected to (or waited on) for a touch event
    /// (`TOUCH_EVENTS`): Studio gives such a part a TouchTransmitter and only then
    /// tests its overlaps; a Humanoid here wants its limbs' touches (Humanoid.Touched).
    /// Kept after a disconnect (testing a pair nobody hears changes nothing).
    pub touch_refs: rustc_hash::FxHashSet<Ref>,
    /// Bumped when `touch_refs` grows.
    pub touch_rev: u64,
    /// Something connected to (or waits on) game.ItemChanged: every
    /// property change then becomes a Changed fire and an ItemChanged
    /// (services' `on_fire`). Set on connect, recomputed once a frame
    /// (services `step`), so the DataModel merely being listened to (for
    /// DescendantAdded, say) costs property writes nothing.
    pub item_changed: bool,
    /// Native class filters on game.DescendantAdded / DescendantRemoving
    /// for engine domains (`class_signals`): (classes, class -> matches).
    pub class_watches: Vec<(Vec<String>, HashMap<rbx_dom_weak::Ustr, bool>)>,
    /// Engine requests scripts made this frame, handled by the play session.
    pub requests: ext::Requests,
    /// What the play session tells scripts about the mouse, sounds, etc.
    pub input: ext::Inputs,
    /// Scripts that have run on this side (each starts once).
    pub started: HashSet<Ref>,
    /// Unparented instances the collector (`Runtime::collect`) looks at:
    /// freed with their subtree once no Lua value of any of them is left.
    pub orphans: HashSet<Ref>,
    /// Instances freed so far (`collect`), for RUSTUDIO_MEMSTATS.
    pub freed: u64,
    /// Scripts parented (or enabled) where Roblox runs them, started at the next dispatch.
    pub to_start: Vec<Ref>,
    /// While Play replicates a new character (client): its LocalScripts go to
    /// `held` instead of `to_start`, for Play to start after CharacterAdded and
    /// the new GUI's scripts, in Studio's order.
    pub hold_character_scripts: bool,
    pub held: Vec<Ref>,
    /// Terrain edited by scripts this frame (Terrain:Fill…): its voxels,
    /// written back to SmoothGrid once per step (runtime_ext::flush_terrain).
    pub terrain_edit: Option<(Ref, rustudio_core::terrain::Voxels)>,
    /// GuiBase2d AbsolutePosition / AbsoluteSize / AbsoluteRotation as
    /// scripts last saw them (read, or told by a change), and the Camera's
    /// ViewportSize: what `ext::fire_layout_changes` compares the new layout
    /// with.
    pub abs_seen: HashMap<Ref, ext::AbsBox>,
    pub scroll_seen: HashMap<Ref, ([f32; 2], [f32; 2])>,
    /// TextBounds of listened text objects as scripts last saw them: what
    /// `ext::fire_layout_changes` compares the new layout with.
    pub text_seen: HashMap<Ref, [f32; 2]>,
    pub viewport_seen: Option<[f32; 2]>,
    /// 1-entry cache for `Model:GetPivot()` keyed by `(ref, doc.revision)`.
    pub(crate) pivot_cache: std::cell::Cell<(Ref, u64, Xform)>,
    /// 1-entry cache for offline `GuiBase2d.AbsoluteSize/Position/Rotation` when `gui_layout_gen == 0`.
    pub(crate) abs_fast_cache: Option<(Ref, u64, [u32; 2], ext::DeviceInput, u64, ext::AbsBox)>,
    /// The simulated device and its pad as scripts last saw them
    /// (`ext::fire_device_changes`), and a CurrentScreenOrientation change
    /// due next frame.
    pub device_seen: Option<ext::DeviceInput>,
    pub pad_seen: Option<u8>,
    pub orientation_due: bool,
    /// MouseEnabled / KeyboardEnabled as last announced (Changed).
    pub kbm_seen: Option<[bool; 2]>,
    /// Since the last touch turned the keyboard flip off on this device,
    /// MouseEnabled / KeyboardEnabled change silently.
    pub kbm_quiet: bool,
    /// Last `input.gui_layout_gen` checked by `ext::fire_layout_changes`.
    pub layout_gen_seen: u64,
    /// GUI instances with live connections or waiters.
    pub gui_listening: rustc_hash::FxHashSet<Ref>,
    /// The ScrollingFrames among `gui_listening` (a class never changes):
    /// `ext::fire_layout_changes` checks them each pass without reading the
    /// class of every listened GUI.
    pub scroll_listening: rustc_hash::FxHashSet<Ref>,
    /// The TextLabels / TextButtons / TextBoxes among `gui_listening`.
    pub text_listening: rustc_hash::FxHashSet<Ref>,
    pub layout_listening: rustc_hash::FxHashSet<Ref>,
    /// Newly listened GUI objects and the listened objects drawn last pass.
    pub listen_new: rustc_hash::FxHashSet<Ref>,
    pub abs_laid: rustc_hash::FxHashSet<Ref>,
    /// Inputs from the last content-size pass for each listened layout.
    pub(crate) layout_content: rustc_hash::FxHashMap<Ref, ext::ContentDependencies>,
    /// What scripts changed since the drawn layout was handed over (Studio
    /// lays a GUI object out when it is read, so a box read right after a
    /// script moved or resized it is the new one): the journal position read
    /// up to, and the objects whose box (or text) may differ from the drawn
    /// one (`ext::abs_now`). `abs_all`: the journal lost track, all may.
    pub abs_scan: u64,
    pub abs_dirty: rustc_hash::FxHashSet<Ref>,
    pub abs_all: bool,
    pub(crate) layout_dirty: rustc_hash::FxHashSet<Ref>,
    pub(crate) styled_layout_marks: Vec<doc::Mark>,
    pub(crate) read_layout: rustc_hash::FxHashMap<Ref, ext::ReadLayout>,
    /// something they depend on changes: a script reading the same undrawn
    /// objects again (a game's marquee poll: 277 labels every 0.5 s,
    /// most in hidden menus) laid each one out again on every read.
    /// `abs_memo_key`: what they all depend on (the view, the device, the
    /// text faces). `abs_stamps`: when each object (or what it lays out)
    /// last changed, by `abs_clock`. `abs_epoch` moves with the journal and
    /// the drawn layout (`abs_epoch_key`); a read kept in the current one
    /// is not checked again. `abs_holders`: the non-GUI objects on the way
    /// up of a kept read (a Folder, a Model holding frames).
    pub(crate) abs_memo: rustc_hash::FxHashMap<Ref, ext::AbsMemo>,
    pub(crate) abs_memo_key: Option<ext::AbsMemoKey>,
    pub(crate) abs_stamps: rustc_hash::FxHashMap<Ref, u64>,
    pub(crate) abs_clock: u64,
    pub(crate) abs_epoch: u64,
    pub(crate) abs_epoch_key: (u64, u64),
    pub(crate) abs_holders: rustc_hash::FxHashSet<Ref>,
    /// TextBounds measured for reads of undrawn text (`ext::text_bounds_kept`),
    /// kept like `abs_memo`.
    pub(crate) text_memo: rustc_hash::FxHashMap<Ref, ext::TextMemo>,
    /// The collector (`Runtime::collect`): how many unparented instances
    /// were left watched after its last pass, and whether that pass saw new
    /// ones or freed any (`Runtime::gc_step` works faster then).
    pub orphans_seen: usize,
    pub gc_busy: bool,
    /// The last collector pass stopped at its time budget (mech::GC_PASS_MS)
    /// with candidates left: the next pass is due at once.
    pub gc_cut: bool,
    /// Persistent sweep queue so multi-pass collection visits every orphan
    /// once per sweep without livelocking on a prefix of held orphans.
    gc_queue: Vec<Ref>,
    /// Unparented targets kept alive by Instance `Variant::Ref` properties
    /// (e.g. `VRInventorySelector.SelectionImageObject = selectorImage`).
    // Indexed by owner so collecting an unrelated instance takes one lookup.
    prop_ref_edges: HashMap<Ref, Vec<(rbx_dom_weak::Ustr, Ref)>>,
    pub prop_ref_counts: HashMap<Ref, usize>,
    /// Camera → the ViewportFrames showing it (`mirror_vf_camera`).
    vf_cameras: HashMap<Ref, Vec<Ref>>,
    /// Roblox's CoreScripts and CorePackages put in this DataModel
    /// (`Runtime::start_core_scripts`): the modules' bytecode by instance
    /// and the CoreScripts by name.
    pub core_scripts: rustudio_core::core_scripts::Installed,
    /// Set if any runtime tag is written under CorePackages / CoreGui.RobloxGui.Modules
    /// (so `sync_tag_cache` can skip those ~53,000 static bytecode modules on initial scan).
    pub(crate) core_scripts_tagged: bool,
    /// Per-WorldRoot physics worlds created lazily by `WorldRoot:StepPhysics`.
    pub(crate) step_physics: HashMap<Ref, Box<rustudio_physics::physics::Physics>>,
    /// Raw (non-UTF-8) instance name bytes when `Name` was cut mid-character or
    /// assigned non-UTF-8 bytes; empty for normal UTF-8 names.
    pub(crate) raw_names: rustc_hash::FxHashMap<Ref, Vec<u8>>,
}
}

impl World {
    /// Whether a script at its current place runs on this side, as Roblox
    /// decides: Scripts (Legacy / Server) under Workspace or
    /// ServerScriptService on the server; LocalScripts under the player's
    /// PlayerGui, Backpack, PlayerScripts, Character or ReplicatedFirst, and
    /// RunContext Client Scripts anywhere, on the client.
    pub fn runs_here(&self, r: Ref) -> bool {
        let d = self.d();
        let Some(i) = d.dom.get_by_ref(r) else {
            return false;
        };
        let enabled = !matches!(d.prop(r, "Disabled"), Some(Variant::Bool(true)))
            && !matches!(d.prop(r, "Enabled"), Some(Variant::Bool(false)));
        if !enabled || self.mode != RunMode::Play && self.side == Side::Client {
            return false;
        }
        // In edit mode no place script runs; the plugin host starts plugin
        // scripts itself (src/plugin_host).
        if self.mode == RunMode::Edit {
            return false;
        }
        let ctx = rustudio_render::scene::enum_u32(d.prop(r, "RunContext")).unwrap_or(0);
        let root = d.dom.root_ref();
        let under = |class: &str| {
            d.find_child(root, class)
                .is_some_and(|s| d.is_ancestor(s, r))
        };
        match (self.side, i.class.as_str()) {
            // Legacy Scripts also run in a player's Backpack and PlayerGui
            // (tools; StarterGui's server Scripts, as in Studio).
            (Side::Server, "Script") => {
                // RunContext Server: wherever it is (Studio's own
                // StarterPlayer.PlayerModule.InputSetup runs in StarterPlayer),
                // but not in ServerStorage or as a template the engine
                // copies to players.
                let server_anywhere = ctx == 1 && !under("ServerStorage") && {
                    let mut p = i.parent();
                    let mut template = false;
                    while let Some(a) = d.dom.get_by_ref(p) {
                        if matches!(a.class.as_str(), "StarterPlayerScripts" | "StarterCharacterScripts" | "StarterGui" | "StarterPack") {
                            template = true;
                            break;
                        }
                        p = a.parent();
                    }
                    !template
                };
                server_anywhere
                    || ctx != 2
                    && (under("Workspace")
                        || under("ServerScriptService")
                        || d.find_child(root, "Players").is_some_and(|ps| {
                            d.dom.get_by_ref(ps).is_some_and(|pi| {
                                pi.children().iter().any(|p| {
                                    ["Backpack", "PlayerGui"].iter().any(|c| {
                                        d.find_child(*p, c).is_some_and(|f| d.is_ancestor(f, r))
                                    })
                                })
                            })
                        }))
            }
            (Side::Client, "Script") => {
                ctx == 2 && !under("ServerScriptService") && !under("ServerStorage")
            }
            (Side::Client, "LocalScript") => {
                let lp =
                    d.find_child(root, "Players")
                        .and_then(|p| match d.prop(p, "LocalPlayer") {
                            Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
                            _ => None,
                        });
                let in_player = lp.is_some_and(|lp| {
                    ["PlayerGui", "Backpack", "PlayerScripts"]
                        .iter()
                        .any(|c| d.find_child(lp, c).is_some_and(|f| d.is_ancestor(f, r)))
                });
                let in_character = lp
                    .and_then(|lp| match d.prop(lp, "Character") {
                        Some(Variant::Ref(c)) if d.exists(c) => Some(c),
                        _ => None,
                    })
                    .is_some_and(|c| d.is_ancestor(c, r));
                in_player || in_character || under("ReplicatedFirst")
            }
            _ => false,
        }
    }

    /// Whether `r` is in the LocalPlayer's Character (client).
    fn in_local_character(&self, r: Ref) -> bool {
        let d = self.d();
        let root = d.dom.root_ref();
        d.find_child(root, "Players")
            .and_then(|p| match d.prop(p, "LocalPlayer") {
                Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
                _ => None,
            })
            .and_then(|lp| match d.prop(lp, "Character") {
                Some(Variant::Ref(c)) if d.exists(c) => Some(c),
                _ => None,
            })
            .is_some_and(|c| d.is_ancestor(c, r))
    }

    /// Queues scripts at and under `r` that now run here.
    fn queue_scripts(&mut self, r: Ref) {
        let refs: Vec<Ref> = self.d().dom.descendants_of(r).map(|i| i.referent()).collect();
        self.queue_subtree_scripts(&refs);
    }

    fn queue_subtree_scripts(&mut self, refs: &[Ref]) {
        for &s in refs {
            if !self.started.contains(&s)
                && self
                    .d()
                    .class_of(s)
                    .is_some_and(|c| c == "Script" || c == "LocalScript")
                && self.runs_here(s)
            {
                if self.hold_character_scripts && self.in_local_character(s) {
                    self.held.push(s);
                } else {
                    self.to_start.push(s);
                }
            }
        }
    }
}

struct Timer {
    at: f64,
    started: f64,
    /// Wall-clock start: a wait returns the larger of the simulated and the
    /// real elapsed time, so it agrees with os.clock across frame hitches
    /// (Play caps dt at mech::MAX_FRAME_DT, so time() lags the wall clock then).
    wall: Instant,
    thread: SchedThread,
    args: Option<Vec<Value>>,
    legacy: bool,
    scheduled_step: u64,
    /// A WaitForChild's once-a-frame check (`child_wait_tick`) instead of a
    /// resume: `thread` is the waiting thread.
    child_wait: Option<Box<ChildWait>>,
}

/// What a pending `Instance:WaitForChild` (the prelude's) checks once a
/// frame, natively: the child by name (one renamed to it, which its
/// ChildAdded handler misses), the timeout and the "Infinite yield" warning.
struct ChildWait {
    id: u64,
    parent: Ref,
    key: String,
    /// `time()` at the call.
    start: f64,
    timeout: ChildWaitTimeout,
    /// Seconds until the "Infinite yield possible" warning.
    warn_after: f64,
    warned: bool,
    /// The waiter's ChildAdded connection (disconnected if it dies waiting).
    conn: Value,
}

enum ChildWaitTimeout {
    None,
    After(f64),
    /// Not a number: the waiter fails on it when woken, so it's woken.
    Invalid,
}


/// Thread handle stored in `Sched`: either a standard `mlua::Thread` or a
/// zero-allocation raw `lua_State` anchored in registry table `"rs_sched_threads"`
/// at integer index `slot` (eliminating `exec_raw_lua` + `mlua::Thread` ref/unref churn).
enum SchedThread {
    Handle(Thread),
    Slot { state: *mut mlua::ffi::lua_State, slot: i32 },
}

impl SchedThread {
    #[inline]
    fn state(&self) -> *mut mlua::ffi::lua_State {
        match self {
            SchedThread::Handle(th) => th.state(),
            SchedThread::Slot { state, .. } => *state,
        }
    }
    #[inline]
    fn ptr_usize(&self) -> usize {
        self.state() as usize
    }
    #[inline]
    fn slot(&self) -> Option<i32> {
        match self {
            SchedThread::Slot { slot, .. } => Some(*slot),
            SchedThread::Handle(_) => None,
        }
    }
    #[inline]
    fn into_handle(self) -> Option<Thread> {
        match self {
            SchedThread::Handle(th) => Some(th),
            SchedThread::Slot { .. } => None,
        }
    }
}
#[derive(Clone, Copy)]
struct TimerHeapKey {
    at: f64,
    id: u64,
}
impl PartialEq for TimerHeapKey {
    fn eq(&self, o: &Self) -> bool {
        self.at.to_bits() == o.at.to_bits() && self.id == o.id
    }
}
impl Eq for TimerHeapKey {}
impl PartialOrd for TimerHeapKey {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for TimerHeapKey {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        o.at.total_cmp(&self.at).then_with(|| o.id.cmp(&self.id))
    }
}

#[derive(Default)]
struct Sched {
    /// Active pending timers by monotonic id (O(1) cancel/remove).
    timer_map: rustc_hash::FxHashMap<u64, Timer>,
    /// Min-heap of `(at, id)` for O(log N) schedule and O(K log N) due extraction.
    timer_heap: std::collections::BinaryHeap<TimerHeapKey>,
    next_id: u64,
    /// Number of active legacy timers in `timer_map` or `ready`.
    legacy_count: usize,
    ready: VecDeque<(u64, Timer)>,
    deferred: VecDeque<(u64, SchedThread, Vec<Value>)>,
    /// O(1) active state lookup by thread pointer (`co as usize`).
    thread_states: rustc_hash::FxHashMap<usize, (&'static str, u64)>,
    /// Lazy tombstones for cancelled entries currently sitting in `ready` or `deferred`.
    cancelled: rustc_hash::FxHashSet<u64>,
    /// Dense free-list of integer slots in registry table `"rs_sched_threads"`.
    free_slots: Vec<i32>,
    next_slot: i32,
    step: u64,
    /// WaitForChild calls still waiting (`ChildWait::id`).
    child_waits: HashSet<u64>,
    next_child_wait: u64,
}
// Public Windows Studio uses 0.1 / 60 seconds by default.
// Studio turns that interval into a deadline for the legacy queue.
const LEGACY_TIMER_BUDGET: Duration = Duration::from_nanos(1_666_667);

impl Sched {
    #[inline]
    fn alloc_slot(&mut self) -> i32 {
        if let Some(s) = self.free_slots.pop() {
            s
        } else {
            self.next_slot += 1;
            self.next_slot
        }
    }

    #[inline]
    fn free_slot(&mut self, slot: i32) {
        self.free_slots.push(slot);
    }

    fn schedule(&mut self, now: f64, delay: f64, thread: Thread, args: Option<Vec<Value>>, legacy: bool) {
        self.schedule_with_thread(now, delay, SchedThread::Handle(thread), args, legacy, None);
    }

    #[inline]
    fn schedule_slot(
        &mut self,
        now: f64,
        delay: f64,
        state: *mut mlua::ffi::lua_State,
        slot: i32,
        args: Option<Vec<Value>>,
    ) {
        self.schedule_with_thread(now, delay, SchedThread::Slot { state, slot }, args, false, None);
    }

    fn schedule_child_wait(&mut self, now: f64, thread: Thread, cw: Box<ChildWait>) {
        self.schedule_with_thread(now, 0.0, SchedThread::Handle(thread), None, false, Some(cw));
    }

    fn schedule_with_thread(
        &mut self,
        now: f64,
        delay: f64,
        thread: SchedThread,
        args: Option<Vec<Value>>,
        legacy: bool,
        child_wait: Option<Box<ChildWait>>,
    ) {
        let minimum = if legacy { mech::WAIT_MIN_S } else { 0.0 };
        let at = now + delay.max(minimum);
        self.next_id += 1;
        let id = self.next_id;
        if legacy {
            self.legacy_count += 1;
        } else if child_wait.is_none() {
            let st = if args.is_some() { "delayed" } else { "waiting" };
            self.thread_states.insert(thread.ptr_usize(), (st, id));
        }
        self.timer_map.insert(
            id,
            Timer {
                at,
                started: now,
                wall: rustudio_core::sim_clock::now(),
                thread,
                args,
                legacy,
                scheduled_step: self.step,
                child_wait,
            },
        );
        self.timer_heap.push(TimerHeapKey { at, id });
    }

    fn push_deferred(&mut self, thread: Thread, args: Vec<Value>) {
        self.next_id += 1;
        let id = self.next_id;
        self.thread_states.insert(thread.to_pointer() as usize, ("deferred", id));
        self.deferred.push_back((id, SchedThread::Handle(thread), args));
    }

    #[inline]
    fn push_deferred_slot(&mut self, state: *mut mlua::ffi::lua_State, slot: i32) {
        self.next_id += 1;
        let id = self.next_id;
        self.thread_states.insert(state as usize, ("deferred", id));
        self.deferred.push_back((id, SchedThread::Slot { state, slot }, Vec::new()));
    }

    #[inline]
    fn thread_state(&self, th: &Thread) -> Option<&'static str> {
        if self.thread_states.is_empty() {
            return None;
        }
        self.thread_states.get(&(th.to_pointer() as usize)).map(|(st, _)| *st)
    }

    fn cancel_thread(&mut self, th: &Thread) -> Option<i32> {
        let key = th.to_pointer() as usize;
        let mut freed_slot = None;
        if let Some((_, id)) = self.thread_states.remove(&key) {
            if let Some(t) = self.timer_map.remove(&id) {
                freed_slot = t.thread.slot();
                if self.timer_map.is_empty() {
                    self.timer_heap.clear();
                }
            } else {
                self.cancelled.insert(id);
            }
        }
        if self.legacy_count > 0 {
            let mut removed_legacy = 0usize;
            self.timer_map.retain(|_, t| {
                if t.legacy && t.thread.ptr_usize() == key && t.child_wait.is_none() {
                    removed_legacy += 1;
                    false
                } else {
                    true
                }
            });
            for (id, t) in &self.ready {
                if t.legacy && t.thread.ptr_usize() == key && t.child_wait.is_none() {
                    self.cancelled.insert(*id);
                }
            }
            self.legacy_count = self.legacy_count.saturating_sub(removed_legacy);
            if self.timer_map.is_empty() {
                self.timer_heap.clear();
            }
        }
        if let Some(slot) = freed_slot {
            self.free_slot(slot);
        }
        freed_slot
    }

    /// Zero-allocation raw-pointer cancel when no legacy timers are pending.
    /// Returns `Some(freed_slot)` if handled completely, `None` if legacy timers require full check.
    #[inline]
    fn cancel_thread_ptr(&mut self, key: usize) -> Option<Option<i32>> {
        if self.legacy_count > 0 {
            return None;
        }
        let mut freed_slot = None;
        if let Some((_, id)) = self.thread_states.remove(&key) {
            if let Some(t) = self.timer_map.remove(&id) {
                freed_slot = t.thread.slot();
                if let Some(slot) = freed_slot {
                    self.free_slot(slot);
                }
                if self.timer_map.is_empty() {
                    self.timer_heap.clear();
                }
            } else {
                self.cancelled.insert(id);
            }
        }
        Some(freed_slot)
    }

    fn extract_due(&mut self, now: f64, realtime: bool) {
        let step = self.step;
        self.ready.clear();
        if !realtime {
            let mut defer_back: Vec<TimerHeapKey> = Vec::new();
            while let Some(&top) = self.timer_heap.peek() {
                if top.at > now + 1e-9 {
                    break;
                }
                self.timer_heap.pop();
                let Some(t) = self.timer_map.get(&top.id) else {
                    continue;
                };
                if t.scheduled_step >= step {
                    defer_back.push(top);
                    continue;
                }
                let t = self.timer_map.remove(&top.id).unwrap();
                self.ready.push_back((top.id, t));
            }
            for k in defer_back {
                self.timer_heap.push(k);
            }
        } else {
            let wall_now = rustudio_core::sim_clock::now();
            let mut due_ids = Vec::new();
            for (&id, t) in &self.timer_map {
                if t.scheduled_step < step
                    && (t.at <= now + 1e-9
                        || wall_now.saturating_duration_since(t.wall).as_secs_f64() >= t.at - t.started)
                {
                    due_ids.push(id);
                }
            }
            for id in due_ids {
                if let Some(t) = self.timer_map.remove(&id) {
                    self.ready.push_back((id, t));
                }
            }
        }
        // Periodically compact tombstoned heap entries if many timers were cancelled.
        if self.timer_heap.len() > self.timer_map.len().saturating_mul(4).max(256) {
            self.timer_heap.clear();
            for (&id, t) in &self.timer_map {
                self.timer_heap.push(TimerHeapKey { at: t.at, id });
            }
        }
        self.ready
            .make_contiguous()
            .sort_by(|(_, a), (_, b)| b.legacy.cmp(&a.legacy).then_with(|| a.at.total_cmp(&b.at)));
    }

    fn pop_ready(&mut self, freed_slots_out: &mut Vec<i32>) -> Option<(u64, Timer)> {
        while let Some((id, t)) = self.ready.pop_front() {
            if t.legacy {
                self.legacy_count = self.legacy_count.saturating_sub(1);
            }
            if self.cancelled.remove(&id) {
                if let Some(slot) = t.thread.slot() {
                    self.free_slot(slot);
                    freed_slots_out.push(slot);
                }
                continue;
            }
            let key = t.thread.ptr_usize();
            if self.thread_states.get(&key).is_some_and(|(_, eid)| *eid == id) {
                self.thread_states.remove(&key);
            }
            return Some((id, t));
        }
        None
    }

    fn push_back_timer(&mut self, id: u64, t: Timer) {
        let at = t.at;
        if t.legacy {
            self.legacy_count += 1;
        } else if t.child_wait.is_none() {
            let st = if t.args.is_some() { "delayed" } else { "waiting" };
            self.thread_states.insert(t.thread.ptr_usize(), (st, id));
        }
        self.timer_map.insert(id, t);
        self.timer_heap.push(TimerHeapKey { at, id });
    }

    fn drain_deferred(&mut self, freed_slots_out: &mut Vec<i32>) -> Vec<(SchedThread, Vec<Value>)> {
        if self.deferred.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(self.deferred.len());
        while let Some((id, th, args)) = self.deferred.pop_front() {
            if self.cancelled.remove(&id) {
                if let Some(slot) = th.slot() {
                    self.free_slot(slot);
                    freed_slots_out.push(slot);
                }
                continue;
            }
            let key = th.ptr_usize();
            if self.thread_states.get(&key).is_some_and(|(_, eid)| *eid == id) {
                self.thread_states.remove(&key);
            }
            out.push((th, args));
        }
        out
    }

    fn reset_walls(&mut self, now: Instant) {
        for t in self.timer_map.values_mut() {
            t.wall = now;
        }
    }

    fn timer_count(&self) -> usize {
        self.timer_map.len()
    }

    fn child_wait_timer_count(&self) -> usize {
        self.timer_map.values().filter(|t| t.child_wait.is_some()).count()
    }
}

#[derive(Clone)]
struct Conn {
    id: u64,
    func: Function,
    /// Cached `script` of `func`'s environment (for zero-lookup pooled handler dispatch).
    f_script: Option<Ref>,
    owner: Option<Ref>,
    once: bool,
    /// The connecting thread's identity: handlers run at it (security.rs).
    ident: u8,
    /// The connecting thread's Roblox-visible `getfenv(0)` environment
    /// (globals_parity.rs): handlers inherit it even when `func` is a wrapper
    /// closure from another module (e.g. Roact's `SingleEventManager`).
    env: Option<Table>,
    /// Connected with ConnectParallel: in an Actor's VM the handler starts
    /// in the parallel phase.
    parallel: bool,
}

/// Maximum pre-connect invocations buffered per `(RemoteEvent, event)` before
/// dropping and warning once (matches Roblox's RemoteEvent invocation queue).
const REMOTE_QUEUE_LIMIT: usize = 256;

fn is_remote_event_signal(name: &str) -> bool {
    matches!(name, "OnClientEvent" | "OnServerEvent")
}

/// Signal names that end in a string a script picks: GetAttributeChangedSignal
/// (and SetAttribute's fire of it), GetMarkerReachedSignal and
/// GetAssetFetchStatusChangedSignal. The process-wide ustr table frees
/// nothing, so interning these, as the other signal names are, kept every
/// such name a script ever set or listened to for the life of the process
/// (#147). They key the signal tables by a slot name from `DynSigNames`
/// instead.
fn is_dyn_sig_name(name: &str) -> bool {
    const ASSET: &str = "AssetFetchStatusChanged";
    name.starts_with("AttributeChanged:")
        || name.starts_with("MarkerReached:")
        || (name.len() > ASSET.len() && name.ends_with(ASSET))
}

/// What a slot name starts with (no event name does).
const DYN_SIG_MARK: char = '\u{1}';

/// The slot names (`DYN_SIG_MARK` and a number, interned) the signal
/// tables key `is_dyn_sig_name` signals by. A slot goes back to the free
/// list once no connection or waiter is on it and no signal object holds it
/// (`sweep_dyn_sig_names`), so the slots interned stay as many as the most
/// such names in use at once. A queued fire or an `RBXScriptConnection` of
/// a reused slot reaches nothing of the new name's: connection ids only grow
/// and a fire reaches the connections and waiters made before it.
#[derive(Default)]
pub struct DynSigNames {
    by_text: rustc_hash::FxHashMap<Box<str>, rbx_dom_weak::Ustr>,
    text_of: rustc_hash::FxHashMap<rbx_dom_weak::Ustr, Box<str>>,
    free: Vec<rbx_dom_weak::Ustr>,
    slots: u32,
    /// `by_text` length that starts the next sweep.
    sweep_at: usize,
}

impl DynSigNames {
    const MIN_SWEEP: usize = 256;

    fn get(&self, name: &str) -> Option<rbx_dom_weak::Ustr> {
        self.by_text.get(name).copied()
    }

    fn insert(&mut self, name: &str) -> rbx_dom_weak::Ustr {
        if let Some(&u) = self.by_text.get(name) {
            return u;
        }
        let u = self.free.pop().unwrap_or_else(|| {
            self.slots += 1;
            ustr(&format!("{DYN_SIG_MARK}{}", self.slots))
        });
        self.by_text.insert(name.into(), u);
        self.text_of.insert(u, name.into());
        u
    }

    /// The signal name a key's name stands for.
    pub fn text<'a>(&'a self, name: &'a rbx_dom_weak::Ustr) -> &'a str {
        self.text_of.get(name).map_or(name.as_str(), |t| t)
    }

    fn postpone_sweep(&mut self) {
        self.sweep_at = self.by_text.len() * 2;
    }

    fn needs_sweep(&self) -> bool {
        self.by_text.len() >= self.sweep_at.max(Self::MIN_SWEEP)
    }

    /// Frees the slots not in `live`; returns them.
    fn release_unused(&mut self, live: &rustc_hash::FxHashSet<rbx_dom_weak::Ustr>) -> rustc_hash::FxHashSet<rbx_dom_weak::Ustr> {
        let freed: rustc_hash::FxHashSet<_> = self.text_of.keys().filter(|u| !live.contains(u)).copied().collect();
        for u in &freed {
            if let Some(t) = self.text_of.remove(u) {
                self.by_text.remove(&t);
            }
            self.free.push(*u);
        }
        self.sweep_at = self.by_text.len() * 2;
        freed
    }
}

/// The key name for signal `name` on a new signal object, connection or
/// waiter: interned, or a `DynSigNames` slot for a script-picked name.
fn sig_key_name(lua: &Lua, name: &str) -> rbx_dom_weak::Ustr {
    if !is_dyn_sig_name(name) {
        return ustr(name);
    }
    if lua.app_data_ref::<World>().is_some_and(|w| w.dyn_sigs.needs_sweep()) {
        sweep_dyn_sig_names(lua);
    }
    match lua.app_data_mut::<World>() {
        Some(mut w) => w.dyn_sigs.insert(name),
        None => ustr(name),
    }
}

/// The signal name `name` (a key's) stands for.
pub(crate) fn sig_text(lua: &Lua, name: &str) -> String {
    if !name.starts_with(DYN_SIG_MARK) {
        return name.to_owned();
    }
    let full = rbx_dom_weak::Ustr::from_existing(name).and_then(|u| {
        let w = lua.try_app_data_ref::<World>().ok().flatten()?;
        Some(w.dyn_sigs.text(&u).to_owned())
    });
    full.unwrap_or_else(|| name.to_owned())
}

/// Registry key of the weak-keyed set of signal objects holding a slot.
const DYN_SIG_OBJECTS: &str = "rs_dyn_sig_objects";

/// Returns to `DynSigNames`' free list the slots no connection, waiter or
/// live signal object uses, dropping their emptied keys from the signal
/// tables and `:Once` bookkeeping.
fn sweep_dyn_sig_names(lua: &Lua) {
    let mut live: rustc_hash::FxHashSet<rbx_dom_weak::Ustr> = Default::default();
    if let Ok(objects) = lua.named_registry_value::<Table>(DYN_SIG_OBJECTS) {
        for (sig, _) in objects.pairs::<AnyUserData, Value>().flatten() {
            if let Ok(sig) = sig.borrow::<LInstSignal>() {
                live.insert(sig.name);
            }
        }
    }
    let Ok(mut s) = signals(lua) else { return };
    let Ok(mut w) = world(lua) else { return };
    // The side's slots are shared by its Actors' VMs, whose connections
    // this VM can't see: none is freed then.
    if w.has_actors {
        w.dyn_sigs.postpone_sweep();
        return;
    }
    let is_slot = |u: &rbx_dom_weak::Ustr| u.as_str().starts_with(DYN_SIG_MARK);
    live.extend(s.conns.iter().filter(|(k, v)| is_slot(&k.1) && !v.is_empty()).map(|(k, _)| k.1));
    live.extend(s.waiters.iter().filter(|(k, v)| is_slot(&k.1) && !v.is_empty()).map(|(k, _)| k.1));
    let freed = w.dyn_sigs.release_unused(&live);
    if freed.is_empty() {
        return;
    }
    s.conns.retain(|k, _| !freed.contains(&k.1));
    s.waiters.retain(|k, _| !freed.contains(&k.1));
    s.conn_names.retain(|_, names| {
        names.retain(|n| !freed.contains(n));
        !names.is_empty()
    });
    for keys in s.script_connections.values_mut() {
        keys.retain(|k, _| !freed.contains(&k.1));
    }
    w.has_once.retain(|k| !freed.contains(&k.1));
    w.once_fired.retain(|k, _| !freed.contains(&k.1));
}

#[derive(Default)]
struct Signals {
    // (Fx hashing + Arc CoW: every fire clones only an Arc instead of N Function handles.)
    conns: rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), std::sync::Arc<Vec<Conn>>>,
    waiters: rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), Vec<(u64, Thread)>>,
    /// O(1) reverse map from waiting thread pointer to its signal key (for O(1) `task.cancel`).
    waiter_threads: rustc_hash::FxHashMap<usize, (Ref, rbx_dom_weak::Ustr)>,
    next_id: u64,
    /// Monotonic counter bumped on every disconnect so multi-handler `deliver` skips O(N) live checks
    /// with a single atomic load (zero AppData borrow inside handler loops).
    disconnect_gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Destroy disconnects these handlers from future fires. A queued
    /// AncestryChanged can still deliver through the last pre-Destroy sequence.
    destroyed_ancestry: rustc_hash::FxHashMap<Ref, (u64, Vec<Conn>)>,
    /// can look up handlers without walking the other instances' signals.
    conn_names: rustc_hash::FxHashMap<Ref, Vec<rbx_dom_weak::Ustr>>,
    /// Active and queued AncestryChanged handlers by their callback's script.
    /// Destroy can stop a script without inspecting other scripts' callbacks.
    script_connections: rustc_hash::FxHashMap<Ref, rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), usize>>,
    /// Pre-connect invocations queued for reliable `RemoteEvent`s while no
    /// listener or waiter is attached to `OnClientEvent` / `OnServerEvent`.
    remote_queue: rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), VecDeque<Vec<Value>>>,
    remote_queue_warned: rustc_hash::FxHashSet<(Ref, rbx_dom_weak::Ustr)>,
}
impl Signals {
    fn note_name(&mut self, r: Ref, name: rbx_dom_weak::Ustr) {
        let names = self.conn_names.entry(r).or_default();
        if !names.contains(&name) {
            names.push(name);
        }
    }

    fn note_connection(&mut self, key: &(Ref, rbx_dom_weak::Ustr), owner: Option<Ref>) {
        if let Some(owner) = owner {
            let keys = self.script_connections.entry(owner).or_default();
            *keys.entry(*key).or_default() += 1;
        }
    }

    fn forget_connection(&mut self, key: &(Ref, rbx_dom_weak::Ustr), owner: Option<Ref>) {
        let Some(owner) = owner else { return };
        if let Some(keys) = self.script_connections.get_mut(&owner) {
            if let Some(count) = keys.get_mut(key) {
                *count -= 1;
                if *count == 0 {
                    keys.remove(key);
                }
            }
            // Keep empty inner map to avoid repeated FxHashMap alloc/free churn on Connect/Disconnect loops.
        }
    }

    /// O(log N) removal of a single connection by monotonic `id` (zero heap allocation).
    fn remove_conn_by_id(&mut self, key: &(Ref, rbx_dom_weak::Ustr), id: u64) -> bool {
        let Some(arc) = self.conns.get_mut(key) else { return false };
        let Ok(idx) = arc.binary_search_by_key(&id, |c| c.id) else { return false };
        let list = std::sync::Arc::make_mut(arc);
        let owner = list.remove(idx).owner;
        self.disconnect_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let became_empty = list.is_empty();
        if owner.is_some() {
            self.forget_connection(key, owner);
        }
        became_empty
    }

    fn remove_connections(&mut self, key: &(Ref, rbx_dom_weak::Ustr), retired: bool, mut remove: impl FnMut(&Conn) -> bool) -> bool {
        let list: &mut Vec<Conn> = if retired {
            let Some((_, list)) = self.destroyed_ancestry.get_mut(&key.0) else { return false };
            list
        } else {
            let Some(arc) = self.conns.get_mut(key) else { return false };
            if !arc.iter().any(&mut remove) {
                return false;
            }
            std::sync::Arc::make_mut(arc)
        };
        let before = list.len();
        let mut owners = Vec::new();
        list.retain(|conn| {
            if !remove(conn) {
                return true;
            }
            if let Some(owner) = conn.owner {
                owners.push(owner);
            }
            false
        });
        if list.len() != before {
            self.disconnect_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let became_empty = before != 0 && list.is_empty();
        for owner in owners {
            self.forget_connection(key, Some(owner));
        }
        became_empty
    }
    fn has_listener(&self, r: Ref) -> bool {
        self.conn_names.get(&r).is_some_and(|names| {
            names.iter().any(|&name| {
                let key = (r, name);
                self.conns.get(&key).is_some_and(|v| !v.is_empty())
                    || self.waiters.get(&key).is_some_and(|v| !v.is_empty())
            })
        })
    }

    /// Whether `cur` has any active ancestry listener (`DescendantAdded`/`DescendantRemoving`,
    /// plus `ChildAdded`/`ChildRemoved` when `direct` is true) in `conns` or `waiters`.
    #[inline]
    pub(crate) fn has_ancestry_listeners(&self, cur: Ref, direct: bool) -> bool {
        let k_da = rustudio_core::ukey!("DescendantAdded");
        let k_dr = rustudio_core::ukey!("DescendantRemoving");
        if self.conns.get(&(cur, k_da)).is_some_and(|v| !v.is_empty())
            || self.conns.get(&(cur, k_dr)).is_some_and(|v| !v.is_empty())
        {
            return true;
        }
        if direct {
            let k_ca = rustudio_core::ukey!("ChildAdded");
            let k_cr = rustudio_core::ukey!("ChildRemoved");
            if self.conns.get(&(cur, k_ca)).is_some_and(|v| !v.is_empty())
                || self.conns.get(&(cur, k_cr)).is_some_and(|v| !v.is_empty())
            {
                return true;
            }
        }
        if !self.waiters.is_empty() {
            if self.waiters.get(&(cur, k_da)).is_some_and(|v| !v.is_empty())
                || self.waiters.get(&(cur, k_dr)).is_some_and(|v| !v.is_empty())
            {
                return true;
            }
            if direct {
                let k_ca = rustudio_core::ukey!("ChildAdded");
                let k_cr = rustudio_core::ukey!("ChildRemoved");
                if self.waiters.get(&(cur, k_ca)).is_some_and(|v| !v.is_empty())
                    || self.waiters.get(&(cur, k_cr)).is_some_and(|v| !v.is_empty())
                {
                    return true;
                }
            }
        }
        false
    }
}

/// After a connection or waiter on `r` went away: with none left, `r` is
/// no longer listened to, so its writes take the quiet path and its fires
/// queue nothing (`fire_at_seq`), as before anything connected. (It stayed
/// listened to until Destroy: a GUI object React-lua once connected
/// Changed on paid the full write path, ~4.6x a quiet one, for good.)
/// Its `:Once` fire cutoffs go too: no connection is left to read them.
fn prune_listener(lua: &Lua, r: Ref) {
    let Ok(mut w) = world(lua) else { return };
    let Ok(s) = signals(lua) else { return };
    if s.has_listener(r) {
        return;
    }
    if !w.has_once.is_empty() {
        if let Some(names) = s.conn_names.get(&r) {
            for &name in names {
                if w.has_once.remove(&(r, name)) {
                    w.once_fired.remove(&(r, name));
                }
            }
        }
    }
    if w.listening.contains(&r) && !s.destroyed_ancestry.contains_key(&r) {
        w.listening.remove(&r);
        w.forget_layout_listener(r);
    }
}


#[derive(Default)]
pub struct Cache {
    /// Instance → its slot in `weak`. The userdata lives in `weak`, a Lua
    /// table with weak values, so an instance's Lua value is collected once
    /// no script can reach it (a strong map here kept every instance ever
    /// touched alive: the power-up weapon's tracers grew RSS without bound).
    slots: rustc_hash::FxHashMap<Ref, i64>,
    next_slot: i64,
    weak: Option<Table>,
    /// Instances given a new Lua value since the last `collect`.
    fresh: Vec<Ref>,
    /// `slot` → per-instance weak-valued table (`event_name -> data`).
    sigs: Option<Table>,
    /// Shared `{ __mode = "vs" }` metatable for per-instance signal tables.
    sig_mt: Option<Table>,
    /// The prelude's Signal methods (every event object's).
    sig_methods: Option<Table>,
    /// bridge caches them: `Part.IsA == game.IsA`.
    methods: HashMap<(&'static str, &'static str), Function>,
    /// Rust methods that run as Lua instead (media's *Async ones yield a
    /// frame after answering): name → the Lua function, called with self.
    pub overrides: HashMap<&'static str, Function>,
    /// Instance callback writes (OnInvoke, OnServerInvoke, OnClientInvoke),
    /// paired with the thread identity and owning script that assigned them
    /// (so a CoreScript callback like TextChannel.OnIncomingMessage runs with
    /// Core capabilities even when triggered by a game script's SendAsync, and
    /// callbacks inherit their registrant's owning script).
    callbacks: HashMap<(Ref, String), (Function, u8, Option<Ref>)>,
}

struct Budget {
    start: Option<Instant>,
    /// Once a resume times out, every later interrupt edge of it errors
    /// too, so a `pcall` loop can't catch the timeout and keep spinning.
    timed_out: bool,
}

/// Runs blocking work (a download a Roblox call would yield for, e.g.
/// InsertService:LoadAsset) outside the running script's timeout budget.
pub(crate) fn outside_budget<T>(lua: &Lua, f: impl FnOnce() -> T) -> T {
    let t0 = Instant::now();
    let r = f();
    if let Some(mut b) = lua.app_data_mut::<Budget>() {
        if let Some(start) = b.start.as_mut() {
            *start += t0.elapsed();
        }
    }
    r
}

pub struct Runtime {
    pub lua: Lua,
    shared: Table,
    /// This VM's lua_Callbacks (the watchdog arms its interrupt).
    callbacks: usize,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        interrupt_watchdog::unregister(self.callbacks);
        crate::script_profiler::detach(self.callbacks);
    }
}

/// Luau calls the interrupt callback at every call and loop edge while one is
/// set. The timeout check needs it only now and then, so the callback stays
/// unset and a watchdog thread sets it every WATCHDOG_MS; the callback unsets
/// itself when it runs. (Before, mlua's interrupt wrapper ran on every edge:
/// a large share of tight Luau loops.) Luau supports setting it from another
/// thread; Roblox arms its script timeout the same way.
mod interrupt_watchdog {
    use std::sync::Mutex;
    use mlua::ffi;
    type Proc = unsafe extern "C-unwind" fn(*mut ffi::lua_State, std::ffi::c_int);
    #[cfg(not(target_arch = "wasm32"))]
    const WATCHDOG_MS: u64 = 100;
    #[cfg(not(target_arch = "wasm32"))]
    static VMS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    #[cfg(not(target_arch = "wasm32"))]
    static STARTED: std::sync::Once = std::sync::Once::new();

    #[cfg(target_arch = "wasm32")]
    static WASM_PROC: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    #[cfg(target_arch = "wasm32")]
    thread_local! {
        static WASM_TICK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    #[cfg(target_arch = "wasm32")]
    unsafe extern "C-unwind" fn wasm_trampoline(state: *mut ffi::lua_State, gc: std::ffi::c_int) {
        let hit = WASM_TICK.with(|t| {
            let n = t.get().wrapping_add(1);
            t.set(n);
            (n & 65535) == 0
        });
        if !hit {
            return;
        }
        let p = WASM_PROC.load(std::sync::atomic::Ordering::Relaxed);
        if p != 0 {
            let proc: Proc = std::mem::transmute::<usize, Proc>(p);
            proc(state, gc);
        }
    }

    /// Takes the installed interrupt off `cb` and arms it periodically.
    pub fn register(cb: *mut ffi::lua_Callbacks) {
        #[cfg(target_arch = "wasm32")]
        {
            // Single-threaded wasm32 has no watchdog thread; replace mlua's
            // heavy Rust interrupt wrapper with a tiny C-ABI counter trampoline
            // so normal Luau loops don't pay callback_error_ext per backedge.
            let proc = unsafe { (*cb).interrupt };
            if let Some(proc) = proc {
                WASM_PROC.store(proc as usize, std::sync::atomic::Ordering::Relaxed);
                unsafe { (*cb).interrupt = Some(wasm_trampoline) };
            }
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
        let proc = unsafe { (*cb).interrupt.take() };
        let Some(proc) = proc else { return };
        VMS.lock().unwrap().push((cb as usize, proc as usize));
        STARTED.call_once(|| {
            std::thread::Builder::new()
                .name("lua-watchdog".into())
                .spawn(|| loop {
                    std::thread::sleep(std::time::Duration::from_millis(WATCHDOG_MS));
                    for &(cb, proc) in VMS.lock().unwrap().iter() {
                        let cb = cb as *mut ffi::lua_Callbacks;
                        // SAFETY: registered VMs are alive until unregister,
                        // which takes this lock first.
                        unsafe {
                            std::ptr::write_volatile(
                                &mut (*cb).interrupt,
                                Some(std::mem::transmute::<usize, Proc>(proc)),
                            )
                        };
                    }
                })
                .ok();
        });
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn disarm(cb: usize) {
        if cb != 0 {
            let cb = cb as *mut ffi::lua_Callbacks;
            unsafe { std::ptr::write_volatile(&mut (*cb).interrupt, None) };
        }
    }

    /// Arms `cb`'s interrupt now (a timed-out resume: every edge checks).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn rearm(cb: usize) {
        let vms = VMS.lock().unwrap();
        if let Some(&(c, proc)) = vms.iter().find(|e| e.0 == cb) {
            let c = c as *mut ffi::lua_Callbacks;
            // SAFETY: registered VMs are alive until unregister, which
            // takes this lock first.
            unsafe { std::ptr::write_volatile(&mut (*c).interrupt, Some(std::mem::transmute::<usize, Proc>(proc))) };
        }
    }

    pub fn unregister(cb: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        VMS.lock().unwrap().retain(|e| e.0 != cb);
        #[cfg(target_arch = "wasm32")]
        let _ = cb;
    }
}

// ------------------------------------------------------------- utilities

pub(crate) fn flush_immediate(lua: &Lua) {
    signal_timing::flush_immediate(lua);
}

pub(crate) fn fire_filtered(lua: &Lua, r: Ref, name: &str, args: &[Value], core_only: bool) {
    signal_timing::deliver_filtered(lua, r, name, args, core_only);
}

pub(crate) fn has_any_handler(lua: &Lua, r: Ref, names: &[&str]) -> bool {
    signal_timing::has_any_handler(lua, r, names)
}

/// Fixed-step runs (a World that is not `realtime`, i.e. RUSTUDIO_FIXED_DT Play):
/// a wall-clock epoch time (tick(), GetServerTimeNow) as a fixed epoch plus game
/// time, so scripts that read it behave the same on every run. None otherwise.
pub(crate) fn fixed_epoch_time(lua: &Lua) -> Option<f64> {
    const EPOCH: f64 = 1_767_225_600.0; // 2026-01-01 00:00 UTC
    let w = lua.app_data_ref::<World>()?;
    (!w.realtime && fixed_dt_env()).then(|| EPOCH + w.time)
}

/// RUSTUDIO_FIXED_DT is set (test runs).
fn fixed_dt_env() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_FIXED_DT").is_some_and(|v| !v.is_empty()))
}

pub fn world(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, World>> {
    lua.app_data_mut::<World>()
        .ok_or_else(|| rt_err("the play session has ended"))
}

fn cache(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Cache>> {
    lua.app_data_mut::<Cache>()
        .ok_or_else(|| rt_err("runtime cache missing"))
}

fn sched(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Sched>> {
    lua.app_data_mut::<Sched>()
        .ok_or_else(|| rt_err("scheduler missing"))
}

fn signals(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Signals>> {
    lua.app_data_mut::<Signals>()
        .ok_or_else(|| rt_err("signals missing"))
}

impl World {
    pub fn new(doc: Document, mode: RunMode) -> Self {
        let signal_mode = signal_timing::SignalMode::of(&doc);
        let authority = rustudio_core::authority::effective(&doc);
        let mut w = Self::with_document(Some(doc), mode, signal_mode);
        w.authority = authority;
        w
    }

    fn with_document(doc: Option<Document>, mode: RunMode, signal_mode: signal_timing::SignalMode) -> Self {
        World {
            actor_owner: None,
            read_view: None,
            has_actors: false,
            actor_listeners: Default::default(),
            actor_events: Vec::new(),
            actor_messages: Vec::new(),
            actor_stops: Vec::new(),
            actor_disconnects: Vec::new(),
            signal_mode,
            authority: Default::default(),
            sim: SimState::default(),
            camera_states: HashMap::new(),
            predicted: Default::default(),
            stitch: Default::default(),
            doc,
            shutdown_requested: false,
            mode,
            side: Side::Server,
            has_peer: false,
            rep: Vec::new(),
            stream_requests: Vec::new(),
            persistent_players: HashMap::new(),
            outbox: Vec::new(),
            unreliable_rate: remote_xfer::UnreliableRateTracker::default(),
            time: 0.0,
            realtime: false,
            network_ping: 0.0,
            events: Vec::new(),
            now: Vec::new(),
            defer_depth: 0,
            conn_seq: 0,
            structure_changed: false,
            destroyed: HashSet::new(),
            output: Vec::new(),
            velocities: Default::default(),
            velocity_requests: Vec::new(),
            died: Vec::new(),
            load_character: Vec::new(),
            kicks: Vec::new(),
            close_callbacks: Vec::new(),
            closing: false,
            close_threads: Vec::new(),
            keys_down: HashSet::new(),
            core_gui_off: HashSet::new(),
            topbar_off: false,
            topbar_inset: None,
            humanoid_states: HashMap::new(),
            states_disabled: HashMap::new(),
            groups: rustudio_core::collision_groups::shared(),
            avatar: None,
            desc_rig: HashMap::new(),
            server_humanoids: Default::default(),
            listening: Default::default(),
            has_once: Default::default(),
            once_fired: Default::default(),
            dyn_sigs: Default::default(),
            touch_refs: Default::default(),
            touch_rev: 0,
            item_changed: false,
            class_watches: Vec::new(),
            abs_seen: HashMap::new(),
            scroll_seen: HashMap::new(),
            text_seen: HashMap::new(),
            viewport_seen: None,
            device_seen: None,
            pivot_cache: std::cell::Cell::new((Ref::none(), u64::MAX, Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY })),
            abs_fast_cache: None,
            pad_seen: None,
            orientation_due: false,
            kbm_seen: None,
            kbm_quiet: false,
            layout_gen_seen: 0,
            gui_listening: Default::default(),
            scroll_listening: Default::default(),
            text_listening: Default::default(),
            layout_listening: Default::default(),
            listen_new: Default::default(),
            abs_laid: Default::default(),
            layout_content: Default::default(),
            abs_scan: 0,
            abs_dirty: Default::default(),
            abs_all: true,
            layout_dirty: Default::default(),
            styled_layout_marks: Vec::new(),
            read_layout: Default::default(),
            abs_memo: Default::default(),
            abs_memo_key: None,
            abs_stamps: Default::default(),
            abs_clock: 0,
            abs_epoch: 0,
            abs_epoch_key: (u64::MAX, u64::MAX),
            abs_holders: Default::default(),
            text_memo: Default::default(),
            orphans_seen: 0,
            gc_busy: true,
            gc_cut: false,
            gc_queue: Vec::new(),
            prop_ref_edges: HashMap::new(),
            prop_ref_counts: HashMap::new(),
            vf_cameras: HashMap::new(),
            core_scripts: Default::default(),
            core_scripts_tagged: false,
            step_physics: HashMap::new(),
            requests: Default::default(),
            input: Default::default(),
            started: HashSet::new(),
            orphans: HashSet::new(),
            freed: 0,
            to_start: Vec::new(),
            hold_character_scripts: false,
            held: Vec::new(),
            terrain_edit: None,
            raw_names: rustc_hash::FxHashMap::default(),
        }
    }

    pub fn d(&self) -> &Document {
        self.doc.as_ref().or(self.read_view.as_deref())
            .expect("play document present while Lua runs")
    }

    pub fn dm(&mut self) -> &mut Document {
        // Some public reads maintain a mutable, per-Document derived cache.
        // They never receive mutable access to the borrowed live DataModel.
        if self.doc.is_none() {
            if let Some(view) = &self.read_view {
                let mut mirror = rbx_dom_weak::with_scratch_refs(|| Document::from_play_dom(view.dom.clone(), view.title.clone()));
                mirror.path.clone_from(&view.path);
                mirror.cloud.clone_from(&view.cloud);
                self.doc = Some(mirror);
            }
        }
        self.doc
            .as_mut()
            .expect("play document present while Lua runs")
    }

    fn vm_marks(&mut self, reader: doc::Reader, pos: &mut Option<u64>) -> doc::Marks {
        if self.actor_owner.is_none() { return self.dm().marks_for(reader); }
        let d = self.d();
        let prev = pos.replace(d.journal_end());
        prev.and_then(|p| d.marks_since(p)).map_or(doc::Marks::All, |m| doc::Marks::Some(m.to_vec()))
    }

    pub fn topbar_inset(&self, width: f32) -> LRect {
        if self.mode == RunMode::Edit {
            return LRect { min: glam::Vec2::ZERO, max: glam::Vec2::ZERO };
        }
        self.topbar_inset.unwrap_or_else(|| {
            let chat = self.side != Side::Client || !self.core_gui_off.contains("Chat");
            crate::gui::fallback_topbar_inset(width, chat)
        })
    }

    /// Notes a server change for replication (clients don't replicate back).
    pub fn record(&mut self, op: RepOp) {
        if self.side == Side::Server && self.has_peer {
            self.rep.push(op);
        }
    }

    /// A connection or waiter on `r`'s event `name`: a touch event marks `r` as
    /// wanting its overlaps tested (`touch_refs`).
    /// Records that this VM listens to `(r, name)` (connections up to
    /// `seq`), so a fire in another VM of the side reaches it
    /// (actor_scheduler::multicast). Only kept once the side has Actors:
    /// `actor_scheduler::start` records the side VM's earlier listeners.
    #[inline]
    pub(crate) fn note_actor_listener(&mut self, r: Ref, name: &str, seq: u64) {
        if self.has_actors || self.actor_owner.is_some() {
            actor_scheduler::listen(self, r, name, seq);
        }
    }

    pub fn note_touch_interest(&mut self, r: Ref, name: &str) {
        // FlagStand.FlagCaptured comes from the stand's touches (world_misc.rs).
        if (TOUCH_EVENTS.contains(&name) || name == "FlagCaptured") && self.touch_refs.insert(r) {
            self.touch_rev += 1;
        }
    }

    fn note_listener(&mut self, r: Ref, seed_box: bool) {
        let first = self.listening.insert(r);
        if !self.destroyed.is_empty() && self.destroyed.contains(&r) {
            return;
        }
        if !self.gui_listening.is_empty() && self.gui_listening.contains(&r) {
            if seed_box {
                ext::seed_unlaid(self, r);
            }
            return;
        }
        if !self.layout_listening.is_empty() && self.layout_listening.contains(&r) {
            return;
        }
        let Some(class) = self.d().class_of(r) else { return };
        // Direct-mapped cache for GuiBase2d (1) / UIGridStyleLayout (2) / other (0),
        // avoiding two api::is_a HashMap walks on every BindableEvent/RunService/Part Connect.
        const SLOTS: usize = 64;
        thread_local! {
            static GUI_CLASS_CACHE: [std::cell::Cell<(usize, u8)>; SLOTS] =
                const { [const { std::cell::Cell::new((0, 0)) }; SLOTS] };
        }
        let cid = class.as_str().as_ptr() as usize;
        let slot = (cid >> 4) & (SLOTS - 1);
        let kind = GUI_CLASS_CACHE.with(|cache| {
            let (k, v) = cache[slot].get();
            if k == cid {
                return v;
            }
            let v = if doc::is_a(&class, "GuiBase2d") {
                1
            } else if doc::is_a(&class, "UIGridStyleLayout") {
                2
            } else {
                0
            };
            cache[slot].set((cid, v));
            v
        });
        if kind == 1 {
            self.gui_listening.insert(r);
            if class == "ScrollingFrame" {
                self.scroll_listening.insert(r);
            }
            if matches!(class.as_str(), "TextLabel" | "TextButton" | "TextBox") {
                self.text_listening.insert(r);
            }
            if first && seed_box {
                ext::seed_unlaid(self, r);
            }
            if self.side == Side::Client || self.mode == RunMode::Edit {
                self.listen_new.insert(r);
            }
        } else if kind == 2 {
            self.layout_listening.insert(r);
        }
    }

    /// Whether any registered `class_signals` watch matches `class` (cached per `Ustr`).
    #[inline]
    pub(crate) fn watches_class(&mut self, class: rbx_dom_weak::Ustr) -> bool {
        for (classes, cache) in self.class_watches.iter_mut() {
            let hit = *cache
                .entry(class)
                .or_insert_with(|| classes.iter().any(|c| doc::is_a(&class, c)));
            if hit {
                return true;
            }
        }
        false
    }

    fn forget_layout_listener(&mut self, r: Ref) {
        if !self.gui_listening.is_empty() {
            self.gui_listening.remove(&r);
        }
        if !self.scroll_listening.is_empty() {
            self.scroll_listening.remove(&r);
        }
        if !self.text_listening.is_empty() {
            self.text_listening.remove(&r);
        }
        if !self.text_seen.is_empty() {
            self.text_seen.remove(&r);
        }
        if !self.layout_listening.is_empty() {
            self.layout_listening.remove(&r);
        }
        if !self.layout_content.is_empty() {
            self.layout_content.remove(&r);
        }
        if !self.listen_new.is_empty() {
            self.listen_new.remove(&r);
        }
        if !self.abs_laid.is_empty() {
            self.abs_laid.remove(&r);
        }
    }

    pub fn conn_seq(&self) -> u64 {
        self.conn_seq
    }

    pub fn fire(&mut self, r: Ref, name: &str, args: Vec<Value>) {
        self.fire_at_seq(r, name, args, self.conn_seq);
    }

    /// Fires an event as of connection sequence `seq`: only connections made
    /// at or before `seq` receive it (used by deferred host signals such as
    /// `Selection.SelectionChanged`, where a script calling `Selection:Set({})`
    /// and then `Selection.SelectionChanged:Connect(...)` must not observe its
    /// own preceding `Set`).
    pub fn fire_at_seq(&mut self, r: Ref, name: &str, args: Vec<Value>, seq: u64) {
        rustudio_core::telemetry::fired(name);
        actor_scheduler::multicast(self, r, name, &args);
        if name == "Changed" || name.starts_with("Tag") {
            domains::services::on_fire(self, r, name, &args);
        }
        // Nobody connected to anything on this instance: nothing to queue.
        if !self.listening.contains(&r) {
            return;
        }
        let uname = if is_dyn_sig_name(name) {
            // Nothing connected to or waits on a name with no slot.
            match self.dyn_sigs.get(name) {
                Some(u) => u,
                None => return,
            }
        } else {
            ustr(name)
        };
        if !self.has_once.is_empty() && self.has_once.contains(&(r, uname)) {
            self.once_fired.insert((r, uname), seq);
        }
        if self.signal_mode.defers(name, &args) {
            self.events.push((r, uname, args, seq, self.defer_depth));
        } else {
            self.now.push((r, uname, args, seq));
        }
    }

    /// Queues a native frame hook right behind the frame event `after`, in
    /// the same queue (immediate or deferred) whether or not anything
    /// listens; `signal_timing` runs it at that point.
    pub fn queue_hook(&mut self, r: Ref, after: &str, hook: &str, dt: Value) {
        let uhook = ustr(hook);
        if self.signal_mode.defers(after, &[]) {
            self.events.push((r, uhook, vec![dt], self.conn_seq, self.defer_depth));
        } else {
            self.now.push((r, uhook, vec![dt], self.conn_seq));
        }
    }

    pub fn full_name(&self, r: Ref) -> String {
        let d = self.d();
        let root = d.dom.root_ref();
        let mut parts = Vec::new();
        let mut cur = r;
        while let Some(i) = d.dom.get_by_ref(cur) {
            if cur == root {
                break;
            }
            if !parts.is_empty() && matches!(i.class.as_str(), "GlobalSettings" | "UserSettings") {
                break;
            }
            parts.push(i.name.clone());
            cur = i.parent();
            if cur.is_none() {
                break;
            }
        }
        parts.reverse();
        parts.join(".")
    }

    #[inline]
    pub(crate) fn name_bytes<'a>(&'a self, r: Ref, fallback: &'a [u8]) -> &'a [u8] {
        if self.raw_names.is_empty() {
            fallback
        } else {
            self.raw_names.get(&r).map(|v| v.as_slice()).unwrap_or(fallback)
        }
    }

    pub(crate) fn full_name_bytes(&self, r: Ref) -> Vec<u8> {
        let d = self.d();
        let root = d.dom.root_ref();
        let mut parts: Vec<&[u8]> = Vec::new();
        let mut cur = r;
        while let Some(i) = d.dom.get_by_ref(cur) {
            if cur == root {
                break;
            }
            if !parts.is_empty() && matches!(i.class.as_str(), "GlobalSettings" | "UserSettings") {
                break;
            }
            parts.push(self.name_bytes(cur, i.name.as_bytes()));
            cur = i.parent();
            if cur.is_none() {
                break;
            }
        }
        parts.reverse();
        let mut out = Vec::new();
        for (idx, part) in parts.iter().enumerate() {
            if idx > 0 {
                out.push(b'.');
            }
            out.extend_from_slice(part);
        }
        out
    }
}

/// RUSTUDIO_MEMSTATS=1: a line of memory / instance / frame counters every
/// 5 s of Play on stderr (src/play.rs collect_garbage).
pub fn memstats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_MEMSTATS").is_some())
}

/// The Lua value for an instance (one userdata per instance, so `==` and
/// table keys work as in Roblox).
pub fn inst_value(lua: &Lua, r: Ref) -> mlua::Result<Value> {
    if r.is_none() {
        return Ok(Value::Nil);
    }
    if domains::assets_cloud::scene::access_blocked(lua,r){
        return Err(rt_err("The current thread cannot access 'RealtimeMedia' (lacking capability InternalTest)"));
    }
    let mut c = cache(lua)?;
    let slot = c.instance_slot(r);
    let Some(weak) = c.weak.as_ref() else {
        return new_inst_ud(lua, r).map(Value::UserData);
    };
    if let Value::UserData(u) = weak.raw_get::<Value>(slot)? {
        return Ok(Value::UserData(u));
    }
    let u = new_inst_ud(lua, r)?;
    weak.raw_set(slot, u.clone())?;
    // A new Lua value (Instance.new, Clone, or one Lua let go of before): the
    // collector looks at it if it's unparented then.
    c.fresh.push(r);
    Ok(Value::UserData(u))
}

/// Returns the denied target name when `r` requires `Plugin` capability to
/// access from an identity-2 game script (`CoreGui`, `CorePackages`, any
/// descendant of either, or an instance with `RobloxLocked = true`).
fn instance_access_denial(d: &Document, r: Ref) -> Option<&'static str> {
    thread_local! {
        static ROBLOX_LOCKED: rbx_dom_weak::Ustr = ustr("RobloxLocked");
    }
    let inst = d.dom.get_by_ref(r)?;
    if security::is_hidden_service_class(&inst.class) {
        return Some(if inst.class == "CoreGui" { "CoreGui" } else { "CorePackages" });
    }
    let locked_key = ROBLOX_LOCKED.with(|k| *k);
    if matches!(inst.properties.get(&locked_key), Some(Variant::Bool(true))) {
        return Some("Instance");
    }
    let root = d.dom.root_ref();
    let mut cur = inst.parent();
    let mut steps = 0usize;
    while cur.is_some() && cur != root && steps < 512 {
        let Some(p) = d.dom.get_by_ref(cur) else { break };
        if security::is_hidden_service_class(&p.class) {
            return Some("Instance");
        }
        cur = p.parent();
        steps += 1;
    }
    None
}

/// Checks whether the current Lua thread may access instance `r`.
/// Identity-2 game scripts cannot touch `CoreGui`, `CorePackages`, their
/// descendants, or `RobloxLocked` instances even when they obtain a reference
/// (for example through an `ObjectValue`).
pub(crate) fn check_instance_access(lua: &Lua, r: Ref) -> mlua::Result<()> {
    if !security::hides_core_services(lua) {
        return Ok(());
    }
    let w = world(lua)?;
    if let Some(target) = instance_access_denial(w.d(), r) {
        return Err(rt_err(format!(
            "The current thread cannot access '{target}' (lacking capability Plugin)"
        )));
    }
    Ok(())
}

/// Clears the cached inline class on already-interned userdata for `refs` so
/// fast paths fall through to `check_instance_access` without breaking Lua
/// userdata identity (`==` / table keys).
fn mark_ud_protected(lua: &Lua, refs: &[Ref]) {
    let slots_and_weak = {
        let Ok(c) = cache(lua) else { return };
        let Some(weak) = c.weak.as_ref() else { return };
        let mut slots = Vec::new();
        for &r in refs {
            if let Some(&slot) = c.slots.get(&r) {
                slots.push((r, slot));
            }
        }
        if slots.is_empty() {
            return;
        }
        (weak.clone(), slots)
    };
    let (weak, slots) = slots_and_weak;
    let _ = unsafe {
        lua.exec_raw::<()>(weak, |l| {
            use mlua::ffi;
            for (r, slot) in slots {
                if ffi::lua_checkstack(l, 1) == 0 {
                    break;
                }
                ffi::lua_rawgeti(l, -1, slot as _);
                let p = ffi::lua_touserdatatagged(l, -1, crate::ltypes::INST_TAG) as *mut LInst;
                if !p.is_null() {
                    std::ptr::write_unaligned(p, LInst(r, rbx_dom_weak::Ustr::default()));
                } else {
                    let p = ffi::lua_touserdatatagged(l, -1, crate::ltypes::OBJ_TAG) as *mut LObj;
                    if !p.is_null() {
                        std::ptr::write_unaligned(p, LObj(r, rbx_dom_weak::Ustr::default()));
                    }
                }
                ffi::lua_pop(l, 1);
            }
        })
    };
}

/// An Instance's userdata, or an `LObj` for engine objects that aren't
/// Instances (Logger, EditableImage, EditableMesh…: Studio's typeof says
/// "Object" for them). Protected instances store an empty inline class so
/// hot paths stay branch-free for normal instances while routing protected
/// ones through `check_instance_access`.
fn new_inst_ud(lua: &Lua, r: Ref) -> mlua::Result<AnyUserData> {
    let (class, protected) = class_for_ud(lua, r);
    let inline = if protected { rbx_dom_weak::Ustr::default() } else { class };
    if !class.is_empty() && !is_instance_class(class) {
        lua.create_userdata(LObj(r, inline))
    } else {
        lua.create_userdata(LInst(r, inline))
    }
}

fn class_for_ud(lua: &Lua, r: Ref) -> (rbx_dom_weak::Ustr, bool) {
    lua.app_data_ref::<World>()
        .and_then(|w| {
            let d = w.doc.as_ref()?;
            let class = d.class_any(r).unwrap_or_default();
            let protected = instance_access_denial(d, r).is_some();
            Some((class, protected))
        })
        .unwrap_or_default()
}

impl Cache {
    fn instance_slot(&mut self, r: Ref) -> i64 {
        *self.slots.entry(r).or_insert_with(|| {
            self.next_slot += 1;
            self.next_slot
        })
    }
}

/// Whether Studio's API has `class` under Instance (unknown classes are).
fn is_instance_class(class: rbx_dom_weak::Ustr) -> bool {
    const SLOTS: usize = 64;
    thread_local! {
        static RECENT: [std::cell::Cell<(usize, bool)>; SLOTS] = const { [const { std::cell::Cell::new((0, true)) }; SLOTS] };
        static CACHE: std::cell::RefCell<rustc_hash::FxHashMap<rbx_dom_weak::Ustr, bool>> = Default::default();
    }
    let cid = class.as_str().as_ptr() as usize;
    let slot = (cid >> 4) & (SLOTS - 1);
    if let Some(hit) = RECENT.with(|r| {
        let (k, v) = r[slot].get();
        (k == cid).then_some(v)
    }) {
        return hit;
    }
    let res = CACHE.with(|c| {
        *c.borrow_mut().entry(class).or_insert_with(|| {
            let name = class.as_str();
            match rustudio_core::api::get() {
                Some(api) if api.classes.contains_key(name) => api.is_a(name, "Instance"),
                _ => true,
            }
        })
    });
    RECENT.with(|r| r[slot].set((cid, res)));
    res
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LInst(pub Ref, pub rbx_dom_weak::Ustr);

/// A non-Instance engine object: an `LInst` in all but its typeof.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LObj(pub Ref, pub rbx_dom_weak::Ustr);

const _: () = assert!(std::mem::offset_of!(LInst, 1) == std::mem::offset_of!(LObj, 1));

impl FromLua for LInst {
    fn from_lua(v: Value, _: &Lua) -> mlua::Result<Self> {
        opt_inst_class(&v)
            .map(|(r, c)| LInst(r, c))
            .ok_or_else(|| rt_err(format!("Instance expected, got {}", v.type_name())))
    }

    unsafe fn from_stack(idx: std::ffi::c_int, lua: &mlua::state::RawLua) -> mlua::Result<Self> {
        unsafe {
            let l = lua.state();
            let p = mlua::ffi::lua_touserdatatagged(l, idx, crate::ltypes::INST_TAG) as *const LInst;
            if !p.is_null() {
                return Ok(p.read_unaligned());
            }
            let p = mlua::ffi::lua_touserdatatagged(l, idx, crate::ltypes::OBJ_TAG) as *const LObj;
            if !p.is_null() {
                let o = p.read_unaligned();
                return Ok(LInst(o.0, o.1));
            }
            Self::from_lua(lua.rs_stack_value(idx)?, lua.rs_lua())
        }
    }
}

fn opt_inst_class(v: &Value) -> Option<(Ref, rbx_dom_weak::Ustr)> {
    match v {
        Value::UserData(u) => match u.borrow::<LInst>() {
            Ok(r) => Some((r.0, r.1)),
            Err(_) => u.borrow::<LObj>().ok().map(|r| (r.0, r.1)),
        },
        _ => None,
    }
}

pub fn opt_inst(v: &Value) -> Option<Ref> {
    opt_inst_class(v).map(|(r, _)| r)
}

pub fn opt_ud<T: Clone + 'static>(v: &Value) -> Option<T> {
    if let Some(x) = crate::ltypes::vec_any::<T>(v) {
        return Some(x);
    }
    match v {
        Value::UserData(u) => u.borrow::<T>().ok().map(|r| (*r).clone()),
        _ => None,
    }
}

macro_rules! inst_userdata {
    ($ty:ty, $type_name:literal, $tag:expr) => {
impl UserData for $ty {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some($tag)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", $type_name);
        // The bridge's C functions (crates/rustudio-engine/src/cmeta.rs, RE-BRIDGE.md): unnamed,
        // shared by every Instance; the metatable is locked (lock_bridge).
        f.add_meta_field_with("__namecall", |lua| {
            lua.named_registry_value::<Function>("rs_inst_namecall")
        });
        f.add_meta_field_with("__index", |lua| {
            lua.named_registry_value::<Function>("rs_inst_index")
        });
        f.add_meta_field_with("__newindex", |lua| {
            lua.named_registry_value::<Function>("rs_inst_newindex")
        });
    }

    // No __eq [verified: matches Roblox: an Instance's metatable has
    // __index, __newindex, __namecall, __tostring and no __eq]. Each
    // instance has one Lua value (`inst_value` interns it), so `==` and
    // table.find compare identities in the VM; an __eq made every
    // comparison of two different instances a call into Rust.
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_function(MetaMethod::ToString, |lua, this: LInst| {
            if this.1.is_empty() {
                check_instance_access(lua, this.0)?;
            }
            Ok(world(lua)?
                .d()
                .dom
                .get_by_ref(this.0)
                .map(|i| i.name.clone())
                .unwrap_or_default())
        });
    }
}
    };
}
inst_userdata!(LInst, "Instance", crate::ltypes::INST_TAG);
inst_userdata!(LObj, "Object", crate::ltypes::OBJ_TAG);
/// An `RBXScriptConnection`.
#[derive(Debug, Clone, Copy)]
struct LConn {
    key: (Ref, rbx_dom_weak::Ustr),
    id: u64,
}

impl UserData for LConn {
    fn inline_tag() -> Option<std::ffi::c_int> {
        Some(crate::ltypes::CONN_TAG)
    }
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "RBXScriptConnection");
        // C functions, as Studio's: self is checked first
        // on reads, the key first on writes.
        f.add_meta_field_with("__index", |lua| {
            crate::cmeta::cached(lua, "rs_conn_index", |lua| {
                let inner = lua.create_function(|lua, (this, key): (AnyUserData, String)| {
                    let key = key.split('\0').next().unwrap_or(&key);
                    let this = this.borrow::<LConn>()?.clone();
                    match key {
                        "Connected" | "connected" => {
                            let conn = signals(lua)?
                                .conns
                                .get(&this.key)
                                .and_then(|v| v.binary_search_by_key(&this.id, |c| c.id).ok().map(|i| v[i].once));
                            let alive = match conn {
                                None => false,
                                Some(false) => true,
                                Some(true) => {
                                    let cutoff = world(lua)
                                        .ok()
                                        .and_then(|w| w.once_fired.get(&this.key).copied())
                                        .unwrap_or(0);
                                    this.id > cutoff
                                }
                            };
                            Ok(Value::Boolean(alive))
                        }
                        // (`disconnect` is the deprecated spelling Animate
                        // still uses.) A new function each read, as Studio's.
                        "Disconnect" | "disconnect" => {
                            let check = crate::cmeta::cached(lua, "rs_conn_disconnect_check", |lua| {
                                lua.create_function(|lua, this: AnyUserData| {
                                    let this = this.borrow::<LConn>()?.clone();
                                    let empty = {
                                        let mut s = signals(lua)?;
                                        let mut e = s.remove_conn_by_id(&this.key, this.id);
                                        if this.key.1 == rustudio_core::ukey!("AncestryChanged") {
                                            e |= s.remove_connections(&this.key, true, |c| c.id == this.id);
                                        }
                                        e
                                    };
                                    if empty {
                                        prune_listener(lua, this.key.0);
                                    }
                                    Ok(true)
                                })
                            })?;
                            Ok(Value::Function(crate::cmeta::method(
                                lua,
                                key,
                                Some(check),
                                None,
                                Some("RBXScriptConnection"),
                            )?))
                        }
                        _ => Err(rt_err(format!("{key} is not a valid member of RBXScriptConnection"))),
                    }
                })?;
                crate::cmeta::wrap_meta(lua, inner, false, &CONN_INDEX)
            })
        });
        f.add_meta_field_with("__namecall", |lua| {
            crate::cmeta::cached(lua, "rs_conn_namecall", |lua| {
                let dispatch = lua.create_function(
                    |lua, (name_ptr, this): (mlua::LightUserData, AnyUserData)| {
                        let key = unsafe {
                            std::ffi::CStr::from_ptr(name_ptr.0 as *const std::ffi::c_char)
                                .to_string_lossy()
                        };
                        let key = key.split('\0').next().unwrap_or(&key);
                        if !matches!(key, "Disconnect" | "disconnect") {
                            return Ok(MultiValue::from_iter([
                                Value::Boolean(false),
                                Value::String(lua.create_string(format!(
                                    "{key} is not a valid member of RBXScriptConnection"
                                ))?),
                            ]));
                        }
                        let this = this.borrow::<LConn>()?.clone();
                        let empty = {
                            let mut s = signals(lua)?;
                            let mut e = s.remove_conn_by_id(&this.key, this.id);
                            if this.key.1 == rustudio_core::ukey!("AncestryChanged") {
                                e |= s.remove_connections(&this.key, true, |c| c.id == this.id);
                            }
                            e
                        };
                        if empty {
                            prune_listener(lua, this.key.0);
                        }
                        Ok(MultiValue::from_iter([Value::Boolean(true)]))
                    },
                )?;
                let fallback = crate::cmeta::simple_namecall(lua, dispatch, Some("RBXScriptConnection"))?;
                unsafe extern "C-unwind" fn conn_namecall_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
                    use mlua::ffi;
                    unsafe {
                        let name = ffi::lua_namecallatom(l, std::ptr::null_mut());
                        if !name.is_null() {
                            let bytes = std::ffi::CStr::from_ptr(name).to_bytes();
                            if bytes == b"Disconnect" || bytes == b"disconnect" {
                                let p = ffi::lua_touserdatatagged(l, 1, crate::ltypes::CONN_TAG) as *const LConn;
                                if !p.is_null() {
                                    let conn = p.read_unaligned();
                                    let res = Lua::rs_fast_app_mut::<SLOT_SIGNALS, Signals, _>(l, |s| {
                                        let mut e = s.remove_conn_by_id(&conn.key, conn.id);
                                        if conn.key.1 == rustudio_core::ukey!("AncestryChanged") {
                                            e |= s.remove_connections(&conn.key, true, |c| c.id == conn.id);
                                        }
                                        if e {
                                            !s.has_listener(conn.key.0)
                                                && !s.destroyed_ancestry.contains_key(&conn.key.0)
                                        } else {
                                            false
                                        }
                                    });
                                    if let Some(prune) = res {
                                        if prune {
                                            let once = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
                                                !w.has_once.is_empty()
                                            });
                                            if once == Some(true) {
                                                // (its `:Once` cutoffs go too)
                                                prune_listener(Lua::get_or_init_from_ptr(l), conn.key.0);
                                            } else {
                                                Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                                                    if w.listening.remove(&conn.key.0) {
                                                        w.forget_layout_listener(conn.key.0);
                                                    }
                                                });
                                            }
                                        }
                                        return 0;
                                    }
                                }
                            }
                        }
                        let n = ffi::lua_gettop(l);
                        ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                        ffi::lua_insert(l, 1);
                        ffi::lua_call(l, n, ffi::LUA_MULTRET);
                        ffi::lua_gettop(l)
                    }
                }
                unsafe {
                    lua.exec_raw::<Function>(fallback, |l| {
                        mlua::ffi::lua_pushcclosurek(l, conn_namecall_fast, std::ptr::null(), 1, None);
                    })
                }
            })
        });
        f.add_meta_field_with("__newindex", |lua| {
            crate::cmeta::cached(lua, "rs_conn_newindex", |lua| {
                let inner = lua.create_function(|_, (_, key): (Value, String)| {
                    Err::<(), _>(rt_err(format!("{key} is not a valid member of RBXScriptConnection")))
                })?;
                crate::cmeta::wrap_meta(lua, inner, false, &CONN_NEWINDEX)
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_function(MetaMethod::ToString, |_, _: AnyUserData| Ok("Connection"));
    }
}

const CONN_INDEX: crate::cmeta::Spec =
    crate::cmeta::Spec { self_types: &[c"RBXScriptConnection"], key_first: false };
const CONN_NEWINDEX: crate::cmeta::Spec =
    crate::cmeta::Spec { self_types: &[c"RBXScriptConnection"], key_first: true };

// ------------------------------------------------------- class knowledge

/// Events the runtime knows (the reflection database lists only properties).
fn event_exists(class: &str, name: &str) -> bool {
    let is = |b: &str| doc::is_a(class, b);
    match name {
        "Changed" | "ChildAdded" | "ChildRemoved" | "DescendantAdded" | "DescendantRemoving"
        | "AncestryChanged" | "Destroying" | "AttributeChanged" => true,
        "Touched" | "TouchEnded" => is("BasePart"),
        "Heartbeat" | "Stepped" | "RenderStepped" | "PreSimulation" | "PostSimulation"
        | "PreRender" | "PreAnimation" => class == "RunService",
        "PlayerAdded" | "PlayerRemoving" => class == "Players",
        "CharacterAdded" | "CharacterRemoving" => class == "Player",
        "Died" | "HealthChanged" | "Jumping" | "StateChanged" | "Running" | "FreeFalling" => {
            class == "Humanoid"
        }
        "Event" => class == "BindableEvent",
        "OnServerEvent" | "OnClientEvent" => is("BaseRemoteEvent"),
        "InputBegan" | "InputEnded" => class == "UserInputService",
        _ => false,
    }
}

/// (method, class that has it), implemented in Rust.
const METHODS: &[(&str, &str)] = &[
    ("FindFirstChild", "Instance"),
    ("FindFirstChildOfClass", "Instance"),
    ("FindFirstChildWhichIsA", "Instance"),
    ("FindFirstAncestor", "Instance"),
    ("FindFirstAncestorOfClass", "Instance"),
    ("FindFirstAncestorWhichIsA", "Instance"),
    ("FindFirstDescendant", "Instance"),
    ("GetChildren", "Instance"),
    ("GetDescendants", "Instance"),
    ("IsA", "Instance"),
    ("IsDescendantOf", "Instance"),
    ("IsAncestorOf", "Instance"),
    ("Clone", "Instance"),
    ("Destroy", "Instance"),
    ("Remove", "Instance"),
    ("ClearAllChildren", "Instance"),
    ("GetFullName", "Instance"),
    ("GetAxis", "Attachment"),
    ("GetSecondaryAxis", "Attachment"),
    ("GetAttribute", "Instance"),
    ("SetAttribute", "Instance"),
    ("GetAttributes", "Instance"),
    ("GetPropertyChangedSignal", "Instance"),
    ("GetAttributeChangedSignal", "Instance"),
    ("GetService", "DataModel"),
    ("FindService", "DataModel"),
    ("GetPivot", "PVInstance"),
    ("PivotTo", "PVInstance"),
    ("SetPrimaryPartCFrame", "Model"),
    ("GetPrimaryPartCFrame", "Model"),
    ("MoveTo", "Model"),
    ("GetMass", "BasePart"),
    ("ApplyImpulse", "BasePart"),
    ("TakeDamage", "Humanoid"),
    ("GetState", "Humanoid"),
    ("Fire", "BindableEvent"),
    ("FireServer", "BaseRemoteEvent"),
    ("FireClient", "BaseRemoteEvent"),
    ("FireAllClients", "BaseRemoteEvent"),
    ("GetPlayers", "Players"),
    ("GetPlayerFromCharacter", "Players"),
    ("LoadCharacter", "Player"),
    ("IsClient", "RunService"),
    ("IsServer", "RunService"),
    ("IsStudio", "RunService"),
    ("IsRunning", "RunService"),
    ("IsRunMode", "RunService"),
    ("IsEdit", "RunService"),
    ("IsKeyDown", "UserInputService"),
];

/// Methods written in Lua because they yield (see PRELUDE).
const LUA_METHODS: &[(&str, &str)] = &[
    ("WaitForChild", "Instance"),
    ("Invoke", "BindableFunction"),
    ("InvokeServer", "RemoteFunction"),
    ("InvokeClient", "RemoteFunction"),
];

/// Property lookup through the class chain; aliases resolve to their
/// canonical property. Returns (canonical name, type, read-only).
/// The reflected property `name` of `class` is no member for scripts
/// (Scriptability::None, or tagged NotScriptable: Instance.Attributes and
/// Tags are Custom + NotScriptable): Studio's `inst.name` finds a child.
pub(super) fn prop_hidden_from_scripts(class: &str, name: &str) -> bool {
    if (class == "Workspace" && name == "AuthorityMode")
        || (class == "Terrain" && matches!(name, "Decoration" | "GrassLength"))
        || (doc::is_a(class, "TriangleMeshPart")
            && matches!(name, "CollisionFidelity" | "CollisionPrecision" | "FluidFidelity"))
        || security::rule(class, name).is_some_and(|r| !r.not_scriptable)
    {
        return false;
    }
    let db = doc::db();
    let Some(c) = db.classes.get(class) else { return false };
    db.superclasses_iter(c)
        .find_map(|cls| cls.properties.get(name))
        .is_some_and(|p| {
            !matches!(p.kind, PropertyKind::Alias { .. })
                && (matches!(p.scriptability, Scriptability::None) || p.tags.contains(&PropertyTag::NotScriptable))
        })
}

/// A property the reflection database hides (Scriptability::None) that game
/// scripts read anyway: only Instance.Capabilities, the one checked
/// [verified: Studio 0.750, a Script and a LocalScript read a
/// SecurityCapabilities]. Instance is the API dump's only class with a
/// Capabilities member.
fn script_reads_hidden_prop(name: &str) -> bool {
    name == "Capabilities"
}

fn prop_desc<'a>(class: &str, name: &'a str) -> Option<(&'a str, DataType<'static>, bool)> {
    // Decal.ColorMapContent is a non-serialized view of the stored texture.
    // Route it through the real Content property, not the string-valued stub.
    // The route cache uses this canonical name for both reads and writes.
    if class == "Decal" && name == "ColorMapContent" {
        return Some(("TextureContent", DataType::Value(VariantType::Content), false));
    }
    // Sound.Pitch is a deprecated alias of PlaybackSpeed in Roblox, but the
    // reflection database lists it as its own property (RbxCharacterSounds sets it).
    if name == "Pitch" && class == "Sound" {
        return prop_desc(class, "PlaybackSpeed");
    }
    // Camera.CoordinateFrame is a legacy alias of Camera.CFrame (used by
    // classic CameraScript, RbxStamper, etc.), absent from rbx_reflection_database.
    if name == "CoordinateFrame" && class == "Camera" {
        return prop_desc(class, "CFrame");
    }
    let db = doc::db();
    let Some(c) = db.classes.get(class) else {
        return dump_prop_desc(class, name);
    };
    for cls in db.superclasses_iter(c) {
        if let Some(p) = cls.properties.get(name) {
            if let PropertyKind::Alias { alias_for } = &p.kind {
                return prop_desc(class, alias_for);
            }
            let privileged_scriptable = matches!(p.scriptability, Scriptability::None)
                && security::rule(class, p.name).is_some_and(|r| !r.not_scriptable);
            let read_only = if privileged_scriptable {
                p.tags.contains(&PropertyTag::ReadOnly)
                    || rustudio_core::api::get()
                        .and_then(|a| a.lookup(class, p.name))
                        .is_some_and(|(_, m)| m.read_only)
            } else {
                p.tags.contains(&PropertyTag::ReadOnly)
                    || matches!(p.scriptability, Scriptability::Read | Scriptability::None)
            };
            return Some((p.name, p.data_type.clone(), read_only));
        }
    }
    // The class is in the database but this property is not: fall back to the
    // API dump for newer enum / plain-value properties.
    dump_prop_desc(class, name)
}

/// A property the bundled reflection database does not know yet, resolved from
/// `api-dump.json` (`rustudio_core::api::get()`). Only enums and plain
/// primitive values are taken from the dump; complex `DataType` / `Class`
/// properties require a reflection descriptor.
fn dump_prop_desc<'a>(class: &str, name: &'a str) -> Option<(&'a str, DataType<'static>, bool)> {
    let api = rustudio_core::api::get()?;
    let (_, member) = api.lookup(class, name)?;
    if member.kind != rustudio_core::api::Kind::Property {
        return None;
    }
    // Only the dump's ReadOnly tag: a security-gated property stays
    // writable here, so its capability check (security.rs) answers first
    // with Studio's error, not a read-only one.
    let read_only = member.read_only;
    let (cat, ty_name) = member.value_type.as_ref()?;
    match cat.as_str() {
        "Enum" => Some((name, DataType::Enum(ty_name.as_str()), read_only)),
        "Primitive" => {
            let ty = match ty_name.as_str() {
                "bool" => VariantType::Bool,
                "int" => VariantType::Int32,
                "int64" => VariantType::Int64,
                "float" => VariantType::Float32,
                "double" => VariantType::Float64,
                "string" => VariantType::String,
                _ => return None,
            };
            Some((name, DataType::Value(ty), read_only))
        }
        _ => None,
    }
}
fn validate_prop_changed_signal(lua: &Lua, r: Ref, class: &str, p: &str) -> mlua::Result<String> {
    if security::rule(class, p).is_some_and(|rule| !rule.not_scriptable) {
        security::index_hook(lua, r, p)?;
    }
    if prop_hidden_from_scripts(class, p) && security::current(lua) < security::CORE && !security::internal(lua) {
        return Err(rt_err(format!("{p} is not a scriptable property.")));
    }
    if matches!(p, "name" | "parent" | "className") {
        return Err(rt_err(format!("{p} is not a valid property name.")));
    }
    let desc = prop_desc(class, p);
    let is_prop = desc.is_some()
        || matches!(p, "Name" | "Parent" | "ClassName")
        || rustudio_core::api::get()
            .and_then(|a| a.lookup(class, p))
            .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property);
    if !is_prop {
        return Err(rt_err(format!("{p} is not a valid property name.")));
    }
    security::index_hook(lua, r, p)?;
    Ok(desc.map_or(p, |(c, _, _)| c).to_string())
}


/// Reflected property metadata for `TweenService:Create` validation.
pub(crate) fn tween_prop_info<'a>(
    class: &str,
    key: &'a str,
) -> Option<(&'a str, VariantType, bool)> {
    if prop_hidden_from_scripts(class, key) {
        return None;
    }
    let (canon, dt, read_only) = prop_desc(class, key)?;
    let vt = match dt {
        DataType::Value(v) => v,
        DataType::Enum(_) => VariantType::Enum,
        _ => return None,
    };
    Some((canon, vt, read_only))
}

// ------------------------------------------------------- value conversion

pub fn variant_to_lua(lua: &Lua, v: &Variant, enum_name: Option<&str>) -> mlua::Result<Value> {
    let u = |x| -> mlua::Result<Value> { Ok(Value::UserData(x)) };
    Ok(match v {
        Variant::Bool(b) => Value::Boolean(*b),
        Variant::Int32(i) => Value::Number(*i as f64),
        Variant::Int64(i) => Value::Number(*i as f64),
        Variant::Float32(f) => Value::Number(*f as f64),
        Variant::Float64(f) => Value::Number(*f),
        Variant::String(s) => Value::String(lua.create_string(s)?),
        // rbx-dom reads string attributes (and some string properties) from
        // binary places as BinaryString: to scripts they are strings.
        Variant::BinaryString(b) => Value::String(lua.create_string(AsRef::<[u8]>::as_ref(b))?),
        Variant::ContentId(c) => Value::String(lua.create_string(c.as_str())?),
        Variant::Content(c) => editable::content_value(lua, c)?,
        Variant::Vector3(v) => LVector3(Vec3::new(v.x, v.y, v.z)).into_value(),
        Variant::Vector2(v) => u(lua.create_userdata(LVector2(glam::Vec2::new(v.x, v.y)))?)?,
        Variant::CFrame(cf) => LCFrame(Xform::from_cframe(cf)).into_lua(lua)?,
        Variant::Color3(c) => u(lua.create_userdata(LColor3([c.r, c.g, c.b]))?)?,
        Variant::Color3uint8(c) => u(lua.create_userdata(LColor3([
            c.r as f32 / 255.0,
            c.g as f32 / 255.0,
            c.b as f32 / 255.0,
        ]))?)?,
        Variant::BrickColor(b) => u(lua.create_userdata(LBrickColor(*b))?)?,
        Variant::UDim(x) => u(lua.create_userdata(LUDim {
            scale: x.scale,
            offset: x.offset,
        })?)?,
        Variant::UDim2(x) => u(lua.create_userdata(LUDim2 {
            x: LUDim {
                scale: x.x.scale,
                offset: x.x.offset,
            },
            y: LUDim {
                scale: x.y.scale,
                offset: x.y.offset,
            },
        })?)?,
        Variant::Enum(e) => match enum_name {
            Some(n) => crate::ltypes::enum_value_of(lua, n, e.to_u32())?.unwrap_or(Value::Number(e.to_u32() as f64)),
            None => Value::Number(e.to_u32() as f64),
        },
        Variant::EnumItem(e) => {
            crate::ltypes::enum_value_of(lua, &e.ty, e.value)?.unwrap_or(Value::Number(e.value as f64))
        }
        Variant::Ref(r) => inst_value(lua, *r)?,
        Variant::Font(f) => Value::UserData(lua.create_userdata(LFont(f.clone()))?),
        other => crate::ltypes::variant_to_datatype(lua, other)?.unwrap_or(Value::Nil),
    })
}

fn bad_assign(prop: &str, expected: &str, got: &Value) -> mlua::Error {
    rt_err(format!(
        "Unable to assign property {prop}. {expected} expected, got {}",
        crate::cmeta::type_name(got)
    ))
}

/// A Lua string as text for a property, attribute, name or string
/// argument. Roblox takes any bytes there (a script's `string.sub` can cut a
/// name mid-character); rustudio's properties hold UTF-8, so the bytes that
/// aren't are left out (estimate: what is read back never grows past what
/// was set, so a shorten-until-it-fits loop still ends).
pub fn lua_text(s: &mlua::String) -> String {
    let b = s.as_bytes();
    match std::str::from_utf8(&b) {
        Ok(t) => t.to_owned(),
        Err(_) => b.utf8_chunks().map(|c| c.valid()).collect(),
    }
}

/// Studio packs Color3uint8 using a truncating signed conversion, then keeps
/// the low byte. Values outside the signed conversion range produce zero.
fn pack_color3uint8(c: Color3) -> Color3uint8 {
    let channel = |value: f32| {
        let scaled = value * 255.0;
        if (-2_147_483_648.0..2_147_483_648.0).contains(&scaled) {
            scaled as i32 as u8
        } else {
            0
        }
    };
    Color3uint8::new(channel(c.r), channel(c.g), channel(c.b))
}

/// Converts a Lua value to a property's type. `existing` keeps the stored
/// representation (Color3uint8 vs Color3).
fn stored_cframe_for(class: &str, prop: &str, x: Xform) -> Xform {
    use rustudio_core::math::cf32;
    if prop == "CFrame" && doc::is_a(class, "BasePart") {
        cf32::stored_part(x)
    } else if matches!(prop, "C0" | "C1") && doc::is_a(class, "JointInstance") {
        cf32::stored_joint(x)
    } else {
        x
    }
}

fn lua_to_variant(
    prop: &str,
    v: &Value,
    ty: VariantType,
    enum_name: Option<&str>,
    existing: Option<&Variant>,
) -> mlua::Result<Variant> {
    lua_to_variant_for("", prop, v, ty, enum_name, existing)
}

fn lua_to_variant_for(
    class: &str,
    prop: &str,
    v: &Value,
    ty: VariantType,
    enum_name: Option<&str>,
    existing: Option<&Variant>,
) -> mlua::Result<Variant> {
    // A numeric string converts, as Luau's tonumber (Place B's
    // `Code.Value = "042917"` on an IntValue; Studio takes it).
    let number = || {
        num(v)
            .or_else(|| match v {
                Value::String(s) => s.to_str().ok().and_then(|s| s.trim().parse::<f64>().ok()),
                _ => None,
            })
            .ok_or_else(|| bad_assign(prop, "number", v))
    };
    Ok(match ty {
        // Any value converts by Luau truthiness, as in Roblox (`Visible = 0`
        // shows the frame): Place D's second admin script binds a number state to
        // Visible, and Studio takes it (round 26).
        VariantType::Bool => Variant::Bool(!matches!(v, Value::Nil | Value::Boolean(false))),
        VariantType::Int32 => Variant::Int32(number()?.round() as i32),
        VariantType::Int64 => Variant::Int64(number()?.round() as i64),
        VariantType::Float32 => Variant::Float32(number()? as f32),
        VariantType::Float64 => Variant::Float64(number()?),
        VariantType::String => match v {
            Value::String(s) => Variant::String(lua_text(s)),
            Value::Number(n) => Variant::String(n.to_string()),
            Value::Integer(n) => Variant::String(n.to_string()),
            _ => return Err(bad_assign(prop, "string", v)),
        },
        VariantType::ContentId => match v {
            Value::String(s) => Variant::ContentId(ContentId::from(lua_text(s))),
            Value::Number(n) => Variant::ContentId(ContentId::from(n.to_string())),
            Value::Integer(n) => Variant::ContentId(ContentId::from(n.to_string())),
            _ => return Err(bad_assign(prop, "ContentId", v)),
        },
        VariantType::Content => match opt_ud::<editable::LContent>(v) {
            Some(c) => c.variant(),
            None => return Err(bad_assign(prop, "Content", v)),
        },
        VariantType::Vector3 => {
            let p = opt_ud::<LVector3>(v).ok_or_else(|| bad_assign(prop, "Vector3", v))?;
            Variant::Vector3(Vector3::new(p.0.x, p.0.y, p.0.z))
        }
        VariantType::Vector2 => {
            let p = opt_ud::<LVector2>(v).ok_or_else(|| bad_assign(prop, "Vector2", v))?;
            Variant::Vector2(Vector2::new(p.0.x, p.0.y))
        }
        VariantType::CFrame => {
            let c = opt_ud::<LCFrame>(v).ok_or_else(|| bad_assign(prop, "CoordinateFrame", v))?;
            Variant::CFrame(stored_cframe_for(class, prop, c.0).to_cframe())
        }
        VariantType::Color3 | VariantType::Color3uint8 => {
            let c = opt_ud::<LColor3>(v).ok_or_else(|| bad_assign(prop, "Color3", v))?;
            let c3 = Color3::new(c.0[0], c.0[1], c.0[2]);
            if ty == VariantType::Color3uint8 || matches!(existing, Some(Variant::Color3uint8(_))) {
                Variant::Color3uint8(pack_color3uint8(c3))
            } else {
                Variant::Color3(c3)
            }
        }
        VariantType::BrickColor => Variant::BrickColor(
            opt_ud::<LBrickColor>(v)
                .ok_or_else(|| bad_assign(prop, "BrickColor", v))?
                .0,
        ),
        VariantType::UDim => {
            let x = opt_ud::<LUDim>(v).ok_or_else(|| bad_assign(prop, "UDim", v))?;
            Variant::UDim(UDim::new(x.scale, x.offset))
        }
        VariantType::UDim2 => {
            let x = opt_ud::<LUDim2>(v).ok_or_else(|| bad_assign(prop, "UDim2", v))?;
            Variant::UDim2(UDim2::new(
                UDim::new(x.x.scale, x.x.offset),
                UDim::new(x.y.scale, x.y.offset),
            ))
        }
        VariantType::Enum => {
            let ename = enum_name.unwrap_or("");
            let value = match v {
                Value::UserData(_) => {
                    let item = opt_ud::<LEnumItem>(v)
                        .ok_or_else(|| bad_assign(prop, "EnumItem, number, or string", v))?;
                    if !ename.is_empty() && item.enum_type != ename {
                        return Err(rt_err(format!(
                            "Unable to assign property {prop}. EnumItem of type {ename} expected, got an EnumItem of type {}",
                            item.enum_type
                        )));
                    }
                    item.value
                }
                Value::Number(n) => {
                    let raw = if n.is_finite() { *n as i64 } else { -1 };
                    if !ename.is_empty() {
                        if raw >= 0 {
                            if let Some(item) = LEnumItem::from_value(ename, raw as u32) {
                                item.value
                            } else {
                                return Err(rt_err(format!(
                                    "Unable to assign property {prop}. Invalid value {raw} for enum {ename}"
                                )));
                            }
                        } else {
                            return Err(rt_err(format!(
                                "Unable to assign property {prop}. Invalid value {raw} for enum {ename}"
                            )));
                        }
                    } else {
                        *n as u32
                    }
                }
                Value::Integer(n) => {
                    if !ename.is_empty() {
                        if *n >= 0 {
                            if let Some(item) = LEnumItem::from_value(ename, *n as u32) {
                                item.value
                            } else {
                                return Err(rt_err(format!(
                                    "Unable to assign property {prop}. Invalid value {n} for enum {ename}"
                                )));
                            }
                        } else {
                            return Err(rt_err(format!(
                                "Unable to assign property {prop}. Invalid value {n} for enum {ename}"
                            )));
                        }
                    } else {
                        *n as u32
                    }
                }
                Value::String(s) => {
                    let text = s.to_str()?;
                    if let Some(item) = LEnumItem::from_name(ename, &text) {
                        item.value
                    } else if let Ok(n) = text.trim().parse::<i64>() {
                        if !ename.is_empty() {
                            if n >= 0 {
                                if let Some(item) = LEnumItem::from_value(ename, n as u32) {
                                    item.value
                                } else {
                                    return Err(rt_err(format!(
                                        "Unable to assign property {prop}. Invalid value {n} for enum {ename}"
                                    )));
                                }
                            } else {
                                return Err(rt_err(format!(
                                    "Unable to assign property {prop}. Invalid value {n} for enum {ename}"
                                )));
                            }
                        } else {
                            n as u32
                        }
                    } else if ename.is_empty() {
                        return Err(bad_assign(prop, "EnumItem", v));
                    } else {
                        return Err(rt_err(format!(
                            "Unable to assign property {prop}. Invalid value \"{text}\" for enum {ename}"
                        )));
                    }
                }
                _ => return Err(bad_assign(prop, "EnumItem, number, or string", v)),
            };
            Variant::Enum(Enum::from_u32(value))
        }
        VariantType::Font => Variant::Font(
            opt_ud::<LFont>(v)
                .ok_or_else(|| bad_assign(prop, "Font", v))?
                .0,
        ),
        VariantType::Ref => match v {
            Value::Nil => Variant::Ref(Ref::none()),
            _ => Variant::Ref(opt_inst(v).ok_or_else(|| {
                if prop == "Parent" {
                    crate::cmeta::located(format!(
                        "invalid argument #3 (Instance expected, got {})",
                        crate::cmeta::type_name(v)
                    ))
                } else {
                    bad_assign(prop, "Instance", v)
                }
            })?),
        },
        // `part.CustomPhysicalProperties = nil` is how a script goes back to
        // the material's physics in Roblox (the property reads nil then);
        // the stored value is PhysicalProperties::Default.
        VariantType::PhysicalProperties if matches!(v, Value::Nil) => {
            Variant::PhysicalProperties(rbx_types::PhysicalProperties::Default)
        }
        VariantType::Region3int16 => match crate::ltypes::datatype_to_variant(v) {
            Some(var) if var.ty() == VariantType::Region3int16 => var,
            _ => return Err(rt_err(format!("Unable to set property {prop}, type Region3int16"))),
        },
        other => match crate::ltypes::datatype_to_variant(v) {
            Some(var) if var.ty() == other => var,
            _ => {
                let name = match other {
                    VariantType::Rect => "Rect2D".to_string(),
                    _ => format!("{other:?}"),
                };
                return Err(bad_assign(prop, &name, v));
            }
        },
    })
}

// ------------------------------------------------------------ index / set

fn inst_meta(lua: &Lua, r: Ref) -> mlua::Result<(String, String, Ref)> {
    let w = world(lua)?;
    let i = w
        .d()
        .dom
        .get_by_ref(r)
        .ok_or_else(|| rt_err("attempt to use an Instance that no longer exists"))?;
    Ok((i.class.to_string(), i.name.clone(), i.parent()))
}

/// An instance's class and parent, without copying its name.
pub fn inst_class(lua: &Lua, r: Ref) -> mlua::Result<(rbx_dom_weak::Ustr, Ref)> {
    let w = world(lua)?;
    let i = w
        .d()
        .dom
        .get_by_ref(r)
        .ok_or_else(|| rt_err("attempt to use an Instance that no longer exists"))?;
    Ok((i.class, i.parent()))
}

/// What `inst.key` is for a class, as far as it depends only on the class:
/// worked out once per (class, key) instead of scanning the method tables
/// (with an IsA per entry) on every property read.
#[derive(Clone, Copy)]
enum Disp {
    Callback,
    /// (name, base class): a method written in Lua.
    LuaMethod(&'static str, &'static str),
    /// (name, base class): a method implemented in Rust.
    Method(&'static str, &'static str),
    Event,
    Other,
}

/// The method tables by name: each name's base classes in the order the
/// route computes used to scan the chained tables for it. `lua`: the
/// Lua-written methods (core, ext, the domains'); `rust`: the others (core,
/// marked true, then ext, editable, the domains'). A route is worked out
/// once per (class, key), but a client's first frames work out tens of
/// thousands (every child name a script indexes is one), and scanning every
/// table for each was ~0.3 s of a CoreScripts start (measured). Built on
/// first use, inside a runtime: after the plugin domain is registered.
struct MethodNames {
    lua: rustc_hash::FxHashMap<&'static str, Vec<&'static str>>,
    rust: rustc_hash::FxHashMap<&'static str, Vec<(&'static str, bool)>>,
}

static METHOD_NAMES: std::sync::LazyLock<MethodNames> = std::sync::LazyLock::new(|| {
    let mut lua = rustc_hash::FxHashMap::<&'static str, Vec<&'static str>>::default();
    for (m, base) in LUA_METHODS.iter().chain(ext::LUA_METHODS).chain(domains::lua_methods()) {
        lua.entry(*m).or_default().push(*base);
    }
    let mut rust = rustc_hash::FxHashMap::<&'static str, Vec<(&'static str, bool)>>::default();
    for (m, base) in METHODS.iter() {
        rust.entry(*m).or_default().push((*base, true));
    }
    for (m, base) in ext::METHODS.iter().chain(editable::METHODS).chain(domains::methods()) {
        rust.entry(*m).or_default().push((*base, false));
    }
    MethodNames { lua, rust }
});

fn disp(class: rbx_dom_weak::Ustr, key: &str) -> Disp {
    thread_local! {
        static CACHE: std::cell::RefCell<rustc_hash::FxHashMap<rbx_dom_weak::Ustr, rustc_hash::FxHashMap<Box<str>, Disp>>> =
            Default::default();
    }
    if let Some(d) = CACHE.with(|c| c.borrow().get(&class).and_then(|m| m.get(key).copied())) {
        return d;
    }
    let d = (|| {
        if rustudio_core::api::get()
            .and_then(|a| a.lookup(&class, key))
            .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Callback)
        {
            return Disp::Callback;
        }
        // Old scripts use deprecated spellings (findFirstChild, clone, remove…).
        let method = ext::canonical(key).unwrap_or(key);
        let names = &*METHOD_NAMES;
        if let Some((m, bases)) = names.lua.get_key_value(method) {
            if let Some(base) = bases.iter().find(|b| doc::is_a(&class, b)) {
                return Disp::LuaMethod(m, base);
            }
        }
        if let Some((m, bases)) = names.rust.get_key_value(method) {
            if let Some((base, _)) = bases.iter().find(|(b, _)| doc::is_a(&class, b)) {
                return Disp::Method(m, base);
            }
        }
        if event_exists(&class, key) || ext::event_exists(&class, key) || domains::event_exists(&class, key) {
            return Disp::Event;
        }
        Disp::Other
    })();
    CACHE.with(|c| c.borrow_mut().entry(class).or_default().insert(key.into(), d));
    d
}

/// Whether `name` is a core and/or an extension method of `class` (cached).
fn method_owner(class: rbx_dom_weak::Ustr, name: &str) -> (bool, bool) {
    thread_local! {
        static CACHE: std::cell::RefCell<rustc_hash::FxHashMap<rbx_dom_weak::Ustr, rustc_hash::FxHashMap<Box<str>, (bool, bool)>>> =
            Default::default();
    }
    if let Some(v) = CACHE.with(|c| c.borrow().get(&class).and_then(|m| m.get(name).copied())) {
        return v;
    }
    let bases = METHOD_NAMES.rust.get(name).map_or(&[][..], Vec::as_slice);
    let core = bases.iter().any(|(b, core)| *core && doc::is_a(&class, b));
    let extended = bases.iter().any(|(b, core)| !*core && doc::is_a(&class, b));
    CACHE.with(|c| c.borrow_mut().entry(class).or_default().insert(name.into(), (core, extended)));
    (core, extended)
}

/// The self of a member function call: an Instance that has the method
/// `name` of `base`, else Studio's `Expected ':' not '.' calling member
/// function X` (no position), checked before any argument.
fn member_self(lua: &Lua, args: &MultiValue, base: &str, name: &str) -> mlua::Result<Ref> {
    let expected = || rt_err(format!("Expected ':' not '.' calling member function {name}"));
    let this = opt_inst(&arg(args, 0)).ok_or_else(expected)?;
    let class = inst_class(lua, this)?.0;
    if !doc::is_a(&class, base) {
        return Err(expected());
    }
    actor_vm::check_method(lua, class.as_str(), name)?;
    // (A method taken as a value, `inst.Destroy(inst)`: the same rule as
    // `inst:Destroy()` inside a simulation callback, sim_access.rs.)
    if in_simulation() {
        sim_access::check_call(lua, routes::route(class, name, -1).sim_call)?;
    }
    Ok(this)
}

/// Argument checks a Lua-written method makes before it runs, as Studio's
/// reflected arguments (WaitForChild(nil): `Argument 1 missing or nil`).
fn lua_method_args(lua: &Lua, class: &str, name: &str, args: &MultiValue) -> mlua::Result<()> {
    if name == "WaitForChild" {
        if arg(args, 1).is_nil() {
            return Err(rt_err("Argument 1 missing or nil"));
        }
        return Ok(());
    }
    let _ = stubs::prevalidate_method_args(lua, class, name, args)?;
    Ok(())
}

/// A method's function, one per descriptor (base, name) per VM as in
/// Studio: a C function named after the method (crates/rustudio-engine/src/cmeta.rs).
fn method_fn(
    lua: &Lua,
    name: &'static str,
    base: &'static str,
    alias: Option<&'static str>,
) -> mlua::Result<Function> {
    let cache_key = alias.unwrap_or(name);
    if let Some(f) = cache(lua)?.methods.get(&(base, cache_key)) {
        return Ok(f.clone());
    }
    let over = cache(lua)?.overrides.get(name).cloned();
    if let Some(imp) = over {
        let check = lua.create_function(move |lua, args: MultiValue| {
            let r = member_self(lua, &args, base, cache_key).and_then(|this| {
                let cls = inst_class(lua, this)?.0;
                let _ = stubs::prevalidate_method_args(lua, cls.as_str(), name, &args)?;
                Ok(MultiValue::new())
            });
            checked(lua, r)
        })?;
        let f = crate::cmeta::method(lua, cache_key, Some(check), Some(imp), None)?;
        cache(lua)?.methods.insert((base, cache_key), f.clone());
        return Ok(f);
    }
    let raw = lua.create_function(move |lua, args: MultiValue| {
        crate::lua_bridge::site(lua, "call", name);
        let r = rustudio_core::bench::api_timed("call", name, || {
            checked(lua, member_self(lua, &args, base, cache_key).and_then(|_| call_method(lua, name, args)))
        });
        signal_timing::flush_immediate(lua);
        r
    })?;
    let f = crate::cmeta::method(lua, cache_key, Some(raw), None, None)?;
    cache(lua)?.methods.insert((base, cache_key), f.clone());
    Ok(f)
}

/// A Lua-written method's function: a named C function that checks self
/// and the arguments, then calls the Lua implementation (which may yield)
/// through a continuation.
fn lua_method_fn(
    lua: &Lua,
    name: &'static str,
    base: &'static str,
    alias: Option<&'static str>,
) -> mlua::Result<Function> {
    let cache_key = alias.unwrap_or(name);
    if let Some(f) = cache(lua)?.methods.get(&(base, cache_key)) {
        return Ok(f.clone());
    }
    let check = lua.create_function(move |lua, args: MultiValue| {
        checked(
            lua,
            member_self(lua, &args, base, cache_key)
                .and_then(|this| {
                    let cls = inst_class(lua, this)?.0;
                    lua_method_args(lua, cls.as_str(), name, &args)
                })
                .map(|_| MultiValue::new()),
        )
    })?;
    let imp: Option<Function> = lua_methods(lua)?.get(name)?;
    let f = crate::cmeta::method(lua, cache_key, Some(check), imp, None)?;
    cache(lua)?.methods.insert((base, cache_key), f.clone());
    Ok(f)
}

/// The prelude's `__rs_lua_methods` (kept in the registry: inside a
/// callback, `lua.globals()` can be a script's environment).
fn lua_methods(lua: &Lua) -> mlua::Result<Table> {
    lua.named_registry_value("rs_lua_methods")
}

/// `X is not a valid member of Class "Full.Name"` (the DataModel by its
/// name: `… of DataModel "Game"`).
fn not_member(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Error {
    let key = key.split('\0').next().unwrap_or(key);
    let full = match world(lua) {
        Ok(w) => {
            let full = w.full_name(r);
            if full.is_empty() {
                w.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default()
            } else {
                full
            }
        }
        Err(_) => String::new(),
    };
    rt_err(format!("{key} is not a valid member of {class} \"{full}\""))
}

/// `inst:name(...)` (the Instance `__namecall`, crates/rustudio-engine/src/cmeta.rs): the
/// method's results, or the Lua function to call for a Lua-written one.
/// Only methods are callable: properties, events, children and unknown
/// names are `not a valid member`.
fn namecall(lua: &Lua, name: &str, atom: i32, args: MultiValue) -> mlua::Result<MultiValue> {
    let (this, inline_class) = opt_inst_class(&arg(&args, 0)).ok_or_else(|| rt_err("Instance expected"))?;
    if inline_class.is_empty() {
        if let Err(e) = check_instance_access(lua, this) {
            return checked(lua, Err(e));
        }
    }
    let class_u = inst_class(lua, this)?.0;
    if let Err(e) = actor_vm::check_method(lua, class_u.as_str(), name) {
        return checked(lua, Err(e));
    }
    rustudio_core::telemetry::touch(class_u.as_str(), name);
    let rt = routes::route(class_u, name, atom);
    // Inside a simulation callback, a method without simulation access
    // (sim_access.rs); the fast path stepped aside for this.
    if in_simulation() {
        if let Err(e) = sim_access::check_call(lua, rt.sim_call) {
            return checked(lua, Err(e));
        }
    }
    // Capability gates (security.rs) answer for restricted members first,
    // as they do for reads.
    if rt.restricted {
        match security::index_hook(lua, this, name) {
            Ok(None) => {}
            Ok(Some(Value::Function(f))) => return Ok(MultiValue::from_iter([Value::Function(f)])),
            Ok(Some(_)) => return checked(lua, Err(not_member(lua, this, class_u.as_str(), name))),
            Err(e) => return checked(lua, Err(e)),
        }
    }
    if security::is_sandboxed(lua) {
        if let Err(e) = security::sandbox_check_call(lua, this, class_u.as_str(), name) {
            return checked(lua, Err(e));
        }
    }
    match rt.disp {
        Disp::Method(m, _) => {
            if rt.overridable {
                if let Some(f) = cache(lua)?.overrides.get(m).cloned() {
                    if let Err(e) = stubs::prevalidate_method_args(lua, class_u.as_str(), m, &args) {
                        return checked(lua, Err(e));
                    }
                    return Ok(MultiValue::from_iter([Value::Function(f)]));
                }
            }
            crate::lua_bridge::site(lua, "call", m);
            let r = rustudio_core::bench::api_timed("call", m, || {
                checked(lua, call_method_routed(lua, m, args, this, class_u, &rt.method))
            });
            signal_timing::flush_immediate(lua);
            r
        }
        Disp::LuaMethod(m, _) => {
            if let Err(e) = lua_method_args(lua, class_u.as_str(), m, &args) {
                return checked(lua, Err(e));
            }
            let f: Option<Function> = lua_methods(lua)?.get(m)?;
            match f {
                Some(f) => Ok(MultiValue::from_iter([Value::Function(f)])),
                None => checked(lua, Ok(MultiValue::new())),
            }
        }
        Disp::Callback | Disp::Event => checked(lua, Err(not_member(lua, this, class_u.as_str(), name))),
        Disp::Other => {
            if !matches!(name, "Name" | "name" | "ClassName" | "className" | "Parent" | "parent") {
                // A member only index knows (stubs, gated members): its
                // function, or its failure (a capability refusal).
                match index(lua, this, name) {
                    Ok(Value::Function(f)) => return Ok(MultiValue::from_iter([Value::Function(f)])),
                    Err(e) => return checked(lua, Err(e)),
                    Ok(_) => {}
                }
            }
            checked(lua, Err(not_member(lua, this, class_u.as_str(), name)))
        }
    }
}

/// Marks a stack-trace line (Studio's blue "Stack Begin" … "Stack End"
/// after an error); not shown.
pub const STACK_MARK: char = '\u{2063}';

/// "Full.Name" and line of an error message's "Full.Name:line: ..." prefix.
pub fn error_origin(msg: &str) -> Option<(&str, u32)> {
    let mut it = msg.splitn(3, ':');
    let path = it.next()?;
    let line = it.next()?.trim().parse().ok()?;
    it.next()?;
    (!path.is_empty() && !path.contains(' ')).then_some((path, line))
}

/// The cause of an error, without location or traceback.
pub fn error_message(e: &mlua::Error) -> String {
    let m = raw_error_message(e);
    match m.strip_prefix(crate::cmeta::LOCATED) {
        Some(rest) => rest.to_string(),
        None => m,
    }
}

/// `error_message`, keeping cmeta's LOCATED mark for the C bridge.
fn raw_error_message(e: &mlua::Error) -> String {
    match e {
        mlua::Error::RuntimeError(m) => {
            m.split("\nstack traceback:").next().unwrap_or(m).to_string()
        }
        mlua::Error::SyntaxError { message, .. } => {
            message.lines().next().unwrap_or("").to_string()
        }
        mlua::Error::CallbackError { cause, .. } => raw_error_message(cause),
        mlua::Error::WithContext { cause, .. } => raw_error_message(cause),
        other => other.to_string().lines().next().unwrap_or("").to_string(),
    }
}

/// `(true, results...)` or `(false, message)` for the Lua shims to rethrow.
/// `checked` for one result, without building a MultiValue (the bridge's
/// hot paths: Instance __index / __newindex).
fn checked1(lua: &Lua, r: mlua::Result<Value>) -> mlua::Result<(bool, Value)> {
    Ok(match r {
        Ok(v) => (true, v),
        Err(e) => (false, Value::String(lua.create_string(raw_error_message(&e))?)),
    })
}

fn checked(lua: &Lua, r: mlua::Result<MultiValue>) -> mlua::Result<MultiValue> {
    let mut out = MultiValue::new();
    match r {
        Ok(vals) => {
            out.push_back(Value::Boolean(true));
            out.extend(vals);
        }
        Err(e) => {
            out.push_back(Value::Boolean(false));
            out.push_back(Value::String(lua.create_string(raw_error_message(&e))?));
        }
    }
    Ok(out)
}

/// For engine domains that keep up with a few classes in the DataModel:
/// signals on `game` that fire like DescendantAdded / DescendantRemoving,
/// but only for instances that are one of `classes` (IsA), decided here
/// instead of in a Lua handler per instance (a 20k-part model arriving ran
/// four such handlers 20k times each: most of a client bulk reparent).
pub fn class_signals(lua: &Lua, classes: Vec<String>) -> mlua::Result<(Value, Value)> {
    let (root, id) = {
        let mut w = world(lua)?;
        w.class_watches.push((classes, HashMap::new()));
        (w.d().dom.root_ref(), w.class_watches.len() - 1)
    };
    Ok((
        signal(lua, root, &format!("ClassAdded:{id}"))?,
        signal(lua, root, &format!("ClassRemoving:{id}"))?,
    ))
}

/// Whether `r` has a connection or a waiter on `event` (true when the
/// signal tables are busy: then the fire is made and sorted out later).
/// The events a part's touches fire (play.rs `fire_touches`, rig.rs
/// `fire_humanoid_touched`): connecting to one is what makes Studio test the part's
/// overlaps (its TouchTransmitter).
pub const TOUCH_EVENTS: [&str; 4] = ["Touched", "TouchEnded", "LocalSimulationTouched", "StoppedTouching"];

pub(crate) fn hears(lua: &Lua, r: Ref, event: &str) -> bool {
    let Ok(Some(s)) = lua.try_app_data_ref::<Signals>() else {
        return true;
    };
    let key = (r, ustr(event));
    s.conns.get(&key).is_some_and(|v| !v.is_empty())
        || s.waiters.get(&key).is_some_and(|v| !v.is_empty())
        || match lua.try_app_data_ref::<World>() {
            Ok(Some(w)) => w.has_actors && actor_scheduler::heard_elsewhere(&w, r, event),
            Err(_) => true, // a native caller owns World; let fire route to the listening VMs
            Ok(None) => false,
        }
}

/// The class watches (`class_signals`) that instance `d` is one of.
fn class_watch_hits(w: &mut World, d: Ref) -> Vec<usize> {
    let Some(class) = w.d().class_of(d) else { return Vec::new() };
    let mut out = Vec::new();
    for (i, (classes, cache)) in w.class_watches.iter_mut().enumerate() {
        let hit = *cache
            .entry(class)
            .or_insert_with(|| classes.iter().any(|c| doc::is_a(&class, c)));
        if hit {
            out.push(i);
        }
    }
    out
}

pub(crate) fn signal(lua: &Lua, r: Ref, name: &str) -> mlua::Result<Value> {
    // A new signal object on every read, as Studio's (Studio probes
    // RBXScriptSignal.values: two reads are `==` but not rawequal).
    // Inline tagged 16-byte userdata: zero Lua table allocs, zero heap box, zero Drop.
    let dynamic = is_dyn_sig_name(name);
    let sig = lua.create_userdata(crate::ltypes::LInstSignal { inst: r, name: sig_key_name(lua, name) })?;
    if dynamic {
        // Its slot stays taken while the object lives.
        let objects = match lua.named_registry_value::<Table>(DYN_SIG_OBJECTS) {
            Ok(t) => t,
            Err(_) => {
                let t = lua.create_table()?;
                let mt = lua.create_table()?;
                mt.raw_set("__mode", "k")?;
                t.set_metatable(Some(mt))?;
                lua.set_named_registry_value(DYN_SIG_OBJECTS, &t)?;
                t
            }
        };
        objects.raw_set(&sig, true)?;
    }
    Ok(Value::UserData(sig))
}

/// `inst.key` from a script (the Instance `__index`): the capability
/// gates first (security.rs), for members a rule names, then `index`.
pub(crate) fn index_entry(lua: &Lua, r: Ref, key: &str, atom: i32) -> mlua::Result<Value> {
    let (class_u, parent) = inst_class(lua, r)?;
    actor_vm::check_read(lua, class_u.as_str(), key)?;
    let rt = routes::route(class_u, key, atom);
    if rt.restricted {
        if let Some(v) = security::index_hook(lua, r, key)? {
            return Ok(v);
        }
    }
    if security::is_sandboxed(lua) {
        security::sandbox_check_read(lua, class_u.as_str(), key)?;
    }
    index_routed(lua, r, key, class_u, parent, &rt)
}

/// `index_entry` for the C `__index` (runtime_routes.rs `fast_index`):
/// a plain member (name, class name, parent, a stored reflected property
/// no handler computes) is read in one borrow. Also says whether the read
/// was quiet (no handler ran: no signal flush needed).
/// A fast read's answer: a value, or an instance (pushed from the
/// instance cache without an mlua value when it has one).
pub(crate) enum Fv {
    V(Value),
    Inst(Ref),
    /// A new array of these instances (GetChildren).
    Insts(Vec<Ref>),
    OneChild(Ref),
    NoChildren,
    /// A string, pushed as is.
    Str(String),
    /// Raw string bytes (used when an instance Name has non-UTF-8 bytes).
    Bytes(Vec<u8>),
    Static(&'static str),
    /// A new CFrame, pushed without a registry reference.
    CFrame(Xform),
}

fn index_entry_fast(lua: &Lua, r: Ref, key: &str, atom: i32) -> (mlua::Result<Fv>, bool) {
    enum Got {
        Name(String),
        RawName(Vec<u8>),
        Class,
        Parent(Ref),
        Position(Vec3),
        Stored(Variant, Option<&'static str>),
        Default(Variant, Option<&'static str>, rbx_dom_weak::Ustr),
        Full(Ref),
    }
    let got = (|| -> mlua::Result<(rbx_dom_weak::Ustr, routes::RouteRef, Got)> {
        let w = world(lua)?;
        let i = w
            .d()
            .dom
            .get_by_ref(r)
            .ok_or_else(|| rt_err("attempt to use an Instance that no longer exists"))?;
        let class_u = i.class;
        let rt = routes::route(class_u, key, atom);
        let got = if rt.child_only {
            // `inst.Child` (Studio: FindFirstChild after the
            // member lookup misses): a stored non-reflected property of that
            // name still wins, as in prop_get_plain; big child lists use
            // the child index (find_named_child).
            let stored = rbx_dom_weak::Ustr::from_existing(key).is_some_and(|k| i.properties.contains_key(&k));
            if stored || i.children().len() >= CHILD_INDEX_MIN {
                Got::Full(i.parent())
            } else {
                let d = w.d();
                let hide_core = d.dom.root_ref() == r && security::hides_core_services(lua);
                match i.children().iter().copied().find(|c| {
                    d.dom.get_by_ref(*c).is_some_and(|c| {
                        c.name == key && !(hide_core && security::is_hidden_service_class(&c.class))
                    })
                }) {
                    Some(c) => Got::Parent(c),
                    None => Got::Full(i.parent()),
                }
            }
        } else if key == "Position" && rt.core_special && rt.domains == 0 && !rt.ext
            && !rt.restricted && doc::is_a(class_u.as_str(), "BasePart")
        {
            thread_local!(static CFRAME_KEY: rbx_dom_weak::Ustr = ustr("CFrame"));
            let cf_key = CFRAME_KEY.with(|k| *k);
            let pos = match i.properties.get(&cf_key) {
                Some(Variant::CFrame(cf)) => Vec3::new(cf.position.x, cf.position.y, cf.position.z),
                _ => match w.d().prop_key(r, cf_key) {
                    Some(Variant::CFrame(cf)) => Vec3::new(cf.position.x, cf.position.y, cf.position.z),
                    _ => Vec3::ZERO,
                },
            };
            Got::Position(pos)
        } else if !rt.plain {
            Got::Full(i.parent())
        } else {
            match rt.special {
                routes::Special::Name => {
                    if !w.raw_names.is_empty() {
                        if let Some(b) = w.raw_names.get(&r) {
                            Got::RawName(b.clone())
                        } else {
                            Got::Name(i.name.clone())
                        }
                    } else {
                        Got::Name(i.name.clone())
                    }
                }
                routes::Special::ClassName => Got::Class,
                routes::Special::Parent => Got::Parent(i.parent()),
                _ => match rt.prop {
                    Some(p) => match i.properties.get(&p.canon) {
                        // An unset object property yields to a same-named
                        // child (prop_get_plain): the full path.
                        Some(Variant::Ref(x)) if x.is_none() => Got::Full(i.parent()),
                        Some(Variant::Ref(x)) => Got::Parent(*x),
                        Some(v) => Got::Stored(v.clone(), p.enum_name),
                        // The class default (prop_get_plain's answer when it
                        // isn't an object property, which may yield to a
                        // child of the same name).
                        None => match w.d().prop_key(r, p.canon) {
                            Some(v) if !matches!(v, Variant::Ref(_)) => Got::Default(v, p.enum_name, p.canon),
                            _ => Got::Full(i.parent()),
                        },
                    },
                    None => Got::Full(i.parent()),
                },
            }
        };
        Ok((class_u, rt, got))
    })();
    let (class_u, rt, got) = match got {
        Ok(x) => x,
        Err(e) => return (Err(e), false),
    };
    let quiet = rt.quiet;
    let v = match got {
        Got::Full(parent) => {
            if rt.restricted {
                match security::index_hook(lua, r, key) {
                    Ok(Some(v)) => return (Ok(Fv::V(v)), false),
                    Ok(None) => {}
                    Err(e) => return (Err(e), false),
                }
            }
            return (index_routed(lua, r, key, class_u, parent, &rt).map(Fv::V), quiet);
        }
        Got::Name(name) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::Str(name)), quiet);
        }
        Got::RawName(bytes) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::Bytes(bytes)), quiet);
        }
        Got::Class => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::Static(class_u.as_str())), quiet);
        }
        Got::Position(pos) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::V(LVector3(pos).into_value())), true);
        }
        Got::Stored(Variant::String(s), _) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::Str(s)), quiet);
        }
        Got::Parent(p) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::Inst(p)), quiet);
        }
        Got::Stored(Variant::CFrame(cf), _) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            return (Ok(Fv::CFrame(Xform::from_cframe(&cf))), quiet);
        }
        Got::Stored(v, en) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            variant_to_lua(lua, &v, en)
        }
        Got::Default(Variant::CFrame(cf), _, canon) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            crate::lua_bridge::default_read(lua, class_u.as_str(), canon.as_str());
            return (Ok(Fv::CFrame(Xform::from_cframe(&cf))), quiet);
        }
        Got::Default(v, en, canon) => {
            rustudio_core::telemetry::touch(class_u.as_str(), key);
            crate::lua_bridge::default_read(lua, class_u.as_str(), canon.as_str());
            variant_to_lua(lua, &v, en)
        }
    };
    (v.map(Fv::V), quiet)
}

/// The cached userdata of instance `r` (the instance cache's weak table
/// slot), if it has one and access isn't blocked (else None: `inst_value`).
pub(crate) fn cached_inst_slot(lua: &Lua, r: Ref) -> Option<i64> {
    if domains::assets_cloud::scene::access_blocked(lua, r) {
        return None;
    }
    lua.app_data_ref::<Cache>()?.slots.get(&r).copied()
}

/// An argument of a native method, read off the Lua stack.
pub(crate) enum NArg<'a> {
    Nil,
    Bool(bool),
    Str(&'a str, i32),
    Inst(Ref),
    /// Anything else (the general dispatcher converts it).
    Other,
}

fn child_result(children: &[Ref]) -> Fv {
    match children {
        [] => Fv::NoChildren,
        [child] => Fv::OneChild(*child),
        children => Fv::Insts(children.to_vec()),
    }
}

/// Studio-style typed thunks for the hottest core methods, called from the
/// C `__namecall` with their arguments straight off the stack
/// (runtime_routes.rs `fast_namecall`): only when the method's route shows
/// the core implementation answers (no domain, no override, no gate) and
/// the arguments are the plain types it takes; else None, and the general
/// dispatcher runs. Answers as `call_method` would, and whether it was
/// quiet (nothing fired).
pub(crate) fn native_call(lua: &Lua, r: Ref, name: &str, atom: i32, args: &[NArg]) -> Option<mlua::Result<(Fv, bool)>> {
    let w = world(lua).ok()?;
    let instance = w.d().dom.get_by_ref(r)?;
    let class_u = instance.class;
    let rt = routes::route(class_u, name, atom);
    // WaitForChild on a child that is there: the Lua implementation
    // (`__rs_lua_methods.WaitForChild`) answers FindFirstChild's child at
    // once, without waiting; answered here without entering Lua. A missing
    // child (or a FindFirstChild a domain or gate takes) goes to Lua.
    if let Disp::LuaMethod("WaitForChild", _) = rt.disp {
        let Some(NArg::Str(child, _)) = args.first() else { return None };
        if rt.restricted || args.len() > 2 || !routes::find_first_child_core(class_u) {
            return None;
        }
        drop(w);
        let found = match find_named_child_plain(lua, r, child) {
            Ok(Some(c)) => Some((c, true)),
            // (an aliased service may be made: not quiet)
            Ok(None) => match find_named_child(lua, r, child) {
                Ok(c) => c.map(|c| (c, false)),
                Err(e) => return Some(Err(e)),
            },
            Err(e) => return Some(Err(e)),
        }?;
        rustudio_core::telemetry::touch(class_u.as_str(), name);
        return Some(Ok((Fv::Inst(found.0), found.1)));
    }
    let Disp::Method(m, _) = rt.disp else { return None };
    if rt.restricted || rt.overridable || rt.method.domains != 0 {
        return None;
    }
    let class = class_u.as_str();
    let str1 = || match args.first() {
        Some(NArg::Str(s, _)) => Some(*s),
        _ => None,
    };
    if m == "GetChildren" && rt.method.core && (args.is_empty() || matches!(args, [NArg::Nil])) {
        let hide_core = w.d().dom.root_ref() == r && security::hides_core_services(lua);
        let value = if hide_core {
            let d = w.d();
            let kids: Vec<Ref> = instance
                .children()
                .iter()
                .copied()
                .filter(|c| d.dom.get_by_ref(*c).is_none_or(|i| !security::is_hidden_service_class(&i.class)))
                .collect();
            child_result(&kids)
        } else {
            child_result(instance.children())
        };
        rustudio_core::telemetry::touch(class, name);
        return Some(Ok((value, true)));
    }
    // The same list as the general GetDescendants (call_method), pushed
    // as an Instance array through the weak cache instead of an mlua table
    // built one inst_value at a time.
    if m == "GetDescendants" && rt.method.core && (args.is_empty() || matches!(args, [NArg::Nil])) {
        let d = w.d();
        let refs: Vec<Ref> = if d.dom.root_ref() == r && security::hides_core_services(lua) {
            descendants_skip_hidden(d, r)
        } else {
            d.dom.descendants_of(r).map(|i| i.referent()).filter(|x| *x != r).collect()
        };
        rustudio_core::telemetry::touch(class, name);
        return Some(Ok((child_result(&refs), true)));
    }
    if rt.method.core && class_u == "Players" {
        let d = w.d();
        match (m, args) {
            ("GetPlayers", []) => {
                let mut players = instance.children().iter().copied()
                    .filter(|r| d.class_of(*r).is_some_and(|class| class == "Player"));
                let value = match (players.next(), players.next()) {
                    (Some(first), Some(second)) => Fv::Insts([first, second].into_iter().chain(players).collect()),
                    (Some(player), None) => Fv::OneChild(player),
                    _ => Fv::NoChildren,
                };
                rustudio_core::telemetry::touch(class, name);
                return Some(Ok((value, true)));
            }
            ("GetPlayerFromCharacter", [NArg::Inst(character)]) => {
                let player = instance.children().iter().copied().find(|r| {
                    matches!(d.prop(*r, "Character"), Some(Variant::Ref(model)) if model == *character)
                });
                rustudio_core::telemetry::touch(class, name);
                return Some(Ok((Fv::Inst(player.unwrap_or_else(Ref::none)), true)));
            }
            _ => {}
        }
    }
    if m == "FindFirstChild" && rt.method.core && instance.children().len() < CHILD_INDEX_MIN {
        let child_name = str1()?;
        if matches!(args.get(1), None | Some(NArg::Nil | NArg::Bool(false))) {
            let is_root = w.d().dom.root_ref() == r;
            let hide_core = is_root && security::hides_core_services(lua);
            let child = instance.children().iter().copied().find(|c| {
                w.d().dom.get_by_ref(*c).is_some_and(|i| {
                    i.name == child_name && !(hide_core && security::is_hidden_service_class(&i.class))
                })
            });
            // (`game:FindFirstChild("Run Service")`, a service by its
            // Roblox name: find_named_child's alias, the slow way)
            let aliased = child.is_none()
                && mech::service_class_for_name(child_name).is_some()
                && is_root;
            if !aliased {
                rustudio_core::telemetry::touch(class, name);
                return Some(Ok((Fv::Inst(child.unwrap_or_else(Ref::none)), true)));
            }
        }
    }
    if m == "GetAttribute" && rt.method.core {
        let name = str1()?;
        static ATTRS: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| ustr("Attributes"));
        let value = match instance.properties.get(&*ATTRS) {
            Some(Variant::Attributes(attributes)) => attributes.get(name),
            _ => None,
        };
        rustudio_core::telemetry::touch(class, m);
        return Some(match value {
            None => Ok((Fv::V(Value::Nil), true)),
            Some(Variant::Float64(value)) => Ok((Fv::V(Value::Number(*value)), true)),
            Some(Variant::Bool(value)) => Ok((Fv::V(Value::Boolean(*value)), true)),
            Some(Variant::Ref(target)) => {
                let target = (!target.is_none()).then_some(*target);
                drop(w);
                instance_handle::make_handle(lua, target).map(|value| (Fv::V(value), true))
            }
            Some(value) => {
                let value = value.clone();
                drop(w);
                variant_to_lua(lua, &value, None).map(|value| (Fv::V(value), true))
            }
        });
    }
    drop(w);
    if !rt.method.core {
        if m == "GetTagged" && rt.method.extended {
            let tag = str1()?;
            rustudio_core::telemetry::touch(class, name);
            return Some(ext::tagged(lua, tag).map(|refs| (Fv::Insts(refs), true)));
        }
        return None;
    }
    let out = match m {
        "IsA" => {
            let Some(NArg::Str(base, atom)) = args.first() else { return None };
            Ok((Fv::V(Value::Boolean(routes::is_a(class_u, base, *atom))), true))
        }
        "FindFirstChild" => {
            let n = str1()?;
            let rec = match args.get(1) {
                None | Some(NArg::Nil) => false,
                Some(NArg::Bool(b)) => *b,
                _ => return None,
            };
            let found = if rec {
                find_child(lua, r, |i| i.name == n, true)
            } else {
                find_named_child(lua, r, n)
            };
            found.map(|f| (Fv::Inst(f.unwrap_or_else(Ref::none)), true))
        }
        "FindFirstChildOfClass" => {
            let c = str1()?;
            find_child(lua, r, |i| i.class == c, false).map(|f| (Fv::Inst(f.unwrap_or_else(Ref::none)), true))
        }
        "FindFirstAncestorOfClass" => {
            let c = str1()?;
            find_ancestor(lua, r, |i| i.class == c).map(|f| (Fv::Inst(f.unwrap_or_else(Ref::none)), true))
        }
        "IsDescendantOf" => {
            match args.first() {
                None => return None,
                Some(NArg::Nil) => Ok((Fv::V(Value::Boolean(true)), true)),
                Some(NArg::Inst(o)) => {
                    let w = world(lua).ok()?;
                    Ok((Fv::V(Value::Boolean(w.d().is_ancestor(*o, r))), true))
                }
                _ => return None,
            }
        }
        "GetService" | "FindService" => {
            let c = str1()?;
            let c = c.split('\0').next().unwrap_or(c);
            if security::service_hidden(lua, c) {
                Ok((Fv::V(Value::Nil), true))
            } else {
                // (A service that exists is found without side effects:
                // nothing to flush after it.)
                let existing = world(lua).ok().and_then(|w| {
                    let d = w.d();
                    d.find_child(d.dom.root_ref(), c)
                });
                match existing {
                    Some(f) if !service_studio_only(lua, c) => Ok((Fv::Inst(f), true)),
                    _ => get_service(lua, c, m == "GetService").map(|f| (Fv::Inst(f.unwrap_or_else(Ref::none)), false)),
                }
            }
        }
        "GetPropertyChangedSignal" => {
            let p = str1()?;
            let p = p.split('\0').next().unwrap_or(p);
            let canon = match validate_prop_changed_signal(lua, r, class, p) {
                Ok(c) => c,
                Err(e) => return Some(Err(e)),
            };
            let mut buf = String::with_capacity(8 + canon.len());
            buf.push_str("Changed:");
            buf.push_str(&canon);
            signal(lua, r, &buf).map(|v| (Fv::V(v), true))
        }
        _ => return None,
    };
    rustudio_core::telemetry::touch(class, name);
    Some(out)
}

/// `inst.Parent = p` from the C `__newindex` when no domain or
/// runtime_ext takes Parent for the class (else None: the full path):
/// assigning the parent it has is a no-op, answered in one borrow.
/// Returns whether the write was quiet (nothing changed or fired).
fn parent_write(lua: &Lua, r: Ref, key: &str, atom: i32, p: Ref) -> Option<mlua::Result<bool>> {
    let (class_u, same, old_is_root) = {
        let w = world(lua).ok()?;
        let i = w.d().dom.get_by_ref(r)?;
        (i.class, i.parent() == p, i.parent() == w.d().dom.root_ref())
    };
    let rt = routes::route(class_u, key, atom);
    if !rt.plain_parent_write {
        return None;
    }
    rustudio_core::telemetry::touch(class_u.as_str(), key);
    // Domains whose newindex names Parent (testing's debugger objects) are
    // asked first, as in `newindex_routed`.
    if rt.ni_domains != 0 {
        let class = class_u.as_str();
        let taken = inst_value(lua, p)
            .and_then(|v| domains::newindex_masked(lua, r, class, key, &v, rt.ni_domains));
        match taken {
            Ok(false) => {}
            Ok(true) => return Some(Ok(false)),
            Err(e) => return Some(Err(e)),
        }
    }
    if same && !is_class_parent_locked(class_u.as_str(), old_is_root, security::internal(lua)) {
        return Some(Ok(true));
    }
    Some(script_set_parent(lua, r, p).map(|_| false))
}

/// A script's `inst.Parent = p`. A client script moving a Tool into or out
/// of a character equips or unequips it (ext::script_tool_move).
fn script_set_parent(lua: &Lua, r: Ref, p: Ref) -> mlua::Result<()> {
    let equip = ext::script_tool_move(lua, r, p)?;
    set_parent(lua, r, p)?;
    if let Some(request) = equip {
        world(lua)?.requests.equip.push(request);
    }
    Ok(())
}

/// Numeric Light.Brightness assignments use the usual property store and
/// change delivery, with no Lua value conversion or second World borrow.
fn brightness_write(lua: &Lua, r: Ref, atom: i32, value: f32) -> Option<mlua::Result<bool>> {
    let w = world(lua).ok()?;
    let instance = w.d().dom.get_by_ref(r)?;
    let class = instance.class.as_str();
    if !matches!(class, "PointLight" | "SpotLight" | "SurfaceLight") {
        return None;
    }
    let route = routes::route(instance.class, "Brightness", atom);
    let info = route.set?;
    if route.restricted
        || route.ni_domains != 0
        || route.ni_ext
        || info.read_only
        || info.acts
        || !matches!(info.ty, Some((VariantType::Float32, _)))
    {
        return None;
    }
    rustudio_core::telemetry::touch(class, "Brightness");
    let key = info.canon.as_str();
    crate::lua_bridge::plain_write(lua, class, key);
    let value = Variant::Float32(mech::setter_clamp(class, key, value).unwrap_or(value));
    let no_dispatch = w.now.is_empty();
    if instance.properties.get(&info.canon) == Some(&value) {
        return Some(Ok(no_dispatch));
    }
    let quiet = no_dispatch && !w.listening.contains(&r) && !w.item_changed && !rustudio_core::telemetry::on();
    Some(store_prop_in_world(lua, w, r, info.canon, value, true).map(|_| quiet))
}

/// A written value read straight off the Lua stack (`typed_write`).
#[derive(Clone, Copy)]
pub(crate) enum FastVal<'a> {
    Num(f64),
    Bool(bool),
    Vec3(Vec3),
    CFrame(Xform),
    Vec2(glam::Vec2),
    Color3([f32; 3]),
    UDim(LUDim),
    UDim2(LUDim2),
    /// A Lua string's bytes (a string property: Text, a Value's Value…).
    Str(&'a [u8]),
}

fn joint_pose_property(class: &str, name: &str) -> bool {
    match name {
        "Anchored" => doc::is_a(class, "BasePart"),
        "C0" | "C1" | "Enabled" | "Part0" | "Part1" => domains::world::part::poses_immediately(class),
        "Attachment0" | "Attachment1" => class == "RigidConstraint",
        _ => false,
    }
}

fn camera_zoom_opposite(class: &str, property: &str) -> Option<&'static str> {
    match (class, property) {
        ("Player" | "StarterPlayer", "CameraMinZoomDistance") => Some("CameraMaxZoomDistance"),
        ("Player" | "StarterPlayer", "CameraMaxZoomDistance") => Some("CameraMinZoomDistance"),
        _ => None,
    }
}

#[inline]
fn clamp_part_size(v: Vec3) -> Vector3 {
    // Studio clamps finite BasePart.Size axes to [0.001, 2048] studs.
    let c = |x: f32| if x.is_finite() { x.clamp(0.001, 2048.0) } else { x };
    Vector3::new(c(v.x), c(v.y), c(v.z))
}

/// `inst.key = value` for a reflected property stored as given: no domain,
/// runtime_ext or capability rule takes the member, it isn't one of
/// newindex_routed's own (Name, Parent, Attachment / BasePart frames, a
/// script's Enabled / Disabled, Humanoid.Health, FontSize), and `value`
/// is already the property's type. The value is converted, clamped and
/// stored as `newindex_routed` does, without making an mlua `Value` or
/// looking the World up again; an unchanged value is not stored again
/// (it fires nothing either way). Some(quiet): done (quiet: nothing can
/// have been fired); None: take the full path.
pub(crate) fn typed_write(lua: &Lua, r: Ref, key: &str, atom: i32, val: FastVal<'_>) -> Option<mlua::Result<bool>> {
    if domains::route_check_on() {
        return None;
    }
    let w = world(lua).ok()?;
    let instance = w.d().dom.get_by_ref(r)?;
    let class_u = instance.class;
    let route = routes::route(class_u, key, atom);
    let info = route.set?;
    let ext_bypass = key == "CFrame"
        && doc::is_a(class_u.as_str(), "BasePart")
        && matches!(
            val,
            FastVal::CFrame(x)
                if x.pos.is_finite()
                    && x.rot.x_axis.is_finite()
                    && x.rot.y_axis.is_finite()
                    && x.rot.z_axis.is_finite()
        );
    if route.restricted
        || route.ni_domains != 0
        || (route.ni_ext && !ext_bypass)
        || route.special != routes::Special::None
        || route.set_attachment
        || route.prop.is_some_and(|p| p.hidden)
        || info.read_only
        // (sets all four corner radii too: newindex_routed)
        || class_u == "UICorner"
        || class_u == "Debris"
        || class_u == "Player"
    {
        return None;
    }
    let class = class_u.as_str();
    if route.set_part {
        // BasePart.Position (newindex_routed's set_part): the part moves,
        // keeping its turn; stored as its CFrame. Only when nothing hears
        // Changed (that path fires Position after CFrame).
        let FastVal::Vec3(v) = val else { return None };
        if key != "Position"
            || w.listening.contains(&r)
            || w.item_changed
            || rustudio_core::telemetry::on()
            || domains::world::part::with_graph(w.d(), |g| g.has_joints(r))
        {
            return None;
        }
        static CFRAME: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| ustr("CFrame"));
        let rot = match w.d().prop_key(r, *CFRAME) {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).rot,
            _ => glam::Mat3::IDENTITY,
        };
        let value = Variant::CFrame(Xform { pos: v, rot }.to_cframe());
        rustudio_core::telemetry::touch(class, key);
        let no_dispatch = w.now.is_empty();
        if instance.properties.get(&*CFRAME) == Some(&value) {
            return Some(Ok(no_dispatch));
        }
        return Some(store_prop_in_world(lua, w, r, *CFRAME, value, true).map(|_| no_dispatch));
    }
    let canon = info.canon.as_str();
    // (A plugin writing Source asks the store first: newindex_entry.)
    if key == "FontSize" || canon == "Disabled" || canon == "Source" || (canon == "Health" && class == "Humanoid")
        || (class == "ScreenGui" && matches!(canon, "IgnoreGuiInset" | "ScreenInsets"))
        || camera_zoom_opposite(class, canon).is_some()
    {
        return None;
    }
    let (ty, _) = info.ty?;
    // The same text again: nothing to convert or store (React-lua writes
    // every prop of an element it updates).
    if let (VariantType::String, FastVal::Str(b)) = (ty, val) {
        if matches!(instance.properties.get(&info.canon), Some(Variant::String(s)) if s.as_bytes() == b) {
            rustudio_core::telemetry::touch(class, key);
            if !info.acts {
                crate::lua_bridge::plain_write(lua, class, canon);
            }
            return Some(Ok(w.now.is_empty()));
        }
    }
    let value = match (ty, val) {
        (VariantType::Float32, FastVal::Num(n)) => {
            let f = n as f32;
            Variant::Float32(mech::setter_clamp(class, canon, f).unwrap_or(f))
        }
        (VariantType::Float64, FastVal::Num(n)) => Variant::Float64(n),
        (VariantType::Int32, FastVal::Num(n)) => Variant::Int32(n.round() as i32),
        (VariantType::Int64, FastVal::Num(n)) => Variant::Int64(n.round() as i64),
        (VariantType::Bool, FastVal::Bool(b)) => Variant::Bool(b),
        (VariantType::Vector3, FastVal::Vec3(v)) => {
            if canon == "Size" && doc::is_a(class, "BasePart") {
                if !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite() {
                    return Some(Ok(w.now.is_empty()));
                }
                Variant::Vector3(clamp_part_size(v))
            } else {
                Variant::Vector3(Vector3::new(v.x, v.y, v.z))
            }
        }
        (VariantType::CFrame, FastVal::CFrame(x)) => Variant::CFrame(stored_cframe_for(class, canon, x).to_cframe()),
        (VariantType::Vector2, FastVal::Vec2(v)) => Variant::Vector2(Vector2::new(v.x, v.y)),
        (VariantType::Color3 | VariantType::Color3uint8, FastVal::Color3(c)) => {
            // (As lua_to_variant: a property stored as Color3uint8 stays
            // one.)
            let c3 = Color3::new(c[0], c[1], c[2]);
            let uint8 = ty == VariantType::Color3uint8
                || match instance.properties.get(&info.canon) {
                    Some(v) => matches!(v, Variant::Color3uint8(_)),
                    None => matches!(w.d().prop_key(r, info.canon), Some(Variant::Color3uint8(_))),
                };
            if uint8 {
                Variant::Color3uint8(pack_color3uint8(c3))
            } else {
                Variant::Color3(c3)
            }
        }
        (VariantType::UDim, FastVal::UDim(x)) => Variant::UDim(UDim::new(x.scale, x.offset)),
        (VariantType::UDim2, FastVal::UDim2(x)) => {
            Variant::UDim2(UDim2::new(UDim::new(x.x.scale, x.x.offset), UDim::new(x.y.scale, x.y.offset)))
        }
        // (As lua_text: invalid UTF-8 keeps its valid runs.)
        (VariantType::String, FastVal::Str(b)) => Variant::String(match std::str::from_utf8(b) {
            Ok(t) => t.to_owned(),
            Err(_) => b.utf8_chunks().map(|c| c.valid()).collect(),
        }),
        _ => return None,
    };
    rustudio_core::telemetry::touch(class, key);
    if !info.acts {
        crate::lua_bridge::plain_write(lua, class, canon);
    }
    let no_dispatch = w.now.is_empty();
    if instance.properties.get(&info.canon) == Some(&value)
        || (matches!(value, Variant::CFrame(_)) && w.d().prop_key(r, info.canon).as_ref() == Some(&value))
    {
        return Some(Ok(no_dispatch));
    }
    // A part's CFrame carries its assembly (carry_assembly, after the store).
    let carry = if canon == "CFrame" && doc::is_a(class, "BasePart") {
        match instance.properties.get(&info.canon) {
            Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(cf)),
            _ => return None,
        }
    } else {
        None
    };
    let quiet = no_dispatch && !w.listening.contains(&r) && !w.item_changed && !rustudio_core::telemetry::on();
    // Nothing to fire or record for the change history: the value goes
    // into its slot in place (store_prop_in_world's changed path with no
    // listener, outside Edit; ScreenGui's twinned inset properties excepted).
    let mut w = w;
    if quiet && w.mode != RunMode::Edit && class_u != "ScreenGui"
        && canon != "CanvasPosition"
        && !joint_pose_property(class, canon) && store_in_place(&mut w, r, info.canon, &value)
    {
        if carry.is_some() {
            drop(w);
            return Some(carry_assembly(lua, r, carry).map(|_| true));
        }
        return Some(Ok(true));
    }
    let done = store_prop_in_world(lua, w, r, info.canon, value, true).map(|_| quiet);
    if done.is_ok() && carry.is_some() {
        return Some(carry_assembly(lua, r, carry).map(|_| quiet));
    }
    Some(done)
}

/// Zero-lock direct-from-stack quiet property write for `fast_newindex`.
/// Handles in-place updates (no listeners, no immediate flush, not Edit mode, no joints on BasePart)
/// without `with_current_state`, `ReentrantMutex`, `Arc`, or `catch_unwind`.
/// Returns `true` when completed, `false` to fall back to `typed_write` / `newindex_entry`.
pub(crate) fn typed_write_direct(
    w: &mut World,
    r: Ref,
    class_u: rbx_dom_weak::Ustr,
    key: &str,
    atom: i32,
    val: FastVal<'_>,
) -> bool {
    if !w.now.is_empty() || w.mode == RunMode::Edit || w.item_changed || (w.side == Side::Server && w.has_peer) {
        return false;
    }
    let route = routes::route(class_u, key, atom);
    let Some(info) = route.set else { return false };
    let ext_bypass = key == "CFrame"
        && doc::is_a(class_u.as_str(), "BasePart")
        && matches!(
            val,
            FastVal::CFrame(x)
                if x.pos.is_finite()
                    && x.rot.x_axis.is_finite()
                    && x.rot.y_axis.is_finite()
                    && x.rot.z_axis.is_finite()
        );
    if route.restricted
        || route.ni_domains != 0
        || (route.ni_ext && !ext_bypass)
        || route.special != routes::Special::None
        || route.set_attachment
        || route.prop.is_some_and(|p| p.hidden)
        || info.read_only
        || class_u == "UICorner"
        || class_u == "ScreenGui"
        || class_u == "Debris"
        || class_u == "Player"
    {
        return false;
    }
    let class = class_u.as_str();
    if route.set_part {
        let FastVal::Vec3(v) = val else { return false };
        if key != "Position"
            || w.listening.contains(&r)
            || domains::world::part::with_graph(w.d(), |g| g.has_joints(r))
        {
            return false;
        }
        static CFRAME: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| ustr("CFrame"));
        let cf_key = *CFRAME;
        let rot = match w.d().prop_key(r, cf_key) {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).rot,
            _ => glam::Mat3::IDENTITY,
        };
        let value = Variant::CFrame(Xform { pos: v, rot }.to_cframe());
        let Some(inst) = w.d().dom.get_by_ref(r) else { return false };
        if inst.properties.get(&cf_key) == Some(&value) {
            return true;
        }
        return store_in_place(w, r, cf_key, &value);
    }
    let canon = info.canon.as_str();
    if key == "FontSize"
        || canon == "Disabled"
        || canon == "Source"
        || canon == "CanvasPosition"
        || (canon == "Health" && class == "Humanoid")
        || camera_zoom_opposite(class, canon).is_some()
        || joint_pose_property(class, canon)
    {
        return false;
    }
    let Some((ty, _)) = info.ty else { return false };
    let Some(inst) = w.d().dom.get_by_ref(r) else { return false };
    // Fast in-place String write (reuses existing String capacity, zero heap allocation;
    // also handles first-time insert on newly created quiet GUI/Value instances).
    if let (VariantType::String, FastVal::Str(b)) = (ty, val) {
        if matches!(inst.properties.get(&info.canon), Some(Variant::String(s)) if s.as_bytes() == b) {
            return true;
        }
        if w.listening.contains(&r) {
            return false;
        }
        let Ok(text) = std::str::from_utf8(b) else { return false };
        let d = w.dm();
        if let Some(i) = d.dom.get_by_ref_mut(r) {
            if let Some(Variant::String(slot)) = i.properties.get_mut(&info.canon) {
                slot.clear();
                slot.push_str(text);
                d.mark_prop(r, info.canon);
                return true;
            }
            if !info.acts
                && matches!(
                    class,
                    "Frame" | "TextLabel" | "TextButton" | "ImageLabel" | "ImageButton"
                        | "ScrollingFrame" | "CanvasGroup" | "Folder" | "StringValue"
                )
            {
                i.properties.insert(info.canon, Variant::String(text.to_string()));
                d.mark_prop(r, info.canon);
                return true;
            }
        }
        return false;
    }
    let value = match (ty, val) {
        (VariantType::Float32, FastVal::Num(n)) => {
            let f = n as f32;
            Variant::Float32(mech::setter_clamp(class, canon, f).unwrap_or(f))
        }
        (VariantType::Float64, FastVal::Num(n)) => Variant::Float64(n),
        (VariantType::Int32, FastVal::Num(n)) => Variant::Int32(n as i32),
        (VariantType::Int64, FastVal::Num(n)) => Variant::Int64(n as i64),
        (VariantType::Bool, FastVal::Bool(b)) => Variant::Bool(b),
        (VariantType::Vector3, FastVal::Vec3(v)) => {
            if canon == "Size" && doc::is_a(class, "BasePart") {
                if !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite() {
                    return true;
                }
                Variant::Vector3(Vector3::new(
                    v.x.clamp(0.001, 2048.0),
                    v.y.clamp(0.001, 2048.0),
                    v.z.clamp(0.001, 2048.0),
                ))
            } else {
                Variant::Vector3(Vector3::new(v.x, v.y, v.z))
            }
        }
        (VariantType::CFrame, FastVal::CFrame(x)) => Variant::CFrame(stored_cframe_for(class, canon, x).to_cframe()),
        (VariantType::Vector2, FastVal::Vec2(v)) => Variant::Vector2(Vector2::new(v.x, v.y)),
        (VariantType::Color3 | VariantType::Color3uint8, FastVal::Color3(c)) => {
            let c3 = Color3::new(c[0], c[1], c[2]);
            let uint8 = ty == VariantType::Color3uint8
                || match inst.properties.get(&info.canon) {
                    Some(v) => matches!(v, Variant::Color3uint8(_)),
                    None => matches!(w.d().prop_key(r, info.canon), Some(Variant::Color3uint8(_))),
                };
            if uint8 {
                Variant::Color3uint8(pack_color3uint8(c3))
            } else {
                Variant::Color3(c3)
            }
        }
        (VariantType::UDim, FastVal::UDim(x)) => Variant::UDim(UDim::new(x.scale, x.offset)),
        (VariantType::UDim2, FastVal::UDim2(x)) => {
            Variant::UDim2(UDim2::new(UDim::new(x.x.scale, x.x.offset), UDim::new(x.y.scale, x.y.offset)))
        }
        _ => return false,
    };
    if inst.properties.get(&info.canon) == Some(&value)
        || (matches!(value, Variant::CFrame(_)) && w.d().prop_key(r, info.canon).as_ref() == Some(&value))
    {
        return true;
    }
    if w.listening.contains(&r) {
        return false;
    }
    if canon == "CFrame" && doc::is_a(class, "BasePart") {
        if domains::world::part::with_graph(w.d(), |g| g.has_joints(r)) {
            return false;
        }
    }
    if store_in_place(w, r, info.canon, &value) {
        return true;
    }
    if !info.acts
        && matches!(
            class,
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
                | "IntValue"
                | "NumberValue"
                | "BoolValue"
                | "Color3Value"
                | "Vector3Value"
                | "CFrameValue"
        )
    {
        let d = w.dm();
        if let Some(i) = d.dom.get_by_ref_mut(r) {
            i.properties.insert(info.canon, value);
            d.mark_prop(r, info.canon);
            return true;
        }
    }
    false
}

/// Replaces a property's stored (or class-shared) value with `value`,
/// known to differ, and marks it as `store_prop_in_world` would; false
/// (nothing done) when the instance has no value for it at all.
fn store_in_place(w: &mut World, r: Ref, key: rbx_dom_weak::Ustr, value: &Variant) -> bool {
    let d = w.dm();
    let Some(slot) = d.dom.get_by_ref_mut(r).and_then(|i| i.properties.get_mut(&key)) else {
        return false;
    };
    match (slot, value) {
        (Variant::String(dst), Variant::String(src)) => {
            dst.clear();
            dst.push_str(src);
        }
        (slot, value) => *slot = value.clone(),
    }
    d.mark_prop(r, key);
    if !w.vf_cameras.is_empty() || key == "CurrentCamera" {
        mirror_vf_camera(w, r, key.as_str());
    }
    if w.side == Side::Server && w.has_peer {
        w.record(RepOp::Prop(r, key.as_str().to_string()));
    }
    true
}

/// Keeps a ViewportFrame's `CameraCFrame` / `CameraFieldOfView` (radians)
/// a copy of its CurrentCamera's CFrame and FieldOfView, as Roblox does
/// (gui.rs `vf_camera` has the evidence): after its CurrentCamera is set
/// (nil: the identity CFrame and 70°) and after that camera's CFrame or
/// FieldOfView changes. The frame draws from them when the camera is not
/// in the drawn document: a Camera no instance parents (a script's
/// `Instance.new("Camera")` only set as CurrentCamera) never is.
fn mirror_vf_camera(w: &mut World, r: Ref, name: &str) {
    let class = w.d().class_of(r);
    let frames: Vec<Ref> = match (name, class.as_deref()) {
        ("CurrentCamera", Some("ViewportFrame")) => {
            for list in w.vf_cameras.values_mut() {
                list.retain(|f| *f != r);
            }
            w.vf_cameras.retain(|_, list| !list.is_empty());
            if let Some(Variant::Ref(c)) = w.d().prop(r, "CurrentCamera") {
                if c.is_some() {
                    w.vf_cameras.entry(c).or_default().push(r);
                }
            }
            vec![r]
        }
        ("CFrame" | "FieldOfView", Some("Camera")) => match w.vf_cameras.get(&r) {
            Some(list) => list.clone(),
            None => return,
        },
        _ => return,
    };
    for f in frames {
        let cam = match w.d().prop(f, "CurrentCamera") {
            Some(Variant::Ref(c)) if w.d().exists(c) => Some(c),
            _ => None,
        };
        let cf = cam.and_then(|c| match w.d().prop(c, "CFrame") {
            Some(Variant::CFrame(cf)) => Some(cf),
            _ => None,
        });
        let cf = cf.unwrap_or_else(|| rbx_dom_weak::types::CFrame::new(
            rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
            rbx_dom_weak::types::Matrix3::identity(),
        ));
        let fov = match cam.and_then(|c| w.d().prop(c, "FieldOfView")) {
            Some(Variant::Float32(f)) => f,
            _ => 70.0,
        };
        let d = w.dm();
        if let Some(i) = d.dom.get_by_ref_mut(f) {
            i.properties.insert(ustr("CameraCFrame"), Variant::CFrame(cf));
            i.properties.insert(ustr("CameraFieldOfView"), Variant::Float32(fov.to_radians()));
        }
        d.mark_prop(f, ustr("CameraCFrame"));
        d.mark_prop(f, ustr("CameraFieldOfView"));
    }
}

/// `inst.key = value` from a script (the Instance `__newindex`): the
/// capability gates for members a rule names, then `newindex`.
fn newindex_entry(lua: &Lua, r: Ref, key: &str, value: Value, atom: i32) -> mlua::Result<()> {
    actor_vm::require_serial(lua)?;
    let (class_u, _) = inst_class(lua, r)?;
    let rt = routes::route(class_u, key, atom);
    // Inside a simulation callback, a property without simulation access on
    // an instance in the DataModel (sim_access.rs).
    if in_simulation() {
        sim_access::check_write(lua, r, rt.sim_write)?;
    }
    if rt.restricted {
        security::newindex_hook(lua, r, key)?;
    }
    if security::is_sandboxed(lua) {
        security::sandbox_check_write(lua, r, class_u.as_str(), key, &value)?;
    }
    // A plugin writing a script's source asks the store's permission check
    // (Studio's script-injection permission for installed plugins).
    // (Unanswered: the write is held until the prompt's answer.)
    if key == "Source" && security::current(lua) == security::PLUGIN_IDENT {
        if domains::hold_source_write(lua, r, &value)? {
            return Ok(());
        }
    }
    newindex_routed(lua, r, key, value, class_u, &rt)
}

fn index(lua: &Lua, r: Ref, key: &str) -> mlua::Result<Value> {
    let (class_u, parent) = inst_class(lua, r)?;
    index_routed(lua, r, key, class_u, parent, &routes::route(class_u, key, -1))
}

fn index_routed(
    lua: &Lua,
    r: Ref,
    key: &str,
    class_u: rbx_dom_weak::Ustr,
    parent: Ref,
    rt: &routes::Route,
) -> mlua::Result<Value> {
    let class: &str = class_u.as_str();
    rustudio_core::telemetry::touch(class, key);
    match rt.special {
        routes::Special::None => {}
        routes::Special::Name => {
            let w = world(lua)?;
            let bytes = w
                .d()
                .dom
                .get_by_ref(r)
                .map(|i| w.name_bytes(r, i.name.as_bytes()))
                .unwrap_or(b"");
            return Ok(Value::String(lua.create_string(bytes)?));
        }
        routes::Special::ClassName => return Ok(Value::String(lua.create_string(class)?)),
        routes::Special::Parent => return inst_value(lua, parent),
        routes::Special::ScriptEnabled => return Ok(Value::Boolean(script_enabled_here(lua, r)?)),
    }
    match rt.disp {
        // Callbacks can only be set by game scripts: Studio's __index (Luau
        // bridge) refuses to read one, set or not. CoreScripts
        // (RobloxScriptSecurity) may read callbacks like TextChatService's
        // OnChatWindowAdded / OnBubbleAdded to invoke developer hooks.
        Disp::Callback => {
            if security::current(lua) >= security::CORE {
                return Ok(cache(lua)?
                    .callbacks
                    .get(&(r, key.to_string()))
                    .map(|(f, _, _)| Value::Function(f.clone()))
                    .unwrap_or(Value::Nil));
            }
            return Err(rt_err(format!(
                "{key} is a callback member of {class}; you can only set the callback value, get is not available"
            )));
        }
        Disp::LuaMethod(method, base) => {
            return Ok(Value::Function(lua_method_fn(lua, method, base, ext::deprecated_name(key))?));
        }
        Disp::Method(method, base) => {
            return Ok(Value::Function(method_fn(lua, method, base, ext::deprecated_name(key))?));
        }
        Disp::Event => {
            crate::lua_bridge::event_used(lua, class, key);
            return signal(lua, r, key);
        }
        Disp::Other => {}
    }
    // Only the handlers that can answer this member (runtime_routes.rs).
    if rt.domains != 0 || domains::route_check_on() {
        if let Some(v) = domains::prop_get_masked(lua, r, class, key, rt.domains)? {
            return Ok(v);
        }
    }
    if rt.ext {
        if let Some(v) = ext::prop_get(lua, r, class, key)? {
            return Ok(v);
        }
    } else if domains::route_check_on() {
        if let Ok(Some(_)) | Err(_) = ext::prop_get(lua, r, class, key) {
            eprintln!("ROUTE MISS ext answers {class}.{key}");
        }
    }
    if let Some(v) = prop_get_routed(lua, r, class, key, rt.core_special, rt.prop)? {
        return Ok(v);
    }
    // Old lowercase spellings (sound:play, player:isFriendsWith) reach the
    // real capitalised member before any stub of the deprecated name; only
    // the ones Roblox has (in the API dump): `frame.transparency` is a child
    // named "transparency" there (VFX Suite's buttons), not Transparency.
    let api_alias = |c: &str| rustudio_core::api::get().map_or(true, |a| a.lookup(c, key).is_some());
    if let Some(cap) = capitalized(key).filter(|c| real_member(&class, c) && api_alias(&class)) {
        if key == "loadAsset" && class == "InsertService" {
            if let Disp::Method(method, base) = routes::route(class_u, &cap, -1).disp {
                return Ok(Value::Function(method_fn(lua, method, base, Some("loadAsset"))?));
            }
            if let Disp::LuaMethod(method, base) = routes::route(class_u, &cap, -1).disp {
                return Ok(Value::Function(lua_method_fn(lua, method, base, Some("loadAsset"))?));
            }
        }
        return index(lua, r, &cap);
    }
    // UICorner's per-corner radii (in the API dump; the reflection database
    // predates them): a corner nothing set reads the corner radius.
    if class == "UICorner" && UICORNER_RADII.contains(&key) {
        let v = {
            let w = world(lua)?;
            w.d().prop(r, key).or_else(|| w.d().prop(r, "CornerRadius"))
        };
        return match v {
            Some(v) => variant_to_lua(lua, &v, None),
            None => Ok(Value::Nil),
        };
    }
    // A member rustudio has no behaviour for yet still exists (crates/rustudio-engine/src/stubs.rs);
    // members come before children, as in Roblox.
    if let Some(v) = stubs::index(lua, r, &class, key)? {
        return Ok(v);
    }
    if let Some(c) = find_named_child(lua, r, key)? {
        return inst_value(lua, c);
    }
    // Old scripts use lowercase names (script.parent, game.workspace).
    if let Some(cap) = capitalized(key) {
        if let Ok(v) = index(lua, r, &cap) {
            return Ok(v);
        }
    }
    crate::lua_bridge::gap(lua, "missing", &class, key);
    Err(not_member(lua, r, &class, key))
}

/// Whether rustudio itself implements `name` on `class` (a method, an event
/// or a reflected property), as opposed to answering it with a stub.
fn real_member(class: &str, name: &str) -> bool {
    let names = &*METHOD_NAMES;
    names.lua.get(name).is_some_and(|bases| bases.iter().any(|b| doc::is_a(class, b)))
        || names.rust.get(name).is_some_and(|bases| bases.iter().any(|(b, _)| doc::is_a(class, b)))
        || event_exists(class, name)
        || ext::event_exists(class, name)
        || domains::event_exists(class, name)
        || prop_desc(class, name).is_some()
}

/// "parent" → "Parent" for keys starting lowercase.
fn capitalized(key: &str) -> Option<String> {
    let mut c = key.chars();
    let first = c.next()?;
    first
        .is_ascii_lowercase()
        .then(|| first.to_ascii_uppercase().to_string() + c.as_str())
}

fn part_xform(lua: &Lua, r: Ref) -> mlua::Result<Xform> {
    Ok(match world(lua)?.d().prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
    })
}

/// An Attachment's frame in its part (CFrame) and the part's frame in the
/// world (identity when it isn't on a part yet, as in Roblox).
fn attachment_frames(lua: &Lua, r: Ref) -> mlua::Result<(Xform, Xform)> {
    let w = world(lua)?;
    let d = w.d();
    let local = match d.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
    };
    // Bone.WorldCFrame / Bone.WorldPosition stays in bind pose (whereas
    // Bone.TransformedWorldCFrame applies ancestor & self Bone.Transform).
    // A regular Attachment parented under a Bone follows the posed Bone.Transform.
    let transformed = d.class_of(r).map(|c| c.as_str()) != Some("Bone");
    let part = rustudio_core::attachment::parent(d, r, transformed).unwrap_or(Xform {
        pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY,
    });
    Ok((local, part))
}

fn compose(a: &Xform, b: &Xform) -> Xform {
    Xform {
        pos: a.apply(b.pos),
        rot: a.rot * b.rot,
    }
}

fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let rt = routes::route(ustr(class), key, -1);
    prop_get_routed(lua, r, class, key, rt.core_special, rt.prop)
}

/// The core read: computed frames and the like (`special`), else the
/// stored or default value of the reflected property `prop`.
fn prop_get_routed(
    lua: &Lua,
    r: Ref,
    class: &str,
    key: &str,
    special: bool,
    prop: Option<routes::PropInfo>,
) -> mlua::Result<Option<Value>> {
    if special {
        if let Some(v) = prop_get_special(lua, r, class, key)? {
            return Ok(Some(v));
        }
    }
    prop_get_plain(lua, r, class, key, prop)
}

fn prop_get_special(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    // A text object's Font is its FontFace's Enum.Font item (font_enum.rs);
    // a file from before FontFace keeps only Font.
    if key == "Font" && crate::font_enum::has_font_view(class) {
        let v = {
            let w = world(lua)?;
            let d = w.d();
            let stored = |n: &str| {
                d.dom.get_by_ref(r).and_then(|i| i.properties.get(&rbx_dom_weak::ustr(n)).cloned())
            };
            match (stored("FontFace"), stored("Font")) {
                (Some(Variant::Font(f)), _) => crate::font_enum::enum_of_face(&f),
                (_, Some(Variant::Enum(e))) => e.to_u32(),
                _ => match d.prop(r, "FontFace") {
                    Some(Variant::Font(f)) => crate::font_enum::enum_of_face(&f),
                    _ => 0,
                },
            }
        };
        return Ok(Some(variant_to_lua(lua, &Variant::Enum(Enum::from_u32(v)), Some("Font"))?));
    }
    if class == "Bone" && matches!(key, "TransformedCFrame" | "TransformedWorldCFrame") {
        let d = world(lua)?;
        let xf = if key == "TransformedCFrame" { rustudio_core::attachment::local(d.d(), r, true) }
            else { rustudio_core::attachment::world(d.d(), r, true).unwrap_or(rustudio_core::attachment::local(d.d(), r, true)) };
        return Ok(Some(LCFrame(xf).into_lua(lua)?));
    }
    if doc::is_a(class, "Attachment")
        && matches!(
            key,
            "WorldCFrame" | "WorldPosition" | "WorldOrientation" | "Position" | "Orientation"
            | "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis"
        )
    {
        let (local, part) = attachment_frames(lua, r)?;
        let worldf = compose(&part, &local);
        let v = match key {
            "WorldCFrame" => {
                return Ok(Some(crate::ltypes::LCFrame(worldf).into_lua(lua)?))
            }
            "WorldPosition" => worldf.pos,
            "WorldOrientation" => worldf.orientation_deg(),
            "Position" => local.pos,
            "Axis" => local.rot.x_axis,
            "SecondaryAxis" => local.rot.y_axis,
            "WorldAxis" => worldf.rot.x_axis,
            "WorldSecondaryAxis" => worldf.rot.y_axis,
            _ => local.orientation_deg(),
        };
        return Ok(Some(LVector3(v).into_value()));
    }
    if doc::is_a(class, "GuiBase3d") {
        match key {
            "Color" => {
                let rgb = match world(lua)?.d().prop(r, "Color3") {
                    Some(Variant::Color3(c)) => {
                        let c = Color3uint8::from(c);
                        [c.r, c.g, c.b]
                    }
                    Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
                    _ => match world(lua)?.d().prop(r, "Color") {
                        Some(Variant::BrickColor(b)) => {
                            let c = b.to_color3uint8();
                            [c.r, c.g, c.b]
                        }
                        _ => [13, 105, 172],
                    },
                };
                return Ok(Some(Value::UserData(
                    lua.create_userdata(LBrickColor(nearest_brick(rgb)))?,
                )));
            }
            "Color3" => {
                let c = match world(lua)?.d().prop(r, "Color3") {
                    Some(Variant::Color3(c)) => Some([c.r, c.g, c.b]),
                    Some(Variant::Color3uint8(c)) => {
                        Some([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0])
                    }
                    _ => match world(lua)?.d().prop(r, "Color") {
                        Some(Variant::BrickColor(b)) => {
                            let u = b.to_color3uint8();
                            Some([u.r as f32 / 255.0, u.g as f32 / 255.0, u.b as f32 / 255.0])
                        }
                        _ => None,
                    },
                };
                if let Some([cr, cg, cb]) = c {
                    return Ok(Some(Value::UserData(
                        lua.create_userdata(LColor3([cr, cg, cb]))?,
                    )));
                }
            }
            _ => {}
        }
    }
    if doc::is_a(class, "BasePart") {
        match key {
            "Position" | "Orientation" | "Rotation" => {
                let xf = part_xform(lua, r)?;
                let v = match key {
                    "Position" => xf.pos,
                    "Rotation" => rustudio_core::math::cf32::part_degrees(xf.rotation_deg()),
                    _ => rustudio_core::math::cf32::part_degrees(xf.orientation_deg()),
                };
                return Ok(Some(LVector3(v).into_value()));
            }
            "BrickColor" => {
                let rgb = match world(lua)?.d().prop(r, "Color") {
                    Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
                    Some(Variant::Color3(c)) => {
                        let c = Color3uint8::from(c);
                        [c.r, c.g, c.b]
                    }
                    _ => [163, 162, 165],
                };
                return Ok(Some(Value::UserData(
                    lua.create_userdata(LBrickColor(nearest_brick(rgb)))?,
                )));
            }
            "AssemblyLinearVelocity" => {
                let v = world(lua)?
                    .velocities
                    .get(&r)
                    .copied()
                    .unwrap_or(Vec3::ZERO);
                return Ok(Some(LVector3(v).into_value()));
            }
            "Velocity" => {
                let (v, doc_id) = {
                    let w = world(lua)?;
                    (
                        w.velocities.get(&r).copied().unwrap_or(Vec3::ZERO),
                        w.d().id,
                    )
                };
                let (spin, com) = rustudio_physics::physics::live::with_stats(doc_id, |s| {
                    s.spin.get(&r).copied()
                })
                .flatten()
                .unwrap_or((Vec3::ZERO, Vec3::ZERO));
                let pt_v = if spin != Vec3::ZERO {
                    let pos = part_xform(lua, r)?.pos;
                    v + spin.cross(pos - com)
                } else {
                    v
                };
                return Ok(Some(LVector3(pt_v).into_value()));
            }
            _ => {}
        }
    }
    if doc::is_a(class, "GuiObject") {
        let color3_prop = match key {
            "BackgroundColor" => Some("BackgroundColor3"),
            "BorderColor" => Some("BorderColor3"),
            "TextColor" if matches!(class, "TextLabel" | "TextButton" | "TextBox") => Some("TextColor3"),
            _ => None,
        };
        if let Some(c3_key) = color3_prop {
            let stored = world(lua)?.d().prop(r, c3_key);
            let rgb = match stored {
                Some(Variant::Color3(c)) => [c.r, c.g, c.b],
                Some(Variant::Color3uint8(c)) => [
                    f32::from(c.r) / 255.0,
                    f32::from(c.g) / 255.0,
                    f32::from(c.b) / 255.0,
                ],
                _ => [163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0],
            };
            return Ok(Some(Value::UserData(
                lua.create_userdata(LBrickColor(nearest_brick_f32(rgb)))?,
            )));
        }
    }
    Ok(None)
}

fn prop_get_plain(
    lua: &Lua,
    r: Ref,
    class: &str,
    key: &str,
    prop: Option<routes::PropInfo>,
) -> mlua::Result<Option<Value>> {
    // (set_callback keeps only these)
    if matches!(key, "OnInvoke" | "OnServerInvoke" | "OnClientInvoke") {
        if let Some((f, _, _)) = cache(lua)?.callbacks.get(&(r, key.to_string())) {
            return Ok(Some(Value::Function(f.clone())));
        }
    }
    // A property scripts can't see (reflection NotScriptable, e.g.
    // Instance.Attributes): a child of that name answers, as in Studio.
    // A game's `require(Packages.Attributes)` got nil here and its
    // whole player setup failed (2026-11-21).
    if prop.is_some_and(|p| p.hidden) && !security::internal(lua) && !script_reads_hidden_prop(key) {
        return Ok(None);
    }
    let (enum_name, value, defaulted) = match prop {
        Some(p) => {
            let (stored, v) = {
                let w = world(lua)?;
                let d = w.d();
                // (ScreenGui's IgnoreGuiInset / ScreenInsets are one value: doc.rs)
                let derived = |i: &rbx_dom_weak::Instance| {
                    i.class == "ScreenGui" && matches!(p.canon.as_str(), "IgnoreGuiInset" | "ScreenInsets")
                };
                match d.dom.get_by_ref(r).filter(|i| !derived(i)).and_then(|i| i.properties.get(&p.canon)) {
                    Some(v) => (true, Some(v.clone())),
                    None => (false, d.prop_key(r, p.canon)),
                }
            };
            (p.enum_name, v, (!stored).then_some(p.canon.as_str()))
        }
        None => {
            let v = world(lua)?
                .d()
                .dom
                .get_by_ref(r)
                // (A name never interned is no instance's property: don't
                // intern every child name a script indexes.)
                .and_then(|i| i.properties.get(&rbx_dom_weak::Ustr::from_existing(key)?).cloned());
            match v {
                // A stored non-reflected value (the file's own data) never
                // hides a child of that name (see `prop_hidden_from_scripts`).
                Some(_)
                    if !rustudio_core::api::get()
                        .and_then(|a| a.lookup(class, key))
                        .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property)
                        && find_named_child(lua, r, key)?.is_some() =>
                {
                    return Ok(None)
                }
                Some(v) => (None, Some(v), None),
                // A class newer than the reflection database: Studio's
                // measured constructor value where there is one
                // (doc::constructor_default), else the stub's.
                None => match doc::class_default(class, key) {
                    Some(v) => (None, Some(v), None),
                    None => return Ok(None),
                },
            }
        }
    };
    // An unset object property (game.Workspace, workspace.Terrain, …) yields
    // to a child of the same name, which is what those properties point at.
    if matches!(value, Some(Variant::Ref(x)) if x.is_none())
        || (value.is_none() && !stubs::typed_default(class, key))
    {
        let child = {
            let w = world(lua)?;
            let d = w.d();
            let cap = capitalized(key);
            d.dom.get_by_ref(r).and_then(|i| {
                i.children().iter().copied().find(|c| {
                    d.dom
                        .get_by_ref(*c)
                        .is_some_and(|ci| ci.name == key || Some(&ci.name) == cap.as_ref())
                })
            })
        };
        if let Some(c) = child {
            return Ok(Some(inst_value(lua, c)?));
        }
    }
    // Answered from the reflection default: a gap if Roblox computes it.
    if let Some(canon) = defaulted {
        crate::lua_bridge::default_read(lua, class, canon);
    }
    match value {
        Some(v) => Ok(Some(variant_to_lua(lua, &v, enum_name)?)),
        // Known to the reflection database but with no default there: the
        // stub's typed default (false, 0, Enum.X.Default…) rather than nil.
        // (An unset object property is nil in Roblox too: not a stub.)
        None if stubs::typed_default(class, key) => match stubs::default_value(lua, r, class, key)? {
            Some(v) => Ok(Some(v)),
            None => Ok(Some(Value::Nil)),
        },
        None => Ok(Some(Value::Nil)),
    }
}

const INSTANCE_LOCKED_SERVICES: &[&str] = &[
    "AnimationClipProvider", "AssetService", "CollectionService", "ContentProvider",
    "ContextActionService", "CookiesService", "Debris", "GuidRegistryService",
    "HeightmapImporterService", "KeyboardService", "KeyframeSequenceProvider",
    "MemoryStoreService", "PermissionsService", "PhysicsService", "Players",
    "ProximityPromptService", "RunService", "ScriptService", "Selection",
    "SpawnerService", "StarterGui", "StarterPack", "Stats", "TeleportService",
    "TestService", "TextService", "TouchInputService", "TweenService",
    "VirtualInputManager", "Workspace",
];

const CLASS_LOCKED_PARENTS: &[&str] = &[
    "BubbleChatConfiguration", "ChannelTabsConfiguration", "ChatInputBarConfiguration",
    "ChatWindowConfiguration", "ClientReplicator", "PlayerGui", "PlayerScripts",
    "ScreenshotHud", "ServerReplicator", "StarterCharacterScripts",
    "StarterPlayerScripts", "Terrain", "TextFilterResult", "Translator",
    "UserGameSettings",
];

fn is_class_parent_locked(class_str: &str, old_is_root: bool, is_internal: bool) -> bool {
    if is_internal {
        return false;
    }
    let is_svc = doc::is_service(class_str)
        || matches!(class_str, "FeatureMatchingService" | "IntegrityService");
    CLASS_LOCKED_PARENTS.contains(&class_str)
        || (old_is_root && is_svc && !INSTANCE_LOCKED_SERVICES.contains(&class_str))
}
pub fn set_parent(lua: &Lua, r: Ref, new_parent: Ref) -> mlua::Result<()> {
    set_parent_opts(lua, r, new_parent, true, true, domains::world::part::EnterPose::Full, false)
}

/// `destroy_detach`: Destroy taking a descendant out of its destroyed
/// subtree (`destroy_inst`), which the class parent lock does not stop.
fn set_parent_opts(
    lua: &Lua,
    r: Ref,
    new_parent: Ref,
    replicate: bool,
    stop_scripts: bool,
    pose: domains::world::part::EnterPose,
    destroy_detach: bool,
) -> mlua::Result<()> {
    let (old, descendants, lost, snaps, enters_ws, enters_protected, stopped, gripped, ungripped, moved_sounds) = {
        let mut w = world(lua)?;
        let old = w
            .d()
            .dom
            .get_by_ref(r)
            .map(|i| i.parent())
            .unwrap_or_else(Ref::none);
        // Studio 0.747 parent locks & parent rules (credit: roblox-engine-emulator):
        // 1) Class-locked instances/services refuse every write (even same/self).
        // 2) Same-parent write is a no-op.
        // 3) Instance-locked instances (destroyed, DataModel, 30 instance-locked
        //    services, PlayerMouse, GetTextBoundsParams) refuse naming current/new parent.
        let root = w.d().dom.root_ref();
        let (class_str, inst_name) = w
            .d()
            .dom
            .get_by_ref(r)
            .map(|i| (i.class.as_str(), i.name.clone()))
            .unwrap_or(("", String::new()));
        let is_service = doc::is_service(class_str);
        // Destroy taking a subtree apart under its destroyed root
        // (destroy_inst, Immediate signals) is the engine's own detach, not
        // a script's Parent write: the class lock does not stop it. A
        // handler's write during that Destroy is still a script's.
        if !destroy_detach && is_class_parent_locked(class_str, old == root, security::internal(lua)) {
            return Err(rt_err(format!("Cannot change Parent of type {class_str}")));
        }
        // Assigning the existing parent is a no-op, including nil after
        // Destroy(). Index cleanup repeats Parent=nil on stripped book parts.
        if old == new_parent {
            return Ok(());
        }
        let parent_name = |d: &Document, p: Ref| -> String {
            if p.is_none() {
                "NULL".into()
            } else {
                d.dom.get_by_ref(p).map(|i| i.name.clone()).unwrap_or_else(|| "NULL".into())
            }
        };
        let inst_locked = w.destroyed.contains(&r)
            || r == root
            || (old == root && is_service && INSTANCE_LOCKED_SERVICES.contains(&class_str))
            || matches!(class_str, "PlayerMouse" | "GetTextBoundsParams");
        if inst_locked {
            let cur = parent_name(w.d(), old);
            let dst = parent_name(w.d(), new_parent);
            return Err(rt_err(format!(
                "The Parent property of {inst_name} is locked, current parent: {cur}, new parent {dst}"
            )));
        }
        if new_parent.is_some() {
            if new_parent == r {
                let full = w.full_name(r);
                let shown = if full.is_empty() { inst_name.clone() } else { full };
                return Err(rt_err(format!("Attempt to set {shown} as its own parent")));
            }
            if class_str == "UserSettings" && security::current(lua) < security::CORE && !security::internal(lua) {
                return Err(rt_err(
                    "The current thread cannot set 'UserSettings parent' (lacking capability RobloxScript)",
                ));
            }
            if w.d().is_ancestor(r, new_parent) {
                return Err(rt_err(
                    "Attempt to set parent of an Instance to itself or one of its descendants",
                ));
            }
            let Some(p_inst) = w.d().dom.get_by_ref(new_parent) else {
                return Err(rt_err("The new parent no longer exists"));
            };
            let p_class = p_inst.class.as_str();
            if is_service && new_parent != root && !security::internal(lua) {
                let p_name = p_inst.name.clone();
                return Err(rt_err(format!(
                    "Invalid parent for Service. {class_str} cannot be parented to {p_name} ."
                )));
            }
            if p_class == "TextChannelWindow"
                && !matches!(
                    class_str,
                    "Script"
                        | "LocalScript"
                        | "ModuleScript"
                        | "UICorner"
                        | "UIAspectRatioConstraint"
                        | "UISizeConstraint"
                )
            {
                return Err(rt_err("TextChannelWindow only accepts Script, LocalScript, ModuleScript, UICorner, UIAspectRatioConstraint, or UISizeConstraint as children"));
            }
            if class_str == "AdPortal" && p_class != "Part" {
                return Err(rt_err("AdPortal must be parented to a Part."));
            }
            if class_str == "Animator"
                && !doc::is_a(p_class, "Humanoid")
                && !doc::is_a(p_class, "AnimationController")
            {
                return Err(rt_err("Animator has to be placed under Humanoid or AnimationController!"));
            }
            if class_str == "Bone" && !doc::is_a(p_class, "BasePart") && !doc::is_a(p_class, "Bone") {
                return Err(rt_err("Bones must be parented to a BasePart or another Bone."));
            }
            if doc::is_a(class_str, "BaseWrap") && !doc::is_a(p_class, "MeshPart") {
                return Err(rt_err("BaseWrap must be parented to a MeshPart."));
            }
            let allowed_settings_parent = (p_class == "GlobalSettings"
                && matches!(
                    class_str,
                    "GameSettings"
                        | "LuaSettings"
                        | "DebugSettings"
                        | "PhysicsSettings"
                        | "NetworkSettings"
                        | "RenderSettings"
                        | "TaskScheduler"
                        | "Studio"
                ))
                || (p_class == "UserSettings" && class_str == "UserGameSettings");
            if is_service && new_parent != root && !allowed_settings_parent {
                return Err(rt_err(format!(
                    "Invalid parent for Service. {class_str} cannot be parented to {} .",
                    p_inst.name
                )));
            }
        }
        let parent_denial = if new_parent.is_some() {
            instance_access_denial(w.d(), new_parent)
        } else {
            None
        };
        if let Some(target) = parent_denial {
            if !matches!(pose, domains::world::part::EnterPose::Replicated) && security::hides_core_services(lua) {
                return Err(rt_err(format!(
                    "The current thread cannot access '{target}' (lacking capability Plugin)"
                )));
            }
        }
        let enters_protected = parent_denial.is_some();
        let was_in = w.mode == RunMode::Edit && w.d().records_change(r);
        let in_ws = |d: &Document, p: Ref| p.is_some() && d.workspace().is_some_and(|ws| p == ws || d.is_ancestor(ws, p));
        let enters_ws = !in_ws(w.d(), old) && in_ws(w.d(), new_parent);
        let lost = primary_parts_leaving(&w, r, old, new_parent);
        let root = w.d().dom.root_ref();

        if replicate && w.mode != RunMode::Edit && (w.side == Side::Client || !w.has_peer)
            && w.d().is_ancestor(root, r) && new_parent != root && !w.d().is_ancestor(root, new_parent)
        {
            let removed: Vec<_> = w.d().dom.descendants_of(r)
                .filter_map(|instance| crate::audio_scene::on_remove(w.d(), instance.referent(), w.input.sound_listener))
                .collect();
            w.requests.removed_sounds.extend(removed);
        }
        if old.is_some() {
            let class = w.d().class_of(r);
            let component = class.is_some_and(|c| doc::is_a(&c, "UIComponent"));
            if component || class.is_some_and(|c| doc::is_a(&c, "GuiBase2d")) {
                ext::invalidate_layout_parent(&mut w, old, component);
            } else {
                // (a Folder or Model of GUI objects leaving a GUI object)
                ext::note_child_left(&mut w, old, false);
            }
        }
        w.dm().dom.transfer_within(r, new_parent);
        if new_parent.is_none() {
            w.orphans.insert(r);
        }
        if w.mode == RunMode::Edit {
            let is_in = w.d().records_change(r);
            if was_in || is_in {
                let c = if is_in && !was_in {
                    doc::Change::Enter { r, old, new: new_parent }
                } else {
                    doc::Change::Parent { r, old, new: new_parent }
                };
                w.dm().note_script_change(c);
            }
        }
        if replicate {
            w.record(RepOp::Parent(r));
        }
        w.dm().mark_tree(r);
        w.structure_changed = true;
        enum Desc {
            Leaf(Ref),
            Tree(Vec<Ref>),
        }
        impl Desc {
            fn as_slice(&self) -> &[Ref] {
                match self {
                    Desc::Leaf(r) => std::slice::from_ref(r),
                    Desc::Tree(v) => v.as_slice(),
                }
            }
        }
        let is_leaf = w.d().dom.get_by_ref(r).is_some_and(|i| i.children().is_empty());
        let descendants = if is_leaf {
            Desc::Leaf(r)
        } else {
            Desc::Tree(w.d().dom.descendants_of(r).map(|i| i.referent()).collect())
        };
        let desc_slice = descendants.as_slice();
        // Keep physics touch-interest in sync when a loose Tool or its Handle
        // enters/leaves Workspace (e.g. Instance.new("Tool", workspace) or Backspace drop).
        if w.mode != RunMode::Edit {
            let d = w.d();
            let touches_tool = desc_slice
                .iter()
                .any(|&cand| d.class_of(cand).is_some_and(|c| doc::is_a(&c, "Tool")))
                || (d
                    .dom
                    .get_by_ref(r)
                    .is_some_and(|i| i.name == "Handle" && doc::is_a(&i.class, "BasePart"))
                    && (d.class_of(old).is_some_and(|c| doc::is_a(&c, "Tool"))
                        || d.class_of(new_parent).is_some_and(|c| doc::is_a(&c, "Tool"))));
            if touches_tool {
                w.touch_rev = w.touch_rev.wrapping_add(1);
            }
        }
        // An Explosion entering Workspace (directly or via an ancestor) subscribes
        // to IStepped and detonates on the next step.
        // (`descendants_of(r)` already includes `r` itself.)
        if enters_ws {
            for &cand in desc_slice {
                if w.d().class_of(cand).is_some_and(|c| c == "Explosion") {
                    w.requests.explosions.push(cand);
                }
            }
        }
        // Scripts arriving where they run start (next dispatch), as in Roblox.
        if new_parent.is_some() {
            w.queue_subtree_scripts(desc_slice);
        }
        let snaps = if enters_ws {
            let (snaps, activated) = weld_snaps(w.d(), desc_slice);
            for (weld, rel) in activated {
                set_weld_offset(w.dm(), weld, Some(rel));
            }
            snaps
        } else {
            Vec::new()
        };
        // A legacy Script moved from Workspace into ReplicatedStorage
        // stops. LocalScripts also stop on leaving a runnable container.
        let stopped = if stop_scripts && w.mode != RunMode::Edit && !w.started.is_empty() {
            desc_slice.iter().copied().filter(|d| {
                w.started.contains(d) && !w.runs_here(*d)
            }).collect()
        } else {
            HashSet::new()
        };
        // Sounds that moved: Studio loads a Sound (or a Clone of one) as it
        // enters the DataModel, its descendants too, and unloads it on
        // leaving, in Edit and in Play alike (checks/sound-clone-load).
        let moved_sounds: Vec<Ref> = {
            let d = w.d();
            if desc_slice.iter().any(|s| d.dom.get_by_ref(*s).is_some_and(|i| i.class == "Sound")) {
                desc_slice
                    .iter()
                    .copied()
                    .filter(|s| d.dom.get_by_ref(*s).is_some_and(|i| i.class == "Sound"))
                    .collect()
            } else {
                Vec::new()
            }
        };
        let gripped = if w.mode != RunMode::Edit { crate::tool_grip::gripped_tools(w.d(), r, enters_ws) } else { Vec::new() };
        let ungripped = if w.mode != RunMode::Edit { crate::tool_grip::ungripped_welds(w.d(), r, old) } else { Vec::new() };
        (old, descendants, lost, snaps, enters_ws, enters_protected, stopped, gripped, ungripped, moved_sounds)
    };
    if enters_protected {
        mark_ud_protected(lua, descendants.as_slice());
    }
    for (model, pivot) in lost {
        store_prop(lua, model, "PrimaryPart", Variant::Ref(Ref::none()))?;
        store_prop(lua, model, "WorldPivotData", Variant::OptionalCFrame(Some(pivot.to_cframe())))?;
    }
    for (part, xf) in snaps {
        store_prop(lua, part, "CFrame", Variant::CFrame(xf.to_cframe()))?;
    }
    if enters_ws {
        let mut w = world(lua)?;
        let moves = domains::world::part::entering_joint_moves(w.d(), descendants.as_slice(), pose);
        apply_assembly_pose(&mut w, moves);
    }
    fire_parent_signals_slice(lua, r, old, new_parent, descendants.as_slice(), true)?;
    for s in moved_sounds {
        domains::media::touch_sound(lua, s)?;
    }
    // After the hierarchy signals (Studio: an AncestryChanged handler on the Tool still
    // reads CanCollide true; EquipTool has returned with it false): the queued
    // Immediate fires run first.
    if !gripped.is_empty() || !ungripped.is_empty() {
        signal_timing::flush_immediate(lua);
    }
    for weld in ungripped {
        let still_exists = world(lua).is_ok_and(|w| w.d().exists(weld));
        if still_exists {
            set_parent_opts(lua, weld, Ref::none(), replicate, false, domains::world::part::EnterPose::Full, false)?;
        }
    }
    for g in gripped {
        if g.turn_off_collide {
            store_prop(lua, g.handle, "CanCollide", Variant::Bool(false))?;
        }
        let existing = {
            let w = world(lua)?;
            let d = w.d();
            d.dom.get_by_ref(g.hand).and_then(|h| {
                h.children().iter().copied().find(|c| {
                    d.dom.get_by_ref(*c).is_some_and(|i| {
                        i.name == "RightGrip"
                            && doc::is_a(&i.class, "Weld")
                            && matches!(d.prop(*c, "Part1"), Some(Variant::Ref(p1)) if p1 == g.handle)
                    })
                })
            })
        };
        if let Some(weld) = existing {
            store_prop(lua, weld, "Part0", Variant::Ref(g.hand))?;
            store_prop(lua, weld, "C0", Variant::CFrame(g.c0))?;
            store_prop(lua, weld, "C1", Variant::CFrame(g.c1))?;
        } else {
            let weld = {
                let mut w = world(lua)?;
                let b = rbx_dom_weak::InstanceBuilder::new("Weld")
                    .with_name("RightGrip")
                    .with_property("Part0", Variant::Ref(g.hand))
                    .with_property("Part1", Variant::Ref(g.handle))
                    .with_property("C0", Variant::CFrame(g.c0))
                    .with_property("C1", Variant::CFrame(g.c1));
                let root = w.d().dom.root_ref();
                let wref = w.dm().dom.insert(root, b);
                w.dm().dom.transfer_within(wref, Ref::none());
                w.orphans.insert(wref);
                wref
            };
            set_parent_opts(lua, weld, g.hand, replicate, false, domains::world::part::EnterPose::Full, false)?;
        }
    }
    if !stopped.is_empty() {
        signal_timing::flush_immediate(lua);
        stop_code_of(lua, &stopped);
    }
    Ok(())
}


/// Parts of `r`'s tree that its saved WeldConstraints place as it enters the
/// Workspace, and the welds of the tree that take their offset now. A
/// WeldConstraint keeps its offset (the hidden CFrame0 = Part0⁻¹ · Part1,
/// saved and cloned with it) and the assembly is built from it: a part a
/// script moved while the tree was out of the Workspace goes back where its
/// weld holds it. A game's lantern clones its
/// LanternAssets, sets every part's CFrame to the tool's Handle and only
/// then parents it; in Roblox the lantern still comes out whole. Parts
/// outside the tree stay put and the tree's parts are placed outward from
/// them (else from the first weld's Part0).
///
/// The offset is only there once the weld has been active (`weld_offset`):
/// a weld made outside the Workspace (a game's hunter rigs, built in
/// ReplicatedStorage) is saved with State 1 and an identity CFrame0, and
/// takes its parts' offset as it enters the Workspace (Studio 0.747,
/// measured in Studio). Snapping those to identity pulled every welded
/// trim of a cloned rig into its limb.
fn weld_snaps(d: &Document, subtree: &[Ref]) -> (Vec<(Ref, Xform)>, Vec<(Ref, Xform)>) {
    let cf = |x: Ref| match d.prop(x, "CFrame") {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(&c)),
        _ => None,
    };
    let part = |x: Option<Variant>| match x {
        Some(Variant::Ref(p)) if p.is_some() && d.class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart")) => Some(p),
        _ => None,
    };
    // (Part0, Part1, Part0⁻¹ · Part1) for each enabled weld between live parts.
    let mut welds: Vec<(Ref, Ref, Xform)> = Vec::new();
    let mut activated: Vec<(Ref, Xform)> = Vec::new();
    for x in subtree {
        let Some(i) = d.dom.get_by_ref(*x) else { continue };
        if i.class != "WeldConstraint" || !rustudio_core::body::joint_enabled(d, *x) {
            continue;
        }
        if let Some((p0, p1)) = rustudio_core::body::joint_parts(d, *x) {
            // (a weld to a part outside the Workspace holds nothing: a clone's weld to
            // its template's part, still in ReplicatedStorage)
            let live = |p: Ref| part(Some(Variant::Ref(p))).is_some() && d.workspace().is_some_and(|ws| d.is_ancestor(ws, p));
            if p0 == p1 || !live(p0) || !live(p1) {
                continue;
            }
            match weld_offset(d, *x) {
                Some(off) => welds.push((p0, p1, off)),
                None => {
                    let (Some(a), Some(b)) = (cf(p0), cf(p1)) else { continue };
                    let rel = compose(&a.inverse(), &b);
                    activated.push((*x, rel));
                    welds.push((p0, p1, rel));
                }
            }
        }
    }
    if welds.is_empty() {
        return (Vec::new(), activated);
    }
    let inside: HashSet<Ref> = subtree.iter().copied().collect();
    welds.sort_by_key(|(a, b, _)| (format!("{a:?}"), format!("{b:?}")));
    let mut at: HashMap<Ref, Xform> = HashMap::new();
    let mut queue: VecDeque<Ref> = VecDeque::new();
    for (p0, p1, _) in &welds {
        for p in [*p0, *p1] {
            if !inside.contains(&p) && !at.contains_key(&p) {
                if let Some(x) = cf(p) {
                    at.insert(p, x);
                    queue.push_back(p);
                }
            }
        }
    }
    let mut out = Vec::new();
    let inv = |x: &Xform| Xform { rot: x.rot.transpose(), pos: -(x.rot.transpose() * x.pos) };
    loop {
        while let Some(p) = queue.pop_front() {
            let px = at[&p];
            for (p0, p1, off) in &welds {
                let (q, step) = if *p0 == p {
                    (*p1, *off)
                } else if *p1 == p {
                    (*p0, inv(off))
                } else {
                    continue;
                };
                if at.contains_key(&q) {
                    continue;
                }
                let want = compose(&px, &step);
                at.insert(q, want);
                queue.push_back(q);
                if let Some(cur) = cf(q) {
                    if (cur.pos - want.pos).length() > 1e-3 || !cur.rot.abs_diff_eq(want.rot, 1e-4) {
                        out.push((q, want));
                    }
                }
            }
        }
        // A tree of its own: placed from its first weld's Part0, which stays.
        let Some(start) = welds.iter().map(|w| w.0).find(|p| !at.contains_key(p)) else { break };
        let Some(x) = cf(start) else { break };
        at.insert(start, x);
        queue.push_back(start);
    }
    (out, activated)
}

/// A WeldConstraint's offset (Part0⁻¹ · Part1) if it has one: once a weld
/// has been active Studio keeps the offset in CFrame0 and sets State bit 2
/// (saved: 3 enabled, 0 disabled; a weld that was never in the Workspace
/// saves State 1 and an identity CFrame0, which holds nothing). A stored
/// CFrame0 that isn't identity counts too (the live wire carries State 1).
pub(crate) fn weld_offset(d: &Document, j: Ref) -> Option<Xform> {
    let i = d.dom.get_by_ref(j)?;
    let stored = match i.properties.get(&ustr("CFrame0")) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    };
    let active = matches!(i.properties.get(&ustr("State")), Some(Variant::Int32(s)) if s & 2 != 0);
    let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
    match stored {
        Some(x) if active => Some(x),
        None if active => Some(ident),
        Some(x) if !(x.pos.length() < 1e-6 && x.rot.abs_diff_eq(ident.rot, 1e-6)) => Some(x),
        _ => None,
    }
}

/// Records a WeldConstraint's offset (`Some`: CFrame0 and State bit 2, as
/// Studio does when the weld becomes active) or forgets it (`None`: the
/// weld takes a new one when it next becomes active).
fn set_weld_offset(d: &mut Document, j: Ref, rel: Option<Xform>) {
    let enabled = rustudio_core::body::joint_enabled(d, j);
    let Some(i) = d.dom.get_by_ref_mut(j) else { return };
    let bit0 = i32::from(enabled);
    match rel {
        Some(x) => {
            i.properties.insert(ustr("CFrame0"), Variant::CFrame(x.to_cframe()));
            i.properties.insert(ustr("State"), Variant::Int32(bit0 | 2));
        }
        None => {
            i.properties.insert(ustr("State"), Variant::Int32(bit0));
            i.properties.remove(&ustr("CFrame0"));
        }
    }
    d.mark_prop(j, ustr("CFrame0"));
    d.mark_prop(j, ustr("State"));
}

/// A script set a WeldConstraint's Part0, Part1 or Enabled: Studio takes the
/// offset again from where its parts are if the weld is active now, and
/// otherwise when it next enters the Workspace (a weld re-enabled while out
/// of the Workspace took the parts' new offset there).
fn weld_rejoined(w: &mut World, j: Ref) {
    let d = w.d();
    let live = |p: Ref| d.workspace().is_some_and(|ws| d.is_ancestor(ws, p));
    let cf = |x: Ref| match d.prop(x, "CFrame") {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(&c)),
        _ => None,
    };
    let rel = if w.mode != RunMode::Edit && live(j) && rustudio_core::body::joint_enabled(d, j) {
        rustudio_core::body::joint_parts(d, j)
            .filter(|(a, b)| a != b && live(*a) && live(*b))
            .and_then(|(a, b)| Some(compose(&cf(a)?.inverse(), &cf(b)?)))
    } else {
        None
    };
    set_weld_offset(w.dm(), j, rel);
}

/// The Models (among `old` and its ancestors) whose PrimaryPart leaves them
/// when `r` moves from `old` to `new_parent`, each with the pivot it had.
/// Studio (checked in a Studio-11-15, execute_luau in Edit):
/// destroying the PrimaryPart, or parenting it out of the model, sets
/// Model.PrimaryPart to nil at once (the model in the DataModel or not), and
/// the model's pivot stays where the part's pivot was: GetPivot and
/// WorldPivot both read the old PrimaryPart.CFrame · PivotOffset after, so a
/// later PivotTo measures from there. A game's teleport menu
/// clones its sky box, destroys the box's Center (its PrimaryPart) and then
/// PivotTo's the box onto the camera every frame.
fn primary_parts_leaving(w: &World, r: Ref, old: Ref, new_parent: Ref) -> Vec<(Ref, Xform)> {
    let d = w.d();
    let mut out = Vec::new();
    let mut cur = old;
    while cur.is_some() {
        let Some(i) = d.dom.get_by_ref(cur) else { break };
        let pp = if doc::is_a(&i.class, "Model") {
            match d.prop(cur, "PrimaryPart") {
                Some(Variant::Ref(pp)) => pp,
                _ => Ref::none(),
            }
        } else {
            Ref::none()
        };
        {
            if pp.is_some()
                && (pp == r || d.is_ancestor(r, pp))
                && !(new_parent == cur || d.is_ancestor(cur, new_parent))
            {
                let pivot = match d.prop(pp, "CFrame") {
                    Some(Variant::CFrame(cf)) => {
                        let off = match d.prop(pp, "PivotOffset") {
                            Some(Variant::CFrame(o)) => Xform::from_cframe(&o),
                            _ => Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
                        };
                        compose(&Xform::from_cframe(&cf), &off)
                    }
                    _ => model_pivot(w, cur),
                };
                out.push((cur, pivot));
            }
        }
        cur = i.parent();
    }
    out
}

/// The signals of `r` having moved from `old` to `new_parent` (already done
/// in the DOM): ChildRemoved / ChildAdded, DescendantRemoving / Added on
/// the ancestors that listen, CollectionService's tag signals, Changed
/// ("Parent") and AncestryChanged. Also used for edits made outside Lua
/// (the editor, undo, Team Create) that the plugin host passes on.
pub fn fire_parent_signals(
    lua: &Lua,
    r: Ref,
    old: Ref,
    new_parent: Ref,
    descendants: Vec<Ref>,
) -> mlua::Result<()> {
    fire_parent_signals_opts(lua, r, old, new_parent, descendants, true)
}

/// DescendantRemoving alone, on `old`'s listening ancestors for `r` and its
/// `descendants` (`r` still in place): the plugin host fires it before it
/// takes an instance the editor removed out of the tree again, so handlers
/// read its Parent as Studio's do (Immediate signals).
pub fn fire_descendant_removing(lua: &Lua, old: Ref, descendants: &[Ref]) -> mlua::Result<()> {
    let chain: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        let mut out = Vec::new();
        let mut cur = old;
        while cur.is_some() {
            out.push(cur);
            cur = d.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or_else(Ref::none);
        }
        out.into_iter().filter(|a| w.listening.contains(a) && hears(lua, *a, "DescendantRemoving")).collect()
    };
    for a in chain {
        for d in descendants {
            let v = inst_value(lua, *d)?;
            world(lua)?.fire(a, "DescendantRemoving", vec![v]);
        }
    }
    Ok(())
}

/// `fire_parent_signals`, DescendantRemoving left out when `removing` is
/// false (already fired by `fire_descendant_removing`).
pub fn fire_parent_signals_opts(
    lua: &Lua,
    r: Ref,
    old: Ref,
    new_parent: Ref,
    descendants: Vec<Ref>,
    removing: bool,
) -> mlua::Result<()> {
    fire_parent_signals_slice(lua, r, old, new_parent, &descendants, removing)
}

fn fire_parent_signals_slice(
    lua: &Lua,
    r: Ref,
    old: Ref,
    new_parent: Ref,
    descendants: &[Ref],
    removing: bool,
) -> mlua::Result<()> {
    // The ancestor chains the subtree left and joined, and whether each
    // reaches the DataModel: tagged instances entering or leaving it fire
    // CollectionService's InstanceAdded / InstanceRemoved signals (Roblox
    // does this for parenting, cloning in and replication, not only AddTag).
    let chain = |w: &World, from: Ref| -> (Vec<Ref>, bool) {
        if from.is_none() {
            return (Vec::new(), false);
        }
        let d = w.d();
        let root = d.dom.root_ref();
        let mut out = Vec::new();
        let mut cur = from;
        while cur.is_some() {
            out.push(cur);
            if cur == root {
                return (out, true);
            }
            cur = d.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or_else(Ref::none);
        }
        (out, false)
    };
    let ((old_chain, was_in), (new_chain, now_in)) = {
        let w = world(lua)?;
        (chain(&w, old), chain(&w, new_parent))
    };
    let tagged_moved: Vec<(Ref, Vec<String>)> = if was_in != now_in {
        let w = world(lua)?;
        let key = ustr("Tags");
        descendants
            .iter()
            .filter_map(|d| match w.d().dom.get_by_ref(*d)?.properties.get(&key) {
                Some(Variant::Tags(t)) if t.iter().next().is_some() => {
                    Some((*d, t.iter().map(|s| s.to_string()).collect()))
                }
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let cs = if tagged_moved.is_empty() {
        None
    } else {
        get_service(lua, "CollectionService", false)?
    };
    // DescendantAdded / DescendantRemoving fire on every ancestor for the
    // moved instance and each of its descendants, as in Roblox. Values are
    // only made for ancestors someone listens to (maps move thousands).
    let mut values: HashMap<Ref, Value> = HashMap::new();
    let mut value_of = |d: Ref| -> mlua::Result<Value> {
        if let Some(v) = values.get(&d) {
            return Ok(v.clone());
        }
        let v = inst_value(lua, d)?;
        values.insert(d, v.clone());
        Ok(v)
    };
    // Only ancestors with a connection or waiter on that very event: `game`
    // always has some (engine domains), and a 20k-part model made 20k
    // DescendantRemoving fires there for nobody.
    let listening = |chain: &[Ref], event: &str| -> mlua::Result<Vec<Ref>> {
        let w = world(lua)?;
        Ok(chain
            .iter()
            .copied()
            .filter(|a| w.listening.contains(a) && hears(lua, *a, event))
            .collect())
    };
    let old_listen = if removing { listening(&old_chain, "DescendantRemoving")? } else { Vec::new() };
    let new_listen = listening(&new_chain, "DescendantAdded")?;
    let mut fires: Vec<(Ref, &'static str, Value)> = Vec::new();
    for a in &old_listen {
        for d in descendants {
            fires.push((*a, "DescendantRemoving", value_of(*d)?));
        }
    }
    let mut add_fires: Vec<(Ref, &'static str, Value)> = Vec::new();
    for a in &new_listen {
        for d in descendants {
            add_fires.push((*a, "DescendantAdded", value_of(*d)?));
        }
    }
    let mut tag_fires: Vec<(Ref, String, Value)> = Vec::new();
    if let Some(cs) = cs {
        let ev = if now_in { "TagAdded:" } else { "TagRemoved:" };
        for (d, tags) in &tagged_moved {
            for t in tags {
                tag_fires.push((cs, format!("{ev}{t}"), value_of(*d)?));
            }
        }
    }
    // Class watches (`class_signals`): DescendantRemoving / Added on game
    // for the instances of the watched classes only.
    let mut watch_out: Vec<(Ref, String, Value)> = Vec::new();
    let mut watch_in: Vec<(Ref, String, Value)> = Vec::new();
    let watched = !world(lua)?.class_watches.is_empty();
    if watched && (was_in || now_in) {
        let root = world(lua)?.d().dom.root_ref();
        for d in descendants {
            let hits = class_watch_hits(&mut *world(lua)?, *d);
            for i in hits {
                if was_in {
                    watch_out.push((root, format!("ClassRemoving:{i}"), value_of(*d)?));
                }
                if now_in {
                    watch_in.push((root, format!("ClassAdded:{i}"), value_of(*d)?));
                }
            }
        }
    }
    // AncestryChanged runs children first, with siblings in tree order.
    // Skip the traversal entirely when the subtree has no listeners.
    let ancestry = {
        let w = world(lua)?;
        if descendants.iter().any(|d| w.listening.contains(d) && hears(lua, *d, "AncestryChanged")) {
            let mut targets = Vec::new();
            let mut stack = vec![(r, false)];
            while let Some((d, visited)) = stack.pop() {
                if visited {
                    if w.listening.contains(&d) && hears(lua, d, "AncestryChanged") {
                        targets.push(d);
                    }
                } else {
                    stack.push((d, true));
                    if let Some(i) = w.d().dom.get_by_ref(d) {
                        stack.extend(i.children().iter().rev().map(|&c| (c, false)));
                    }
                }
            }
            targets
        } else {
            Vec::new()
        }
    };
    let (needs_child, needs_property) = {
        let w = world(lua)?;
        (
            !ancestry.is_empty() || w.listening.contains(&old) || w.listening.contains(&new_parent),
            w.item_changed || w.listening.contains(&r),
        )
    };
    let me = if needs_child { value_of(r)? } else { Value::Nil };
    let pname = if needs_property { Value::String(lua.create_string("Parent")?) } else { Value::Nil };
    let parent = if ancestry.is_empty() { Value::Nil } else { inst_value(lua, new_parent)? };
    let mut w = world(lua)?;
    if old.is_some() {
        w.fire(old, "ChildRemoved", vec![me.clone()]);
        for (a, name, v) in fires {
            w.fire(a, name, vec![v]);
        }
        for (a, name, v) in watch_out {
            w.fire(a, &name, vec![v]);
        }
    }
    if new_parent.is_some() {
        w.fire(new_parent, "ChildAdded", vec![me.clone()]);
        for (a, name, v) in add_fires {
            w.fire(a, name, vec![v]);
        }
        for (a, name, v) in watch_in {
            w.fire(a, &name, vec![v]);
        }
    }
    for (cs, name, v) in tag_fires {
        w.fire(cs, &name, vec![v]);
    }
    w.fire(r, "Changed", vec![pname]);
    w.fire(r, "Changed:Parent", vec![]);
    for d in ancestry {
        w.fire(d, "AncestryChanged", vec![me.clone(), parent.clone()]);
    }
    drop(w);
    domains::players_chat::team_link_after_parent(lua, r, old, new_parent)
}

/// UICorner's per-corner radii (API dump): top left, top right, bottom
/// left, bottom right.
pub const UICORNER_RADII: [&str; 4] = ["TopLeftRadius", "TopRightRadius", "BottomLeftRadius", "BottomRightRadius"];

pub(crate) fn store_prop(lua: &Lua, r: Ref, name: &str, v: Variant) -> mlua::Result<()> {
    store_prop_key(lua, r, ustr(name), v)
}

/// A replicated Ref whose instance was still in flight when it was copied
/// (`replicate::flush_refs`): both sides arrived from the server, which
/// already posed them. Posing the joint here walked the whole assembly for
/// every weld of a streaming map (a Play load freeze).
pub(crate) fn store_prop_arrived(lua: &Lua, r: Ref, name: &str, v: Variant) -> mlua::Result<()> {
    store_prop_in_world(lua, world(lua)?, r, ustr(name), v, false)
}

/// `store_prop` by an interned name.
fn store_prop_key(lua: &Lua, r: Ref, key: rbx_dom_weak::Ustr, v: Variant) -> mlua::Result<()> {
    store_prop_in_world(lua, world(lua)?, r, key, v, true)
}

fn store_prop_in_world(
    lua: &Lua,
    mut w: mlua::AppDataRefMut<'_, World>,
    r: Ref,
    key: rbx_dom_weak::Ustr,
    v: Variant,
    pose_joints: bool,
) -> mlua::Result<()> {
    let name = key.as_str();
    if name == "Contents" {
        domains::players_chat::loc::bump_contents_gen();
    }
    // A plugin's change of the edit DataModel goes into ChangeHistoryService
    // (doc_history.rs; Source is the script editor's own undo, as Studio's).
    let before = (w.mode == RunMode::Edit && name != "Source" && w.d().records_change(r))
        .then(|| w.d().dom.get_by_ref(r).map(|i| i.properties.clone()))
        .flatten();
    let old_frame = if matches!(name, "C0" | "C1") {
        w.d().prop_key(r, key).or_else(|| Some(Variant::CFrame(rbx_dom_weak::types::CFrame::identity())))
    } else {
        None
    };
    let mut v = v;
    if name == "CanvasPosition" {
        if let Variant::Vector2(cp) = v {
            let is_sf = w.d().class_of(r).is_some_and(|c| c == "ScrollingFrame");
            if is_sf {
                let (cs, acs) = {
                    let d = w.d();
                    let cs = match d.prop(r, "CanvasSize") {
                        Some(Variant::UDim2(u)) => {
                            [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32]
                        }
                        _ => [0.0, 0.0, 2.0, 0.0],
                    };
                    let acs = rustudio_render::scene::enum_u32(d.prop(r, "AutomaticCanvasSize"))
                        .unwrap_or(0);
                    (cs, acs)
                };
                let clamped = if let Some(b) = w.input.gui_layout.get(&r).copied() {
                    b.canvas_for(cs).or(b.canvas).map(|canvas| {
                        let win = b.window.unwrap_or(b.size);
                        let max_x = (canvas[0] - win[0]).max(0.0);
                        let max_y = (canvas[1] - win[1]).max(0.0);
                        rbx_dom_weak::types::Vector2::new(
                            cp.x.clamp(0.0, max_x),
                            cp.y.clamp(0.0, max_y),
                        )
                    })
                } else {
                    let ab = ext::abs_now(&mut w, r);
                    if ab.size[0] > 0.0 || ab.size[1] > 0.0 {
                        let nx = if acs & 1 != 0 {
                            cp.x.max(0.0)
                        } else {
                            let max_x = ((cs[0] * ab.size[0] + cs[1]).max(ab.size[0]) - ab.size[0]).max(0.0);
                            cp.x.clamp(0.0, max_x)
                        };
                        let ny = if acs & 2 != 0 {
                            cp.y.max(0.0)
                        } else {
                            let max_y = ((cs[2] * ab.size[1] + cs[3]).max(ab.size[1]) - ab.size[1]).max(0.0);
                            cp.y.clamp(0.0, max_y)
                        };
                        Some(rbx_dom_weak::types::Vector2::new(nx, ny))
                    } else {
                        None
                    }
                };
                if let Some(c) = clamped {
                    v = Variant::Vector2(c);
                }
            }
        }
    }
    let is_float_val = matches!(
        v,
        Variant::Float32(_)
            | Variant::Float64(_)
            | Variant::Vector3(_)
            | Variant::Vector2(_)
            | Variant::Color3(_)
            | Variant::CFrame(_)
            | Variant::UDim(_)
            | Variant::UDim2(_)
    );
    if is_float_val {
        let existing_prop = w.d().prop_key(r, key);
        if existing_prop.as_ref() == Some(&v) {
            return Ok(());
        }
        if existing_prop.is_none() {
            let dflt = w.d().class_of(r).and_then(|c| {
                doc::studio_default(c.as_str(), name).or_else(|| {
                    let db = doc::db();
                    db.classes
                        .get(c.as_str())
                        .and_then(|cd| db.find_default_property(cd, name).cloned())
                })
            });
            if dflt.as_ref() == Some(&v) {
                return Ok(());
            }
        }
    }
    let changed = {
        let Some(inst) = w.dm().dom.get_by_ref_mut(r) else {
            return Err(rt_err("the Instance no longer exists"));
        };
        let twin = doc::screen_insets_twin(inst.class.as_str(), Some(inst), name, &v);
        let old = inst.properties.insert(key, v.clone());
        let unset = old.is_none();
        if let Some((twin, tv)) = twin {
            inst.properties.insert(ustr(twin), tv);
        }
        // A legacy asset id and its Content twin are one property in Roblox
        // (Texture / TextureContent …): keep the twin in step, or readers that
        // take the twin first see a stale value or the class default (every
        // Place A Vfx emitter, made with Instance.new and then given Texture, drew
        // the default sparkle from TextureContent's default).
        if let Some(twin) = doc::content_twin(name) {
            let uri = rustudio_render::scene::content_string(Some(v.clone())).unwrap_or_default();
            let c = if uri.is_empty() {
                rbx_dom_weak::types::Content::none()
            } else {
                rbx_dom_weak::types::Content::from_uri(uri)
            };
            inst.properties.insert(ustr(twin), Variant::Content(c));
        } else if name.ends_with("Content") {
            for legacy in doc::content_legacy_names(name) {
                inst.properties.remove(&ustr(legacy));
            }
        } else if name == "FontFace" && crate::font_enum::has_font_view(inst.class.as_str()) {
            // The legacy Font enum is a view of FontFace (font_enum.rs): a
            // stored one would be stale now.
            inst.properties.remove(&ustr("Font"));
        }
        (old.as_ref() != Some(&v), unset)
    };
    let target = match &v {
        Variant::Ref(target) if target.is_some() => Some(*target),
        _ => None,
    };
    if let Some(edges) = w.prop_ref_edges.get_mut(&r) {
        if let Some(index) = edges.iter().position(|(prop, _)| *prop == key) {
            let (_, old_target) = edges.swap_remove(index);
            if edges.is_empty() {
                w.prop_ref_edges.remove(&r);
            }
            release_prop_ref(&mut w.prop_ref_counts, old_target);
        }
    }
    if let Some(target) = target {
        w.prop_ref_edges.entry(r).or_default().push((key, target));
        *w.prop_ref_counts.entry(target).or_insert(0) += 1;
    }
    // A property never set reads its default: writing that same value
    // changes nothing and fires nothing (Studio: Anchored = false on a new
    // Part fires no Changed, captures/misc2.txt).
    let changed = match changed {
        (true, true) => {
            let d = w.d();
            let class = d.class_of(r);
            let dflt = class.and_then(|c| doc::studio_default(c.as_str(), name).or_else(|| {
                let db = doc::db();
                db.classes.get(c.as_str()).and_then(|cd| db.find_default_property(cd, name).cloned())
            }));
            dflt.as_ref() != Some(&v)
        }
        (c, _) => c,
    };
    if let Some(before) = before {
        note_prop_changes(&mut w, r, &before);
    }
    if changed {
        w.dm().mark_prop(r, key);
        mirror_vf_camera(&mut w, r, name);
        // (The record only when a peer takes it: no name copied per write
        // on a client or in Edit.)
        if w.side == Side::Server && w.has_peer {
            w.record(RepOp::Prop(r, name.to_string()));
        }
        // Updating Tool.Grip (or GripPos / GripForward / GripRight / GripUp)
        // while a Tool is equipped updates its live RightGrip Weld's C1 so
        // physics, client_joints, and remote clients see the new grip pose
        // (Pizza eating, Bloxy Cola drinking, Sword lunge, Magic Carpet).
        let right_grip = if name == "Grip" && w.d().class_of(r).is_some_and(|c| doc::is_a(&c, "Tool")) {
            crate::tool_grip::right_grip_of(w.d(), r)
        } else {
            None
        };
        if matches!(name, "Part0" | "Part1" | "Enabled") && w.d().class_of(r).is_some_and(|c| c == "WeldConstraint") {
            weld_rejoined(&mut w, r);
        }
        if pose_joints
            && matches!(
                name,
                "Anchored" | "C0" | "C1" | "Enabled" | "Part0" | "Part1" | "Attachment0" | "Attachment1"
            )
            && w.d().class_of(r).is_some_and(|class| joint_pose_property(class.as_str(), name))
        {
            let moves = domains::world::part::joint_property_moves(w.d(), r, name, old_frame.as_ref());
            apply_assembly_pose(&mut w, moves);
        }
        // (Physics sees the change through the document's marks.)
        // A part's Size changes its mass: Studio fires Changed for Size,
        // then AssemblyMass, then Mass (checks/plugins/services/captures/
        // misc2.txt `part.size.changed`).
        let class = if matches!(
            name,
            "Size"
                | "CFrame"
                | "Color"
                | "Material"
                | "CustomPhysicalProperties"
                | "Massless"
                | "Anchored"
                | "Value"
                | "TeamColor"
                | "Neutral"
        ) {
            w.d().class_of(r)
        } else {
            None
        };
        let is_part = class.is_some_and(|c| doc::is_a(&c, "BasePart"));
        let mass_changed = name == "Size" && is_part;
        let part_cf_changed = name == "CFrame" && is_part;
        let part_color_changed = name == "Color" && is_part;
        let part_mat_changed = name == "Material" && is_part;
        let part_phys_changed = name == "CustomPhysicalProperties" && is_part;
        let part_massless_changed = name == "Massless" && is_part;
        let part_anchored_changed = name == "Anchored" && is_part;
        // between teams once Changed for it is queued (as in Roblox).
        let team_link = matches!(name, "TeamColor" | "Neutral") && class.is_some_and(|c| c == "Player" || c == "Team");
        let mark_locked = name == "RobloxLocked" && matches!(v, Variant::Bool(true));
        // Nobody listening to this instance or to game.ItemChanged
        // (services' on_fire), telemetry off: both fires below would do nothing.
        if !w.listening.contains(&r) && !w.item_changed && !rustudio_core::telemetry::on() {
            if let Some(rg) = right_grip {
                store_prop_in_world(lua, w, rg, ustr("C1"), v, pose_joints)?;
            } else {
                drop(w);
            }
            if mark_locked {
                mark_ud_protected(lua, &[r]);
            }
            if let (true, Some(c)) = (team_link, class) {
                domains::players_chat::team_link_after_store(lua, r, c.as_str(), name)?;
            }
            return Ok(());
        }
        // Changed's argument: the property name, or a ValueBase's new value.
        let value_changed = name == "Value" && class.is_some_and(|c| doc::is_a(&c, "ValueBase"));
        drop(w);
        if mark_locked {
            mark_ud_protected(lua, &[r]);
        }
        if let Some(rg) = right_grip {
            store_prop_in_world(lua, world(lua)?, rg, ustr("C1"), v.clone(), pose_joints)?;
        }
        let pname = if value_changed {
            variant_to_lua(lua, &v, None)?
        } else {
            Value::String(lua.create_string(name)?)
        };
        let mut w = world(lua)?;
        if part_color_changed {
            w.fire(r, "Changed", vec![Value::String(lua.create_string("BrickColor")?)]);
            w.fire(r, "Changed:BrickColor", vec![]);
        }
        if part_phys_changed {
            w.fire(r, "Changed", vec![Value::String(lua.create_string("CurrentPhysicalProperties")?)]);
            w.fire(r, "Changed:CurrentPhysicalProperties", vec![]);
        }
        w.fire(r, "Changed", vec![pname]);
        w.fire(r, &format!("Changed:{name}"), vec![]);
        if part_cf_changed {
            for k in ["Position", "AssemblyCenterOfMass", "Orientation", "Rotation"] {
                w.fire(r, "Changed", vec![Value::String(lua.create_string(k)?)]);
                w.fire(r, &format!("Changed:{k}"), vec![]);
            }
        }
        if mass_changed {
            for k in ["AssemblyMass", "Mass"] {
                w.fire(r, "Changed", vec![Value::String(lua.create_string(k)?)]);
                w.fire(r, &format!("Changed:{k}"), vec![]);
            }
        }
        if part_mat_changed {
            w.fire(r, "Changed", vec![Value::String(lua.create_string("CurrentPhysicalProperties")?)]);
            w.fire(r, "Changed:CurrentPhysicalProperties", vec![]);
        }
        if part_phys_changed || part_anchored_changed {
            for k in ["AssemblyMass", "AssemblyCenterOfMass"] {
                w.fire(r, "Changed", vec![Value::String(lua.create_string(k)?)]);
                w.fire(r, &format!("Changed:{k}"), vec![]);
            }
        }
        if part_massless_changed {
            w.fire(r, "Changed", vec![Value::String(lua.create_string("AssemblyMass")?)]);
            w.fire(r, "Changed:AssemblyMass", vec![]);
        }
        drop(w);
        if let (true, Some(c)) = (team_link, class) {
            domains::players_chat::team_link_after_store(lua, r, c.as_str(), name)?;
        }
    }
    Ok(())
}

/// Changed(key) and Changed:key on `r` for a property set through another
/// (Position through CFrame), made only when something could hear them:
/// a connection on `r`, game.ItemChanged, or telemetry.
fn fire_changed(lua: &Lua, r: Ref, key: &str) -> mlua::Result<()> {
    {
        let w = world(lua)?;
        if !w.listening.contains(&r) && !w.item_changed && !rustudio_core::telemetry::on() {
            return Ok(());
        }
    }
    let pname = Value::String(lua.create_string(key)?);
    let mut w = world(lua)?;
    w.fire(r, "Changed", vec![pname]);
    w.fire(r, &format!("Changed:{key}"), vec![]);
    Ok(())
}

/// After a script moved part `r` from `before` (CFrame, PivotTo): the rest
/// of its assembly moves with it at once, keeping its offsets, as in
/// Studio, where a read of a welded part right after the write already
/// sees it moved (an FPS view model sets its AnimBase from the camera,
/// then reads the Grip and AimPart it carries to aim down the sights; a
/// read a frame stale left the sights half way). The offsets are the
/// parts' current ones: a Motor6D.Transform set since the last step
/// isn't in them yet (Studio's neither). Play / Run only; parts outside
/// Workspace aren't joined (Studio leaves them where they are).
/// Writes `Attachment.CFrame` and emits Studio's exact `Changed` property
/// fan-out in order (verified Section 1 oracle):
/// - `CFrame`/`WorldCFrame`: `[Axis, WorldAxis, SecondaryAxis, WorldSecondaryAxis, Orientation, WorldOrientation, Position, WorldPosition, CFrame, WorldCFrame]`
/// - `Position`/`WorldPosition`: `[Position, WorldPosition, CFrame, WorldCFrame]`
/// - `Orientation`/`WorldOrientation`/`Rotation`/`WorldRotation`/`Axis`/`WorldAxis`: `[Axis, WorldAxis, SecondaryAxis, WorldSecondaryAxis, Orientation, WorldOrientation, CFrame, WorldCFrame]`
/// - `SecondaryAxis`/`WorldSecondaryAxis`: `[SecondaryAxis, WorldSecondaryAxis, Orientation, WorldOrientation, CFrame, WorldCFrame]`
pub(crate) fn store_attachment_cframe(lua: &Lua, r: Ref, key: &str, new_local: Xform) -> mlua::Result<()> {
    store_attachment_cframe_flags(lua, r, key, new_local, None)
}

fn store_attachment_cframe_flags(
    lua: &Lua,
    r: Ref,
    key: &str,
    new_local: Xform,
    accepted: Option<(bool, bool)>,
) -> mlua::Result<()> {
    const FAN_POS: &[&str] = &["Position", "WorldPosition", "CFrame", "WorldCFrame"];
    const FAN_ORI: &[&str] = &[
        "Axis", "WorldAxis", "SecondaryAxis", "WorldSecondaryAxis",
        "Orientation", "WorldOrientation", "CFrame", "WorldCFrame",
    ];
    const FAN_SEC: &[&str] = &[
        "SecondaryAxis", "WorldSecondaryAxis", "Orientation", "WorldOrientation",
        "CFrame", "WorldCFrame",
    ];
    let cf_key = ustr("CFrame");
    let v = Variant::CFrame(new_local.to_cframe());
    let mut w = world(lua)?;
    let before = (w.mode == RunMode::Edit && w.d().records_change(r))
        .then(|| w.d().dom.get_by_ref(r).map(|i| i.properties.clone()))
        .flatten();
    let (changed, old_xf) = {
        let Some(inst) = w.dm().dom.get_by_ref_mut(r) else {
            return Err(rt_err("the Instance no longer exists"));
        };
        let old = inst.properties.insert(cf_key, v.clone());
        let old_xf = match &old {
            Some(Variant::CFrame(c)) => Xform::from_cframe(c),
            _ => Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
        };
        let unset = old.is_none();
        let ch = if unset {
            Variant::CFrame(rbx_dom_weak::types::CFrame::identity()) != v
        } else {
            old.as_ref() != Some(&v)
        };
        (ch, old_xf)
    };
    if let Some(before) = before {
        note_prop_changes(&mut w, r, &before);
    }
    if !changed {
        return Ok(());
    }
    w.dm().mark_prop(r, cf_key);
    if w.side == Side::Server && w.has_peer {
        w.record(RepOp::Prop(r, "CFrame".to_string()));
    }
    let rigid_moves = domains::world::part::attachment_rigid_moves(w.d(), r);
    apply_assembly_pose(&mut w, rigid_moves);
    if !w.listening.contains(&r) && !w.item_changed && !rustudio_core::telemetry::on() {
        return Ok(());
    }
    drop(w);
    let mut dynamic_fan: Vec<&'static str> = Vec::new();
    let fan: &[&'static str] = match key {
        "Position" | "WorldPosition" => FAN_POS,
        "SecondaryAxis" | "WorldSecondaryAxis" => FAN_SEC,
        "Orientation" | "WorldOrientation" | "Rotation" | "WorldRotation" | "Axis" | "WorldAxis" => FAN_ORI,
        _ => {
            let (axis_ch, sec_ch) = match accepted {
                Some((a, s)) => (a && old_xf.rot.x_axis != new_local.rot.x_axis, s && old_xf.rot.y_axis != new_local.rot.y_axis),
                None => (old_xf.rot.x_axis != new_local.rot.x_axis, old_xf.rot.y_axis != new_local.rot.y_axis),
            };
            let rot_ch = axis_ch || sec_ch || old_xf.rot.z_axis != new_local.rot.z_axis;
            let pos_ch = old_xf.pos != new_local.pos;
            if axis_ch {
                dynamic_fan.push("Axis");
                dynamic_fan.push("WorldAxis");
            }
            if sec_ch {
                dynamic_fan.push("SecondaryAxis");
                dynamic_fan.push("WorldSecondaryAxis");
            }
            if rot_ch {
                dynamic_fan.push("Orientation");
                dynamic_fan.push("WorldOrientation");
            }
            if pos_ch {
                dynamic_fan.push("Position");
                dynamic_fan.push("WorldPosition");
            }
            dynamic_fan.push("CFrame");
            dynamic_fan.push("WorldCFrame");
            &dynamic_fan
        }
    };
    let names: Vec<Value> = fan
        .iter()
        .map(|k| Ok(Value::String(lua.create_string(k)?)))
        .collect::<mlua::Result<_>>()?;
    let mut w = world(lua)?;
    for (k, pname) in fan.iter().zip(names) {
        w.fire(r, "Changed", vec![pname]);
        if *k == "CFrame" {
            w.fire(r, "Changed:CFrame", vec![]);
        }
    }
    Ok(())
}

/// After a script sets `BasePart.Position`, `Orientation`, or `Rotation` on `r`
/// (which moves only `r`, without carrying its assembly):
/// - Active `WeldConstraint`s update `CFrame0` so the new offset persists across physics steps.
/// - Active rigid `JointInstance`s (`Weld`, `Snap`, `Glue`, `ManualWeld`, `ManualGlue`,
///   `Motor`, `Motor6D`) update `C1` (if `r == Part1`) or `C0` (if `r == Part0`) so
///   `Part0.CFrame * C0 == Part1.CFrame * C1` persists across physics steps.
/// - Active `RigidConstraint`s snap non-root `r` back to its attachment alignment.
fn adjust_joints_after_part_move(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let mut w = world(lua)?;
    let d = w.d();
    let Some(ws) = d.workspace() else { return Ok(()) };
    if !d.is_ancestor(ws, r) {
        return Ok(());
    }
    let cf = |d: &Document, x: Ref| match d.prop(x, "CFrame") {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(&c)),
        _ => None,
    };
    let anchored = |d: &Document, p: Ref| {
        matches!(d.prop(p, "Anchored"), Some(Variant::Bool(true)))
            || d.class_of(p).is_some_and(|c| c == "Terrain")
    };
    let (weld_updates, joint_updates, rigid_snap) = domains::world::part::with_graph(d, |g| {
        let mut weld_updates: Vec<(Ref, Xform)> = Vec::new();
        let mut joint_updates: Vec<(Ref, &'static str, Xform)> = Vec::new();
        let mut rigid_snap: Option<Xform> = None;
        let root = g.root(d, r);
        for j in g.joints_of(r) {
            if !rustudio_core::body::joint_enabled(d, j) {
                continue;
            }
            let Some(cls) = d.class_of(j) else { continue };
            match cls.as_str() {
                "WeldConstraint" => {
                    if let Some((p0, p1)) = rustudio_core::body::joint_parts(d, j) {
                        if p0 != p1 && d.is_ancestor(ws, p0) && d.is_ancestor(ws, p1) {
                            if let (Some(xf0), Some(xf1)) = (cf(d, p0), cf(d, p1)) {
                                weld_updates.push((j, compose(&xf0.inverse(), &xf1)));
                            }
                        }
                    }
                }
                "Weld" | "ManualWeld" | "Snap" | "Glue" | "ManualGlue" | "Motor" | "Motor6D" => {
                    if let Some((p0, p1, c0, c1)) = rustudio_core::body::joint_frames(d, j) {
                        if p0 != p1 && d.is_ancestor(ws, p0) && d.is_ancestor(ws, p1) {
                            if let (Some(xf0), Some(xf1)) = (cf(d, p0), cf(d, p1)) {
                                if r == p1 {
                                    let new_c1 = compose(&xf1.inverse(), &compose(&xf0, &c0)).orthonormalized();
                                    joint_updates.push((j, "C1", new_c1));
                                } else if r == p0 {
                                    let new_c0 = compose(&xf0.inverse(), &compose(&xf1, &c1)).orthonormalized();
                                    joint_updates.push((j, "C0", new_c0));
                                }
                            }
                        }
                    }
                }
                "RigidConstraint" if rigid_snap.is_none() => {
                    if let Some((p0, p1, c0, c1)) = rustudio_core::body::joint_frames(d, j) {
                        if p0 != p1
                            && d.is_ancestor(ws, p0)
                            && d.is_ancestor(ws, p1)
                            && !(anchored(d, p0) && anchored(d, p1))
                            && root != r
                        {
                            if r == p1 {
                                if let Some(xf0) = cf(d, p0) {
                                    rigid_snap = Some(compose(&compose(&xf0, &c0), &c1.inverse()).orthonormalized());
                                }
                            } else if r == p0 {
                                if let Some(xf1) = cf(d, p1) {
                                    rigid_snap = Some(compose(&compose(&xf1, &c1), &c0.inverse()).orthonormalized());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        (weld_updates, joint_updates, rigid_snap)
    });
    for (j, rel) in weld_updates {
        set_weld_offset(w.dm(), j, Some(rel));
    }
    for (j, prop, xf) in joint_updates {
        let key = ustr(prop);
        let val = Variant::CFrame(xf.to_cframe());
        if let Some(inst) = w.dm().dom.get_by_ref_mut(j) {
            inst.properties.insert(key, val);
        }
        w.dm().mark_prop(j, key);
        if w.side == Side::Server && w.has_peer {
            w.record(RepOp::Prop(j, prop.to_string()));
        }
    }
    if let Some(snap) = rigid_snap {
        apply_assembly_pose(&mut w, vec![(r, snap)]);
    }
    Ok(())
}

fn carry_assembly(lua: &Lua, r: Ref, before: Option<Xform>) -> mlua::Result<()> {
    let Some(before) = before else { return Ok(()) };
    let mut w = world(lua)?;
    let moves = {
        let d = w.d();
        let after = match d.prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            _ => return Ok(()),
        };
        if after == before {
            return Ok(());
        }
        let carried = domains::world::part::with_graph(d, |g| g.carried_by_move(d, r));
        if carried.is_empty() {
            return Ok(());
        }
        let delta = cf_mul(&after, &cf_inv(&before));
        let moves: Vec<(Ref, Xform)> = carried
            .into_iter()
            .filter_map(|q| match d.prop(q, "CFrame") {
                Some(Variant::CFrame(cf)) => Some((
                    q,
                    cf_mul(&delta, &Xform::from_cframe(&cf)).orthonormalized(),
                )),
                _ => None,
            })
            .collect();
        moves
    };
    apply_assembly_pose(&mut w, moves);
    Ok(())
}

fn apply_assembly_pose(w: &mut World, moves: Vec<(Ref, Xform)>) {
    static CFRAME: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| ustr("CFrame"));
    for (q, pose) in moves {
        let v = Variant::CFrame(pose.to_cframe());
        if !store_in_place(w, q, *CFRAME, &v) {
            if let Some(i) = w.dm().dom.get_by_ref_mut(q) {
                i.properties.insert(*CFRAME, v);
            }
            w.dm().mark_prop(q, *CFRAME);
            if w.side == Side::Server && w.has_peer {
                w.record(RepOp::Prop(q, "CFrame".to_string()));
            }
        }
    }
}

/// The change history's record of a script's property write: every
/// property of `r` that differs from `before` (the written one and its
/// twins).
pub(crate) fn note_prop_changes(w: &mut World, r: Ref, before: &rbx_dom_weak::PropMap) {
    let Some(inst) = w.d().dom.get_by_ref(r) else { return };
    let mut changes = Vec::new();
    for (k, nv) in inst.properties.iter() {
        if before.get(k) != Some(nv) {
            changes.push(doc::Change::Prop { r, name: *k, old: before.get(k).cloned(), new: Some(nv.clone()) });
        }
    }
    for (k, ov) in before.iter() {
        if !inst.properties.contains_key(k) {
            changes.push(doc::Change::Prop { r, name: *k, old: Some(ov.clone()), new: None });
        }
    }
    for c in changes {
        w.dm().note_script_change(c);
    }
}

/// A script's write of one property the runtime makes directly (Tags…),
/// `old` its value before: into the change history as `store_prop` does.
pub(crate) fn note_script_prop(w: &mut World, r: Ref, key: rbx_dom_weak::Ustr, old: Option<Variant>) {
    if w.mode != RunMode::Edit || !w.d().records_change(r) {
        return;
    }
    let new = w.d().dom.get_by_ref(r).and_then(|i| i.properties.get(&key).cloned());
    if new != old {
        w.dm().note_script_change(doc::Change::Prop { r, name: key, old, new });
    }
}

/// Sets or clears one attribute on `r`, preserving all other attributes,
/// firing `AttributeChanged` / `AttributeChanged:{name}`, and recording a
/// per-attribute replication op on the server.
fn set_attr(lua: &Lua, r: Ref, name: &str, var: Option<Variant>) -> mlua::Result<()> {
    let mut w = world(lua)?;
    let key = rustudio_core::ukey!("Attributes");
    let record_edit = w.mode == RunMode::Edit && w.d().records_change(r);
    let old_prop = {
        let Some(inst) = w.dm().dom.get_by_ref_mut(r) else {
            return Err(rt_err("the Instance no longer exists"));
        };
        let empty = Attributes::new();
        let old = match inst.properties.get(&key) {
            Some(Variant::Attributes(a)) => a,
            _ => &empty,
        };
        // The value it already has: nothing changes and nothing fires
        // (Roblox fires AttributeChanged only on a change).
        if old.get(name) == var.as_ref() {
            return Ok(());
        }
        if !record_edit {
            if let Some(var) = var {
                match inst.properties.get_mut(&key) {
                    Some(Variant::Attributes(attrs)) => {
                        attrs.insert(name.to_string(), var);
                    }
                    _ => {
                        let mut attrs = Attributes::new();
                        attrs.insert(name.to_string(), var);
                        inst.properties.insert(key, Variant::Attributes(attrs));
                    }
                }
                None
            } else {
                let mut attrs = Attributes::new();
                for (k, v) in old.iter() {
                    if k.as_str() != name {
                        attrs.insert(k.clone(), v.clone());
                    }
                }
                inst.properties.insert(key, Variant::Attributes(attrs));
                None
            }
        } else {
            // Rebuild without the key, then add the new value (nil clears it).
            let mut attrs = Attributes::new();
            for (k, v) in old.iter() {
                if k.as_str() != name {
                    attrs.insert(k.clone(), v.clone());
                }
            }
            if let Some(var) = var {
                attrs.insert(name.to_string(), var);
            }
            inst.properties.insert(key, Variant::Attributes(attrs))
        }
    };
    if record_edit {
        note_script_prop(&mut w, r, key, old_prop);
    }
    w.dm().mark_prop(r, key);
    w.record(RepOp::Attr(r, name.to_string()));
    if !w.listening.contains(&r) && !rustudio_core::telemetry::on() {
        return Ok(());
    }
    drop(w);
    let an = Value::String(lua.create_string(name)?);
    let mut w = world(lua)?;
    w.fire(r, "AttributeChanged", vec![an]);
    w.fire(r, &format!("AttributeChanged:{name}"), vec![]);
    Ok(())
}

pub(crate) fn set_callback(lua: &Lua, r: Ref, key: &str, value: Value) -> mlua::Result<()> {
    let ident = security::current(lua);
    let mut c = cache(lua)?;
    match value {
        Value::Function(f) => {
            let owner = if security::is_engine_function(&f) {
                None
            } else {
                security::current_script(lua).or_else(|| script_of_function(&f))
            };
            c.callbacks.insert((r, key.to_string()), (f, ident, owner));
        }
        _ => {
            c.callbacks.retain(|k, _| !(k.0 == r && k.1 == key));
        }
    }
    Ok(())
}

fn newindex(lua: &Lua, r: Ref, key: &str, value: Value) -> mlua::Result<()> {
    let (class_u, _) = inst_class(lua, r)?;
    newindex_routed(lua, r, key, value, class_u, &routes::route(class_u, key, -1))
}

/// `inst.key = value` with the member's route (runtime_routes.rs): only
/// the domains that can take the write are asked.
fn newindex_routed(
    lua: &Lua,
    r: Ref,
    key: &str,
    value: Value,
    class_u: rbx_dom_weak::Ustr,
    rt: &routes::Route,
) -> mlua::Result<()> {
    let class: &str = class_u.as_str();
    rustudio_core::telemetry::touch(class, key);
    // UICorner's per-corner radii are stored like any property (Foundation's
    // StyleSheets round with them: `.radius-circle ::UICorner` sets all four
    // to $RadiusCircle); CornerRadius sets all four (estimate: the API dump
    // has it NotReplicated beside them, an alias).
    if class == "UICorner" && (UICORNER_RADII.contains(&key) || key == "CornerRadius") {
        let x = opt_ud::<LUDim>(&value).ok_or_else(|| bad_assign(key, "UDim", &value))?;
        let u = Variant::UDim(UDim::new(x.scale, x.offset));
        let keys: &[&str] = if key == "CornerRadius" { &["CornerRadius", "TopLeftRadius", "TopRightRadius", "BottomLeftRadius", "BottomRightRadius"] } else { std::slice::from_ref(&key) };
        for k in keys {
            store_prop(lua, r, k, u.clone())?;
            fire_changed(lua, r, k)?;
        }
        return Ok(());
    }
    if (rt.ni_domains != 0 || domains::route_check_on())
        && domains::newindex_masked(lua, r, class, key, &value, rt.ni_domains)?
    {
        return Ok(());
    }
    if (rt.ni_ext || domains::route_check_on()) && ext::newindex(lua, r, class, key, &value)? {
        if !rt.ni_ext {
            eprintln!("ROUTE MISS ext takes {class}.{key} =");
        }
        return Ok(());
    }
    // The old FontSize enum ("Size28", Enum.FontSize.Size28) is TextSize in
    // Roblox: setting one sets the other.
    if key == "FontSize" && matches!(class, "TextLabel" | "TextButton" | "TextBox") {
        let name = match &value {
            Value::String(s) => s.to_str()?.to_string(),
            v => opt_ud::<LEnumItem>(v)
                .map(|e| e.name)
                .ok_or_else(|| bad_assign("FontSize", "EnumItem", v))?,
        };
        let px = name
            .strip_prefix("Size")
            .and_then(|n| n.parse::<f64>().ok())
            .ok_or_else(|| rt_err(&format!("Invalid value \"{name}\" for enum FontSize")))?;
        return newindex(lua, r, "TextSize", Value::Number(px));
    }
    // Any callback member of the API dump (GuiService.SendCoreUiNotification,
    // which NotificationScript2 assigns): kept for whatever invokes it.
    if matches!(rt.disp, Disp::Callback) {
        return set_callback(lua, r, key, value);
    }
    match key {
        "Name" => {
            let raw_full: Vec<u8> = match &value {
                Value::String(s) => s.as_bytes().to_vec(),
                // Studio converts a number, as for any string property.
                Value::Number(n) => n.to_string().into_bytes(),
                Value::Integer(n) => n.to_string().into_bytes(),
                _ => return Err(bad_assign("Name", "string", &value)),
            };
            let capped = &raw_full[..raw_full.len().min(100)];
            let valid_utf8 = std::str::from_utf8(capped).ok();
            let mut w = world(lua)?;
            let same = w
                .d()
                .dom
                .get_by_ref(r)
                .is_some_and(|i| w.name_bytes(r, i.name.as_bytes()) == capped);
            if same {
                return Ok(());
            }
            let s = match valid_utf8 {
                Some(t) => {
                    if !w.raw_names.is_empty() {
                        w.raw_names.remove(&r);
                    }
                    t.to_string()
                }
                None => {
                    w.raw_names.insert(r, capped.to_vec());
                    capped.utf8_chunks().map(|c| c.valid()).collect()
                }
            };
            let rec = w.mode == RunMode::Edit && w.d().records_change(r);
            let mut changed = false;
            if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                if i.name != s {
                    changed = true;
                    let old = std::mem::replace(&mut i.name, s.clone());
                    if rec {
                        w.dm().note_script_change(doc::Change::Name { r, old, new: s });
                    }
                }
            }
            if !changed {
                return Ok(());
            }
            let pname = Value::String(lua.create_string("Name")?);
            w.dm().mark_prop(r, ustr("Name"));
            drop(w);
            let pname = Value::String(lua.create_string("Name")?);
            let mut w = world(lua)?;
            w.fire(r, "Changed", vec![pname]);
            w.fire(r, "Changed:Name", vec![]);
            w.record(RepOp::Name(r));
            return Ok(());
        }
        "Parent" => {
            let p = match &value {
                Value::Nil => Ref::none(),
                // Luau's argument error at the assigning line.
                v => opt_inst(v).ok_or_else(|| {
                    crate::cmeta::located(format!(
                        "invalid argument #3 (Instance expected, got {})",
                        crate::cmeta::type_name(v)
                    ))
                })?,
            };
            return script_set_parent(lua, r, p);
        }
        "ClassName" => {
            return Err(rt_err(
                "Unable to assign property ClassName. Property is read only",
            ))
        }
        "OnInvoke" | "OnServerInvoke" | "OnClientInvoke" => {
            return set_callback(lua, r, key, value)
        }
        // Script.Enabled is Disabled turned round: places save Disabled, and
        // that is what decides whether it runs. Place B Newer's
        // MusicSystemInitializer parents ModernMusicGui and then sets its
        // Handler's Enabled (saved Disabled); rustudio kept that in a stub
        // and the Handler never ran.
        "Enabled" if matches!(class, "Script" | "LocalScript") => {
            let on = !matches!(value, Value::Nil | Value::Boolean(false));
            store_prop(lua, r, "Disabled", Variant::Bool(!on))?;
            if !on {
                stop_script(lua, r);
            }
            {
                let mut w = world(lua)?;
                if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                    i.properties.remove(&ustr("Enabled"));
                }
                w.fire(r, "Changed", vec![Value::String(lua.create_string("Enabled")?)]);
                w.fire(r, "Changed:Enabled", vec![]);
            }
            if on {
                start_if_enabled(lua, r)?;
            }
            return Ok(());
        }
        _ => {}
    }
    // Attachment world placement: stored as CFrame relative to the part (or
    // as given while it isn't on a part, like Roblox), with Studio's exact
    // Changed property fan-out order.
    if rt.set_attachment && key == "CFrame" {
        let written = opt_ud::<LCFrame>(&value)
            .ok_or_else(|| bad_assign(key, "CFrame", &value))?
            .0;
        let held = match world(lua)?.d().prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            _ => Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
        };
        let (cf, a_ok, s_ok) = rustudio_core::math::cf32::stored_attachment_flags(held, written);
        return store_attachment_cframe_flags(lua, r, key, cf, Some((a_ok, s_ok)));
    }
    if rt.set_attachment && key == "Position" {
        // (Only its own frame's turn is kept: the part's frame isn't needed.)
        let v = opt_ud::<LVector3>(&value).ok_or_else(|| bad_assign(key, "Vector3", &value))?.0;
        let rot = match world(lua)?.d().prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).rot,
            _ => glam::Mat3::IDENTITY,
        };
        return store_attachment_cframe(lua, r, key, Xform { pos: v, rot });
    }
    if rt.set_attachment {
        let (local, part) = attachment_frames(lua, r)?;
        let worldf = compose(&part, &local);
        if key == "WorldCFrame" {
            let cf = opt_ud::<LCFrame>(&value)
                .ok_or_else(|| bad_assign(key, "CoordinateFrame", &value))?;
            let rel = rustudio_core::math::cf32::object_space(&part, &cf.0);
            let (new_local, a_ok, s_ok) = rustudio_core::math::cf32::stored_attachment_flags(local, rel);
            return store_attachment_cframe_flags(lua, r, key, new_local, Some((a_ok, s_ok)));
        }
        let v = opt_ud::<LVector3>(&value)
            .ok_or_else(|| bad_assign(key, "Vector3", &value))?
            .0;
        let new_local = match key {
                    "WorldPosition" => rustudio_core::math::cf32::object_space(
                        &part,
                        &Xform {
                            pos: v,
                            rot: worldf.rot,
                        },
                    ),
                    "WorldOrientation" => {
                        let rel = rustudio_core::math::cf32::object_space(
                            &part,
                            &Xform::from_orientation_deg(worldf.pos, v),
                        );
                        rustudio_core::math::cf32::stored_attachment(local, rel)
                    }
                    "WorldRotation" => {
                        let rel = rustudio_core::math::cf32::object_space(
                            &part,
                            &Xform::from_rotation_deg(worldf.pos, v),
                        );
                        rustudio_core::math::cf32::stored_attachment(local, rel)
                    }
                    "Rotation" => rustudio_core::math::cf32::stored_attachment(
                        local,
                        Xform::from_rotation_deg(local.pos, v),
                    ),
                    "Position" => Xform {
                        pos: v,
                        rot: local.rot,
                    },
                    "Axis" | "WorldAxis" => {
                        let axis = if key == "WorldAxis" {
                            rustudio_core::math::cf32::vector_to_object(&part, v)
                        } else {
                            v
                        };
                        rustudio_core::math::cf32::with_axis(local, axis)
                    }
                    "SecondaryAxis" | "WorldSecondaryAxis" => {
                        let sec = if key == "WorldSecondaryAxis" {
                            rustudio_core::math::cf32::vector_to_object(&part, v)
                        } else {
                            v
                        };
                        rustudio_core::math::cf32::with_secondary_axis(local, sec)
                    }
                    _ => rustudio_core::math::cf32::stored_attachment(
                        local,
                        Xform::from_orientation_deg(local.pos, v),
                    ),
        };
        return store_attachment_cframe(lua, r, key, new_local);
    }
    if rt.set_part {
        match key {
            "Position" | "Orientation" | "Rotation" => {
                let v =
                    opt_ud::<LVector3>(&value).ok_or_else(|| bad_assign(key, "Vector3", &value))?;
                let xf = part_xform(lua, r)?;
                let nx = match key {
                    "Position" => Xform {
                        pos: v.0,
                        rot: xf.rot,
                    },
                    "Rotation" => Xform::from_rotation_deg(xf.pos, v.0),
                    _ => Xform::from_orientation_deg(xf.pos, v.0),
                };
                store_prop(lua, r, "CFrame", Variant::CFrame(nx.to_cframe()))?;
                adjust_joints_after_part_move(lua, r)?;
                return Ok(());
            }
            "Size" => {
                let v =
                    opt_ud::<LVector3>(&value).ok_or_else(|| bad_assign(key, "Vector3", &value))?;
                if !v.0.is_finite() {
                    return Ok(());
                }
                return store_prop(lua, r, "Size", Variant::Vector3(clamp_part_size(v.0)));
            }
            "BrickColor" | "brickColor" => {
                let b = opt_ud::<LBrickColor>(&value)
                    .ok_or_else(|| bad_assign(key, "BrickColor", &value))?;
                return store_prop(lua, r, "Color", Variant::Color3uint8(b.0.to_color3uint8()));
            }
            "AssemblyLinearVelocity" | "Velocity" => {
                let v =
                    opt_ud::<LVector3>(&value).ok_or_else(|| bad_assign(key, "Vector3", &value))?;
                let mut w = world(lua)?;
                w.velocities.insert(r, v.0);
                w.velocity_requests.push((r, v.0));
                return Ok(());
            }
            _ => {}
        }
    }
    if doc::is_a(class, "GuiBase3d") && key == "Color" {
        let b = opt_ud::<LBrickColor>(&value)
            .ok_or_else(|| bad_assign(key, "BrickColor", &value))?;
        let u = b.0.to_color3uint8();
        let c3 = rbx_dom_weak::types::Color3::new(
            u.r as f32 / 255.0,
            u.g as f32 / 255.0,
            u.b as f32 / 255.0,
        );
        store_prop(lua, r, "Color", Variant::BrickColor(b.0))?;
        return store_prop(lua, r, "Color3", Variant::Color3(c3));
    }
    if doc::is_a(class, "GuiObject") {
        let color3_prop = match key {
            "BackgroundColor" => Some("BackgroundColor3"),
            "BorderColor" => Some("BorderColor3"),
            "TextColor" if matches!(class, "TextLabel" | "TextButton" | "TextBox") => Some("TextColor3"),
            _ => None,
        };
        if let Some(c3_key) = color3_prop {
            let b = opt_ud::<LBrickColor>(&value)
                .ok_or_else(|| bad_assign(key, "BrickColor", &value))?;
            let u = b.0.to_color3uint8();
            let c3 = rbx_dom_weak::types::Color3::new(
                u.r as f32 / 255.0,
                u.g as f32 / 255.0,
                u.b as f32 / 255.0,
            );
            return store_prop(lua, r, c3_key, Variant::Color3(c3));
        }
    }
    if rt.prop.is_some_and(|p| p.hidden) && !security::internal(lua) {
        return Err(not_member(lua, r, class, key));
    }
    let Some(info) = rt.set else {
        // is a deprecated property in Roblox's reflection (e.g. `archivable`,
        // `brickColor`, `name`, `parent`, `className`, `localPlayer`), not
        // arbitrary auto-capitalized properties like `part.position`.
        let lower_prop_exists = (matches!(key, "name" | "parent" | "className" | "archivable") && !(class == "Terrain" && key == "name"))
            || rustudio_core::api::get()
                .and_then(|a| a.lookup(class, key))
                .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property);
        if lower_prop_exists {
            if let Some(cap) = capitalized(key)
                .filter(|c| prop_desc(class, c).is_some() || c == "Parent" || c == "Name" || c == "ClassName")
            {
                return newindex(lua, r, &cap, value);
            }
        }
        if stubs::assign(lua, r, class, key, &value)? {
            return Ok(());
        }
        crate::lua_bridge::gap(lua, "missing", class, key);
        return Err(not_member(lua, r, class, key));
    };
    let canon = info.canon.as_str();
    if class == "Debris" && key == "MaxItems" && security::current(lua) == security::GAME && !security::internal(lua) {
        return Err(rt_err(
            "The current thread cannot access 'DebrisService MaxItems is restricted' (lacking capability LocalUser)",
        ));
    }
    if class == "Player" && matches!(key, "UserId" | "userId") && security::current(lua) == security::GAME && !security::internal(lua) {
        let cur = match world(lua)?.d().prop(r, "UserId") {
            Some(Variant::Int64(n)) => n,
            Some(Variant::Int32(n)) => n as i64,
            _ => 0,
        };
        let same = match &value {
            Value::Integer(n) => *n == cur,
            Value::Number(n) => n.is_finite() && (*n as i64) == cur && (*n as i64 as f64) == *n,
            Value::String(s) => s.to_str().ok().and_then(|t| t.trim().parse::<f64>().ok()).is_some_and(|n| (n as i64) == cur && (n as i64 as f64) == n),
            _ => false,
        };
        if same {
            return Ok(());
        }
        return Err(rt_err(
            "The current thread cannot set 'Player's ID' (lacking capability WritePlayer)",
        ));
    }
    let Some((ty, enum_name)) = info.ty else {
        if info.read_only {
            return Err(rt_err(format!(
                "Unable to assign property {key}. Property is read only"
            )));
        }
        return Err(rt_err(format!("Unable to assign property {key}")));
    };
    // Validate Ref class and value type BEFORE read-only check (matches Roblox).
    if ty == VariantType::Ref && !value.is_nil() {
        let want = rustudio_core::api::get()
            .and_then(|a| a.prop_value_class(class, canon));
        match opt_inst(&value) {
            Some(ir) => {
                if let Some(want) = want {
                    if let Some(actual) = world(lua)?.d().class_of(ir) {
                        if !doc::is_a(actual.as_str(), want) {
                            return Err(rt_err(format!(
                                "Expected {want} got {actual} for {class}.{key}."
                            )));
                        }
                    }
                }
            }
            None => {
                if key == "Parent" {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #3 (Instance expected, got {})",
                        crate::cmeta::type_name(&value)
                    )));
                }
                let expected = match want {
                    Some("Object") | None => "Instance",
                    Some(w) => w,
                };
                return Err(bad_assign(key, expected, &value));
            }
        }
    }
    // (Only a Color3 conversion looks at what is stored now.)
    let existing = if matches!(ty, VariantType::Color3 | VariantType::Color3uint8) {
        world(lua)?.d().prop_key(r, info.canon)
    } else {
        None
    };
    let mut v = lua_to_variant_for(class, key, &value, ty, enum_name, existing.as_ref())?;
    if class == "Player" && security::current(lua) == security::GAME && !security::internal(lua) {
        if canon == "DisplayName" {
            let cur = match world(lua)?.d().prop(r, "DisplayName") {
                Some(Variant::String(s)) => s,
                _ => world(lua)?.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default(),
            };
            if matches!(&v, Variant::String(s) if *s == cur) {
                return Ok(());
            }
            return Err(rt_err(
                "The current thread cannot set 'Player's display name' (lacking capability WritePlayer)",
            ));
        }
        if matches!(
            canon,
            "DevCameraOcclusionMode"
                | "DevComputerCameraMode"
                | "DevComputerMovementMode"
                | "DevTouchCameraMode"
                | "DevTouchMovementMode"
                | "DevEnableMouseLock"
        ) {
            let is_client = world(lua)?.side == Side::Client;
            if is_client {
                let label = if canon == "DevEnableMouseLock" {
                    "DevEnableMouseLockOption"
                } else {
                    canon
                };
                if let Ok(mut w) = world(lua) {
                    w.output.push((Level::Error, format!("Insufficent permissions to set {label}")));
                }
                return Err(rt_err(format!(
                    "The current thread cannot set '{label}' (lacking capability RobloxScript)"
                )));
            }
        }
    }
    if info.read_only {
        let core_ok = security::current(lua) >= security::CORE && {
            let db = doc::db();
            db.classes
                .get(class)
                .and_then(|c| db.superclasses_iter(c).find_map(|cls| cls.properties.get(canon)))
                .is_some_and(|p| {
                    !p.tags.contains(&PropertyTag::ReadOnly)
                        && matches!(p.scriptability, Scriptability::None | Scriptability::Read)
                })
        };
        if !core_ok {
            return Err(rt_err(format!(
                "Unable to assign property {key}. Property is read only"
            )));
        }
    }
    if !info.acts {
        crate::lua_bridge::plain_write(lua, class, canon);
    }
    // Studio's own setters clamp these (mech::setter_clamp, with addresses).
    if let Variant::Float32(f) = v {
        if let Some(c) = mech::setter_clamp(class, canon, f) {
            v = Variant::Float32(c);
        }
    }
    if canon == "Size" && doc::is_a(class, "BasePart") {
        if let Variant::Vector3(s) = v {
            if !s.x.is_finite() || !s.y.is_finite() || !s.z.is_finite() {
                return Ok(());
            }
            v = Variant::Vector3(Vector3::new(
                s.x.clamp(0.001, 2048.0),
                s.y.clamp(0.001, 2048.0),
                s.z.clamp(0.001, 2048.0),
            ));
        }
    }
    // A write to either zoom limit is bounded by the other limit.
    if let (Some(opposite), Variant::Float32(distance)) = (camera_zoom_opposite(class, canon), &v) {
        let w = world(lua)?;
        if let Some(bound) = rustudio_render::scene::f32_of(w.d().prop(r, opposite)) {
            v = Variant::Float32(if canon == "CameraMinZoomDistance" {
                distance.min(bound)
            } else {
                distance.max(bound)
            });
        }
    }
    if class == "Humanoid" && canon == "Health" {
        let (max, old) = {
            let w = world(lua)?;
            let d = w.d();
            let max = match d.prop(r, "MaxHealth") {
                Some(Variant::Float32(m)) => m.max(0.0),
                _ => 100.0,
            };
            let old = match d.prop(r, "Health") {
                Some(Variant::Float32(h)) => h,
                _ => max,
            };
            (max, old)
        };
        let new = match v {
            Variant::Float32(h) => h.clamp(0.0, max),
            _ => old,
        };
        if new != old {
            store_prop(lua, r, canon, Variant::Float32(new))?;
            let mut w = world(lua)?;
            w.fire(r, "HealthChanged", vec![Value::Number(new as f64)]);
            if new <= 0.0 && old > 0.0 {
                w.fire(r, "Died", vec![]);
                w.died.push(r);
            }
        }
        return Ok(());
    }
    // A text object's Font writes its FontFace (font_enum.rs, Studio's
    // faces); Enum.Font.Unknown writes nothing.
    if canon == "Font" && crate::font_enum::has_font_view(class) {
        let Variant::Enum(e) = v else { return Ok(()) };
        let Some(face) = crate::font_enum::face_of_enum(e.to_u32()) else { return Ok(()) };
        let before = world(lua)?.d().prop(r, "FontFace");
        let changed = !matches!(&before, Some(Variant::Font(f))
            if f.family == face.family && f.weight == face.weight && f.style == face.style);
        store_prop(lua, r, "FontFace", Variant::Font(face))?;
        if changed {
            fire_changed(lua, r, "Font")?;
        }
        return Ok(());
    }
    // (and a FontFace write changes what Font reads: Changed for both, as
    // Studio fires them)
    if canon == "FontFace" && crate::font_enum::has_font_view(class) {
        let view = |v: Option<Variant>| match v {
            Some(Variant::Font(f)) => Some((f.family, f.weight, f.style)),
            _ => None,
        };
        let before = view(world(lua)?.d().prop(r, "FontFace"));
        let after = view(Some(v.clone()));
        store_prop_key(lua, r, info.canon, v)?;
        if before != after {
            fire_changed(lua, r, "Font")?;
        }
        return Ok(());
    }
    let enabling = canon == "Disabled"
        && matches!(v, Variant::Bool(false))
        && matches!(class, "Script" | "LocalScript");
    let disabling = canon == "Disabled"
        && matches!(v, Variant::Bool(true))
        && matches!(class, "Script" | "LocalScript");
    let carry = canon == "CFrame" && doc::is_a(class, "BasePart");
    let before = if carry { part_xform(lua, r).ok() } else { None };
    store_prop_key(lua, r, info.canon, v)?;
    if carry {
        carry_assembly(lua, r, before)?;
    }
    if enabling {
        start_if_enabled(lua, r)?;
    }
    if disabling {
        stop_script(lua, r);
    }
    Ok(())
}

/// The script a function was written in: its environment's `script`.
fn script_of_function(f: &Function) -> Option<Ref> {
    f.environment().and_then(|e| e.raw_get::<Value>("script").ok()).as_ref().and_then(opt_inst)
}

/// Zero-allocation raw-stack version of `script_of_function`: reads `getfenv(idx).script`.
#[inline]
unsafe fn script_of_function_at(l: *mut mlua::ffi::lua_State, idx: std::ffi::c_int) -> Option<Ref> {
    use mlua::ffi;
    unsafe {
        if ffi::lua_checkstack(l, 2) == 0 {
            return None;
        }
        ffi::lua_getfenv(l, idx);
        if ffi::lua_type(l, -1) != ffi::LUA_TTABLE {
            ffi::lua_pop(l, 1);
            return None;
        }
        ffi::lua_rawgetfield(l, -1, c"script".as_ptr());
        let p = ffi::lua_touserdatatagged(l, -1, crate::ltypes::INST_TAG) as *const LInst;
        let out = if !p.is_null() {
            Some(p.read_unaligned().0)
        } else {
            let p2 = ffi::lua_touserdatatagged(l, -1, crate::ltypes::OBJ_TAG) as *const LObj;
            if !p2.is_null() { Some(p2.read_unaligned().0) } else { None }
        };
        ffi::lua_pop(l, 2);
        out
    }
}

/// The script of the running code: the `script` of the nearest Lua
/// function on the current thread's stack that has one (plugin_host's
/// printidentity asset id).
pub fn running_script(lua: &Lua) -> Option<Ref> {
    for level in 0..32 {
        match lua.inspect_stack(level, |d| script_of_function(&d.function())) {
            Some(Some(r)) => return Some(r),
            Some(None) => {}
            None => break,
        }
    }
    None
}

/// A task's entry function precedes its first Lua stack frame. debug.info
/// on a task.delay or task.defer thread therefore sees no script until it runs.
fn unstarted_script_state(thread: *mut mlua::ffi::lua_State) -> Option<Ref> {
    // SAFETY: `thread` is a live Luau coroutine of this VM. A new Luau coroutine
    // has status OK and keeps its entry function in the first stack slot.
    unsafe {
        if mlua::ffi::lua_status(thread) != mlua::ffi::LUA_OK
            || mlua::ffi::lua_type(thread, 1) != mlua::ffi::LUA_TFUNCTION
        {
            return None;
        }
        script_of_function_at(thread, 1)
    }
}

/// A running Script / LocalScript is disabled: it ends, as in Roblox. Its
/// connections are disconnected and its threads (waiting on a signal, in
/// task.wait / task.delay / task.defer) never resume. Enabled again it runs
/// from the top. (A character's Animate script disabled by a game stops
/// playing its walk and run tracks: measured in Studio 0.747, the default
/// rig then stands in its joints' own pose while it moves.)
fn stop_script(lua: &Lua, r: Ref) {
    let was_running = world(lua).is_ok_and(|mut w| w.started.remove(&r));
    if !was_running {
        return;
    }
    // (lists taken out while Lua's debug.info runs)
    if let Ok(mut w) = world(lua) {
        if w.has_actors {
            let owner = w.actor_owner;
            w.actor_stops.push((owner, vec![r], false));
        }
    }
    stop_script_callbacks(lua, &HashSet::from([r]), false);
}

/// Whether a suspended thread is owned by or has any Lua frame matching `pred`
/// on its script ref (ModuleScripts included: a thread spawned or connected by
/// a Script through a ModuleScript carries that Script as its thread owner,
/// and a thread yielding inside a required module also has its caller below).
fn thread_runs(lua: &Lua, th: &Thread, pred: impl FnMut(Ref) -> bool) -> bool {
    thread_runs_state(lua, th.state(), pred)
}

fn thread_runs_state(lua: &Lua, thread: *mut mlua::ffi::lua_State, mut pred: impl FnMut(Ref) -> bool) -> bool {
    if unsafe { security::script_of_state(lua, thread) }.is_some_and(&mut pred) {
        return true;
    }
    use mlua::ffi;
    // Inspect the suspended stack directly. Calling debug.info, converting its
    // result into a Function and looking up its environment for every frame
    // dominated teardown in clients with many unrelated waiting scripts.
    let owners = unsafe {
        // Both states belong to this Lua VM. Protect stack growth just as
        // Luau's debug.info does for inspection of another coroutine.
        lua.exec_raw::<MultiValue>((), |state| {
            ffi::luaL_checkstack(state, 67, c"inspect suspended scripts".as_ptr());
            if thread != state {
                ffi::lua_rawcheckstack(thread, 1);
            }
            let mut frame = std::mem::zeroed::<ffi::lua_Debug>();
            for level in 0..64 {
                if ffi::lua_getinfo(thread, level, c"f".as_ptr(), &mut frame) == 0 {
                    break;
                }
                if thread != state {
                    ffi::lua_xmove(thread, state, 1);
                }
                if ffi::lua_iscfunction(state, -1) != 0 {
                    ffi::lua_pop(state, 1);
                    continue;
                }
                // Replace the frame function with its environment's script,
                // keeping only userdata for the normal Instance type check.
                ffi::lua_getfenv(state, -1);
                ffi::lua_rawgetfield(state, -1, c"script".as_ptr());
                if ffi::lua_type(state, -1) == ffi::LUA_TUSERDATA {
                    ffi::lua_replace(state, -3);
                    ffi::lua_pop(state, 1);
                } else {
                    ffi::lua_pop(state, 3);
                }
            }
        })
    }
    .unwrap_or_default();
    owners.iter().filter_map(opt_inst).any(&mut pred) || unstarted_script_state(thread).is_some_and(pred)
}

/// Whether any Lua frame of a suspended thread runs code of one of `set`'s
/// scripts.
fn thread_runs_any(lua: &Lua, th: &Thread, set: &HashSet<Ref>) -> bool {
    thread_runs(lua, th, |r| set.contains(&r))
}

fn thread_runs_any_state(lua: &Lua, thread: *mut mlua::ffi::lua_State, set: &HashSet<Ref>) -> bool {
    thread_runs_state(lua, thread, |r| set.contains(&r))
}

/// Ends every thread and connection running code of `set`'s scripts,
/// wherever it yields (an unloaded plugin: Studio stops all of its code,
/// including threads parked inside its ModuleScripts).
fn stop_code_of(lua: &Lua, set: &HashSet<Ref>) {
    if set.is_empty() {
        return;
    }
    let _scope = rustudio_core::bench::scope("stop_script_subtree");
    if let Ok(mut w) = world(lua) {
        if w.has_actors {
            let owner = w.actor_owner;
            w.actor_stops.push((owner, set.iter().copied().collect(), true));
        }
        for r in set {
            w.started.remove(r);
        }
    }
    stop_script_callbacks(lua, set, true);
}

fn stop_script_callbacks(lua: &Lua, set: &HashSet<Ref>, include_retired: bool) {
    let (mut waiters, mut changed) = {
        let Ok(mut s) = signals(lua) else { return };
        let keys: rustc_hash::FxHashSet<_> = set.iter()
            .filter_map(|r| s.script_connections.get(r))
            .flat_map(|keys| keys.keys().cloned())
            .collect();
        let mut changed = Vec::new();
        for key in keys {
            let remove = |c: &Conn| c.owner.is_some_and(|r| set.contains(&r));
            if s.remove_connections(&key, false, remove) {
                changed.push(key.0);
            }
            if include_retired && key.1 == rustudio_core::ukey!("AncestryChanged") {
                s.remove_connections(&key, true, remove);
            }
        }
        (std::mem::take(&mut s.waiters), changed)
    };
    for (key, list) in &mut waiters {
        let before = list.len();
        list.retain(|(_, th)| !thread_runs_any(lua, th, set));
        if before != 0 && list.is_empty() {
            changed.push(key.0);
        }
    }
    if let Some(mut s) = lua.app_data_mut::<Signals>() {
        for (k, mut v) in std::mem::take(&mut s.waiters) {
            waiters.entry(k).or_default().append(&mut v);
        }
        s.waiters = waiters;
    }
    for r in changed {
        prune_listener(lua, r);
    }
    retain_scheduled_states(lua, |co| !thread_runs_any_state(lua, co, set));
    if let Some(mut a) = lua.app_data_mut::<actor_vm::Local>() {
        a.retain(|th| !thread_runs_any(lua, th, set));
    }
    retain_invokes(lua, |th| !thread_runs_any(lua, th, set));
    // Disconnect Lua-side signals (LuaSignal: InputObject.Changed /
    // GetPropertyChangedSignal) owned by any stopped script.
    let slots: Vec<u32> = set
        .iter()
        .filter_map(|&r| security::script_slot_existing(lua, r))
        .collect();
    if !slots.is_empty() {
        if let Ok(stop_fn) = lua.named_registry_value::<Function>("rs_stop_lua_signals") {
            let _ = stop_fn.call::<()>(slots);
        }
    }
}

fn retain_invokes(lua: &Lua, mut keep: impl FnMut(&Thread) -> bool) {
    let mut waiting = match lua.app_data_mut::<Invokes>() {
        Some(mut inv) => std::mem::take(&mut inv.waiting),
        None => return,
    };
    waiting.retain(|_, th| keep(th));
    if let Some(mut inv) = lua.app_data_mut::<Invokes>() {
        for (k, v) in std::mem::take(&mut inv.waiting) {
            waiting.insert(k, v);
        }
        inv.waiting = waiting;
    }
}

fn clear_sched_slots(lua: &Lua, slots: &[i32]) {
    if slots.is_empty() {
        return;
    }
    if let Ok(tbl) = lua.named_registry_value::<Table>("rs_sched_threads") {
        for &slot in slots {
            let _ = tbl.raw_set(slot, Value::Nil);
        }
    }
}

fn retain_scheduled_states(lua: &Lua, mut keep: impl FnMut(*mut mlua::ffi::lua_State) -> bool) {
    let (mut timer_map, mut ready, mut deferred) = match lua.app_data_mut::<Sched>() {
        Some(mut s) => {
            s.timer_heap.clear();
            s.thread_states.clear();
            s.cancelled.clear();
            s.legacy_count = 0;
            (
                std::mem::take(&mut s.timer_map),
                std::mem::take(&mut s.ready),
                std::mem::take(&mut s.deferred),
            )
        }
        None => return,
    };
    let mut freed_slots = Vec::new();
    timer_map.retain(|_, t| {
        if keep(t.thread.state()) {
            true
        } else {
            if let Some(slot) = t.thread.slot() {
                freed_slots.push(slot);
            }
            false
        }
    });
    ready.retain(|(_, t)| {
        if keep(t.thread.state()) {
            true
        } else {
            if let Some(slot) = t.thread.slot() {
                freed_slots.push(slot);
            }
            false
        }
    });
    deferred.retain(|(_, th, _)| {
        if keep(th.state()) {
            true
        } else {
            if let Some(slot) = th.slot() {
                freed_slots.push(slot);
            }
            false
        }
    });
    clear_sched_slots(lua, &freed_slots);
    if let Some(mut s) = lua.app_data_mut::<Sched>() {
        for slot in freed_slots {
            s.free_slot(slot);
        }
        let mut new_timers = std::mem::take(&mut s.timer_map);
        let mut new_ready = std::mem::take(&mut s.ready);
        let mut new_deferred = std::mem::take(&mut s.deferred);
        s.timer_heap.clear();
        s.thread_states.clear();
        s.legacy_count = 0;
        timer_map.extend(new_timers.drain());
        ready.append(&mut new_ready);
        deferred.append(&mut new_deferred);
        for (&id, t) in &timer_map {
            s.timer_heap.push(TimerHeapKey { at: t.at, id });
            if t.legacy {
                s.legacy_count += 1;
            } else if t.child_wait.is_none() {
                let st = if t.args.is_some() { "delayed" } else { "waiting" };
                s.thread_states.insert(t.thread.ptr_usize(), (st, id));
            }
        }
        for (id, t) in &ready {
            if t.legacy {
                s.legacy_count += 1;
            } else if t.child_wait.is_none() {
                let st = if t.args.is_some() { "delayed" } else { "waiting" };
                s.thread_states.insert(t.thread.ptr_usize(), (st, *id));
            }
        }
        for (id, th, _) in &deferred {
            s.thread_states.insert(th.ptr_usize(), ("deferred", *id));
        }
        s.timer_map = timer_map;
        s.ready = ready;
        s.deferred = deferred;
    }
}


/// Whether a script is enabled: not Disabled (and no saved Enabled false).
fn script_enabled_here(lua: &Lua, r: Ref) -> mlua::Result<bool> {
    let w = world(lua)?;
    let d = w.d();
    Ok(!matches!(d.prop(r, "Disabled"), Some(Variant::Bool(true)))
        && !matches!(d.prop(r, "Enabled"), Some(Variant::Bool(false))))
}

/// A script that hasn't run starts (next dispatch) when it's enabled where
/// it runs, as in Roblox.
fn start_if_enabled(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if !w.started.contains(&r) && w.runs_here(r) {
        w.to_start.push(r);
    }
    Ok(())
}

// ---------------------------------------------------------------- methods

fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

/// Formats a number as Roblox's reflected string parameter does (`%.20g`,
/// `NAN`, `INF`, `-INF`, `-0`, subnormals kept).
pub(crate) fn cast_number_text(number: f64) -> String {
    if number.is_nan() {
        return "NAN".into();
    }
    if number.is_infinite() {
        return if number > 0.0 { "INF" } else { "-INF" }.into();
    }
    let scientific = format!("{number:.19e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trimmed = |digits: &str| {
        if digits.contains('.') {
            digits.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            digits.to_string()
        }
    };
    if (-4..20).contains(&exponent) {
        trimmed(&format!("{number:.*}", (19 - exponent) as usize))
    } else {
        format!(
            "{}e{}{:02}",
            trimmed(mantissa),
            if exponent < 0 { '-' } else { '+' },
            exponent.abs()
        )
    }
}

/// Formats a Vector3 as Roblox's reflected string parameter does (`%.9g` per
/// component, `NAN`, `INF`, `-INF`).
pub(crate) fn cast_vector_text(vector: mlua::Vector) -> String {
    let fmt = |c: f32| -> String {
        if c.is_nan() {
            "NAN".into()
        } else if c.is_infinite() {
            if c > 0.0 { "INF" } else { "-INF" }.into()
        } else {
            crate::ltypes::fmt_g(c as f64, 9)
        }
    };
    format!("{}, {}, {}", fmt(vector.x()), fmt(vector.y()), fmt(vector.z()))
}

/// Casts any non-nil Lua value to the text Roblox's reflected string parameter
/// produces (Studio 0.747).
pub(crate) fn cast_text(lua: &Lua, value: &Value) -> mlua::Result<String> {
    Ok(match value {
        Value::String(s) => lua_text(s),
        Value::Number(n) => cast_number_text(*n),
        Value::Integer(n) => cast_number_text(*n as f64),
        Value::Vector(v) => cast_vector_text(*v),
        Value::Boolean(b) => b.to_string(),
        Value::Table(_) => "{}".into(),
        Value::Function(_) => "function".into(),
        Value::Thread(_) => "nil".into(),
        Value::Buffer(b) => format!("buffer {{ Size = {} }}", b.len()),
        Value::UserData(u) => {
            if opt_inst(value).is_some() {
                "Instance".into()
            } else if u.is::<LEnum>() || u.is::<LEnums>() {
                "nil".into()
            } else if u.is::<crate::ltypes::LSignal>() {
                "EventInstance".into()
            } else if let Ok(e) = u.borrow::<LEnumItem>() {
                e.name.clone()
            } else if crate::ltypes::userdata_type_name(u) == "userdata" {
                "nil".into()
            } else {
                lua.globals()
                    .get::<Function>("tostring")?
                    .call::<String>(value.clone())?
            }
        }
        _ => "nil".into(),
    })
}

/// Captures the running Luau thread's non-C, non-prelude call frames in
/// Studio's `Stack Begin / Script '...', Line N / Stack End` format.
fn capture_script_stack_lines(lua: &Lua) -> Vec<String> {
    let mut lines = Vec::new();
    let _ = unsafe {
        lua.exec_raw::<()>((), |state| {
            let mut debug: mlua::ffi::lua_Debug = std::mem::zeroed();
            let mut level = 0;
            while level < 128
                && mlua::ffi::lua_getinfo(state, level, c"sln".as_ptr(), &mut debug) != 0
            {
                level += 1;
                if debug.what.is_null()
                    || std::ffi::CStr::from_ptr(debug.what).to_bytes() == b"C"
                {
                    continue;
                }
                let raw_src = if !debug.short_src.is_null() {
                    std::ffi::CStr::from_ptr(debug.short_src).to_string_lossy()
                } else {
                    std::borrow::Cow::Borrowed("")
                };
                let src = raw_src.trim_start_matches(['=', '@']);
                if src.is_empty() || src.starts_with('[') || src.starts_with("rustudio.") {
                    continue;
                }
                let line = debug.currentline.max(0);
                let entry = if !debug.name.is_null() {
                    let fname = std::ffi::CStr::from_ptr(debug.name).to_string_lossy();
                    format!("Script '{src}', Line {line} - function {fname}")
                } else {
                    format!("Script '{src}', Line {line}")
                };
                lines.push(entry);
            }
        })
    };
    lines
}

/// Emits Studio's `argument #<n> expects a string, but <typeof> was passed`
/// warning (with the script stack) into session output / `LogService.MessageOut`.
pub(crate) fn warn_string_param(lua: &Lua, value: &Value, arg_idx: usize) {
    let ty = crate::cmeta::lua_typeof(lua, value);
    let header = format!("argument #{arg_idx} expects a string, but {ty} was passed");
    let frames = capture_script_stack_lines(lua);
    let full = if frames.is_empty() {
        header
    } else {
        let mut out = String::with_capacity(header.len() + 32 + frames.len() * 48);
        out.push_str(&header);
        out.push_str("\nStack Begin\n");
        for f in &frames {
            out.push_str(f);
            out.push('\n');
        }
        out.push_str("Stack End");
        out
    };
    if let Ok(mut w) = world(lua) {
        w.output.push((Level::Warn, full));
    }
}

/// Reflected string parameter coercion (Studio 0.747):
/// - `nil` → `Argument <arg_idx> missing or nil`
/// - `string` → verbatim
/// - `number` → `cast_number_text` (no warning)
/// - anything else → optional `warn_string_param`, table-copy validation, then `cast_text`.
pub(crate) fn string_param(
    lua: &Lua,
    value: &Value,
    arg_idx: usize,
    warn: bool,
    height: usize,
) -> mlua::Result<String> {
    match value {
        Value::Nil => Err(rt_err(format!("Argument {arg_idx} missing or nil"))),
        Value::String(s) => Ok(lua_text(s)),
        Value::Number(_) | Value::Integer(_) => cast_text(lua, value),
        _ => {
            if warn {
                warn_string_param(lua, value, arg_idx);
            }
            if matches!(value, Value::Table(_)) {
                table_copy::validate_table(lua, value, height)?;
            }
            cast_text(lua, value)
        }
    }
}

fn arg_str(args: &MultiValue, i: usize, _what: &str) -> mlua::Result<String> {
    match arg(args, i) {
        Value::String(s) => Ok(lua_text(&s)),
        Value::Number(n) => Ok(cast_number_text(n)),
        Value::Integer(n) => Ok(cast_number_text(n as f64)),
        Value::Vector(v) => Ok(cast_vector_text(v)),
        Value::Boolean(b) => Ok(b.to_string()),
        Value::Nil => Err(rt_err(format!("Argument {i} missing or nil"))),
        Value::Table(_) => Ok("{}".into()),
        v => Err(rt_err(format!("Unable to cast {} to string", crate::cmeta::type_name(&v)))),
    }
}

fn arg_str_lua(lua: &Lua, args: &MultiValue, i: usize) -> mlua::Result<String> {
    let v = arg(args, i);
    string_param(lua, &v, i, true, args.len())
}

/// Descendants of `root` (DataModel), skipping hidden core services (`CoreGui`,
/// `CorePackages`) and their subtrees so game scripts never see or walk them.
fn descendants_skip_hidden(d: &Document, root: Ref) -> Vec<Ref> {
    let mut out = Vec::new();
    let Some(top) = d.dom.get_by_ref(root) else { return out };
    for &c in top.children() {
        let Some(ci) = d.dom.get_by_ref(c) else { continue };
        if security::is_hidden_service_class(&ci.class) {
            continue;
        }
        for desc in d.dom.descendants_of(c) {
            out.push(desc.referent());
        }
    }
    out
}

fn children_of(lua: &Lua, r: Ref) -> mlua::Result<Vec<Ref>> {
    let w = world(lua)?;
    let d = w.d();
    let hide_core = d.dom.root_ref() == r && security::hides_core_services(lua);
    Ok(d.dom
        .get_by_ref(r)
        .map(|i| {
            if hide_core {
                i.children()
                    .iter()
                    .copied()
                    .filter(|c| d.dom.get_by_ref(*c).is_none_or(|ci| !security::is_hidden_service_class(&ci.class)))
                    .collect()
            } else {
                i.children().to_vec()
            }
        })
        .unwrap_or_default())
}

fn list(lua: &Lua, refs: Vec<Ref>) -> mlua::Result<Table> {
    if domains::assets_cloud::scene::any_access_blocked(lua, &refs) {
        return Err(rt_err("The current thread cannot access 'RealtimeMedia' (lacking capability InternalTest)"));
    }
    let t = lua.create_table_with_capacity(refs.len(), 0)?;
    let mut c = cache(lua)?;
    let weak = c.weak.clone();
    for (i, r) in refs.into_iter().enumerate() {
        if r.is_none() {
            t.raw_set(i + 1, Value::Nil)?;
            continue;
        }
        let slot = c.instance_slot(r);
        let val = match weak.as_ref() {
            Some(weak) => match weak.raw_get::<Value>(slot)? {
                Value::UserData(u) => Value::UserData(u),
                _ => {
                    let u = new_inst_ud(lua, r)?;
                    weak.raw_set(slot, u.clone())?;
                    c.fresh.push(r);
                    Value::UserData(u)
                }
            },
            None => Value::UserData(new_inst_ud(lua, r)?),
        };
        t.raw_set(i + 1, val)?;
    }
    Ok(t)
}

fn find_child(
    lua: &Lua,
    r: Ref,
    pred: impl Fn(&rbx_dom_weak::Instance) -> bool,
    recursive: bool,
) -> mlua::Result<Option<Ref>> {
    let w = world(lua)?;
    let d = w.d();
    let hide_core = d.dom.root_ref() == r && security::hides_core_services(lua);
    Ok(if recursive {
        if hide_core {
            let Some(top) = d.dom.get_by_ref(r) else { return Ok(None) };
            top.children().iter().copied().find_map(|c| {
                let ci = d.dom.get_by_ref(c)?;
                if security::is_hidden_service_class(&ci.class) {
                    return None;
                }
                d.dom.descendants_of(c).find(|i| pred(i)).map(|i| i.referent())
            })
        } else {
            d.dom
                .descendants_of(r)
                .filter(|i| i.referent() != r)
                .find(|i| pred(i))
                .map(|i| i.referent())
        }
    } else {
        d.dom.get_by_ref(r).and_then(|i| {
            i.children().iter().copied().find(|c| {
                d.dom
                    .get_by_ref(*c)
                    .is_some_and(|ci| !(hide_core && security::is_hidden_service_class(&ci.class)) && pred(ci))
            })
        })
    })
}

/// Children by name for parents with many children (Place B's Workspace:
/// FindFirstChild scanned thousands per call). Kept from the document's
/// journal: a child added, moved in or renamed is added to its parent's
/// lists; one that left is filtered out when looked up.
/// Open debug.profilebegin markers per thread (by pointer), for the current
/// resumption only: Studio's profiler stack doesn't survive a yield.
#[derive(Default)]
struct ProfileDepth(HashMap<usize, u32>);

#[derive(Default)]
struct ChildIndex {
    doc_id: u64,
    /// An Actor VM's place in the document's journal (World::vm_marks).
    cursor: Option<u64>,
    /// Parent → name → children that had that name there (maybe stale).
    by_parent: HashMap<Ref, HashMap<String, Vec<Ref>>>,
}

/// Parents with fewer children are just scanned.
const CHILD_INDEX_MIN: usize = 64;

/// A child of `r` by name (`inst.Name`, FindFirstChild, WaitForChild).
/// The DataModel's services answer to the Name Roblox's instance has
/// where that differs from the class, too: RunService is "Run Service"
/// there, and a game's modules read `game["Run Service"]` (rustudio names
/// its services by class: crates/rustudio-core/src/doc.rs
/// default_instance_name; mech::service_class_for_name lists the aliases).
fn find_named_child(lua: &Lua, r: Ref, name: &str) -> mlua::Result<Option<Ref>> {
    if let Some(c) = find_named_child_plain(lua, r, name)? {
        return Ok(Some(c));
    }
    let Some(service) = mech::service_class_for_name(name) else {
        return Ok(None);
    };
    let is_game = world(lua)?.d().dom.root_ref() == r;
    if !is_game || security::service_hidden(lua, service) {
        return Ok(None);
    }
    // (made if no script asked for it yet, as `game:GetService` does: the
    // service is always there on Roblox)
    get_service(lua, service, true)
}

fn find_named_child_plain(lua: &Lua, r: Ref, name: &str) -> mlua::Result<Option<Ref>> {
    let w = world(lua)?;
    let d = w.d();
    let Some(i) = d.dom.get_by_ref(r) else {
        return Ok(None);
    };
    let hide_core = d.dom.root_ref() == r && security::hides_core_services(lua);
    if i.children().len() < CHILD_INDEX_MIN {
        return Ok(i.children().iter().copied().find(|c| {
            d.dom
                .get_by_ref(*c)
                .is_some_and(|ci| ci.name == name && !(hide_core && security::is_hidden_service_class(&ci.class)))
        }));
    }
    drop(w);
    let mut w = world(lua)?;
    let mut ix = lua
        .app_data_mut::<ChildIndex>()
        .ok_or_else(|| rt_err("child index missing"))?;
    let marks = w.vm_marks(doc::Reader::Children, &mut ix.cursor);
    let d = w.d();
    match marks {
        doc::Marks::Some(m) if ix.doc_id == d.id => {
            for mark in m {
                let c = match mark {
                    doc::Mark::Tree(c) => c,
                    doc::Mark::Prop(c, n) if n == "Name" => c,
                    _ => continue,
                };
                let Some(ci) = d.dom.get_by_ref(c) else { continue };
                if let Some(names) = ix.by_parent.get_mut(&ci.parent()) {
                    let list = names.entry(ci.name.clone()).or_default();
                    if !list.contains(&c) {
                        list.push(c);
                    }
                }
            }
        }
        doc::Marks::Some(_) => {}
        doc::Marks::All => ix.by_parent.clear(),
    }
    if ix.doc_id != d.id {
        ix.doc_id = d.id;
        ix.by_parent.clear();
    }
    let Some(i) = d.dom.get_by_ref(r) else {
        return Ok(None);
    };
    let names = ix.by_parent.entry(r).or_insert_with(|| {
        let mut m: HashMap<String, Vec<Ref>> = HashMap::with_capacity(i.children().len());
        for c in i.children() {
            if let Some(ci) = d.dom.get_by_ref(*c) {
                m.entry(ci.name.clone()).or_default().push(*c);
            }
        }
        m
    });
    let Some(list) = names.get_mut(name) else {
        return Ok(None);
    };
    // Still here under that name; with several, the first in child order.
    // (The index is shared by every caller, so only stale entries leave it;
    // what this caller may see is filtered below.)
    list.retain(|c| d.dom.get_by_ref(*c).is_some_and(|ci| ci.parent() == r && ci.name == name));
    let visible = |c: &Ref| {
        !(hide_core && d.dom.get_by_ref(*c).is_some_and(|ci| security::is_hidden_service_class(&ci.class)))
    };
    Ok(match list.iter().filter(|c| visible(c)).count() {
        0 => None,
        1 => list.iter().copied().find(|c| visible(c)),
        _ => i.children().iter().copied().find(|c| list.contains(c) && visible(c)),
    })
}

fn find_ancestor(
    lua: &Lua,
    r: Ref,
    pred: impl Fn(&rbx_dom_weak::Instance) -> bool,
) -> mlua::Result<Option<Ref>> {
    let w = world(lua)?;
    let d = w.d();
    let mut cur = d
        .dom
        .get_by_ref(r)
        .map(|i| i.parent())
        .unwrap_or_else(Ref::none);
    while let Some(i) = d.dom.get_by_ref(cur) {
        if pred(i) {
            return Ok(Some(cur));
        }
        cur = i.parent();
    }
    Ok(None)
}

fn opt_ref_value(lua: &Lua, r: Option<Ref>) -> mlua::Result<Value> {
    match r {
        Some(r) => inst_value(lua, r),
        None => Ok(Value::Nil),
    }
}

/// The services `get_service` answers nil for whether or not they exist.
fn service_studio_only(lua: &Lua, class: &str) -> bool {
    // Studio-only services: GetService / FindService give game scripts nil
    // (measured in Studio, checks/parity/testing.md).
    // (Plugins see them: measured, StudioService's Parent is the edit
    // DataModel.)
    (matches!(
        class,
        "DebuggerManager" | "PluginDebugService" | "StudioService" | "DraggerService" | "LiveSyncService" | "TestCoordinatorService"
    ) && security::current(lua) == security::GAME)
    // Studio's edit DataModel hides StudioPublishService from user plugins and
    // game scripts, while
    // built-in Studio plugins (PublishPlaceAs, identity 6) read it directly.
        || (class == "StudioPublishService"
            && !matches!(security::current(lua), security::BUILTIN_PLUGIN | security::CORE))
}

fn get_service(lua: &Lua, class: &str, create: bool) -> mlua::Result<Option<Ref>> {
    let class = class.split('\0').next().unwrap_or(class);
    if class == "AuroraScript" {
        return Err(rt_err("This type can not be instantiated"));
    }
    if service_studio_only(lua, class) {
        return Ok(None);
    }
    let w = world(lua)?;
    let root = w.d().dom.root_ref();
    if let Some(r) = w.d().find_child(root, class) {
        return Ok(Some(r));
    }
    // Studio 0.747: GetService / FindService answers nil for any non-service
    // name known to reflection (classes, members, enums, enum items, types),
    // and raises `'X' is not a valid Service name` for unknown names.
    if !doc::is_service(class) {
        let api_class = rustudio_core::api::get().and_then(|a| a.classes.get(class));
        let is_class = api_class.is_some() || doc::db().classes.contains_key(class);
        if !is_class {
            if is_known_reflection_name(class) {
                return Ok(None);
            }
            return Err(rt_err(format!("'{class}' is not a valid Service name")));
        }
        if create && doc::is_script_creatable(class) {
            drop(w);
            security::check_create(lua, class)?;
        }
        return Ok(None);
    }
    drop(w);
    if !create {
        return Ok(None);
    }
    actor_vm::require_serial(lua)?;
    security::check_create(lua, class)?;
    let service_name = match class {
        "RunService" => "Run Service",
        "TeleportService" => "Teleport Service",
        "ScriptContext" => "Script Context",
        _ => class,
    };
    let mut w = world(lua)?;
    let root = w.d().dom.root_ref();
    let r = w
        .dm()
        .dom
        .insert(root, InstanceBuilder::new(class).with_name(service_name));
    w.dm().mark_tree(r);
    w.structure_changed = true;
    Ok(Some(r))
}

/// RunService:setThrottleFramerateEnabled: a CoreScript asked for a lower
/// frame rate (its page lost focus); the host paces frames at
/// `mech::APP_THROTTLE_FPS` while it is set.
pub static THROTTLE_FRAMERATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A model's pivot: its PrimaryPart, else the centre of its parts.
/// When this process started (os.clock's origin, as in Studio).
/// RUSTUDIO_GAME_CLOCK: virtual script time spent this frame (os.clock calls), and what
/// one call costs (10 µs).
static GAME_CLOCK_SPENT: std::sync::Mutex<f64> = std::sync::Mutex::new(0.0);
const GAME_CLOCK_CALL: f64 = 1e-5;

/// RUSTUDIO_GAME_CLOCK: the script time spent since the last call, in whole periods of a
/// `hz` display (a frame's time is whole display periods), and starts the next frame's
/// count. A frame whose scripts spun on os.clock for 0.083 s steps 5 periods more.
pub fn take_game_clock_spent(hz: f32) -> f32 {
    let mut e = GAME_CLOCK_SPENT.lock().unwrap_or_else(|e| e.into_inner());
    let n = (*e * hz as f64).round();
    *e = 0.0;
    (n / hz as f64) as f32
}

pub fn process_start() -> Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// A BasePart's pivot (Roblox): its CFrame · PivotOffset.
fn part_pivot(d: &Document, r: Ref) -> Option<Xform> {
    static KEYS: std::sync::LazyLock<[rbx_dom_weak::Ustr; 2]> =
        std::sync::LazyLock::new(|| [ustr("CFrame"), ustr("PivotOffset")]);
    let [k_cframe, k_offset] = *KEYS;
    let inst = d.dom.get_by_ref(r)?;
    let cf = match inst.properties.get(&k_cframe) {
        Some(Variant::CFrame(cf)) => *cf,
        Some(_) => return None,
        None => match d.prop_key(r, k_cframe) {
            Some(Variant::CFrame(cf)) => cf,
            _ => return None,
        },
    };
    let frame = Xform::from_cframe(&cf);
    Some(match inst.properties.get(&k_offset) {
        Some(Variant::CFrame(o)) => compose(&frame, &Xform::from_cframe(o)),
        Some(_) => frame,
        None => match d.prop_key(r, k_offset) {
            Some(Variant::CFrame(o)) => compose(&frame, &Xform::from_cframe(&o)),
            _ => frame,
        },
    })
}

pub(crate) fn model_pivot(w: &World, r: Ref) -> Xform {
    // Roblox: the PrimaryPart's pivot (CFrame · PivotOffset), else the
    // model's own WorldPivotData, else the centre of its parts' bounds.
    static KEYS: std::sync::LazyLock<[rbx_dom_weak::Ustr; 4]> =
        std::sync::LazyLock::new(|| [ustr("PrimaryPart"), ustr("WorldPivotData"), ustr("CFrame"), ustr("Size")]);
    let [k_primary, k_pivot, k_cframe, k_size] = *KEYS;
    let d = w.d();
    let rev = d.revision;
    let (cr, crev, cxf) = w.pivot_cache.get();
    if cr == r && crev == rev {
        return cxf;
    }
    let Some(root_inst) = d.dom.get_by_ref(r) else {
        return Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
    };
    if let Some(Variant::Ref(pp)) = root_inst.properties.get(&k_primary) {
        if pp.is_some() {
            if let Some(pivot) = part_pivot(d, *pp) {
                w.pivot_cache.set((r, rev, pivot));
                return pivot;
            }
        }
    }
    if let Some(Variant::OptionalCFrame(Some(cf))) = root_inst.properties.get(&k_pivot) {
        let xf = Xform::from_cframe(cf);
        w.pivot_cache.set((r, rev, xf));
        return xf;
    }
    // Adapted from `roblox-engine-emulator` (`src/lua/services.luau::R.PivotBasis`):
    // a primary-less model with unset WorldPivot orients its default pivot to the
    // first descendant BasePart whose world-axis XZ box covers the most ground,
    // then centers the bounding box of all descendant BaseParts in that basis.
    let mut parts: Vec<(Xform, Vec3)> = Vec::new();
    let mut stack: Vec<Ref> = root_inst.children().iter().rev().copied().collect();
    let mut best_basis: Option<Xform> = None;
    let mut best_ground: f64 = -1.0;
    while let Some(cur) = stack.pop() {
        let Some(i) = d.dom.get_by_ref(cur) else { continue };
        if (i.class == "Part" || doc::is_a(&i.class, "BasePart")) && i.class != "Terrain" {
            let cf = match i.properties.get(&k_cframe) {
                Some(Variant::CFrame(cf)) => Some(*cf),
                Some(_) => None,
                None => match d.prop_key(i.referent(), k_cframe) {
                    Some(Variant::CFrame(cf)) => Some(cf),
                    _ => None,
                },
            };
            if let Some(cf) = cf {
                let xf = Xform::from_cframe(&cf);
                let size = match i.properties.get(&k_size) {
                    Some(Variant::Vector3(s)) => Vec3::new(s.x, s.y, s.z),
                    Some(_) => Vec3::ZERO,
                    None => match d.prop_key(i.referent(), k_size) {
                        Some(Variant::Vector3(s)) => Vec3::new(s.x, s.y, s.z),
                        _ => Vec3::ZERO,
                    },
                };
                let m = xf.rot;
                let gx = (m.x_axis.x.abs() as f64) * (size.x as f64)
                    + (m.y_axis.x.abs() as f64) * (size.y as f64)
                    + (m.z_axis.x.abs() as f64) * (size.z as f64);
                let gz = (m.x_axis.z.abs() as f64) * (size.x as f64)
                    + (m.y_axis.z.abs() as f64) * (size.y as f64)
                    + (m.z_axis.z.abs() as f64) * (size.z as f64);
                let ground = gx * gz;
                if ground > best_ground {
                    best_ground = ground;
                    best_basis = Some(xf);
                }
                parts.push((xf, size * 0.5));
            }
        }
        for &c in i.children().iter().rev() {
            stack.push(c);
        }
    }
    let out = if let Some(basis) = best_basis {
        let inv_rot = basis.rot.transpose();
        let inv_pos = -(inv_rot * basis.pos);
        let (mut mn, mut mx) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for (xf, half) in parts {
            let rel_rot = inv_rot * xf.rot;
            let rel_pos = inv_rot * xf.pos + inv_pos;
            for corner in 0..8 {
                let sx = if corner & 1 == 0 { -half.x } else { half.x };
                let sy = if corner & 2 == 0 { -half.y } else { half.y };
                let sz = if corner & 4 == 0 { -half.z } else { half.z };
                let pt = rel_pos + rel_rot * Vec3::new(sx, sy, sz);
                mn = mn.min(pt);
                mx = mx.max(pt);
            }
        }
        let center_local = (mn + mx) * 0.5;
        Xform {
            pos: basis.pos + basis.rot * center_local,
            rot: basis.rot,
        }
    } else {
        Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }
    };
    w.pivot_cache.set((r, rev, out));
    out
}

fn primary_part_frame(lua: &Lua, model: Ref, method: &str) -> mlua::Result<(Ref, Xform)> {
    let w = world(lua)?;
    let d = w.d();
    if let Some(Variant::Ref(part)) = d.prop(model, "PrimaryPart") {
        if let Some(Variant::CFrame(frame)) = d.prop(part, "CFrame") {
            return Ok((part, Xform::from_cframe(&frame)));
        }
    }
    Err(rt_err(format!(
        "Model:{method}() failed because no PrimaryPart has been set, or the PrimaryPart no longer exists. Please set Model.PrimaryPart before using this."
    )))
}

fn pivot_to(lua: &Lua, r: Ref, target: Xform) -> mlua::Result<()> {
    let (class, _, _) = inst_meta(lua, r)?;
    if doc::is_a(&class, "BasePart") {
        // The pivot (CFrame · PivotOffset) lands on target: CFrame = target · PivotOffset⁻¹.
        let offset = match world(lua)?.d().prop(r, "PivotOffset") {
            Some(Variant::CFrame(o)) => Some(Xform::from_cframe(&o)),
            _ => None,
        };
        let frame = offset.map_or(target, |o| compose(&target, &o.inverse()));
        let before = part_xform(lua, r).ok();
        store_prop(lua, r, "CFrame", Variant::CFrame(frame.to_cframe()))?;
        return carry_assembly(lua, r, before);
    }
    move_model(lua, r, target, None, doc::is_a(&class, "Model"))
}

/// The BasePart descendants (in `descendants_of` order) of models scripts
/// move or measure: a first-person viewmodel PivotTo'd every RenderStepped
/// is a few dozen parts among hundreds of attachments, sounds and effects,
/// all walked per call. Kept until a tree mark inside the model
/// (`Reader::ModelParts`); each part's parent is kept too and checked on
/// use, so one moved without a mark is noticed.
#[derive(Default)]
struct ModelParts {
    doc_id: u64,
    /// An Actor VM's place in the document's journal (World::vm_marks).
    cursor: Option<u64>,
    lists: rustc_hash::FxHashMap<Ref, ModelPartList>,
    trees: Vec<Ref>,
}

struct ModelPartList {
    /// (part, its parent when listed)
    parts: std::rc::Rc<[(Ref, Ref)]>,
    /// The model and every descendant.
    members: rustc_hash::FxHashSet<Ref>,
}

/// `model`'s BasePart descendants (itself first when it is one), each with
/// its parent when listed (see `ModelParts`).
pub(crate) fn model_parts(lua: &Lua, model: Ref) -> mlua::Result<std::rc::Rc<[(Ref, Ref)]>> {
    if lua.app_data_ref::<ModelParts>().is_none() {
        lua.set_app_data(ModelParts::default());
    }
    let mut w = world(lua)?;
    let mut c = lua
        .app_data_mut::<ModelParts>()
        .ok_or_else(|| rt_err("model part lists missing"))?;
    let c = &mut *c;
    // An Actor's VM keeps its own place in the journal (World::vm_marks).
    let actor_marks = w.actor_owner.is_some().then(|| w.vm_marks(doc::Reader::ModelParts, &mut c.cursor));
    let d = w.dm();
    if c.doc_id != d.id || c.lists.is_empty() {
        c.lists.clear();
        c.doc_id = d.id;
        if actor_marks.is_none() {
            d.discard_marks_for(doc::Reader::ModelParts);
        }
    } else {
        let trees = &mut c.trees;
        trees.clear();
        let current = match actor_marks {
            Some(doc::Marks::Some(marks)) => {
                trees.extend(marks.iter().filter_map(|m| match *m {
                    doc::Mark::Tree(t) => Some(t),
                    _ => None,
                }));
                true
            }
            Some(_) => false,
            None => d.visit_marks_for(doc::Reader::ModelParts, |m| {
                if let doc::Mark::Tree(t) = *m {
                    trees.push(t);
                }
            }),
        };
        if !current {
            c.lists.clear();
        }
        for &t in &c.trees {
            // A member moved or went away, or something arrived under a model.
            c.lists.retain(|_, e| !e.members.contains(&t));
            let mut up = d.dom.get_by_ref(t).map(|i| i.parent());
            while let Some(p) = up.filter(|p| p.is_some()) {
                c.lists.remove(&p);
                up = d.dom.get_by_ref(p).map(|i| i.parent());
            }
        }
    }
    if let Some(e) = c.lists.get(&model) {
        return Ok(e.parts.clone());
    }
    if c.lists.len() >= mech::MODEL_PART_LISTS {
        c.lists.clear();
    }
    let mut members = rustc_hash::FxHashSet::default();
    let mut parts = Vec::new();
    for i in d.dom.descendants_of(model) {
        members.insert(i.referent());
        if doc::is_a(&i.class, "BasePart") {
            parts.push((i.referent(), i.parent()));
        }
    }
    let parts: std::rc::Rc<[(Ref, Ref)]> = parts.into();
    c.lists.insert(model, ModelPartList { parts: parts.clone(), members });
    Ok(parts)
}

/// Drops `model`'s kept part list (a part in it was found moved).
pub(crate) fn forget_model_parts(lua: &Lua, model: Ref) {
    if let Some(mut c) = lua.app_data_mut::<ModelParts>() {
        c.lists.remove(&model);
    }
}

/// Each of `model`'s BasePart descendants that `read` answers for, in
/// `descendants_of` order (from the kept list when it is current).
pub(crate) fn model_parts_map<T>(
    lua: &Lua,
    model: Ref,
    mut read: impl FnMut(&Document, Ref, &str) -> Option<T>,
) -> mlua::Result<Vec<T>> {
    let list = model_parts(lua, model)?;
    {
        let w = world(lua)?;
        let d = w.d();
        let mut out = Vec::with_capacity(list.len());
        let mut current = true;
        for &(p, parent) in list.iter() {
            let Some(i) = d.dom.get_by_ref(p).filter(|i| i.parent() == parent) else {
                current = false;
                break;
            };
            out.extend(read(d, p, i.class.as_str()));
        }
        if current {
            return Ok(out);
        }
    }
    forget_model_parts(lua, model);
    let w = world(lua)?;
    let d = w.d();
    Ok(d.dom
        .descendants_of(model)
        .filter(|i| doc::is_a(&i.class, "BasePart"))
        .filter_map(|i| read(d, i.referent(), i.class.as_str()))
        .collect())
}

fn move_model(lua: &Lua, r: Ref, target: Xform, primary: Option<(Ref, Xform)>, is_model: bool) -> mlua::Result<()> {
    let (pivot, direct_root) = {
        let w = world(lua)?;
        let pv = primary.map_or_else(|| model_pivot(&w, r), |(_, frame)| frame);
        let root = if let Some((pr, _)) = primary {
            Some((pr, None))
        } else if is_model {
            match w.d().prop(r, "PrimaryPart") {
                Some(Variant::Ref(pr)) if pr.is_some() => {
                    let off = match w.d().prop(pr, "PivotOffset") {
                        Some(Variant::CFrame(o)) => {
                            let xf = Xform::from_cframe(&o);
                            (xf.pos != Vec3::ZERO || xf.rot != glam::Mat3::IDENTITY).then_some(xf)
                        }
                        _ => None,
                    };
                    Some((pr, off))
                }
                _ => None,
            }
        } else {
            None
        };
        (pv, root)
    };
    let parts: Vec<(Ref, Xform)> = model_parts_map(lua, r, |d, p, _| match d.prop(p, "CFrame") {
        Some(Variant::CFrame(cf)) => Some((p, Xform::from_cframe(&cf))),
        _ => None,
    })?;
    let delta = cf_mul(&target, &cf_inv(&pivot));
    for (part, frame) in parts {
        let moved = if let Some((root, off)) = direct_root.filter(|(root, _)| part == *root) {
            // Set PrimaryPart CFrame directly from target (and PivotOffset⁻¹ if non-identity)
            // so non-orthogonal frames don't accumulate delta * frame inverse drift.
            let _ = root;
            rustudio_core::math::cf32::stored_part(off.map_or(target, |o| cf_mul(&target, &cf_inv(&o))))
        } else {
            rustudio_core::math::cf32::stored_part(cf_mul(&delta, &frame))
        };
        store_prop(lua, part, "CFrame", Variant::CFrame(moved.to_cframe()))?;
    }
    // Roblox: after PivotTo the model's pivot *is* the target (GetPivot
    // returns it). With a PrimaryPart that follows from the part having
    // moved; without one the pivot is the model's own WorldPivotData, so it
    // moves too (a model that had none, pivoting on its parts' bounds, gets
    // one). Left behind, every PivotTo measured its delta from the stale
    // pivot: a game's teleport menu PivotTo's its sky box (a
    // Model, no PrimaryPart) onto the camera every RenderStepped and the
    // box ran off by the same offset each frame (-89600 studs in 6 s), so
    // its Beam sky never showed.
    let primary_moves = {
        let w = world(lua)?;
        let d = w.d();
        matches!(d.prop(r, "PrimaryPart"), Some(Variant::Ref(pp))
            if pp.is_some() && matches!(d.prop(pp, "CFrame"), Some(Variant::CFrame(_))))
    };
    if !primary_moves && is_model {
        store_prop(lua, r, "WorldPivotData", Variant::OptionalCFrame(Some(target.to_cframe())))?;
    }
    Ok(())
}

/// Instance:Destroy(), as Studio's `Instance::destroy`: the
/// instance's Parent goes nil (and locks), then each descendant's in turn,
/// a parent before its children, then the connections go. An immediate
/// ancestry handler can inspect the intermediate tree. Otherwise the
/// descendants are detached in bulk, with fires made only for listeners.
fn destroy_inst(lua: &Lua, r: Ref) -> mlua::Result<()> {
    if security::is_sandboxed(lua) {
        security::sandbox_check_destroy(lua, r)?;
    }
    if r == world(lua)?.d().dom.root_ref() {
        return Err(rt_err("game cannot be destroyed"));
    }
    let class_str = world(lua)?.d().class_of(r).unwrap_or_default();
    if class_str == "Terrain" {
        return Err(rt_err("Cannot Destroy() Terrain"));
    }
    // Destroying what is already destroyed (a descendant of a destroyed
    // instance, as Place D's preview strip loop over GetDescendants does) is a
    // no-op in Roblox, not the locked-Parent error.
    if world(lua)?.destroyed.contains(&r) {
        return Ok(());
    }
    // Reject parent-locked services and singletons before firing `Destroying`
    // or recording replication ops.
    if !matches!(class_str.as_str(), "PlayerGui" | "PlayerScripts" | "Translator") {
        let w = world(lua)?;
        let root = w.d().dom.root_ref();
        let (old, inst_name) = w
            .d()
            .dom
            .get_by_ref(r)
            .map(|i| (i.parent(), i.name.clone()))
            .unwrap_or((Ref::none(), String::new()));
        if is_class_parent_locked(&class_str, old == root, security::internal(lua)) {
            return Err(rt_err(format!("Cannot change Parent of type {class_str}")));
        }
        let is_service = doc::is_service(&class_str);
        let inst_locked = old.is_some()
            && ((old == root && is_service && INSTANCE_LOCKED_SERVICES.contains(&class_str.as_str()))
                || matches!(class_str.as_str(), "PlayerMouse" | "GetTextBoundsParams"));
        if inst_locked {
            let cur = w
                .d()
                .dom
                .get_by_ref(old)
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "NULL".into());
            return Err(rt_err(format!(
                "The Parent property of {inst_name} is locked, current parent: {cur}, new parent NULL"
            )));
        }
    }
    {
        let mut w = world(lua)?;
        w.fire(r, "Destroying", vec![]);
        // One replicated op for the subtree: Studio's server sends one
        // DestroyInstance item and the client runs Destroy on its copy
        // (DeserializedDestroyInstanceItem),
        // not an unparent per descendant. Recorded before the Parent op so
        // the client still has the pair when it gets here.
        w.record(RepOp::Destroy(r));
    }
    if matches!(class_str.as_str(), "PlayerGui" | "PlayerScripts" | "Translator") {
        let mut w = world(lua)?;
        let old = w.d().dom.get_by_ref(r).map(|i| i.parent()).unwrap_or(Ref::none());
        if old.is_some() {
            w.dm().dom.transfer_within(r, Ref::none());
            w.orphans.insert(r);
            w.dm().mark_tree(r);
            w.structure_changed = true;
        }
    } else {
        set_parent_opts(lua, r, Ref::none(), true, false, domains::world::part::EnterPose::Full, false)?;
    }
    let immediate = {
        let mut w = world(lua)?;
        if w.mode == RunMode::Edit {
            w.dm().note_script_destroyed(r);
        }
        w.signal_mode == signal_timing::SignalMode::Immediate
            && w.d().dom.descendants_of(r).any(|i| {
                let d = i.referent();
                w.listening.contains(&d) && hears(lua, d, "AncestryChanged")
            })
    };
    if immediate {
        // Let handlers inspect the root's Parent change while its children
        // are still attached, even if the root is the only listener.
        world(lua)?.destroyed.insert(r);
        signal_timing::flush_immediate(lua);
    }
    let observable_descendants = immediate && {
        let w = world(lua)?;
        w.d().dom.descendants_of(r).skip(1).any(|i| {
            let d = i.referent();
            w.listening.contains(&d) && hears(lua, d, "AncestryChanged")
        })
    };
    let order = if observable_descendants {
        let mut order = Vec::new();
        let mut stack: Vec<_> = children_of(lua, r)?.into_iter().rev().map(|d| (d, r)).collect();
        while let Some((d, p)) = stack.pop() {
            let mut w = world(lua)?;
            if !w.d().dom.get_by_ref(d).is_some_and(|i| i.parent() == p) {
                continue;
            }
            if let Some(quiet) = detach_quiet_leaf_prefix(lua, &mut w, p, d) {
                order.extend(quiet.into_iter().map(|child| (child, p)));
                continue;
            }
            w.fire(d, "Destroying", vec![]);
            drop(w);
            set_parent_opts(lua, d, Ref::none(), false, false, domains::world::part::EnterPose::Full, true)?;
            world(lua)?.destroyed.insert(d);
            signal_timing::flush_immediate(lua);
            order.push((d, p));
            stack.extend(children_of(lua, d)?.into_iter().rev().map(|c| (c, d)));
        }
        order
    } else {
        // Descendant Destroying is queued before replaying the detach signals.
        {
            let mut w = world(lua)?;
            let heard: Vec<Ref> = w
                .d()
                .dom
                .descendants_of(r)
                .map(|i| i.referent())
                .filter(|d| *d != r && w.listening.contains(d) && hears(lua, *d, "Destroying"))
                .collect();
            for d in heard {
                w.fire(d, "Destroying", vec![]);
            }
        }
        detach_descendants(lua, r)?
    };
    // A destroyed MeshPart made from an EditableMesh leaves the link table.
    editable::forget_parts(std::iter::once(r).chain(order.iter().map(|x| x.0)));
    // Connections go only when something in the subtree has any (a walk of
    // every connection in the DataModel otherwise: 125 us per Destroy in
    // Place E, 1.6 ms in a live Place A match, whose effect parts and
    // tracers have none).
    let (listened, stopped_scripts) = {
        let mut w = world(lua)?;
        w.destroyed.insert(r);
        w.destroyed.extend(order.iter().map(|x| x.0));
        let stopped_scripts = std::iter::once(r)
            .chain(order.iter().map(|x| x.0))
            .filter(|x| w.started.contains(x))
            .collect();
        let listened: Vec<_> = std::iter::once(r)
            .chain(order.iter().map(|x| x.0))
            .filter(|x| w.listening.contains(x))
            .collect();
        for &x in &listened {
            w.forget_layout_listener(x);
            w.abs_seen.remove(&x);
            w.scroll_seen.remove(&x);
        }
        (listened, stopped_scripts)
    };
    if !listened.is_empty() {
        let mut s = signals(lua)?;
        let cutoff = s.next_id;
        let mut retired_ancestry = false;
        for &x in &listened {
            let Some(mut names) = s.conn_names.remove(&x) else { continue };
            let destroying = rustudio_core::ukey!("Destroying");
            let ancestry = rustudio_core::ukey!("AncestryChanged");
            names.retain(|&name| {
                if name == destroying {
                    return true;
                }
                let key = (x, name);
                if let Some(arc) = s.conns.remove(&key) {
                    let v = std::sync::Arc::unwrap_or_clone(arc);
                    if name == ancestry && !v.is_empty() {
                        if let Some((_, old)) = s.destroyed_ancestry.insert(x, (cutoff, v)) {
                            for conn in old {
                                s.forget_connection(&key, conn.owner);
                            }
                        }
                        retired_ancestry = true;
                    } else {
                        for conn in v {
                            s.forget_connection(&key, conn.owner);
                        }
                    }
                }
                false
            });
            if !names.is_empty() {
                s.conn_names.insert(x, names);
            }
        }
        if retired_ancestry {
            s.next_id += 1;
            world(lua)?.conn_seq = s.next_id;
        }
    }
    if let Ok(mut s) = signals(lua) {
        if !s.remote_queue.is_empty() || !s.remote_queue_warned.is_empty() {
            let evs = [rustudio_core::ukey!("OnClientEvent"), rustudio_core::ukey!("OnServerEvent")];
            for x in std::iter::once(r).chain(order.iter().map(|x| x.0)) {
                for ev in evs {
                    let key = (x, ev);
                    s.remote_queue.remove(&key);
                    s.remote_queue_warned.remove(&key);
                }
            }
        }
    }
    if let Ok(mut c) = cache(lua) {
        if !c.callbacks.is_empty() {
            let gone: rustc_hash::FxHashSet<Ref> = std::iter::once(r).chain(order.iter().map(|x| x.0)).collect();
            c.callbacks.retain(|(inst, _), _| !gone.contains(inst));
        }
    }
    // A running Script destroyed with its model also loses its connections
    // on surviving objects, such as RunService, and its scheduled threads.
    // A ModuleScript may be shared by other live scripts.
    stop_code_of(lua, &stopped_scripts);
    Ok(())
}

/// Batches silent siblings between immediate callbacks. Removing each leaf
/// from the front of a large child list would repeatedly shift the list.
fn detach_quiet_leaf_prefix(lua: &Lua, w: &mut World, parent: Ref, first: Ref) -> Option<Vec<Ref>> {
    if w.item_changed
        || w.listening.contains(&first)
        || w.listening.contains(&parent)
            && (hears(lua, parent, "ChildRemoved") || hears(lua, parent, "DescendantRemoving"))
    {
        return None;
    }
    let d = w.d();
    let children = d.dom.get_by_ref(parent)?.children();
    if children.first() != Some(&first) {
        return None;
    }
    let primary = d.prop(parent, "PrimaryPart");
    let count = children.iter().take_while(|&&child| {
        !w.listening.contains(&child)
            && !matches!(&primary, Some(Variant::Ref(r)) if *r == child)
            && d.dom.get_by_ref(child).is_some_and(|i| i.children().is_empty())
    }).count();
    if count == 0 {
        return None;
    }
    ext::invalidate_layout_parent(w, parent, true);
    let quiet = w.dm().dom.detach_children_prefix(parent, count);
    for &child in &quiet {
        w.orphans.insert(child);
        w.destroyed.insert(child);
        w.dm().mark_tree(child);
    }
    w.structure_changed = true;
    Some(quiet)
}

/// Cuts every descendant of the (already unparented) `r` loose, as
/// Studio's destroy does one `setParent(nil)` at a time, parent before
/// children: each one's ChildRemoved / DescendantRemoving go to its old
/// parent only (already out of the tree), its Changed("Parent") and the
/// AncestryChanged of it and everything under it to themselves. Fires are
/// made only where someone listens (or, for Changed, game.ItemChanged
/// does). Returns the descendants in pre-order with their old parents.
fn detach_descendants(lua: &Lua, r: Ref) -> mlua::Result<Vec<(Ref, Ref)>> {
    let (order, listens, item_changed) = {
        let mut w = world(lua)?;
        let order = w.dm().dom.detach_descendants(r);
        for (d, _) in &order {
            w.orphans.insert(*d);
            // Each one is a root of its own now: readers (scene, physics,
            // GUI) see it leave through its own mark.
            w.dm().mark_tree(*d);
        }
        if !order.is_empty() {
            w.structure_changed = true;
        }
        let listens: Vec<bool> = order
            .iter()
            .map(|(d, p)| w.listening.contains(d) || w.listening.contains(p))
            .collect();
        let item_changed = w.item_changed;
        (order, listens, item_changed)
    };
    if !item_changed && !listens.iter().any(|x| *x) {
        return Ok(order);
    }
    // Pre-order: each subtree is a contiguous run order[i..end[i]].
    let n = order.len();
    let mut end = vec![n; n];
    {
        let mut stack: Vec<usize> = Vec::new();
        for (i, (_, p)) in order.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if order[top].0 == *p {
                    break;
                }
                end[top] = i;
                stack.pop();
            }
            stack.push(i);
        }
    }
    // Index the ancestry listeners in pre-order so a subtree can select
    // its listeners without scanning quiet descendants for every detach.
    let ancestry: Vec<usize> = {
        let w = world(lua)?;
        (0..n)
            .filter(|&i| w.listening.contains(&order[i].0) && hears(lua, order[i].0, "AncestryChanged"))
            .collect()
    };
    let pname = Value::String(lua.create_string("Parent")?);
    let mut values: HashMap<Ref, Value> = HashMap::new();
    let mut value_of = |d: Ref| -> mlua::Result<Value> {
        if let Some(v) = values.get(&d) {
            return Ok(v.clone());
        }
        let v = inst_value(lua, d)?;
        values.insert(d, v.clone());
        Ok(v)
    };
    for i in 0..n {
        let (d, p) = order[i];
        let start = ancestry.partition_point(|&j| j < i);
        let stop = ancestry.partition_point(|&j| j < end[i]);
        let mut targets = ancestry[start..stop].to_vec();
        if !listens[i] && !item_changed && targets.is_empty() {
            continue;
        }
        // A parent and its last child share an end index.
        targets.sort_unstable_by_key(|&j| (end[j], std::cmp::Reverse(j)));
        let child = if targets.is_empty() { Value::Nil } else { value_of(d)? };
        let (p_hears, d_hears) = {
            let w = world(lua)?;
            (w.listening.contains(&p), w.listening.contains(&d))
        };
        if p_hears && hears(lua, p, "ChildRemoved") {
            let me = value_of(d)?;
            world(lua)?.fire(p, "ChildRemoved", vec![me]);
        }
        if p_hears && hears(lua, p, "DescendantRemoving") {
            let subtree: Vec<Value> = (i..end[i]).map(|j| value_of(order[j].0)).collect::<mlua::Result<_>>()?;
            let mut w = world(lua)?;
            for v in subtree {
                w.fire(p, "DescendantRemoving", vec![v]);
            }
        }
        let mut w = world(lua)?;
        if d_hears || item_changed {
            w.fire(d, "Changed", vec![pname.clone()]);
            w.fire(d, "Changed:Parent", vec![]);
        }
        for j in targets {
            w.fire(order[j].0, "AncestryChanged", vec![child.clone(), Value::Nil]);
        }
    }
    Ok(order)
}

fn part_size(lua: &Lua, r: Ref) -> mlua::Result<Vec3> {
    Ok(match world(lua)?.d().prop(r, "Size") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => Vec3::ONE,
    })
}

/// Studio's attribute-name check: not empty, at most 100
/// bytes (0x64), and only ASCII letters, digits, '_', '-', '.' and '/'.
fn check_attribute_name(n: &str) -> mlua::Result<()> {
    if n.is_empty() {
        return Err(rt_err("Attribute name cannot be empty"));
    }
    if n.len() > mech::ATTRIBUTE_NAME_MAX {
        return Err(rt_err(format!(
            "Attribute name exceeds {} character limit (\"{n}\")",
            mech::ATTRIBUTE_NAME_MAX
        )));
    }
    if let Some(c) = n
        .bytes()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'/')))
    {
        return Err(rt_err(format!(
            "Attribute name contains illegal character '{}' (\"{n}\")",
            c as char
        )));
    }
    Ok(())
}

pub(crate) fn is_known_reflection_name(name: &str) -> bool {
    static NAMES: std::sync::LazyLock<rustc_hash::FxHashSet<String>> = std::sync::LazyLock::new(|| {
        let mut s = rustc_hash::FxHashSet::default();
        for &k in &[
            "nil", "function", "EventInstance", "bool", "int", "int32", "int64", "uint",
            "float", "double", "string", "void", "Variant", "Tuple", "Array", "Dictionary",
            "ValueArray", "ValueTable", "Objects", "Instances", "Object", "Instance",
            "InstanceRef", "User", "Buffer", "buffer", "Content", "ContentId",
            "ProtectedString", "BinaryString", "CoordinateFrame", "Rect2D",
            "Vector3int16", "Region3int16", "WeakFunctionRef",
        ] {
            s.insert(k.to_string());
        }
        if let Some(api) = rustudio_core::api::get() {
            for (cls, c) in &api.classes {
                s.insert(cls.clone());
                for m in c.members.keys() {
                    s.insert(m.clone());
                }
            }
        }
        let db = doc::db();
        for (cls, cd) in &db.classes {
            s.insert(cls.to_string());
            for prop in cd.properties.keys() {
                s.insert(prop.to_string());
            }
        }
        for (en, ed) in &db.enums {
            s.insert(en.to_string());
            for item in ed.items.keys() {
                s.insert(item.to_string());
            }
        }
        s
    });
    NAMES.contains(name)
}

/// Stitch keys (and client-made prediction markers) for a `Clone` copy made
/// inside a simulation callback: walks `this` and `r` in lockstep, skipping
/// `Archivable = false` descendants (which `Clone` omits).
/// (Out of line: kept off the instance methods' hot dispatch.)
#[inline(never)]
fn record_clone_keys(lua: &Lua, this: Ref, r: Ref) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if !w.authority.server {
        return Ok(());
    }
    let is_client = w.side == Side::Client;
    if is_client {
        let copied: Vec<Ref> = w.d().dom.descendants_of(r).map(|i| i.referent()).collect();
        for c in copied {
            w.predicted.client_made.insert(c);
        }
    }
    if !in_simulation() {
        return Ok(());
    }
    // Walk `this` (skipping Archivable=false subtrees) in lockstep with `r`
    // (which already had Archivable=false subtrees pruned).
    let pairs: Vec<(Ref, Ref, rbx_dom_weak::Ustr)> = {
        let d = w.d();
        let mut out = Vec::new();
        let mut stack = vec![(this, r)];
        let arch = ustr("Archivable");
        while let Some((s_ref, c_ref)) = stack.pop() {
            let Some(si) = d.dom.get_by_ref(s_ref) else { continue };
            let Some(ci) = d.dom.get_by_ref(c_ref) else { continue };
            out.push((s_ref, c_ref, ci.class));
            let s_kids: Vec<Ref> = si
                .children()
                .iter()
                .copied()
                .filter(|k| {
                    d.dom
                        .get_by_ref(*k)
                        .is_some_and(|ki| !matches!(ki.properties.get(&arch), Some(Variant::Bool(false))))
                })
                .collect();
            let c_kids = ci.children();
            for (&sk, &ck) in s_kids.iter().zip(c_kids.iter()).rev() {
                stack.push((sk, ck));
            }
        }
        out
    };
    let frame = w.sim.frame;
    for (s, c, class) in pairs {
        w.stitch.record(c, class, crate::stitch::Source::Instance(s), frame, is_client);
    }
    Ok(())
}

/// An attribute's exact wire bytes in Server Authority's payload limit
/// (Studio binary, `mech::SA_ATTR_VALUE_BYTES`).
fn attribute_payload_bytes(v: &Variant) -> usize {
    let kind = match v {
        Variant::String(s) => return mech::SA_ATTR_STRING_OVERHEAD + s.len(),
        Variant::BinaryString(s) => return mech::SA_ATTR_STRING_OVERHEAD + AsRef::<[u8]>::as_ref(s).len(),
        Variant::ColorSequence(cs) => {
            return mech::SA_ATTR_STRING_OVERHEAD + cs.keypoints.len() * mech::SA_ATTR_COLOR_SEQ_KEYPOINT_BYTES;
        }
        Variant::NumberSequence(ns) => {
            return mech::SA_ATTR_STRING_OVERHEAD + ns.keypoints.len() * mech::SA_ATTR_NUMBER_SEQ_KEYPOINT_BYTES;
        }
        Variant::Bool(_) => "bool",
        Variant::Vector2int16(_) => "Vector2int16",
        Variant::Color3uint8(_) => "Color3uint8",
        Variant::Int32(_) => "Int32",
        Variant::Float32(_) => "Float32",
        Variant::BrickColor(_) => "BrickColor",
        Variant::EnumItem(_) => "EnumItem",
        Variant::Vector3int16(_) => "Vector3int16",
        Variant::Float64(_) | Variant::Int64(_) => "number",
        Variant::Vector2(_) => "Vector2",
        Variant::UDim(_) => "UDim",
        Variant::NumberRange(_) => "NumberRange",
        Variant::Vector3(_) => "Vector3",
        Variant::Color3(_) => "Color3",
        Variant::UDim2(_) => "UDim2",
        Variant::Rect(_) => "Rect",
        Variant::Font(_) => "Font",
        Variant::CFrame(_) => "CFrame",
        _ => "other",
    };
    mech::SA_ATTR_VALUE_BYTES.iter().find(|(k, _)| *k == kind).map_or(16, |(_, b)| *b)
}

/// Server Authority (NextGenerationReplication), on the server only
///:
/// SetAttribute errors and stores nothing past 64 attributes, a name or a
/// string value longer than 50 UTF-8 bytes, or 1024 bytes of attribute payload.
/// Skipped on Client, in `RunMode::Edit`, for internal/CoreScripts, and for
/// `TestService` and its descendants.
#[inline(never)]
fn check_server_attribute_limits(lua: &Lua, r: Ref, name: &str, var: Option<&Variant>) -> mlua::Result<()> {
    if security::internal(lua) {
        return Ok(());
    }
    let w = world(lua)?;
    if w.side != Side::Server || !w.authority.next_gen_replication || w.mode == RunMode::Edit {
        return Ok(());
    }
    // Studio : TestService and its descendants are exempt.
    let d = w.d();
    if let Some(ts) = d.find_child(d.dom.root_ref(), "TestService") {
        if r == ts || d.is_ancestor(ts, r) {
            return Ok(());
        }
    }
    // Studio : checks UTF-8 byte length (> 0x32), not char count.
    if name.len() > mech::SA_ATTR_NAME_MAX {
        return Err(rt_err(format!("Attribute name exceeds {} character limit (\"{name}\")", mech::SA_ATTR_NAME_MAX)));
    }
    let Some(var) = var else { return Ok(()) };
    let long_string = match var {
        Variant::String(s) => s.len() > mech::SA_ATTR_STRING_MAX,
        Variant::BinaryString(s) => AsRef::<[u8]>::as_ref(s).len() > mech::SA_ATTR_STRING_MAX,
        _ => false,
    };
    if long_string {
        return Err(rt_err(format!(
            "Attribute string value exceeds {} character limit (\"{name}\")",
            mech::SA_ATTR_STRING_MAX
        )));
    }
    let empty = Attributes::new();
    let attrs = match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr("Attributes"))) {
        Some(Variant::Attributes(a)) => a,
        _ => &empty,
    };
    let count = attrs.iter().filter(|(k, _)| k.as_str() != name).count() + 1;
    if count > mech::SA_ATTR_MAX {
        return Err(rt_err(format!("Attribute count exceeds {} attributes", mech::SA_ATTR_MAX)));
    }
    let entry = |k: &str, v: &Variant| k.len() + mech::SA_ATTR_ENTRY_OVERHEAD + attribute_payload_bytes(v);
    let payload: usize = attrs.iter().filter(|(k, _)| k.as_str() != name).map(|(k, v)| entry(k, v)).sum::<usize>() + entry(name, var);
    if payload > mech::SA_ATTR_PAYLOAD_MAX {
        return Err(rt_err(format!("Attribute total payload exceeds {} bytes", mech::SA_ATTR_PAYLOAD_MAX)));
    }
    Ok(())
}

fn attribute_value(v: &Value) -> mlua::Result<Option<Variant>> {
    Ok(match v {
        Value::Nil => None,
        Value::Boolean(b) => Some(Variant::Bool(*b)),
        Value::Number(x) => Some(Variant::Float64(*x)),
        Value::Integer(i) => Some(Variant::Float64(*i as f64)),
        // An attribute string is bytes, not text: a place file stores it as
        // raw bytes (attribute type 0x02, read as BinaryString), and games
        // keep `buffer.tostring` output in one (a game's CFrame codec reads
        // a 96-byte f64 string back on the client, which Studio runs clean).
        // Text that isn't UTF-8 stays BinaryString so no byte is dropped.
        Value::String(s) => Some(match std::str::from_utf8(&s.as_bytes()) {
            Ok(t) => Variant::String(t.to_owned()),
            Err(_) => Variant::BinaryString(s.as_bytes().to_vec().into()),
        }),
        _ => {
            if let Some(e) = opt_ud::<LEnumItem>(v) {
                Some(Variant::EnumItem(rbx_dom_weak::types::EnumItem {
                    ty: e.enum_type.clone(),
                    value: e.value,
                }))
            } else if let Some(p) = opt_ud::<LVector2>(v) {
                Some(Variant::Vector2(Vector2::new(p.0.x, p.0.y)))
            } else if let Some(b) = opt_ud::<LBrickColor>(v) {
                Some(Variant::BrickColor(b.0))
            } else if let Some(u) = opt_ud::<LUDim>(v) {
                Some(Variant::UDim(UDim::new(u.scale, u.offset)))
            } else if let Some(u) = opt_ud::<LUDim2>(v) {
                Some(Variant::UDim2(UDim2::new(
                    UDim::new(u.x.scale, u.x.offset),
                    UDim::new(u.y.scale, u.y.offset),
                )))
            } else if let Some(f) = opt_ud::<LFont>(v) {
                Some(Variant::Font(f.0))
            } else if let Some(x) = crate::ltypes::datatype_to_variant(v) {
                Some(x)
            } else if let Some(p) = opt_ud::<LVector3>(v) {
                Some(Variant::Vector3(Vector3::new(p.0.x, p.0.y, p.0.z)))
            } else if let Some(c) = opt_ud::<LColor3>(v) {
                Some(Variant::Color3(Color3::new(c.0[0], c.0[1], c.0[2])))
            } else if let Some(c) = opt_ud::<LCFrame>(v) {
                Some(Variant::CFrame(c.0.to_cframe()))
            } else if let Some(r) = opt_inst(v) {
                Some(Variant::Ref(r))
            } else if let Some(h) = instance_handle::handle_of(v) {
                Some(Variant::Ref(h.unwrap_or(Ref::none())))
            } else if matches!(v, Value::Table(_)) {
                return Err(rt_err("Array is not a supported attribute type"));
            } else {
                crate::sharedtable::mark(v);
                return Err(rt_err(format!(
                    "{} is not a supported attribute type",
                    v.type_name()
                )));
            }
        }
    })
}

fn call_method(lua: &Lua, name: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    let this = opt_inst(&arg(&args, 0)).ok_or_else(|| {
        rt_err(format!(
            "Expected ':' not '.' calling member function {name}"
        ))
    })?;
    let class_u = inst_class(lua, this)?.0;
    if security::is_sandboxed(lua) {
        security::sandbox_check_call(lua, this, class_u.as_str(), name)?;
    }
    let m = routes::method_route(class_u, name);
    call_method_routed(lua, name, args, this, class_u, &m)
}

/// `call_method` with the method's route worked out (runtime_routes.rs).
fn call_method_routed(
    lua: &Lua,
    name: &str,
    args: MultiValue,
    this: Ref,
    class_u: rbx_dom_weak::Ustr,
    m: &routes::MethodRoute,
) -> mlua::Result<MultiValue> {
    // Same name, different class (Team:GetPlayers, Humanoid:MoveTo…): the extension handles it.
    let (core, extended) = (m.core, m.extended);
    let class: &str = class_u.as_str();
    // A method taken from one class and called on an instance that hasn't
    // it fails as in Roblox (an admin script's anti-kick check calls
    // `Player.Kick(workspace, …)` and expects exactly this message).
    if !core && !extended {
        return Err(rt_err(format!(
            "Expected ':' not '.' calling member function {name}"
        )));
    }
    let mut args = args;
    // Domains (src/domains) may take over a core method too.
    if core && (m.domains != 0 || domains::route_check_on()) {
        if let Some(coerced) = stubs::prevalidate_method_args(lua, class, name, &args)? {
            args = coerced;
        }
        if let Some(r) = domains::call_masked_check(lua, name, this, &args, m.domains, m.shadowed) {
            return r;
        }
    }
    if !core && extended {
        let coerced = stubs::prevalidate_method_args(lua, class, name, &args)?;
        let call_args = coerced.as_ref().unwrap_or(&args);
        if call_args.len() >= 2 && arg(call_args, 1).is_nil() {
            if name == "EquipTool" && doc::is_a(class, "Humanoid") {
                return Ok(MultiValue::new());
            }
            if name == "GetAudibilityFor" && doc::is_a(class, "AudioEmitter") {
                return Ok(MultiValue::from_iter([Value::Number(0.0)]));
            }
        }
        return Some(ext::call_routed(lua, name, this, call_args, m.domains))
            .unwrap_or_else(|| stubs::unimplemented_call(lua, this, class, name, call_args));
    }
    let one = |v: Value| -> mlua::Result<MultiValue> { Ok(MultiValue::from_iter([v])) };
    let none = || -> mlua::Result<MultiValue> { Ok(MultiValue::new()) };
    match name {
        "GetAxis" | "GetSecondaryAxis" => {
            let key = if name == "GetAxis" { "Axis" } else { "SecondaryAxis" };
            one(prop_get(lua, this, &class, key)?.unwrap_or(Value::Nil))
        }
        "FindFirstChild" => {
            let n = arg_str_lua(lua, &args, 1)?;
            let rec = matches!(arg(&args, 2), Value::Boolean(true));
            let r = if rec {
                find_child(lua, this, |i| i.name == n, rec)?
            } else {
                find_named_child(lua, this, &n)?
            };
            one(opt_ref_value(lua, r)?)
        }
        "FindFirstChildOfClass" => {
            let c = arg_str_lua(lua, &args, 1)?;
            let r = find_child(lua, this, |i| i.class == c.as_str(), false)?;
            one(opt_ref_value(lua, r)?)
        }
        "FindFirstChildWhichIsA" => {
            let c = arg_str_lua(lua, &args, 1)?;
            let rec = matches!(arg(&args, 2), Value::Boolean(true));
            let r = find_child(lua, this, |i| doc::is_a(&i.class, &c), rec)?;
            one(opt_ref_value(lua, r)?)
        }
        "FindFirstDescendant" => {
            let n = arg_str_lua(lua, &args, 1)?;
            let r = find_child(lua, this, |i| i.name == n, true)?;
            one(opt_ref_value(lua, r)?)
        }
        "FindFirstAncestor" => {
            let n = arg_str_lua(lua, &args, 1)?;
            let r = find_ancestor(lua, this, |i| i.name == n)?;
            one(opt_ref_value(lua, r)?)
        }
        "FindFirstAncestorOfClass" => {
            let c = arg_str_lua(lua, &args, 1)?;
            let r = find_ancestor(lua, this, |i| i.class == c.as_str())?;
            one(opt_ref_value(lua, r)?)
        }
        "FindFirstAncestorWhichIsA" => {
            let c = arg_str_lua(lua, &args, 1)?;
            let r = find_ancestor(lua, this, |i| doc::is_a(&i.class, &c))?;
            one(opt_ref_value(lua, r)?)
        }
        "GetChildren" => {
            let kids = children_of(lua, this)?;
            one(Value::Table(list(lua, kids)?))
        }
        "GetDescendants" => {
            let w = world(lua)?;
            let d = w.d();
            let refs: Vec<Ref> = if d.dom.root_ref() == this && security::hides_core_services(lua) {
                descendants_skip_hidden(d, this)
            } else {
                d.dom
                    .descendants_of(this)
                    .map(|i| i.referent())
                    .filter(|r| *r != this)
                    .collect()
            };
            drop(w);
            one(Value::Table(list(lua, refs)?))
        }
        "IsA" => {
            let c = arg_str_lua(lua, &args, 1)?;
            one(Value::Boolean(doc::is_a(&class, &c)))
        }
        "IsDescendantOf" => {
            if args.len() < 2 {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let a = arg(&args, 1);
            let is_nil_like = a.is_nil()
                || matches!(&a, Value::Thread(_))
                || matches!(
                    crate::cmeta::type_name(&a).as_str(),
                    "userdata" | "Enum" | "Enums"
                );
            if is_nil_like {
                return one(Value::Boolean(true));
            }
            let Some(o) = opt_inst(&a) else {
                return Err(rt_err("Unable to cast value to Object"));
            };
            let w = world(lua)?;
            one(Value::Boolean(w.d().is_ancestor(o, this)))
        }
        "IsAncestorOf" => {
            if args.len() < 2 {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let a = arg(&args, 1);
            let is_nil_like = a.is_nil()
                || matches!(&a, Value::Thread(_))
                || matches!(
                    crate::cmeta::type_name(&a).as_str(),
                    "userdata" | "Enum" | "Enums"
                );
            if is_nil_like {
                return one(Value::Boolean(false));
            }
            let Some(o) = opt_inst(&a) else {
                return Err(rt_err("Unable to cast value to Object"));
            };
            let w = world(lua)?;
            one(Value::Boolean(w.d().is_ancestor(this, o)))
        }
        "Clone" => {
            if class == "Terrain" {
                return Err(rt_err("Cannot Clone() Terrain"));
            }
            if matches!(class, "StarterPlayerScripts" | "StarterCharacterScripts") {
                let full = world(lua)?.full_name(this);
                return Err(rt_err(format!("{full} cannot be cloned")));
            }
            if matches!(class, "PlayerGui" | "PlayerScripts" | "GetTextBoundsParams")
                || matches!(
                    world(lua)?.d().prop(this, "Archivable"),
                    Some(Variant::Bool(false))
                )
            {
                return one(Value::Nil);
            }
            // Studio : during client resimulation, recycle a
            // rolled-back speculative leaf clone of the same source & class.
            let recycled = {
                let mut w = world(lua)?;
                let is_leaf = w.d().dom.get_by_ref(this).is_some_and(|i| i.children().is_empty());
                if is_leaf && in_simulation() && w.side == Side::Client && w.authority.server {
                    let frame = w.sim.frame;
                    if let Some((class, name, props)) = w
                        .d()
                        .dom
                        .get_by_ref(this)
                        .map(|i| (i.class, i.name.clone(), i.properties.clone()))
                    {
                        if let Some((old_ref, _)) =
                            w.stitch.try_recycle(class, crate::stitch::Source::Instance(this), frame)
                        {
                            if let Some(inst) = w.dm().dom.get_by_ref_mut(old_ref) {
                                inst.name = name;
                                inst.properties = props;
                                domains::anim::reset_cloned_humanoid(inst);
                                w.dm().mark_tree(old_ref);
                                w.structure_changed = true;
                                Some(old_ref)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(r) = recycled {
                domains::anim::forget_recycled(lua, r);
                return one(inst_value(lua, r)?);
            }
            // clone_within leaves the copy unparented, like Instance:Clone().
            let r = world(lua)?.dm().dom.clone_within(this);
            {
                let mut w = world(lua)?;
                if !w.raw_names.is_empty() {
                    let orig_refs: Vec<Ref> = w.d().dom.descendants_of(this).map(|i| i.referent()).collect();
                    let copy_refs: Vec<Ref> = w.d().dom.descendants_of(r).map(|i| i.referent()).collect();
                    for (o, c) in orig_refs.into_iter().zip(copy_refs) {
                        if let Some(raw) = w.raw_names.get(&o).cloned() {
                            w.raw_names.insert(c, raw);
                        }
                    }
                }
            }
            // Descendants with Archivable = false aren't copied (Roblox):
            // prune them BEFORE recording stitch keys so indices stay 1:1.
            {
                let mut w = world(lua)?;
                let skip: Vec<Ref> = w
                    .d()
                    .dom
                    .descendants_of(r)
                    .filter(|i| {
                        i.referent() != r
                            && matches!(
                                i.properties.get(&ustr("Archivable")),
                                Some(Variant::Bool(false))
                            )
                    })
                    .map(|i| i.referent())
                    .collect();
                for x in skip {
                    if w.d().dom.get_by_ref(x).is_some() {
                        w.dm().dom.destroy(x);
                    }
                }
                if let Some(inst) = w.dm().dom.get_by_ref_mut(r) {
                    domains::anim::reset_cloned_humanoid(inst);
                }
                w.structure_changed = true;
            }
            domains::assets_cloud::scene::track_instance(lua, r)?;
            // Inside a simulation callback under Server Authority each
            // surviving instance of the copy gets a stitch key (stitch.rs),
            // and on client all copied refs are marked client_made.
            record_clone_keys(lua, this, r)?;
            one(inst_value(lua, r)?)
        }
        "Destroy" => {
            destroy_inst(lua, this)?;
            none()
        }
        "Remove" => {
            if security::is_sandboxed(lua) {
                security::sandbox_check_reparent(lua, this, None)?;
            }
            set_parent(lua, this, Ref::none())?;
            none()
        }
        "ClearAllChildren" => {
            // Studio's Instance::clearAllChildren destroys the
            // last child until none is left: ChildRemoved comes newest first,
            // and each child leaves from the end of the list (no shift).
            // DataModel services and non-destroyable singletons (Terrain) are
            // skipped so `game:ClearAllChildren()` preserves services and
            // `workspace:ClearAllChildren()` preserves Terrain.
            for c in children_of(lua, this)?.into_iter().rev() {
                let skip = {
                    let w = world(lua)?;
                    w.d().dom.get_by_ref(c).is_some_and(|i| {
                        doc::is_service(&i.class) || doc::is_singleton(&i.class)
                    })
                };
                if skip {
                    continue;
                }
                destroy_inst(lua, c)?;
            }
            none()
        }
        "GetFullName" => {
            // (game:GetFullName() is its Name: "Place1" in Studio's edit DataModel.)
            let bytes = {
                let w = world(lua)?;
                if this == w.d().dom.root_ref() {
                    w.name_bytes(this, w.d().dom.root().name.as_bytes()).to_vec()
                } else {
                    w.full_name_bytes(this)
                }
            };
            one(Value::String(lua.create_string(&bytes)?))
        }
        "GetAttribute" => {
            let n = arg_str_lua(lua, &args, 1)?;
            // Borrowed: only the one value is cloned (round 27: cloning the
            // whole map per call made GetAttribute 3.5 µs in Place A's nav build).
            let v = {
                let w = world(lua)?;
                let d = w.d();
                match d.dom.get_by_ref(this).and_then(|i| i.properties.get(&rustudio_core::ukey!("Attributes"))) {
                    Some(Variant::Attributes(a)) => a.get(n.as_str()).cloned(),
                    _ => None,
                }
            };
            one(match v {
                Some(Variant::Ref(r)) => {
                    instance_handle::make_handle(lua, (!r.is_none()).then_some(r))?
                }
                Some(v) => variant_to_lua(lua, &v, None)?,
                None => Value::Nil,
            })
        }
        "GetAttributes" => {
            let attrs = match world(lua)?.d().prop(this, "Attributes") {
                Some(Variant::Attributes(a)) => Some(a),
                _ => None,
            };
            let t = lua.create_table()?;
            if let Some(a) = attrs {
                for (k, v) in a.iter() {
                    let lv = match v {
                        Variant::Ref(r) => {
                            instance_handle::make_handle(lua, (!r.is_none()).then_some(*r))?
                        }
                        other => variant_to_lua(lua, other, None)?,
                    };
                    t.set(k.as_str(), lv)?;
                }
            }
            one(Value::Table(t))
        }
        "SetAttribute" => {
            let n = arg_str_lua(lua, &args, 1)?;
            if n.starts_with("RBX") && !security::has_roblox_script(lua) {
                return Err(rt_err(format!(
                    "Attempt to assign attribute {n}. CoreScript permission required"
                )));
            }
            let var = attribute_value(&arg(&args, 2))?;
            // (Server Authority's limits on the server come first, with
            // Studio's 50-character message for a long name.)
            check_server_attribute_limits(lua, this, &n, var.as_ref())?;
            check_attribute_name(&n)?;
            set_attr(lua, this, &n, var)?;
            none()
        }
        "GetPropertyChangedSignal" => {
            let p = arg_str_lua(lua, &args, 1)?;
            let p = p.split('\0').next().unwrap_or(&p);
            let (class, _, _) = inst_meta(lua, this)?;
            let canon = validate_prop_changed_signal(lua, this, &class, p)?;
            one(signal(lua, this, &format!("Changed:{canon}"))?)
        }
        "GetAttributeChangedSignal" => {
            let p = arg_str_lua(lua, &args, 1)?;
            one(signal(lua, this, &format!("AttributeChanged:{p}"))?)
        }
        "GetService" | "FindService" => {
            let c = arg_str_lua(lua, &args, 1)?;
            let c = c.split('\0').next().unwrap_or(&c);
            if security::service_hidden(lua, c) {
                return one(Value::Nil);
            }
            let r = get_service(lua, c, name == "GetService")?;
            one(opt_ref_value(lua, r)?)
        }
        "GetPrimaryPartCFrame" => {
            let (_, frame) = primary_part_frame(lua, this, name)?;
            one(LCFrame(frame).into_lua(lua)?)
        }
        "GetPivot" => {
            let (class, _, _) = inst_meta(lua, this)?;
            let w = world(lua)?;
            let xf = if doc::is_a(&class, "BasePart") {
                part_pivot(w.d(), this).unwrap_or(Xform {
                    pos: Vec3::ZERO,
                    rot: glam::Mat3::IDENTITY,
                })
            } else {
                model_pivot(&w, this)
            };
            drop(w);
            one(LCFrame(xf).into_lua(lua)?)
        }
        "PivotTo" | "SetPrimaryPartCFrame" => {
            let a1 = arg(&args, 1);
            let cf = match &a1 {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                _ => opt_ud::<LCFrame>(&a1).ok_or_else(|| {
                    rt_err(format!(
                        "Unable to cast {} to CoordinateFrame",
                        stubs::cast_value_name(lua, &a1)
                    ))
                })?,
            };
            if name == "SetPrimaryPartCFrame" {
                let primary = primary_part_frame(lua, this, name)?;
                move_model(lua, this, cf.0, Some(primary), true)?;
            } else if class != "Terrain" {
                pivot_to(lua, this, cf.0)?;
            }
            none()
        }
        "MoveTo" => {
            let v = opt_ud::<LVector3>(&arg(&args, 1)).ok_or_else(|| rt_err("Vector3 expected"))?;
            let pivot = model_pivot(&*world(lua)?, this);
            pivot_to(
                lua,
                this,
                Xform {
                    pos: v.0,
                    rot: pivot.rot,
                },
            )?;
            none()
        }
        "GetMass" => {
            let s = part_size(lua, this)?;
            one(Value::Number((s.x * s.y * s.z * mech::PART_DENSITY) as f64))
        }
        "ApplyImpulse" => {
            let imp =
                opt_ud::<LVector3>(&arg(&args, 1)).ok_or_else(|| rt_err("Vector3 expected"))?;
            let s = part_size(lua, this)?;
            let mass = (s.x * s.y * s.z * mech::PART_DENSITY).max(1e-4);
            let mut w = world(lua)?;
            let v = w.velocities.get(&this).copied().unwrap_or(Vec3::ZERO);
            w.velocity_requests.push((this, v + imp.0 / mass));
            none()
        }
        "GetState" => {
            let name = world(lua)?
                .humanoid_states
                .get(&this)
                .copied()
                .unwrap_or("Running");
            match LEnumItem::from_name("HumanoidStateType", name) {
                Some(item) => one(crate::ltypes::enum_value(lua, item)?),
                None => one(Value::Nil),
            }
        }
        "TakeDamage" => {
            let dmg = num(&arg(&args, 1)).unwrap_or(0.0);
            let shielded = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .get_by_ref(this)
                    .map(|i| i.parent())
                    .is_some_and(|p| d.find_child(p, "ForceField").is_some())
            };
            if !shielded {
                let h = {
                    let w = world(lua)?;
                    let d = w.d();
                    match d.prop(this, "Health") {
                        Some(Variant::Float32(h)) => h as f64,
                        _ => match d.prop(this, "MaxHealth") {
                            Some(Variant::Float32(m)) => m as f64,
                            _ => 100.0,
                        },
                    }
                };
                if h > 0.0 {
                    newindex(lua, this, "Health", Value::Number(h - dmg))?;
                }
            }
            none()
        }
        "Fire" => {
            let base_height = args.len();
            let mut rest = Vec::with_capacity(args.len().saturating_sub(1));
            for v in args.iter().skip(1) {
                rest.push(table_copy::capture_value(lua, v, base_height)?);
            }
            world(lua)?.fire(this, "Event", rest);
            none()
        }
        "FireServer" => {
            if world(lua)?.side != Side::Client {
                return Err(rt_err("FireServer can only be called from the client"));
            }
            let payload = export_args(args.iter().skip(1))?;
            let mut w = world(lua)?;
            if w.has_peer {
                let kind = if w.d().class_of(this).is_some_and(|k| k == "UnreliableRemoteEvent") {
                    if !remote_xfer::check_unreliable_send(&mut w, None, &payload) {
                        return none();
                    }
                    RemoteKind::UnreliableEvent
                } else {
                    RemoteKind::Event
                };
                w.outbox.push(RemoteMsg {
                    inst: this,
                    target: None,
                    kind,
                    args: payload,
                });
            }
            none()
        }
        "FireClient" | "FireAllClients" => {
            if world(lua)?.side != Side::Server {
                return Err(rt_err(format!("{name} can only be called from the server")));
            }
            let target = if name == "FireClient" {
                let p = opt_inst(&arg(&args, 1))
                    .ok_or_else(|| rt_err("FireClient: player argument must be a Player object"))?;
                let is_player = world(lua)?.d().class_of(p).is_some_and(|k| k == "Player");
                if !is_player {
                    return Err(rt_err("FireClient: player argument must be a Player object"));
                }
                Some(p)
            } else {
                None
            };
            // FireAllClients before any Player has joined has no recipients
            // (Roblox does not replay pre-join FireAllClients to future players).
            let skip = if name == "FireClient" { 2 } else { 1 };
            let payload = export_args(args.iter().skip(skip))?;
            let mut w = world(lua)?;
            let has_recipient = if name == "FireAllClients" {
                let d = w.d();
                d.find_child(d.dom.root_ref(), "Players").is_some_and(|players| {
                    d.dom.get_by_ref(players).is_some_and(|i| {
                        i.children()
                            .iter()
                            .any(|c| d.class_of(*c).is_some_and(|k| k == "Player"))
                    })
                })
            } else {
                true
            };
            if w.has_peer && has_recipient {
                let kind = if w.d().class_of(this).is_some_and(|k| k == "UnreliableRemoteEvent") {
                    if !remote_xfer::check_unreliable_send(&mut w, target, &payload) {
                        return none();
                    }
                    RemoteKind::UnreliableEvent
                } else {
                    RemoteKind::Event
                };
                w.outbox.push(RemoteMsg {
                    inst: this,
                    target,
                    kind,
                    args: payload,
                });
            }
            none()
        }
        "GetPlayers" => {
            let kids: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .get_by_ref(this)
                    .map(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .filter(|c| d.class_of(*c).is_some_and(|k| k == "Player"))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            one(Value::Table(list(lua, kids)?))
        }
        "GetPlayerFromCharacter" => {
            let ch = opt_inst(&arg(&args, 1));
            let found = {
                let w = world(lua)?;
                let d = w.d();
                ch.and_then(|ch| {
                    d.dom.get_by_ref(this)?.children().iter().copied().find(
                        |p| matches!(d.prop(*p, "Character"), Some(Variant::Ref(c)) if c == ch),
                    )
                })
            };
            one(opt_ref_value(lua, found)?)
        }
        "LoadCharacter" => {
            world(lua)?.load_character.push(this);
            none()
        }
        // Studio's edit DataModel (measured with a plugin, 0.747): IsEdit,
        // IsClient, IsServer and IsStudio true, IsRunning and IsRunMode false.
        "IsClient" => {
            let w = world(lua)?;
            one(Value::Boolean(w.side == Side::Client || w.mode == RunMode::Edit))
        }
        "IsServer" => one(Value::Boolean(world(lua)?.side == Side::Server)),
        "IsStudio" => one(Value::Boolean(true)),
        "IsRunning" => one(Value::Boolean(world(lua)?.mode != RunMode::Edit)),
        "IsRunMode" => one(Value::Boolean(world(lua)?.mode == RunMode::Run)),
        "IsEdit" => one(Value::Boolean(world(lua)?.mode == RunMode::Edit)),
        "IsKeyDown" => {
            let k = opt_ud::<LEnumItem>(&arg(&args, 1))
                .ok_or_else(|| rt_err("Enum.KeyCode expected"))?;
            one(Value::Boolean(world(lua)?.keys_down.contains(&k.name)))
        }
        _ => ext::call_routed(lua, name, this, &args, m.domains),
    }
}

// ---------------------------------------------------------------- prelude

/// Lua side of the runtime: everything that yields, plus the signal type.
const PRELUDE: &str = r##"
local rs_wait, rs_wait_signal, rs_output, rs_connect, rs_load_module, rs_index, rs_newindex, rs_module_thread, rs_push_ctx, rs_restore_ctx, rs_child_wait, rs_child_wait_done, rs_cast_str = ...
local yield, running = coroutine.yield, coroutine.running
-- A wait where the thread can't yield (called through an engine call: a
-- GetCore handler run from Rust) fails as the yield would, before it is
-- queued: queued, the failed waiter was resumed anyway, out of turn, wherever
-- its thread was next [measured: a large game's PlayerSocial thread was
-- resumed ~1700 times a frame].
local isyieldable = coroutine.isyieldable
local function can_yield(msg)
    if not isyieldable() then error(msg or "thread is not yieldable", 0) end
end

-- Engine calls return (ok, ...) and errors are rethrown here without a
-- position, like Roblox's own: pcall gets "X is not a valid member of …"
-- alone (a test place warns "DataStore unavailable: You must
-- publish …"), and Output puts the script and line in the stack after it.
local function check(ok, ...)
    if ok then return ... end
    error((...), 0)
end
local function inst_index(self, key) return check(rs_index(self, key)) end
local function inst_newindex(self, key, value) check(rs_newindex(self, key, value)) end
local function wrap(f) return function(...) return check(f(...)) end end

-- A signal is a userdata over { __inst, __name } (ltypes LSignal), its
-- methods these.
local Signal = {}
-- Events whose Connect / Wait want a capability (API dump Security /
-- Capabilities, checked for the calling thread: src/security.rs).
local rs_identity, sec_event, sec_names = __rs_identity, __rs_sec_event, __rs_sec_event_names
local function gate(self, verb)
    if sec_names[self.__name] then
        local ok, e = sec_event(self.__inst, self.__name, verb)
        if not ok then error(e, 0) end
    end
end
-- Studio: a non-function still answers a (dead) Connection; the failure
-- goes to Output as an error, not to the caller (RE-DATATYPES signal.*).
local function noop() end
local function connect(self, fn, once, parallel)
    gate(self, "connect")
    if type(fn) ~= "function" then
        rs_output("error", "Attempt to connect failed: Passed value is not a function")
        local c = rs_connect(self.__inst, self.__name, noop, once, true)
        c:Disconnect()
        return c
    end
    return rs_connect(self.__inst, self.__name, fn, once, false, parallel)
end
function Signal:Connect(fn) return connect(self, fn, false) end
function Signal:Once(fn) return connect(self, fn, true) end
Signal.connect = Signal.Connect
-- ConnectParallel needs a caller running in an Actor's VM (globals_parity.rs
-- actor_vm): a script under an Actor, or a module one of them required
-- (which may sit anywhere, and runs on its requiring Actor's VM); checked
-- before anything else.
local under_actor = __rs_actor_owns
function Signal:ConnectParallel(fn)
    if not under_actor() and not __rs_caller_vm() then error("Scripts that connect in parallel must be rooted under an Actor.", 0) end
    return connect(self, fn, false, true)
end
Signal.connectParallel = Signal.ConnectParallel
function Signal:Wait()
    gate(self, "wait")
    can_yield("thread cannot be yielded to Wait")
    rs_wait_signal(self.__inst, self.__name, running())
    return yield()
end
Signal.wait = Signal.Wait
__rs_set_signal_methods(Signal)
function __rs_new_signal(inst, name)
    return __rs_make_inst_signal(inst, name)
end

function task.wait(t)
    can_yield("thread is not yieldable")
    if t ~= nil and type(t) ~= "number" then
        error("invalid argument #1 to 'wait' (number expected, got " .. typeof(t) .. ")", 2)
    end
    rs_wait(running(), t or 0, false)
    return yield()
end
function wait(t)
    can_yield("thread is not yieldable")
    local dur = tonumber(t) or 0
    rs_wait(running(), dur, true)
    local elapsed = yield()
    return elapsed, time()
end

local function fmt(...)
    local n = select("#", ...)
    local parts = table.create(n)
    for i = 1, n do parts[i] = tostring((select(i, ...))) end
    return table.concat(parts, " ")
end
function print(...)
    local src, line = debug.info(2, "sl")
    rs_output("print", fmt(...), src, line)
end
function warn(...)
    local src, line = debug.info(2, "sl")
    rs_output("warn", fmt(...), src, line)
end

-- One module cache per identity: a command-bar require (identity 1) must
-- not hand game scripts its result, and Studio runs the module again.
-- These are the main VM's; an Actor's VM has its own (globals_parity.rs
-- actor_vm), where a module runs again.
local loaded_by, loading_by = {}, {}
local req_parent = {}
local asset_modules, asset_loading = {}, {}
local NIL_RESULT = newproxy(false) -- a module that returned nil, cached
local FAILED = newproxy(false) -- a module whose code raised
local BAD_RET = newproxy(false) -- a module that did not return exactly one value
-- Require by string (Luau's require-by-string, as Studio's own messages
-- read): "./X" is a sibling of the requiring script, "../X" one level up,
-- "@self/X" its child, "@game/Service/X" from the DataModel (estimated); ".." inside a
-- path goes to the parent. Children are found, not waited for.
local function require_path(path, ctx)
    -- Studio's require raises without a position (RE-GLOBALS.md require.*).
    local function fail(why) error(string.format('error requiring "%s": %s', path, why), 0) end
    if typeof(ctx) ~= "Instance" then fail("could not get requiring context") end
    local node, rest
    if path:sub(1, 2) == "./" then
        node, rest = ctx.Parent, path:sub(3)
    elseif path:sub(1, 3) == "../" then
        node, rest = ctx.Parent and ctx.Parent.Parent, path:sub(4)
    elseif path:sub(1, 1) == "@" then
        local alias
        alias, rest = path:match("^@([^/\\]*)[/\\]?(.*)$")
        local lower_alias = alias and alias:lower() or ""
        if lower_alias == "self" then node = ctx
        elseif lower_alias == "game" then node = game
        elseif lower_alias == "rbx" and rest ~= "" then
            local first = rest:match("^([^/\\]+)") or rest
            local pl = game:FindFirstChild("PlatformLibraries") or game:FindService("PlatformLibraries")
            local rbx = pl and pl:FindFirstChild("rbx")
            if rbx and rbx:FindFirstChild(first) then
                node = rbx
            else
                error("Unsupported rbx library '" .. first .. "'", 0)
            end
        else
            local ok_r, res = __rs_resolve_alias(ctx, alias, path)
            if not ok_r then error(res, 0) end
            node = res
        end
    else
        fail("require path must start with a valid prefix: ./, ../, or @")
    end
    if not node then fail("could not get parent of requiring context") end
    for comp in rest:gmatch("[^/]+") do
        if comp == ".." then
            node = node.Parent
            if not node then fail('could not get parent of component "' .. comp .. '"') end
        elseif comp ~= "." then
            local c = node:FindFirstChild(comp)
            if not c then fail('could not resolve child component "' .. comp .. '"') end
            node = c
        end
    end
    return node
end
local function require_impl(m, script)
    local raw_path = nil
    if type(m) == "string" then
        raw_path = m
        -- The requiring script: the calling function's environment's `script`.
        m = require_path(m, script or __rs_caller_script())
    end
    -- false is asset id 0 (measured); the client may not load assets.
    if type(m) == "boolean" then m = 0 end
    -- (The edit DataModel is client and server at once: plugins require
    -- asset modules there, as F3X does; Studio measured "function".)
    -- (IsEdit needs PluginOrOpenCloud: a game script that can't ask is not
    -- a plugin in the edit DataModel.)
    local function in_edit()
        local ok, edit = pcall(function() return game:GetService("RunService"):IsEdit() end)
        return ok and edit
    end
    if type(m) == "number" and game:GetService("RunService"):IsClient() and not in_edit() then
        error(string.format("require(assetId) cannot be called from a client.  assetId = %d", m), 0)
    end
    if type(m) == "number" then
        -- An asset id: cache the loaded MainModule per id (Studio loads and
        -- executes each asset module once per VM so multiple scripts requiring
        -- the same id share its state, even across concurrent yields).
        local id = m
        local main = asset_modules[id]
        if not main then
            if asset_loading[id] then
                while asset_loading[id] do task.wait() end
                main = asset_modules[id]
            else
                asset_loading[id] = true
                local ok, model = pcall(function()
                    return game:GetService("InsertService"):LoadAsset(id)
                end)
                local found = ok and model and model:FindFirstChild("MainModule", true)
                if found and found:IsA("ModuleScript") then
                    asset_modules[id] = found
                    main = found
                end
                asset_loading[id] = nil
            end
        end
        if not (main and main:IsA("ModuleScript")) then
            error(string.format('Downloading asset failed for asset id %d.  Is the asset id correct and is the asset type "Model"?', id), 0)
        end
        m = main
    end
    if typeof(m) ~= "Instance" or not m:IsA("ModuleScript") then
        if raw_path ~= nil then
            error("Unable to require module from given path '" .. raw_path .. "'", 0)
        end
        error("Attempted to call require with invalid argument(s).", 0)
    end
    if m.Name == ".config" then
        local label = if raw_path ~= nil then raw_path else m:GetFullName()
        error("cannot require '" .. label .. "': .config modules are configuration scripts and cannot be required directly", 0)
    end
    local ident = rs_identity()
    local vm = __rs_caller_vm()
    local by, loading_of = loaded_by, loading_by
    if vm then by, loading_of = vm.loaded_by, vm.loading_by end
    local loaded, loading = by[ident], loading_of[ident]
    if not loaded then
        loaded, loading = {}, {}
        by[ident], loading_of[ident] = loaded, loading
    end
    local v = loaded[m]
    if v == FAILED then error("Requested module experienced an error while loading", 0) end
    if v == BAD_RET then error("Module code did not return exactly one value", 0) end
    if v ~= nil then return (if v == NIL_RESULT then nil else v) end
    if loading[m] then
        -- Another script is still loading it (the module yielded): wait for
        -- that, like Roblox. Walk req_parent to detect direct or indirect cycles.
        -- Roblox checks only that: its cycle check walks the requires running
        -- on the caller's own stack, and a caller of a module still loading
        -- elsewhere joins its waiters and yields, with no check of what that
        -- load waits on: two threads each waiting on the other's module wait
        -- for ever there too [verified: matches Roblox; inferred: the entry
        -- is popped when the module's run returns, finished or yielded].
        local cur = running()
        while cur do
            if cur == loading[m] then error("Requested module was required recursively", 0) end
            cur = req_parent[cur]
        end
        while loading[m] do task.wait() end
        v = loaded[m]
        if v == BAD_RET then error("Module code did not return exactly one value", 0) end
        if v ~= nil and v ~= FAILED then return (if v == NIL_RESULT then nil else v) end
        error("Requested module experienced an error while loading", 0)
    end
    local ok_load, f = pcall(rs_load_module, m, vm)
    if not ok_load then
        loaded[m] = FAILED
        rs_output("syntax_error", tostring(f))
        error("Requested module experienced an error while loading", 0)
    end
    local done, ok, ret_n, ret_val, mod_tb = false, false, 0, nil, nil
    local loader
    loader = rs_module_thread(m, function()
        local memoryCategory = __ac_scene_mem_begin(m)
        local res = table.pack(xpcall(f, function(err)
            mod_tb = debug.traceback(nil, 2)
            return err
        end))
        __ac_scene_mem_restore(memoryCategory)
        ok, ret_n, ret_val = res[1], res.n, res[2]
        if not ok then
            -- The module's own error and stack trace go to Output; the requirer gets
            -- Studio's generic message, and so does every later require of it.
            loaded[m] = FAILED
            rs_output("module_error", tostring(ret_val), mod_tb)
        elseif ret_n == 2 then
            -- One value, which may be nil (a types-only module ends `return nil`).
            loaded[m] = if ret_val == nil then NIL_RESULT else ret_val
        else
            loaded[m] = BAD_RET
        end
        done = true
        loading[m] = nil
        req_parent[loader] = nil
    end)
    loading[m] = loader
    req_parent[loader] = running()
    task.spawn(loader)
    if not done then
        while not done do task.wait() end
    end
    if not ok then
        error("Requested module experienced an error while loading", 0)
    end
    if ret_n ~= 2 then error("Module code did not return exactly one value", 0) end
    return ret_val
end
-- One require for every script, as Studio's: the requiring script for a
-- path is read from the calling function's environment by
-- __rs_caller_script (src/globals_parity.rs), not getfenv, which would clear
-- the caller's safeenv flag and with it Luau's fast paths.
function require(m) return require_impl(m, nil) end

__rs_lua_methods = {}
-- A Lua-written method called on the wrong thing fails as Roblox's own do
-- (Adonis: `RemoteFunction.InvokeServer(workspace)` must say exactly this).
-- typeof only: a script's proxy userdata must not see an __index.
function __rs_member_check(self, class, name)
    if typeof(self) ~= "Instance" or not self.IsA(self, class) then
        error("Expected ':' not '.' calling member function " .. name, 0)
    end
end
local member = __rs_member_check
-- (WaitForChild's "Infinite yield possible" warning, seconds)
local WAIT_WARN_AFTER = 5
function __rs_lua_methods.WaitForChild(self, name, timeout)
    name = rs_cast_str(name)
    local c = self:FindFirstChild(name)
    if c then return c end
    can_yield("thread is not yieldable")
    -- Studio names the instance as it was at the call (a test place's
    local start, warned, full = time(), false, self:GetFullName()
    -- Studio's warning names the script line that waits, not this prelude.
    local lvl, src, line = 2, nil, nil
    repeat
        src, line = debug.info(lvl, "sl")
        lvl += 1
    until src == nil or (src ~= "[C]" and not string.find(src, "rustudio.", 1, true))
    -- The waiting thread resumes when the child is added, from that
    -- ChildAdded, so it runs before the handlers of anything added after
    -- it, as Roblox's event-driven WaitForChild does. (Polled once a frame,
    -- it ran after them: a game's tool controller equips the first tool
    -- whose handler is built; one tool's handler waits on its ToolWeld,
    -- which arrives in the batch that also brings a second tool, and the
    -- second tool was equipped instead.) A tick each frame still checks the
    -- name (a renamed child), the timeout and the warning: natively
    -- (rs_child_wait, the scheduler's `child_wait_tick`), waking this thread
    -- only when one of them is due. A Lua ticker woke it every frame to look:
    -- two thread resumes a frame for each call still waiting, and Roblox's
    -- CoreScripts keep ~15 waits that never end.
    local thread, armed = coroutine.running(), false
    local key = tostring(name)
    local function wake()
        if armed and coroutine.status(thread) == "suspended" then
            armed = false
            task.spawn(thread)
        end
    end
    local added = self.ChildAdded:Connect(function(child)
        if child.Name == key then wake() end
    end)
    local tick = rs_child_wait(self, key, thread, start, timeout, WAIT_WARN_AFTER, added)
    while true do
        armed = true
        coroutine.yield()
        c = self:FindFirstChild(name)
        if c then break end
        if timeout and time() - start >= timeout then break end
        if not timeout and not warned and time() - start >= WAIT_WARN_AFTER then
            warned = true
            rs_output("warn_stack", "Infinite yield possible on '" .. full .. ":WaitForChild(\"" .. tostring(name) .. "\")'", debug.traceback(nil, 2), line)
        end
    end
    rs_child_wait_done(tick)
    added:Disconnect()
    return c
end
-- Invoke before the callback exists yields until it is set: a
-- BindableFunction's Invoke "yields until the corresponding callback is
-- found" (and never resumes if none is ever set), and a RemoteFunction
-- queues invocations until OnServerInvoke / OnClientInvoke is assigned
-- (both class pages). Erroring "OnInvoke is not set" instead broke every
-- LocalScript that starts before the one that sets the callback (a
-- character's Controls script invoking a RemoteFunction-style
-- BindableFunction that a 70k-line renderer LocalScript sets up).
local function __rs_wait_callback(self, key)
    local cb, ident, owner = __rs_get_callback(self, key)
    while not cb do
        task.wait()
        cb, ident, owner = __rs_get_callback(self, key)
    end
    return cb, ident, owner
end
function __rs_invoke_callback(cb, ident, owner, ...)
    local prev_id, prev_owner = rs_push_ctx(ident, owner)
    local res = table.pack(pcall(cb, ...))
    rs_restore_ctx(prev_id, prev_owner)
    if res[1] then
        return table.unpack(res, 2, res.n)
    end
    error(res[2], 0)
end
local rs_copy_invoke = __rs_copy_invoke
function __rs_run_invoke_cb(cb, ident, owner, ...)
    local args = table.pack(...)
    local done, ok, res, yielded = false, false, nil, false
    local waiter = nil
    local co = coroutine.create(function()
        local prev_id, prev_owner = rs_push_ctx(ident, owner)
        local r = table.pack(xpcall(function()
            return cb(table.unpack(args, 1, args.n))
        end, function(e)
            if not yielded then
                local is_str = type(e) == "string" or type(e) == "number"
                local log_msg = if is_str then tostring(e) else "Error occurred, no output from Luau."
                __rs_report_callback_error(log_msg, coroutine.running())
            end
            return e
        end))
        rs_restore_ctx(prev_id, prev_owner)
        ok = r[1]
        res = r
        done = true
        if waiter then
            local w = waiter
            waiter = nil
            task.spawn(w)
        end
    end)
    coroutine.resume(co)
    if not done then
        yielded = true
        can_yield("thread is not yieldable")
        waiter = running()
        yield()
    end
    if not ok then
        local e = res[2]
        local caller_msg = if type(e) == "string" or type(e) == "number" then tostring(e) else ""
        return false, caller_msg
    end
    return true, res
end
function __rs_lua_methods.Invoke(self, ...)
    member(self, "BindableFunction", "Invoke")
    local n = select("#", ...)
    local args = table.pack(rs_copy_invoke(n + 1, ...))
    local cb, ident, owner = __rs_wait_callback(self, "OnInvoke")
    local ok, res = __rs_run_invoke_cb(cb, ident, owner, table.unpack(args, 1, args.n))
    if not ok then
        error(res, 0)
    end
    local out_n = res.n - 1
    if out_n <= 0 then
        return
    end
    return rs_copy_invoke(out_n, table.unpack(res, 2, res.n))
end
function __rs_lua_methods.InvokeServer(self, ...)
    member(self, "RemoteFunction", "InvokeServer")
    local cb, ident, owner = __rs_wait_callback(self, "OnServerInvoke")
    return __rs_invoke_callback(cb, ident, owner, game:GetService("Players").LocalPlayer, ...)
end
function __rs_lua_methods.InvokeClient(self, player, ...)
    member(self, "RemoteFunction", "InvokeClient")
    error("InvokeClient can only be called from the server", 2)
end

return inst_index, inst_newindex, wrap
"##;

// ---------------------------------------------------------------- runtime

/// `getmetatable` of every bridge object answers "The metatable is locked",
/// as in Studio: one throwaway object of each type.
fn lock_bridge(lua: &Lua) -> mlua::Result<()> {
    use crate::cmeta::lock;
    fn bind_inline_tag<T: mlua::UserData + Copy + 'static>(lua: &Lua, sample: &AnyUserData, tag: std::ffi::c_int) -> mlua::Result<()> {
        lock(lua, sample)?;
        unsafe {
            lua.exec_raw::<()>(sample, |l| {
                if mlua::ffi::lua_getmetatable(l, -1) != 0 {
                    mlua::ffi::lua_setuserdatametatable(l, tag);
                }
                mlua::ffi::lua_settop(l, 0);
            })?;
        }
        lua.register_inline_userdata_tag::<T>(tag);
        Ok(())
    }
    let inst_sample = lua.create_userdata(LInst(Ref::none(), rbx_dom_weak::Ustr::default()))?;
    bind_inline_tag::<LInst>(lua, &inst_sample, crate::ltypes::INST_TAG)?;
    let obj_sample = lua.create_userdata(LObj(Ref::none(), rbx_dom_weak::Ustr::default()))?;
    bind_inline_tag::<LObj>(lua, &obj_sample, crate::ltypes::OBJ_TAG)?;
    let conn_sample = lua.create_userdata(LConn { key: (Ref::none(), rbx_dom_weak::Ustr::default()), id: 0 })?;
    bind_inline_tag::<LConn>(lua, &conn_sample, crate::ltypes::CONN_TAG)?;
    let inst_sig_sample = lua.create_userdata(crate::ltypes::LInstSignal {
        inst: Ref::none(),
        name: rbx_dom_weak::Ustr::default(),
    })?;
    bind_inline_tag::<crate::ltypes::LInstSignal>(lua, &inst_sig_sample, crate::ltypes::SIGNAL_TAG)?;
    lua.register_inline_userdata_alias::<crate::ltypes::LSignal>(crate::ltypes::SIGNAL_TAG);
    let sig: AnyUserData = lua
        .globals()
        .get::<Function>("__rs_make_signal")?
        .call((lua.create_table()?, lua.create_table()?))?;
    lock(lua, &sig)?;
    crate::ltypes::lock_enums(lua)
}

/// Turns a Lua error into Output text, preserving multi-line script errors
/// (e.g. Vide `root()` inner tracebacks) while stripping mlua's appended
/// `\nstack traceback:` suffix.
pub fn describe_error(e: &mlua::Error) -> String {
    fn strip_tb(s: &str) -> String {
        s.split("\nstack traceback:").next().unwrap_or("").trim_end().to_string()
    }
    fn cause_msg(e: &mlua::Error) -> String {
        match e {
            mlua::Error::RuntimeError(m) => strip_tb(m),
            mlua::Error::SyntaxError { message, .. } => strip_tb(message),
            mlua::Error::CallbackError { cause, .. } => cause_msg(cause),
            mlua::Error::WithContext { cause, .. } => cause_msg(cause),
            other => strip_tb(&other.to_string()),
        }
    }
    // alone, as Studio prints "Downloading asset failed for asset id …"
    // (round 26); where it happened is the stack after it (callback_origin).
    let m = cause_msg(e);
    match m.strip_prefix(crate::cmeta::LOCATED) {
        Some(rest) => rest.to_string(),
        None => m,
    }
}

/// Where a Rust callback's error was raised: the first Lua frame of its
/// traceback.
fn callback_origin(e: &mlua::Error) -> Option<(String, u32)> {
    let mlua::Error::CallbackError { traceback, .. } = e else {
        return None;
    };
    for line in traceback.lines() {
        let tok = line.split_whitespace().next().unwrap_or("");
        if tok.is_empty() || tok.starts_with('[') || tok.starts_with("stack") {
            continue;
        }
        if let Some((src, ln)) = tok.trim_end_matches(':').rsplit_once(':') {
            if let Ok(ln) = ln.parse::<u32>() {
                if !src.starts_with("rustudio.") {
                    return Some((src.to_string(), ln));
                }
            }
        }
    }
    None
}

/// Deep-copy & Roblox stack-slot depth validation for BindableEvent:Fire,
/// BindableFunction:Invoke, and ValueCurveKey (stack-height accounting credit:
/// roblox-engine-emulator).
pub(crate) mod table_copy {
    use super::*;
    use std::rc::Rc;

    pub const STACK_LIMIT: usize = 300;
    pub const STACK_FULL: &str = "Max lua stack size reached";
    const COPY_VALUES: u64 = 1 << 22;

    pub enum SentKey {
        Index(i64),
        Name(String),
    }

    pub enum SentVal {
        Raw(Value),
        Buffer(Rc<[u8]>),
        Table(Rc<Vec<(SentKey, SentVal)>>),
    }

    #[derive(Clone)]
    struct SentArg(Rc<SentVal>);
    impl UserData for SentArg {}

    #[inline]
    pub(super) fn is_script_proxy(u: &AnyUserData) -> bool {
        u.type_id().is_none()
            && crate::ltypes::cframe_of(u).is_none()
            && crate::ltypes::vector2_of(u).is_none()
            && crate::ltypes::color3_of(u).is_none()
            && crate::ltypes::udim_of(u).is_none()
            && crate::ltypes::udim2_of(u).is_none()
            && crate::ltypes::brickcolor_of(u).is_none()
            && crate::ltypes::rect_of(u).is_none()
            && crate::ltypes::numberrange_of(u).is_none()
            && opt_inst(&Value::UserData(u.clone())).is_none()
    }

    #[inline]
    pub fn is_sent_arg(v: &Value) -> bool {
        matches!(v, Value::UserData(u) if u.is::<SentArg>())
    }

    pub fn capture_value(lua: &Lua, v: &Value, height: usize) -> mlua::Result<Value> {
        match v {
            Value::Table(_) => {
                let mut path = Vec::new();
                let mut tally = 0u64;
                let sent = capture_inner(lua, v, height, true, &mut path, &mut tally)?;
                Ok(Value::UserData(lua.create_userdata(SentArg(Rc::new(sent)))?))
            }
            Value::Buffer(b) => {
                let sent = SentVal::Buffer(Rc::from(b.to_vec()));
                Ok(Value::UserData(lua.create_userdata(SentArg(Rc::new(sent)))?))
            }
            Value::Thread(_) => Ok(Value::Nil),
            Value::UserData(u) if is_script_proxy(u) => Ok(Value::Nil),
            Value::UserData(u) if u.is::<instance_handle::LInstanceHandle>() || domains::web_social::user::is_user(u) => {
                let sent = SentVal::Raw(v.clone());
                Ok(Value::UserData(lua.create_userdata(SentArg(Rc::new(sent)))?))
            }
            _ => {
                crate::sharedtable::mark(v);
                Ok(v.clone())
            }
        }
    }

    pub fn validate_table(lua: &Lua, v: &Value, height: usize) -> mlua::Result<()> {
        if matches!(v, Value::Table(_)) {
            let mut path = Vec::new();
            let mut tally = 0u64;
            let _ = capture_inner(lua, v, height, true, &mut path, &mut tally)?;
        }
        Ok(())
    }

    pub fn raw_tostring_key(lua: &Lua, k: &Value) -> mlua::Result<String> {
        let tostring: Function = lua.globals().get("tostring")?;
        let mut out: Option<String> = None;
        let mut err_str: Option<String> = None;
        let mut raw_thrown = false;
        unsafe {
            lua.exec_raw::<()>((tostring, k.clone()), |l| {
                use mlua::ffi;
                if ffi::lua_pcall(l, 1, 1, 0) == 0 {
                    let mut len = 0usize;
                    let p = ffi::lua_tolstring(l, -1, &mut len);
                    if !p.is_null() {
                        out = Some(String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, len)).into_owned());
                    } else {
                        out = Some(String::new());
                    }
                    ffi::lua_pop(l, 1);
                } else if ffi::lua_type(l, -1) == ffi::LUA_TSTRING {
                    let mut len = 0usize;
                    let p = ffi::lua_tolstring(l, -1, &mut len);
                    if !p.is_null() {
                        err_str = Some(String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, len)).into_owned());
                    } else {
                        err_str = Some(String::new());
                    }
                    ffi::lua_pop(l, 1);
                } else {
                    ffi::lua_setfield(l, ffi::LUA_REGISTRYINDEX, c"__rs_raw_err".as_ptr());
                    raw_thrown = true;
                }
            })?;
        }
        if raw_thrown {
            return Err(rt_err(crate::cmeta::RAW_ERROR));
        }
        if let Some(e) = err_str {
            return Err(rt_err(e));
        }
        Ok(out.unwrap_or_default())
    }

    fn capture_inner(
        lua: &Lua,
        v: &Value,
        height: usize,
        is_root: bool,
        path: &mut Vec<*const std::ffi::c_void>,
        tally: &mut u64,
    ) -> mlua::Result<SentVal> {
        *tally += 1;
        if *tally > COPY_VALUES {
            return Err(rt_err("table too large"));
        }
        match v {
            Value::Table(t) => {
                if !is_root && height > STACK_LIMIT {
                    return Err(rt_err(STACK_FULL));
                }
                let ptr = t.to_pointer();
                if path.contains(&ptr) {
                    return Err(rt_err("tables cannot be cyclic"));
                }
                path.push(ptr);
                let n = t.raw_len();
                let mut entries = Vec::new();
                if n > 0 {
                    entries.reserve(n);
                    for i in 1..=n {
                        let elem: Value = t.raw_get(i)?;
                        let copied = capture_inner(lua, &elem, height + 1, false, path, tally)?;
                        entries.push((SentKey::Index(i as i64), copied));
                    }
                } else {
                    let next_fn: Function = lua.globals().get("next")?;
                    let mut cur_key = Value::Nil;
                    loop {
                        let (k, val): (Value, Value) = match next_fn.call((t.clone(), cur_key)) {
                            Ok(pair) => pair,
                            Err(e) => {
                                path.pop();
                                return Err(e);
                            }
                        };
                        if k.is_nil() {
                            break;
                        }
                        let key = match &k {
                            Value::String(s) => String::from_utf8_lossy(&s.as_bytes()).into_owned(),
                            Value::Integer(i) => i.to_string(),
                            Value::Number(n) => {
                                let i = if n.is_finite() && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 {
                                    n.trunc() as i64
                                } else {
                                    i64::MIN
                                };
                                i.to_string()
                            }
                            Value::Boolean(_) | Value::Thread(_) | Value::Nil | Value::LightUserData(_) | Value::Error(_) | Value::Other(..) => {
                                path.pop();
                                return Err(rt_err("Invalid table key type used"));
                            }
                            _ => {
                                let text = match raw_tostring_key(lua, &k) {
                                    Ok(s) => s,
                                    Err(e) => {
                                        path.pop();
                                        return Err(e);
                                    }
                                };
                                let tag = ext::table_key_type_tag(&k);
                                format!("<{tag}> ({text})")
                            }
                        };
                        let copied = capture_inner(lua, &val, height + 2, false, path, tally)?;
                        entries.push((SentKey::Name(key), copied));
                        cur_key = k;
                    }
                }
                path.pop();
                Ok(SentVal::Table(Rc::new(entries)))
            }
            Value::Buffer(b) => Ok(SentVal::Buffer(Rc::from(b.to_vec()))),
            Value::Thread(_) => Ok(SentVal::Raw(Value::Nil)),
            Value::UserData(u) if is_script_proxy(u) => Ok(SentVal::Raw(Value::Nil)),
            other => {
                crate::sharedtable::mark(other);
                Ok(SentVal::Raw(other.clone()))
            }
        }
    }

    fn rebuild(lua: &Lua, s: &SentVal) -> mlua::Result<Value> {
        match s {
            SentVal::Raw(Value::UserData(u)) if u.is::<instance_handle::LInstanceHandle>() => {
                instance_handle::copy_handle(lua, u)
            }
            SentVal::Raw(Value::UserData(u)) if domains::web_social::user::is_user(u) => {
                domains::web_social::user::copy_user(lua, u)
            }
            SentVal::Raw(v) => Ok(v.clone()),
            SentVal::Buffer(bytes) => Ok(Value::Buffer(lua.create_buffer(bytes.as_ref())?)),
            SentVal::Table(entries) => {
                let t = lua.create_table()?;
                for (k, v) in entries.iter() {
                    let lv = rebuild(lua, v)?;
                    match k {
                        SentKey::Index(i) => t.raw_set(*i, lv)?,
                        SentKey::Name(name) => {
                            if !matches!(lv, Value::Nil) {
                                t.raw_set(name.as_str(), lv)?;
                            }
                        }
                    }
                }
                Ok(Value::Table(t))
            }
        }
    }

    pub fn materialize_value(lua: &Lua, v: &Value) -> mlua::Result<Value> {
        if let Value::UserData(u) = v {
            if let Ok(sent) = u.borrow::<SentArg>() {
                let inner = Rc::clone(&sent.0);
                drop(sent);
                return rebuild(lua, &inner);
            }
        }
        Ok(v.clone())
    }

    pub fn materialize_args(lua: &Lua, args: &[Value]) -> Vec<Value> {
        if !args.iter().any(is_sent_arg) {
            return args.to_vec();
        }
        args.iter()
            .map(|v| materialize_value(lua, v).unwrap_or_else(|_| v.clone()))
            .collect()
    }

    pub fn materialize_args_owned(lua: &Lua, args: Vec<Value>) -> Vec<Value> {
        if !args.iter().any(is_sent_arg) {
            return args;
        }
        args.iter()
            .map(|v| materialize_value(lua, v).unwrap_or_else(|_| v.clone()))
            .collect()
    }

    pub fn clone_value(lua: &Lua, v: &Value, height: usize) -> mlua::Result<Value> {
        let captured = capture_value(lua, v, height)?;
        materialize_value(lua, &captured)
    }
}

/// C's `strtod`-style leading number parser (credit: roblox-engine-emulator).
fn leading_number(text: &[u8]) -> Option<f64> {
    let start = text.iter().position(|b| !matches!(b, b' ' | b'\t'..=b'\r'))?;
    let text = &text[start..];
    let sign = usize::from(matches!(text.first(), Some(b'+' | b'-')));
    let body = &text[sign..];
    let starts = |w: &[u8]| body.len() >= w.len() && body[..w.len()].eq_ignore_ascii_case(w);
    let number = if starts(b"inf") {
        f64::INFINITY
    } else if starts(b"nan") {
        f64::NAN
    } else if starts(b"0x") && body.get(2).is_some_and(u8::is_ascii_hexdigit) {
        body[2..]
            .iter()
            .map_while(|b| (*b as char).to_digit(16))
            .fold(0.0, |sum, d| sum * 16.0 + f64::from(d))
    } else {
        let digits = |from: usize| body[from..].iter().take_while(|b| b.is_ascii_digit()).count();
        let whole = digits(0);
        let point = usize::from(body.get(whole) == Some(&b'.'));
        let fraction = if point == 1 { digits(whole + 1) } else { 0 };
        if whole + fraction == 0 {
            return None;
        }
        let mut end = whole + point + fraction;
        if matches!(body.get(end), Some(b'e' | b'E')) {
            let exp = end + 1 + usize::from(matches!(body.get(end + 1), Some(b'+' | b'-')));
            let count = if exp <= body.len() { digits(exp) } else { 0 };
            if count > 0 {
                end = exp + count;
            }
        }
        std::str::from_utf8(&body[..end]).ok()?.parse().ok()?
    };
    Some(if text.first() == Some(&b'-') { -number } else { number })
}

/// Parses Roblox's string-to-UDim2 format (credit: roblox-engine-emulator).
pub(crate) fn parse_udim2_text(text: &[u8]) -> Option<LUDim2> {
    let parts = |t: &[u8]| -> Vec<Vec<u8>> { t.split(|b| matches!(b, b',' | b';')).map(<[u8]>::to_vec).collect() };
    let mut axes: Vec<Vec<u8>> = Vec::new();
    let mut rest = text;
    if rest.contains(&b'{') {
        for _ in 0..2 {
            let open = rest.iter().position(|&b| b == b'{')? + 1;
            let close = open + rest[open..].iter().position(|&b| b == b'}')?;
            let group = parts(&rest[open..close]);
            if group.len() < 2 {
                return None;
            }
            axes.extend(group.into_iter().take(2));
            rest = &rest[close + 1..];
        }
    } else {
        axes = parts(rest);
        if axes.len() < 4 {
            return None;
        }
    }
    let scale = |p: &[u8]| leading_number(p).unwrap_or(0.0) as f32;
    let offset = |p: &[u8]| {
        let start = p.iter().position(|b| !matches!(b, b' ' | b'\t'..=b'\r')).unwrap_or(p.len());
        let sign = usize::from(matches!(p.get(start), Some(b'+' | b'-')));
        let end = start + sign + p[start + sign..].iter().take_while(|b| b.is_ascii_digit()).count();
        std::str::from_utf8(&p[start..end]).ok().and_then(|d| d.parse::<i32>().ok()).unwrap_or(0)
    };
    Some(LUDim2 {
        x: LUDim { scale: scale(&axes[0]), offset: offset(&axes[1]) },
        y: LUDim { scale: scale(&axes[2]), offset: offset(&axes[3]) },
    })
}

fn convert_udim2_arg(lua: &Lua, v: Value, idx: usize) -> mlua::Result<Value> {
    if opt_ud::<LUDim2>(&v).is_some() {
        return Ok(v);
    }
    if v.is_nil() {
        return Err(rt_err(format!("Argument {idx} missing or nil")));
    }
    if let Value::String(ref s) = v {
        if let Some(u) = parse_udim2_text(&s.as_bytes()) {
            return Ok(Value::UserData(lua.create_userdata(u)?));
        }
        return Err(rt_err("Unable to cast string to UDim2"));
    }
    let tn = match &v {
        Value::Boolean(_) => "bool".to_string(),
        Value::Number(_) | Value::Integer(_) => "double".to_string(),
        Value::Function(_) => "Function".to_string(),
        Value::Table(t) => if t.raw_len() > 0 || t.is_empty() { "Array".to_string() } else { "Dictionary".to_string() },
        _ => crate::cmeta::type_name(&v),
    };
    Err(rt_err(format!("Unable to cast {tn} to UDim2")))
}

fn install_udim2_tween_hooks(lua: &Lua, lm: &Table) -> mlua::Result<()> {
    for (name, count) in [
        ("TweenPosition", 1usize),
        ("TweenPositionInternal", 1),
        ("TweenSize", 1),
        ("TweenSizeInternal", 1),
        ("TweenSizeAndPosition", 2),
        ("TweenSizeAndPositionInternal", 2),
    ] {
        if let Ok(orig) = lm.get::<Function>(name) {
            let wrapped = lua.create_function(move |lua, args: MultiValue| {
                let mut vec: Vec<Value> = args.into_iter().collect();
                for i in (1..=count).rev() {
                    let val = vec.get(i).cloned().unwrap_or(Value::Nil);
                    let conv = convert_udim2_arg(lua, val, i)?;
                    if i < vec.len() {
                        vec[i] = conv;
                    } else {
                        while vec.len() < i {
                            vec.push(Value::Nil);
                        }
                        vec.push(conv);
                    }
                }
                orig.call::<MultiValue>(MultiValue::from_vec(vec))
            })?;
            lm.set(name, wrapped)?;
        }
    }
    Ok(())
}

fn thread_arg(lua: &Lua, v: Option<Value>, func: &str, pos: usize) -> mlua::Result<(Thread, bool)> {
    match v {
        Some(Value::Function(f)) => {
            let th = domains::assets_cloud::scene::create_thread(lua, f)?;
            actor_vm::inherit(lua, &th)?;
            Ok((th, false))
        }
        Some(Value::Thread(t)) => Ok((t, true)),
        _ => Err(crate::cmeta::located(format!(
            "invalid argument #{pos} to '{func}' (function or thread expected)"
        ))),
    }
}

/// Luau feature flags Roblox ships on.
pub fn luau_flags() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for f in [
            "LuauCompileReuseLocalRegs",
            "LuauCompileReuseLowersLimit",
            "LuauTableFindImprovement",
            "DebugLuauWhileLocalSyntax",
            "LuauCompileTableBuiltinsCreateClear",
            "LuauCompileTableFoldFix",
            "LuauPcallErrorContinuationReentry",
            "LuauSandboxFreezesVectorMetatable",
            "LuauSkipDebugLocked",
        ] {
            if Lua::set_fflag(f, true).is_err() {
                eprintln!("rustudio: Luau flag {f} missing");
            }
        }
    });
}

/// RAII guard that enables x86-64 SSE flush-to-zero (FTZ=1, DAZ=0, MXCSR bit 15)
/// while Luau scripts compile and execute, matching Roblox's float environment
/// (adapted from `roblox-engine-emulator` `src/lua/float_mode.rs`).
pub struct FloatFlushGuard {
    #[cfg(target_arch = "x86_64")]
    prev: u32,
}

impl FloatFlushGuard {
    #[inline]
    pub fn enter() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            let mut prev: u32 = 0;
            unsafe {
                std::arch::asm!("stmxcsr [{}]", in(reg) &mut prev, options(nostack, preserves_flags));
                let next = (prev & !0x8040) | 0x8000;
                if next != prev {
                    std::arch::asm!("ldmxcsr [{}]", in(reg) &next, options(nostack, readonly, preserves_flags));
                }
            }
            Self { prev }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Self {}
        }
    }
}

impl Drop for FloatFlushGuard {
    #[inline]
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::asm!("ldmxcsr [{}]", in(reg) &self.prev, options(nostack, readonly, preserves_flags));
        }
    }
}
impl Runtime {
    pub fn new() -> Result<Self, String> {
        Self::new_vm(None)
    }

    /// A Luau VM: the side's own (`shared` None) or an Actor's, sharing the
    /// side's SharedTable registry and class access index.
    fn new_vm(shared: Option<actor_vm::Resources>) -> Result<Self, String> {
        domains::plugin_api::freeze();
        luau_flags();
        let lua = Lua::new();
        let actor = shared.is_some();
        let (realm, access) = shared.unwrap_or_default();
        lua.set_app_data(realm);
        lua.set_app_data(access);
        // On mobile (iOS/wasm32 Jetsam caps), tighten Luau's GC goal so the
        // heap collects early instead of doubling before sweeping.
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if rustudio_core::rustudio_settings::mobile_ui() {
            let _ = unsafe {
                lua.exec_raw::<()>((), |state| {
                    mlua::ffi::lua_gc(state, mlua::ffi::LUA_GCSETGOAL, 120);
                    mlua::ffi::lua_gc(state, mlua::ffi::LUA_GCSETSTEPMUL, 300);
                })
            };
        }
        // Scripts marked --!native (and @native functions) run as native
        // code, as in Roblox (vendor mlua state/raw.rs: other chunks are
        // interpreted). RUSTUDIO_NO_NATIVE=1: everything interpreted.
        // Builds without luau-jit must not enqueue scripts for native compilation.
        let native_on = !cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))
            && !std::env::var_os("RUSTUDIO_NO_NATIVE").is_some_and(|v| v != "0");
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if !native_on {
            lua.enable_jit(false);
        }
        // Their native code is built in the frames after they load
        // (native_drain), not while Play starts. RUSTUDIO_NATIVE_NOW=1: at
        // the load, as before.
        lua.set_app_data(NativeQueue {
            on: native_on && !std::env::var_os("RUSTUDIO_NATIVE_NOW").is_some_and(|v| v != "0"),
            ..Default::default()
        });
        rustudio_core::load_trace::mark("runtime: Lua made");
        // RUSTUDIO_DETERMINISTIC (test runs): Luau seeds math.random from the time and the
        // state's address; the default Animate script rolls its weighted variants with it,
        // and the chosen pose shapes the character. Seeded by creation order instead.
        if rbx_dom_weak::deterministic() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let _ = lua.load(format!("math.randomseed({n})")).exec();
        }
        routes::install_atoms(&lua);
        rustudio_core::load_trace::mark("runtime: atoms");
        crate::globals_parity::init_vm(&lua);
        rustudio_core::load_trace::mark("runtime: globals parity");
        // Studio compiles scripts at Luau -O1 (no inlining), so Output stacks
        // keep every frame; -O2 inlined local functions out of error stacks.
        // Studio's other compile options:
        // `Vector3.new` is Luau's vector constructor (the LBF_VECTOR fastcall:
        // no call into the engine for `Vector3.new(x, y, z)` with numbers),
        // and these globals stay mutable (not cached as imports).
        // (bytecode_cache::compiler: the same settings for its cached scripts)
        lua.set_compiler(crate::bytecode_cache::compiler());
        lua.set_app_data(Sched::default());
        lua.set_app_data(Signals::default());
        lua.set_app_data(signal_timing::Reentry::default());
        let weak = lua.create_table().map_err(|e| e.to_string())?;
        let mt = lua.create_table().map_err(|e| e.to_string())?;
        mt.raw_set("__mode", "v").map_err(|e| e.to_string())?;
        weak.set_metatable(Some(mt)).map_err(|e| e.to_string())?;
        let sigs = lua.create_table().map_err(|e| e.to_string())?;
        let sig_mt = lua.create_table().map_err(|e| e.to_string())?;
        // Luau's 's' mode shrinks sparse weak tables after collection. Each
        // per-instance signal table uses this weak-valued metatable; `sigs`
        // maps integer `slot` -> per-instance table and is cleared on slot eviction.
        sig_mt.raw_set("__mode", "vs").map_err(|e| e.to_string())?;
        lua.set_app_data(Cache {
            weak: Some(weak),
            sigs: Some(sigs),
            sig_mt: Some(sig_mt),
            ..Default::default()
        });
        lua.set_app_data(Budget { start: None, timed_out: false });
        lua.set_app_data(ChildIndex::default());
        lua.set_app_data(ProfileDepth::default());
        security::install_thread_hook(&lua).map_err(|e| e.to_string())?;
        let mut callbacks = 0usize;
        unsafe {
            lua.exec_raw::<()>((), |state| {
                callbacks = mlua::ffi::lua_callbacks(state) as usize;
            })
        }
        .map_err(|e| e.to_string())?;
        lua.set_interrupt(move |lua| {
            // A resume that timed out stays interrupted at every edge (the
            // interrupt stays armed: see Budget::timed_out).
            if lua.app_data_ref::<Budget>().is_some_and(|b| b.timed_out && b.start.is_some()) {
                return Err(rt_err("Script timeout: exhausted allowed execution time"));
            }
            // On native, armed periodically by interrupt_watchdog: one check, then off.
            // On wasm32, interrupt_watchdog::wasm_trampoline only forwards every
            // 65,536 edges so we reach here rarely without per-edge callback overhead.
            #[cfg(not(target_arch = "wasm32"))]
            interrupt_watchdog::disarm(callbacks);
            let Some(s) = lua.app_data_ref::<Budget>().and_then(|b| b.start) else {
                return Ok(mlua::VmState::Continue);
            };
            // Studio Settings > Debugger > Script Timeout Length
            // (0 or less: no limit; the default without the store).
            // Edit-mode plugins (e.g. Rojo initial sync decoding msgpack
            // and diffing large places on mobile CPUs) need more headroom
            // than Play's 10 s default while still catching runaway loops.
            let base_limit = domains::settings_host::num(
                "Studio",
                "ScriptTimeoutLength",
                mech::SCRIPT_TIMEOUT_S as f64,
            );
            let limit = if base_limit > 0.0
                && world(lua).is_ok_and(|w| w.mode == RunMode::Edit)
            {
                base_limit.max(60.0)
            } else {
                base_limit
            };
            if limit > 0.0 && s.elapsed() > Duration::from_secs_f64(limit.min(1e9)) {
                // Name the script and line that ran too long.
                let at = (0..32)
                    .map_while(|level| {
                        lua.inspect_stack(level, |d| {
                            let src = d
                                .source()
                                .short_src
                                .map(|s| s.trim_start_matches(['=', '@']).to_string())
                                .unwrap_or_default();
                            (src, d.current_line())
                        })
                    })
                    .find(|(s, _)| {
                        !s.is_empty() && !s.starts_with("rustudio.") && s != "[C]"
                    });
                if let Some(mut b) = lua.app_data_mut::<Budget>() {
                    b.timed_out = true;
                }
                #[cfg(not(target_arch = "wasm32"))]
                interrupt_watchdog::rearm(callbacks);
                return Err(rt_err(match at {
                    Some((s, Some(l))) => {
                        format!("{s}:{l}: Script timeout: exhausted allowed execution time")
                    }
                    Some((s, None)) => {
                        format!("{s}: Script timeout: exhausted allowed execution time")
                    }
                    None => "Script timeout: exhausted allowed execution time".to_string(),
                }));
            }
            Ok(mlua::VmState::Continue)
        });
        let shared = lua.create_table().map_err(|e| e.to_string())?;
        crate::script_profiler::attach(&lua, callbacks as *mut mlua::ffi::lua_Callbacks);
        interrupt_watchdog::register(callbacks as *mut mlua::ffi::lua_Callbacks);
        let rt = Runtime { lua, shared, callbacks };
        rustudio_core::load_trace::mark("runtime: hooks");
        rt.install(actor).map_err(|e| describe_error(&e))?;
        rustudio_core::load_trace::mark("runtime: installed");
        Ok(rt)
    }

    fn install(&self, actor: bool) -> mlua::Result<()> {
        let lua = &self.lua;
        let g = lua.globals();
        if !actor {
            lua.set_app_data(actor_scheduler::Host::default());
        }
        actor_vm::install(lua)?;
        install(lua, &g)?;

        let inst = lua.create_table()?;
        let inst_new = lua.create_function(|lua, args: MultiValue| {
                actor_vm::require_serial(lua)?;
                let raw_class = match args.front() {
                    None => {
                        return Err(crate::cmeta::located(
                            "missing argument #1 to 'new' (string expected)",
                        ))
                    }
                    Some(Value::String(s)) => lua_text(s),
                    Some(Value::Number(n)) => n.to_string(),
                    Some(Value::Integer(n)) => n.to_string(),
                    Some(other) => {
                        return Err(crate::cmeta::located(format!(
                            "invalid argument #1 to 'new' (string expected, got {})",
                            crate::cmeta::type_name(other)
                        )))
                    }
                };
                let parent = args.get(1).cloned().unwrap_or(Value::Nil);
                let class = raw_class.split('\0').next().unwrap_or(&raw_class).to_string();
                if class == "NetworkClient" {
                    return Err(rt_err("Unable to create an Instance of type \"NetworkClient\""));
                }
                security::check_create(lua, &class)?;
                if security::is_sandboxed(lua) {
                    security::sandbox_check_create(lua, &class)?;
                }
                if !doc::is_script_creatable(&class) {
                    return Err(rt_err(format!(
                        "Unable to create an Instance of type \"{class}\""
                    )));
                }
                // (Inside a simulation callback under Server Authority the
                // instance gets a stitch key: stitch.rs.)
                let script = in_simulation().then(|| running_script(lua)).flatten();
                let (r, recycled) = {
                    let mut w = world(lua)?;
                    let is_client = w.side == Side::Client;
                    let class_u = ustr(&class);
                    // Studio : during client resimulation, recycle
                    // a rolled-back speculative instance with the same stitch
                    // key so existing Lua object references stay identical!
                    let reused = if let (Some(s), true, true) = (script, is_client, w.authority.server) {
                        let frame = w.sim.frame;
                        w.stitch
                            .try_recycle(class_u, crate::stitch::Source::Script(s), frame)
                            .and_then(|(old_ref, _)| {
                                let inst = w.dm().dom.get_by_ref_mut(old_ref)?;
                                inst.name = doc::default_instance_name(&class).to_string();
                                inst.properties.clear();
                                w.dm().mark_tree(old_ref);
                                w.structure_changed = true;
                                Some(old_ref)
                            })
                    } else {
                        None
                    };
                    if let Some(old_ref) = reused {
                        (old_ref, true)
                    } else {
                        // The constructor's Name (BindableEvent "Event", BloomEffect "Bloom" …).
                        let r = w.dm().dom.insert(
                            Ref::none(),
                            InstanceBuilder::new(class.as_str()).with_name(doc::default_instance_name(&class)),
                        );
                        w.structure_changed = true;
                        // (Server Authority: the client's own instances are never
                        // predicted automatically, prediction.rs.)
                        if is_client && w.authority.server {
                            w.predicted.client_made.insert(r);
                        }
                        if let (Some(s), true) = (script, w.authority.server) {
                            let frame = w.sim.frame;
                            w.stitch.record(r, class_u, crate::stitch::Source::Script(s), frame, is_client);
                        }
                        (r, false)
                    }
                };
                if !recycled {
                    domains::assets_cloud::scene::track_instance(lua, r)?;
                }
                if !parent.is_nil() {
                    let Some(p) = opt_inst(&parent) else {
                        return Err(crate::cmeta::located(format!(
                            "invalid argument #2 to 'new' (Instance expected, got {})",
                            crate::cmeta::type_name(&parent)
                        )));
                    };
                    if security::is_sandboxed(lua) {
                        security::sandbox_check_reparent(lua, r, Some(p))?;
                    }
                    set_parent(lua, r, p)?;
                }
                inst_value(lua, r)
            })?;
        let inst_new_wrap = crate::cmeta::wrap_named(lua, "new", inst_new)?;
        unsafe extern "C-unwind" fn inst_new_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
            use mlua::ffi;
            unsafe {
                let n = ffi::lua_gettop(l);
                if n == 0 {
                    ffi::luaL_where(l, 1);
                    ffi::lua_pushstring(l, c"missing argument #1 to 'new' (string expected)".as_ptr());
                    ffi::lua_concat(l, 2);
                    ffi::lua_error(l);
                }
                let ty1 = ffi::lua_type(l, 1);
                if ty1 != ffi::LUA_TSTRING && ty1 != ffi::LUA_TNUMBER {
                    let got = crate::dtmeta::type_name_at_public(l, 1);
                    let msg = format!("invalid argument #1 to 'new' (string expected, got {got})");
                    ffi::luaL_where(l, 1);
                    ffi::lua_pushlstring(l, msg.as_ptr() as *const std::ffi::c_char, msg.len());
                    drop(msg);
                    ffi::lua_concat(l, 2);
                    ffi::lua_error(l);
                }
                if n >= 2 && ffi::lua_type(l, 2) != ffi::LUA_TNIL && ty1 == ffi::LUA_TSTRING {
                    let is_inst = ffi::lua_type(l, 2) == ffi::LUA_TUSERDATA
                        && (ffi::lua_userdatatag(l, 2) == crate::ltypes::INST_TAG
                            || !ffi::lua_touserdatatagged(l, 2, crate::ltypes::INST_TAG).is_null());
                    if !is_inst {
                        let mut len = 0usize;
                        let p = ffi::lua_tolstring(l, 1, &mut len);
                        let creatable = !p.is_null()
                            && std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len))
                                .ok()
                                .is_some_and(|raw| {
                                    let cls = raw.split('\0').next().unwrap_or(raw);
                                    !security::has_create_restriction(cls) && doc::is_script_creatable(cls)
                                });
                        if creatable {
                            let got = crate::dtmeta::type_name_at_public(l, 2);
                            if got != "Instance" {
                                let msg = format!("invalid argument #2 to 'new' (Instance expected, got {got})");
                                ffi::luaL_where(l, 1);
                                ffi::lua_pushlstring(l, msg.as_ptr() as *const std::ffi::c_char, msg.len());
                                drop(msg);
                                ffi::lua_concat(l, 2);
                                ffi::lua_error(l);
                            }
                        }
                    }
                }
                if n == 1
                    && ty1 == ffi::LUA_TSTRING
                    && !in_simulation()
                    && !security::is_sandboxed_state(l)
                    && Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| w.actor_owner.is_none()).unwrap_or(false)
                {
                    let mut len = 0usize;
                    let p = ffi::lua_tolstring(l, 1, &mut len);
                    if !p.is_null() {
                        if let Ok(raw_cls) = std::str::from_utf8(std::slice::from_raw_parts(p as *const u8, len)) {
                            let class = raw_cls.split('\0').next().unwrap_or(raw_cls);
                            // Direct-mapped cache for creatable class check + pre-interned Ustr,
                            // avoiding security + api HashMap lookups on every Instance.new().
                            const CLS_SLOTS: usize = 64;
                            thread_local! {
                                static CREATABLE_CACHE: [std::cell::Cell<(usize, u8, Option<rbx_dom_weak::Ustr>)>; CLS_SLOTS] =
                                    const { [const { std::cell::Cell::new((0, 0, None)) }; CLS_SLOTS] };
                            }
                            // Luau interns strings, so `p as usize` is stable for live interned strings;
                            // compare against the stored Ustr text to guard against GC address reuse.
                            let key_ptr = if raw_cls.len() == class.len() { p as usize } else { 0 };
                            let cached_u = if key_ptr != 0 {
                                let slot = (key_ptr >> 4) & (CLS_SLOTS - 1);
                                CREATABLE_CACHE.with(|cache| {
                                    let (k, ok, u) = cache[slot].get();
                                    if k == key_ptr {
                                        match (ok, u) {
                                            (1, Some(u)) if u.as_str() == class => Some(Some(u)),
                                            _ => None,
                                        }
                                    } else {
                                        None
                                    }
                                })
                            } else {
                                None
                            };
                            let class_u = match cached_u {
                                Some(opt) => opt,
                                None => {
                                    let ok = !security::has_create_restriction(class)
                                        && doc::is_script_creatable(class);
                                    let u = ok.then(|| ustr(class));
                                    if key_ptr != 0 && ok {
                                        let slot = (key_ptr >> 4) & (CLS_SLOTS - 1);
                                        CREATABLE_CACHE.with(|cache| {
                                            cache[slot].set((key_ptr, 1, u));
                                        });
                                    }
                                    u
                                }
                            };
                            if let Some(class_u) = class_u {
                                let created = Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
                                    if w.authority.server {
                                        return None;
                                    }
                                    let name = doc::default_instance_name(class_u.as_str());
                                    let r = w.dm().dom.insert_leaf(Ref::none(), class_u, name.to_string());
                                    w.structure_changed = true;
                                    Some(r)
                                }).flatten();
                                if let Some(r) = created {
                                    if ffi::lua_mainthread(l) != l {
                                        let lua = Lua::get_or_init_from_ptr(l);
                                        let _ = lua.with_current_state(l, || {
                                            let _ = domains::assets_cloud::scene::track_instance(lua, r);
                                        });
                                    }
                                    let slot = Lua::rs_fast_app_mut::<SLOT_CACHE, Cache, _>(l, |c| {
                                        c.next_slot += 1;
                                        let slot = c.next_slot;
                                        c.slots.insert(r, slot);
                                        c.fresh.push(r);
                                        slot
                                    });
                                    if let Some(slot) = slot {
                                        if ffi::lua_type(l, ffi::lua_upvalueindex(2)) == ffi::LUA_TTABLE
                                            && ffi::lua_checkstack(l, 2) != 0
                                        {
                                            let ud = ffi::lua_newuserdatataggedwithmetatable(
                                                l,
                                                std::mem::size_of::<LInst>(),
                                                crate::ltypes::INST_TAG,
                                            ) as *mut LInst;
                                            ud.write_unaligned(LInst(r, class_u));
                                            ffi::lua_pushvalue(l, -1);
                                            ffi::lua_rawseti(l, ffi::lua_upvalueindex(2), slot as _);
                                            return 1;
                                        }
                                    }
                                    let lua = Lua::get_or_init_from_ptr(l);
                                    if let Ok(v) = inst_value(lua, r) {
                                        let pushed = lua.exec_raw_lua(|raw| {
                                            let cur = raw.state();
                                            if raw.push_value(&v).is_ok() {
                                                if cur != l {
                                                    ffi::lua_xmove(cur, l, 1);
                                                }
                                                true
                                            } else {
                                                false
                                            }
                                        });
                                        if pushed {
                                            return 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                ffi::lua_insert(l, 1);
                ffi::lua_call(l, n, ffi::LUA_MULTRET);
                ffi::lua_gettop(l)
            }
        }
        let weak_uv: Value = lua
            .app_data_ref::<Cache>()
            .and_then(|c| c.weak.clone())
            .map(Value::Table)
            .unwrap_or(Value::Nil);
        let inst_new_fn = unsafe {
            lua.exec_raw::<Function>((inst_new_wrap, weak_uv), |l| {
                mlua::ffi::lua_pushcclosurek(l, inst_new_fast, c"new".as_ptr(), 2, None);
            })?
        };
        inst.set("new", inst_new_fn)?;
        // Instance.fromExisting(x): a new instance of x's class with x's
        // properties (not its children), parentless (Studio: Name and
        // values kept, Parent nil).
        let inst_from_existing = lua.create_function(|lua, v: Value| {
                actor_vm::require_serial(lua)?;
                let src = opt_inst(&v).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
                let class = world(lua)?.d().class_of(src).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
                security::check_create(lua, &class)?;
                if security::is_sandboxed(lua) {
                    security::sandbox_check_create(lua, &class)?;
                }
                if !doc::is_script_creatable(&class) {
                    return Err(rt_err(format!("Unable to create an Instance of type \"{class}\"")));
                }
                let (r, recycled) = {
                    let mut w = world(lua)?;
                    let is_client = w.side == Side::Client;
                    let class_u = ustr(&class);
                    let (name, props) = {
                        let i = w.d().dom.get_by_ref(src).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
                        (i.name.clone(), i.properties.clone())
                    };
                    let reused = if in_simulation() && is_client && w.authority.server {
                        let frame = w.sim.frame;
                        w.stitch
                            .try_recycle(class_u, crate::stitch::Source::Instance(src), frame)
                            .and_then(|(old_ref, _)| {
                                let inst = w.dm().dom.get_by_ref_mut(old_ref)?;
                                inst.name = name.clone();
                                inst.properties = props.clone();
                                w.dm().mark_tree(old_ref);
                                w.structure_changed = true;
                                Some(old_ref)
                            })
                    } else {
                        None
                    };
                    if let Some(old_ref) = reused {
                        (old_ref, true)
                    } else {
                        let b = InstanceBuilder::new(class.as_str()).with_name(name).with_prop_map(props);
                        let r = w.dm().dom.insert(Ref::none(), b);
                        w.structure_changed = true;
                        if is_client && w.authority.server {
                            w.predicted.client_made.insert(r);
                        }
                        if in_simulation() && w.authority.server {
                            let frame = w.sim.frame;
                            w.stitch.record(r, class_u, crate::stitch::Source::Instance(src), frame, is_client);
                        }
                        (r, false)
                    }
                };
                if !recycled {
                    domains::assets_cloud::scene::track_instance(lua, r)?;
                }
                inst_value(lua, r)
            })?;
        inst.set("fromExisting", crate::cmeta::wrap_named(lua, "fromExisting", inst_from_existing)?)?;
        g.set("Instance", inst)?;

        let task = lua.create_table()?;
        let task_spawn = lua.create_function(|lua, args: Variadic<Value>| {
            let mut it = args.into_iter();
            let (th, was_thread) = thread_arg(lua, it.next(), "spawn", 1)?;
            if let Some(st) = sched(lua)?.thread_state(&th) {
                return Err(rt_err(format!(
                    "Cannot call task.spawn on a thread that is already '{st}' in the task library"
                )));
            }
            let rest: Vec<Value> = it.collect();
            if was_thread {
                let status = th.status();
                let is_normal = unsafe {
                    let cur = lua.current_thread().to_pointer() as *mut mlua::ffi::lua_State;
                    let co = th.to_pointer() as *mut mlua::ffi::lua_State;
                    mlua::ffi::lua_costatus(cur, co) == mlua::ffi::LUA_CONOR
                };
                if status != ThreadStatus::Resumable || is_normal {
                    if !rest.is_empty() {
                        return Err(rt_err("cannot spawn non-suspended coroutine with arguments"));
                    }
                    if is_normal || matches!(status, ThreadStatus::Running | ThreadStatus::Error) {
                        report_frames(
                            lua,
                            &mlua::Error::RuntimeError("cannot resume non-suspended coroutine".into()),
                            thread_frames(lua, &th),
                        );
                    }
                    return Ok(th);
                }
            }
            crate::script_profiler::with_entry(
                crate::script_profiler::EntryKind::Spawn,
                || (None, None),
                || resume(lua, &th, rest),
            );
            Ok(th)
        })?;
        let task_spawn_wrap = crate::cmeta::wrap_named(lua, "spawn", task_spawn)?;
        unsafe extern "C-unwind" fn task_spawn_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
            use mlua::ffi;
            unsafe {
                let n = ffi::lua_gettop(l);
                if n >= 1
                    && ffi::lua_type(l, 1) == ffi::LUA_TFUNCTION
                    && !crate::script_profiler::on()
                    && Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| w.actor_owner.is_none()).unwrap_or(false)
                    && !rustudio_core::bench::hitch_on()
                {
                    ffi::luaL_checkstack(l, 3, std::ptr::null());
                    let co = ffi::lua_newthread(l);
                    ffi::luaL_checkstack(co, n + 2, std::ptr::null());
                    for i in 1..=n {
                        ffi::lua_xpush(l, co, i);
                    }
                    let outermost = begin_budget_raw(l);
                    let mut nres: std::ffi::c_int = 0;
                    let st = ffi::lua_resume(co, l, n - 1, &mut nres);
                    if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                        ffi::lua_settop(co, 0);
                    }
                    if outermost {
                        end_budget_raw(l);
                    }
                    if st != ffi::LUA_OK && st != ffi::LUA_YIELD {
                        let lua = Lua::get_or_init_from_ptr(l);
                        let err = lua.exec_raw_lua(|raw| raw.rs_pop_error(co, st));
                        let th_opt = lua.exec_raw_lua(|raw| {
                            let cur = raw.state();
                            if cur == l {
                                raw.rs_stack_value(-1).ok()
                            } else {
                                ffi::lua_xpush(l, cur, -1);
                                let v = raw.rs_stack_value(-1).ok();
                                ffi::lua_pop(cur, 1);
                                v
                            }
                        });
                        if let Some(Value::Thread(th)) = th_opt {
                            report_frames(lua, &err, thread_frames(lua, &th));
                        } else {
                            report(lua, &err);
                        }
                    }
                    return 1;
                }
                if n == 0 || !matches!(ffi::lua_type(l, 1), ffi::LUA_TFUNCTION | ffi::LUA_TTHREAD) {
                    ffi::luaL_where(l, 1);
                    ffi::lua_pushstring(l, c"invalid argument #1 to 'spawn' (function or thread expected)".as_ptr());
                    ffi::lua_concat(l, 2);
                    ffi::lua_error(l);
                }
                ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                ffi::lua_insert(l, 1);
                ffi::lua_call(l, n, ffi::LUA_MULTRET);
                ffi::lua_gettop(l)
            }
        }
        let task_spawn_fn = unsafe {
            lua.exec_raw::<Function>(task_spawn_wrap, |l| {
                mlua::ffi::lua_pushcclosurek(l, task_spawn_fast, c"spawn".as_ptr(), 1, None);
            })?
        };
        task.set("spawn", task_spawn_fn)?;
        let task_defer = lua.create_function(|lua, args: Variadic<Value>| {
            let mut it = args.into_iter();
            let (th, _) = thread_arg(lua, it.next(), "defer", 1)?;
            if let Some(st) = sched(lua)?.thread_state(&th) {
                return Err(rt_err(format!(
                    "Cannot call task.defer on a thread that is already '{st}' in the task library"
                )));
            }
            sched(lua)?.push_deferred(th.clone(), it.collect());
            Ok(th)
        })?;
        let sched_threads = lua.create_table()?;
        lua.set_named_registry_value("rs_sched_threads", sched_threads.clone())?;
        let task_defer_wrap = crate::cmeta::wrap_named(lua, "defer", task_defer)?;
        unsafe extern "C-unwind" fn task_defer_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
            use mlua::ffi;
            unsafe {
                let n = ffi::lua_gettop(l);
                if n == 1
                    && ffi::lua_type(l, 1) == ffi::LUA_TFUNCTION
                    && !crate::script_profiler::on()
                    && Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| w.actor_owner.is_none()).unwrap_or(false)
                {
                    ffi::luaL_checkstack(l, 3, std::ptr::null());
                    let co = ffi::lua_newthread(l);
                    ffi::lua_xpush(l, co, 1);
                    let slot = Lua::rs_fast_app_mut::<SLOT_SCHED, Sched, _>(l, |s| {
                        let slot = s.alloc_slot();
                        s.push_deferred_slot(co, slot);
                        slot
                    });
                    if let Some(slot) = slot {
                        ffi::lua_pushvalue(l, -1);
                        ffi::lua_rawseti(l, ffi::lua_upvalueindex(2), slot as _);
                        return 1;
                    }
                    ffi::lua_pop(l, 1);
                }
                if n == 0 || !matches!(ffi::lua_type(l, 1), ffi::LUA_TFUNCTION | ffi::LUA_TTHREAD) {
                    ffi::luaL_where(l, 1);
                    ffi::lua_pushstring(l, c"invalid argument #1 to 'defer' (function or thread expected)".as_ptr());
                    ffi::lua_concat(l, 2);
                    ffi::lua_error(l);
                }
                ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                ffi::lua_insert(l, 1);
                ffi::lua_call(l, n, ffi::LUA_MULTRET);
                ffi::lua_gettop(l)
            }
        }
        let task_defer_fn = unsafe {
            lua.exec_raw::<Function>((task_defer_wrap, sched_threads.clone()), |l| {
                mlua::ffi::lua_pushcclosurek(l, task_defer_fast, c"defer".as_ptr(), 2, None);
            })?
        };
        task.set("defer", task_defer_fn)?;
        let task_delay = lua.create_function(|lua, args: Variadic<Value>| {
            let mut it = args.into_iter();
            let t_val = it.next().unwrap_or(Value::Nil);
            let t = match &t_val {
                Value::Nil => 0.0,
                Value::Number(n) => *n,
                Value::Integer(n) => *n as f64,
                other => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #1 to 'delay' (number expected, got {})",
                        crate::cmeta::type_name(other)
                    )));
                }
            };
            let (th, _) = thread_arg(lua, it.next(), "delay", 2)?;
            if let Some(st) = sched(lua)?.thread_state(&th) {
                return Err(rt_err(format!(
                    "Cannot call task.delay on a thread that is already '{st}' in the task library"
                )));
            }
            let now = world(lua)?.time;
            sched(lua)?.schedule(now, t, th.clone(), Some(it.collect()), false);
            Ok(th)
        })?;
        let task_delay_wrap = crate::cmeta::wrap_named(lua, "delay", task_delay)?;
        unsafe extern "C-unwind" fn task_delay_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
            use mlua::ffi;
            unsafe {
                let n = ffi::lua_gettop(l);
                if n == 2
                    && ffi::lua_type(l, 1) == ffi::LUA_TNUMBER
                    && ffi::lua_type(l, 2) == ffi::LUA_TFUNCTION
                    && !crate::script_profiler::on()
                    && Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| w.actor_owner.is_none()).unwrap_or(false)
                {
                    let t = ffi::lua_tonumber(l, 1);
                    if let Some(now) = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| w.time) {
                        ffi::luaL_checkstack(l, 3, std::ptr::null());
                        let co = ffi::lua_newthread(l);
                        ffi::lua_xpush(l, co, 2);
                        let slot = Lua::rs_fast_app_mut::<SLOT_SCHED, Sched, _>(l, |s| {
                            let slot = s.alloc_slot();
                            s.schedule_slot(now, t, co, slot, Some(Vec::new()));
                            slot
                        });
                        if let Some(slot) = slot {
                            ffi::lua_pushvalue(l, -1);
                            ffi::lua_rawseti(l, ffi::lua_upvalueindex(2), slot as _);
                            return 1;
                        }
                        ffi::lua_pop(l, 1);
                    }
                }
                if n >= 1 && !matches!(ffi::lua_type(l, 1), ffi::LUA_TNIL | ffi::LUA_TNUMBER) {
                    let got = crate::dtmeta::type_name_at_public(l, 1);
                    let msg = format!("invalid argument #1 to 'delay' (number expected, got {got})");
                    ffi::luaL_where(l, 1);
                    ffi::lua_pushlstring(l, msg.as_ptr() as *const std::ffi::c_char, msg.len());
                    drop(msg);
                    ffi::lua_concat(l, 2);
                    ffi::lua_error(l);
                }
                if n < 2 || !matches!(ffi::lua_type(l, 2), ffi::LUA_TFUNCTION | ffi::LUA_TTHREAD) {
                    ffi::luaL_where(l, 1);
                    ffi::lua_pushstring(l, c"invalid argument #2 to 'delay' (function or thread expected)".as_ptr());
                    ffi::lua_concat(l, 2);
                    ffi::lua_error(l);
                }
                ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                ffi::lua_insert(l, 1);
                ffi::lua_call(l, n, ffi::LUA_MULTRET);
                ffi::lua_gettop(l)
            }
        }
        let task_delay_fn = unsafe {
            lua.exec_raw::<Function>((task_delay_wrap, sched_threads.clone()), |l| {
                mlua::ffi::lua_pushcclosurek(l, task_delay_fast, c"delay".as_ptr(), 2, None);
            })?
        };
        task.set("delay", task_delay_fn)?;
        let close: Function = g.get::<Table>("coroutine")?.get("close")?;
        let task_cancel_inner = lua.create_function(move |lua, th: Thread| {
            if let Some(mut a) = lua.app_data_mut::<actor_vm::Local>() {
                a.retain(|t| t != &th);
            }
            let freed_slot = {
                let mut s = sched(lua)?;
                s.cancel_thread(&th)
            };
            if let Some(slot) = freed_slot {
                clear_sched_slots(lua, &[slot]);
            }
            let mut changed_ref = None;
            if let Ok(mut sigs) = signals(lua) {
                let tptr = th.to_pointer() as usize;
                if let Some(key) = sigs.waiter_threads.remove(&tptr) {
                    if let Some(list) = sigs.waiters.get_mut(&key) {
                        let before = list.len();
                        list.retain(|(_, t)| *t != th);
                        if before != 0 && list.is_empty() {
                            sigs.waiters.remove(&key);
                            changed_ref = Some(key.0);
                        }
                    }
                }
            }
            if let Some(r) = changed_ref {
                prune_listener(lua, r);
            }
            if let Some(mut inv) = lua.app_data_mut::<Invokes>() {
                if !inv.waiting.is_empty() {
                    inv.waiting.retain(|_, t| *t != th);
                }
            }
            let closed_fast = unsafe {
                lua.exec_raw_lua(|raw| {
                    let cur = raw.state();
                    let co = th.state();
                    let st = mlua::ffi::lua_costatus(cur, co);
                    if st == mlua::ffi::LUA_COSUS || st == mlua::ffi::LUA_COFIN || st == mlua::ffi::LUA_COERR {
                        mlua::ffi::lua_resetthread(co);
                        true
                    } else {
                        false
                    }
                })
            };
            if !closed_fast {
                close.call::<MultiValue>(&th)?;
            }
            Ok(())
        })?;
        let task_cancel_wrap = crate::cmeta::wrap_named(lua, "cancel", task_cancel_inner)?;
        unsafe extern "C-unwind" fn task_cancel_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
            use mlua::ffi;
            unsafe {
                let n = ffi::lua_gettop(l);
                if n == 1 && ffi::lua_type(l, 1) == ffi::LUA_TTHREAD {
                    let co = ffi::lua_tothread(l, 1);
                    let tptr = co as usize;
                    let no_waiter = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
                        s.waiter_threads.is_empty() || !s.waiter_threads.contains_key(&tptr)
                    })
                    .unwrap_or(false);
                    let no_invoke = Lua::get_or_init_from_ptr(l)
                        .with_app_data_ref::<Invokes, _>(|inv| inv.waiting.is_empty())
                        .unwrap_or(true);
                    let st = ffi::lua_costatus(l, co);
                    if no_waiter
                        && no_invoke
                        && (st == ffi::LUA_COSUS || st == ffi::LUA_COFIN || st == ffi::LUA_COERR)
                    {
                        if let Some(Some(freed_slot)) =
                            Lua::rs_fast_app_mut::<SLOT_SCHED, Sched, _>(l, |s| s.cancel_thread_ptr(tptr))
                        {
                            if let Some(slot) = freed_slot {
                                ffi::lua_pushnil(l);
                                ffi::lua_rawseti(l, ffi::lua_upvalueindex(2), slot as _);
                            }
                            ffi::lua_resetthread(co);
                            return 0;
                        }
                    }
                }
                ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                ffi::lua_insert(l, 1);
                ffi::lua_call(l, n, ffi::LUA_MULTRET);
                ffi::lua_gettop(l)
            }
        }
        let task_cancel_fn = unsafe {
            lua.exec_raw::<Function>((task_cancel_wrap, sched_threads.clone()), |l| {
                mlua::ffi::lua_pushcclosurek(l, task_cancel_fast, c"cancel".as_ptr(), 2, None);
            })?
        };
        task.set("cancel", task_cancel_fn)?;
        g.set("task", task)?;
        let legacy_trampoline: Function = lua
            .load("return function(target) return function(el, now) return target(el, now) end end")
            .set_name("=rustudio.legacy_spawn")
            .eval()?;
        let make_legacy_thread = move |lua: &Lua, v: Value, tramp: &Function| -> mlua::Result<Thread> {
            let f = match v {
                Value::Function(func) => func,
                other => tramp.call::<Function>(other)?,
            };
            domains::assets_cloud::scene::create_thread(lua, f)
        };
        let tramp1 = legacy_trampoline.clone();
        let legacy_spawn = lua.create_function(move |lua, args: Variadic<Value>| {
            let Some(f) = args.into_iter().next() else {
                return Err(rt_err("Spawn function requires 1 argument"));
            };
            let th = make_legacy_thread(lua, f, &tramp1)?;
            let now = world(lua)?.time;
            sched(lua)?.schedule(now, 0.0, th, None, true);
            Ok(())
        })?;
        g.set("spawn", crate::cmeta::wrap_named(lua, "spawn", legacy_spawn)?)?;
        let tramp2 = legacy_trampoline;
        let legacy_delay = lua.create_function(move |lua, args: Variadic<Value>| {
            let mut it = args.into_iter();
            let Some(t_val) = it.next() else {
                return Err(rt_err("delay function requires 2 arguments"));
            };
            let Some(f) = it.next() else {
                return Err(rt_err("delay function requires 2 arguments"));
            };
            let t = match &t_val {
                Value::Number(n) if n.is_finite() => n.max(0.0),
                Value::Integer(n) => (*n as f64).max(0.0),
                Value::String(s) => s
                    .to_str()
                    .ok()
                    .and_then(|t| t.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                    .map(|n| n.max(0.0))
                    .unwrap_or(0.0),
                _ => 0.0,
            };
            let th = make_legacy_thread(lua, f, &tramp2)?;
            let now = world(lua)?.time;
            sched(lua)?.schedule(now, t, th, None, true);
            Ok(())
        })?;
        g.set("delay", crate::cmeta::wrap_named(lua, "delay", legacy_delay)?)?;
        let rs_copy_invoke = lua.create_function(|lua, args: Variadic<Value>| {
            let mut it = args.into_iter();
            let height = it.next().and_then(|v| num(&v)).unwrap_or(1.0) as usize;
            let mut out = MultiValue::new();
            for v in it {
                out.push_back(table_copy::clone_value(lua, &v, height)?);
            }
            Ok(out)
        })?;
        g.set("__rs_copy_invoke", crate::cmeta::wrap_named(lua, "__rs_copy_invoke", rs_copy_invoke)?)?;
        g.set(
            "__rs_report_callback_error",
            lua.create_function(|lua, (msg, co): (String, Thread)| {
                let mut frames = thread_frames(lua, &co);
                if frames.is_empty() {
                    if let Some((path, line)) = error_origin(&msg) {
                        frames.push((path.to_string(), line, None));
                    }
                }
                let combined = if frames.is_empty() {
                    msg.clone()
                } else {
                    let mut s = format!("{msg}\n    Stack Begin");
                    for (path, line, func) in &frames {
                        match func {
                            Some(f) => s.push_str(&format!("\n    Script '{path}', Line {line} - function {f}")),
                            None => s.push_str(&format!("\n    Script '{path}', Line {line}")),
                        }
                    }
                    s.push_str("\n    Stack End");
                    s
                };
                let target = {
                    let Some(mut w) = lua.app_data_mut::<World>() else { return Ok(()) };
                    w.output.push((Level::Error, combined));
                    w.doc.as_ref().and_then(|d| {
                        let root = d.dom.root_ref();
                        let sc = d.find_child(root, "ScriptContext")?;
                        if !w.listening.contains(&sc) {
                            return None;
                        }
                        let path = match error_origin(&msg) {
                            Some((p, _)) => p,
                            None => frames.first().map(|f| f.0.as_str()).unwrap_or(""),
                        };
                        let mut cur = root;
                        let mut found = !path.is_empty();
                        for name in path.split('.') {
                            let next = d
                                .dom
                                .get_by_ref(cur)
                                .and_then(|parent| {
                                    parent
                                        .children()
                                        .iter()
                                        .copied()
                                        .find(|&c| d.dom.get_by_ref(c).is_some_and(|ch| ch.name == name))
                                })
                                .or_else(|| d.find_child(cur, name));
                            match next {
                                Some(c) => cur = c,
                                None => {
                                    found = false;
                                    break;
                                }
                            }
                        }
                        Some((sc, found.then_some(cur)))
                    })
                };
                if let Some((sc, script)) = target {
                    let trace: String = frames
                        .iter()
                        .map(|(path, line, func)| match func {
                            Some(f) => format!("{path}, line {line} - function {f}\n"),
                            None => format!("{path}, line {line}\n"),
                        })
                        .collect();
                    let args = vec![
                        Value::String(lua.create_string(&msg)?),
                        Value::String(lua.create_string(&trace)?),
                        match script {
                            Some(s) => inst_value(lua, s)?,
                            None => Value::Nil,
                        },
                    ];
                    if let Some(mut w) = lua.app_data_mut::<World>() {
                        w.fire(sc, "Error", args);
                    }
                }
                Ok(())
            })?,
        )?;
        g.set(
            "time",
            lua.create_function(|lua, ()| {
                let w = world(lua)?;
                Ok(if w.mode == RunMode::Edit {
                    0.0
                } else if w.sim.fixed {
                    // Fixed simulation: the simulation frame / 60 in single
                    // precision, inside callbacks and out (Studio 0.749).
                    rustudio_core::fixed_sim::FixedSim::time_of(w.sim.frame)
                } else {
                    w.time
                })
            })?,
        )?;
        g.set(
            "elapsedTime",
            lua.create_function(|lua, ()| Ok(world(lua)?.time))?,
        )?;
        g.set(
            "tick",
            lua.create_function(|lua, ()| {
                // RUSTUDIO_FIXED_DT runs: game time from a fixed epoch; else
                // --fixed-dt's simulated clock or the wall clock (sim_clock).
                if let Some(t) = fixed_epoch_time(lua) {
                    return Ok(t);
                }
                Ok(rustudio_core::sim_clock::epoch_secs())
            })?,
        )?;
        g.set("shared", lua.create_table()?)?;

        let rs_wait = lua.create_function(|lua, (th, t, legacy): (Thread, f64, bool)| {
            if !legacy {
                if let Some(st) = sched(lua)?.thread_state(&th) {
                    return Err(rt_err(format!(
                        "Cannot call task.wait on a thread that is already '{st}' in the task library"
                    )));
                }
            }
            let now = world(lua)?.time;
            sched(lua)?.schedule(now, t, th, None, legacy);
            Ok(())
        })?;
        let rs_wait = crate::cmeta::wrap(lua, rs_wait, false)?;
        // A WaitForChild still waiting (the prelude's): its once-a-frame
        // check, a timer the scheduler runs natively (`child_wait_tick`) the
        // way the Lua ticker's `task.wait()` was run. Returns its id, for
        // rs_child_wait_done when the wait ends.
        let rs_child_wait = lua.create_function(
            |lua, (inst, key, th, start, timeout, warn_after, conn): (LInst, String, Thread, f64, Value, f64, Value)| {
                let timeout = match timeout {
                    Value::Nil | Value::Boolean(false) => ChildWaitTimeout::None,
                    Value::Number(n) => ChildWaitTimeout::After(n),
                    Value::Integer(n) => ChildWaitTimeout::After(n as f64),
                    _ => ChildWaitTimeout::Invalid,
                };
                let now = world(lua)?.time;
                let mut s = sched(lua)?;
                s.next_child_wait += 1;
                let id = s.next_child_wait;
                s.child_waits.insert(id);
                let cw = ChildWait { id, parent: inst.0, key, start, timeout, warn_after, warned: false, conn };
                s.schedule_child_wait(now, th, Box::new(cw));
                Ok(id)
            },
        )?;
        let rs_child_wait_done = lua.create_function(|lua, id: u64| {
            sched(lua)?.child_waits.remove(&id);
            Ok(())
        })?;
        let rs_wait_signal =
            lua.create_function(|lua, (inst, name, th): (LInst, String, Thread)| {
                if security::is_sandboxed(lua) {
                    security::sandbox_check_event(lua, inst.0, &name, "wait")?;
                }
                let uname = sig_key_name(lua, &name);
                let (id, item_changed, touch, pending) = {
                    let mut s = signals(lua)?;
                    s.next_id += 1;
                    let id = s.next_id;
                    let item_changed = uname == rustudio_core::ukey!("ItemChanged");
                    let touch = crate::runtime::TOUCH_EVENTS.contains(&name.as_str());
                    let key = (inst.0, uname);
                    s.note_name(inst.0, uname);
                    s.waiter_threads.insert(th.to_pointer() as usize, key);
                    s.waiters.entry(key).or_default().push((id, th));
                    let pending = if is_remote_event_signal(&name) {
                        let item = s.remote_queue.get_mut(&key).and_then(VecDeque::pop_front);
                        if s.remote_queue.get(&key).is_some_and(VecDeque::is_empty) {
                            s.remote_queue.remove(&key);
                            s.remote_queue_warned.remove(&key);
                        }
                        item
                    } else {
                        None
                    };
                    (id, item_changed, touch, pending)
                };
                let mut w = world(lua)?;
                w.item_changed |= item_changed;
                w.conn_seq = id;
                if touch {
                    w.note_touch_interest(inst.0, "Touched");
                }
                w.note_listener(inst.0, false);
                w.note_actor_listener(inst.0, &name, id);
                if let Some(vals) = pending {
                    w.events.push((inst.0, uname, vals, id, 0));
                }
                Ok(())
            })?;
        let rs_output = lua.create_function(
            |lua, (kind, msg_raw, src, line): (String, mlua::LuaString, Option<String>, Option<i64>)| {
                let msg = lua_text(&msg_raw);
                if kind == "syntax_error" {
                    let first = msg.lines().next().unwrap_or(&msg);
                    let clean = first.strip_prefix("syntax error: ").unwrap_or(first).to_string();
                    if let Some(mut w) = lua.app_data_mut::<World>() {
                        w.output.push((Level::Error, clean));
                    }
                    return Ok(());
                }
                if kind == "module_error" {
                    let tb = src.unwrap_or_default();
                    let mut frames = Vec::new();
                    for raw in tb.lines() {
                        let t = raw.trim();
                        if t.starts_with("rustudio.") {
                            break;
                        }
                        if let Some(f) = parse_frame(t) {
                            frames.push(f);
                        }
                    }
                    report_frames(lua, &mlua::Error::RuntimeError(msg), frames);
                    return Ok(());
                }
                if kind == "warn_stack" {
                    let tb = src.unwrap_or_default();
                    let frames: Vec<_> = tb.lines().filter_map(parse_frame).collect();
                    let mut w = world(lua)?;
                    let loc = frames
                        .first()
                        .map(|(p, l, _)| format!("{p}:{l}"))
                        .unwrap_or_default();
                    let line = if loc.is_empty() { msg } else { format!("{msg}  —  {loc}") };
                    w.output.push((Level::Warn, line));
                    if !frames.is_empty() {
                        let mark = STACK_MARK;
                        w.output.push((Level::Info, format!("{mark}Stack Begin")));
                        for (path, ln, func) in &frames {
                            let text = match func {
                                Some(f) => format!("Script '{path}', Line {ln} - function {f}"),
                                None => format!("Script '{path}', Line {ln}"),
                            };
                            w.output.push((Level::Info, format!("{mark}{text}  —  {path}:{ln}")));
                        }
                        w.output.push((Level::Info, format!("{mark}Stack End")));
                    }
                    return Ok(());
                }
                let src = src.unwrap_or_default();
                let src = src.trim_start_matches(['=', '@']);
                let loc = match line {
                    Some(l) if l > 0 => format!("{src}:{l}"),
                    _ => src.to_string(),
                };
                let level = match kind.as_str() {
                    "warn" => Level::Warn,
                    "error" => Level::Error,
                    _ => Level::Info,
                };
                let line = if loc.is_empty() { msg } else { format!("{msg}  —  {loc}") };
                world(lua)?.output.push((level, line));
                Ok(())
            },
        )?;
        let rs_connect = lua.create_function(
            |lua, (inst, name, f, once, dead, parallel): (LInst, String, Function, bool, Option<bool>, Option<bool>)| {
                if security::is_sandboxed(lua) {
                    security::sandbox_check_event(lua, inst.0, &name, "connect")?;
                }
                let dead = dead.unwrap_or(false);
                let uname = sig_key_name(lua, &name);
                let (id, pending) = {
                    let mut s = signals(lua)?;
                    s.next_id += 1;
                    let id = s.next_id;
                    let key = (inst.0, uname);
                    let arc = s.conns.entry(key).or_default();
                    let list = std::sync::Arc::make_mut(arc);
                    let first = list.is_empty();
                    let is_eng = security::is_engine_function(&f);
                    let f_script = if is_eng { None } else { script_of_function(&f) };
                    let owner = if is_eng {
                        None
                    } else {
                        security::current_script(lua).or(f_script)
                    };
                    let env = if is_eng {
                        None
                    } else {
                        crate::globals_parity::current_thread_env(lua).filter(|e| {
                            f.environment().as_ref().is_none_or(|fe| fe != e)
                        })
                    };
                    list.push(Conn { id, func: f, f_script, owner, once, ident: security::current(lua), env, parallel: parallel == Some(true) });
                    s.note_connection(&key, owner);
                    if first {
                        s.note_name(inst.0, uname);
                    }
                    let pending: Vec<Vec<Value>> = if !dead && is_remote_event_signal(&name) {
                        if once {
                            let item = s.remote_queue.get_mut(&key).and_then(VecDeque::pop_front);
                            if s.remote_queue.get(&key).is_some_and(VecDeque::is_empty) {
                                s.remote_queue.remove(&key);
                                s.remote_queue_warned.remove(&key);
                            }
                            item.into_iter().collect()
                        } else {
                            s.remote_queue_warned.remove(&key);
                            s.remote_queue
                                .remove(&key)
                                .map(|q| q.into_iter().collect())
                                .unwrap_or_default()
                        }
                    } else {
                        Vec::new()
                    };
                    (id, pending)
                };
                if let Some(mut w) = lua.app_data_mut::<World>() {
                    w.conn_seq = id;
                    w.item_changed |= uname == rustudio_core::ukey!("ItemChanged");
                    if once {
                        w.has_once.insert((inst.0, uname));
                    }
                    w.note_touch_interest(inst.0, &name);
                    w.note_listener(inst.0, true);
                    w.note_actor_listener(inst.0, &name, id);
                    for vals in pending {
                        w.events.push((inst.0, uname, vals, id, 0));
                    }
                }
                Ok(LConn {
                    key: (inst.0, uname),
                    id,
                })
            },
        )?;
        let rs_load_module = lua.create_function(|lua, (m, vm): (LInst, Option<Table>)| {
            compile_script(lua, m.0, vm.as_ref())
        })?;
        let rs_index = lua.create_function(|lua, (this, key, atom): (LInst, mlua::LuaString, Option<i32>)| {
            let key = key.to_str()?;
            let key: &str = &key;
            crate::lua_bridge::site(lua, "index", key);
            rustudio_core::bench::api_timed("index", key, || {
                let res = if this.1.is_empty() {
                    check_instance_access(lua, this.0).and_then(|()| index_entry(lua, this.0, key, atom.unwrap_or(-1)))
                } else {
                    index_entry(lua, this.0, key, atom.unwrap_or(-1))
                };
                checked1(lua, res)
            })
            .inspect(|_| signal_timing::flush_immediate(lua))
        })?;
        let rs_newindex =
            lua.create_function(|lua, (this, key, value, atom): (LInst, mlua::LuaString, Value, Option<i32>)| {
                let key = key.to_str()?;
                let key: &str = &key;
                crate::lua_bridge::site(lua, "newindex", key);
                rustudio_core::bench::api_timed("newindex", key, || {
                    let res = if this.1.is_empty() {
                        check_instance_access(lua, this.0)
                            .and_then(|()| newindex_entry(lua, this.0, key, value, atom.unwrap_or(-1)))
                    } else {
                        newindex_entry(lua, this.0, key, value, atom.unwrap_or(-1))
                    };
                    checked1(lua, res.map(|_| Value::Nil))
                })
                .inspect(|_| signal_timing::flush_immediate(lua))
            })?;
        lua.set_named_registry_value("rustudio_shared", self.shared.clone())?;
        let (rs_index_raw, rs_newindex_raw) = (rs_index.clone(), rs_newindex.clone());
        security::install_globals(lua)?;
        let rs_module_thread = lua.create_function(|lua, (m, f): (LInst, Function)| {
            let ident = security::current(lua);
            let th = domains::assets_cloud::scene::create_thread(lua, f)?;
            security::set(&th, ident);
            security::set_module_script(lua, &th, m.0);
            crate::globals_parity::forget_memory_category(th.state() as usize);
            Ok(th)
        })?;
        let rs_push_ctx = lua.create_function(|lua, (ident, owner): (u8, u32)| {
            Ok(security::set_current_ctx(lua, ident, owner))
        })?;
        let rs_restore_ctx = lua.create_function(|lua, (ident, owner): (u8, u32)| {
            security::restore_current_ctx(lua, ident, owner);
            Ok(())
        })?;
        let rs_cast_str = lua.create_function(|lua, v: Value| {
            string_param(lua, &v, 1, false, 2)
        })?;
        let rs_resolve_alias = lua.create_function(|lua, (ctx, alias, full_path): (LInst, String, String)| {
            match resolve_require_alias(lua, ctx.0, &alias, &full_path) {
                Ok(r) => Ok((true, inst_value(lua, r)?)),
                Err(msg) => Ok((false, Value::String(lua.create_string(&msg)?))),
            }
        })?;
        lua.globals().set("__rs_resolve_alias", rs_resolve_alias)?;
        let (inst_index, inst_newindex, wrap): (Function, Function, Function) =
            lua.load(PRELUDE).set_name("=rustudio.prelude").call((
                rs_wait,
                rs_wait_signal,
                rs_output,
                rs_connect.clone(),
                rs_load_module,
                rs_index,
                rs_newindex,
                rs_module_thread,
                rs_push_ctx,
                rs_restore_ctx,
                rs_child_wait,
                rs_child_wait_done,
                rs_cast_str,
            ))?;
        // Roblox's are C functions, and Adonis checks (crates/rustudio-engine/src/cmeta.rs); the
        // prelude's Lua shims stay for anything that calls them directly.
        let _ = (inst_index, inst_newindex);
        let _ = wrap;
        // Pure-C yieldable `task.wait(t?)`: skips Lua wrapper, coroutine.running(),
        // cmeta::wrap, and mlua::Thread allocation; falls back to Lua `task.wait` on error.
        {
            let task_tbl: Table = g.get("task")?;
            let lua_task_wait: Function = task_tbl.get("wait")?;
            let sched_tbl: Table = lua.named_registry_value("rs_sched_threads")?;
            unsafe extern "C-unwind" fn task_wait_fast(l: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
                use mlua::ffi;
                unsafe {
                    let n = ffi::lua_gettop(l);
                    let t_opt = if n == 0 || ffi::lua_type(l, 1) == ffi::LUA_TNIL {
                        Some(0.0)
                    } else if ffi::lua_type(l, 1) == ffi::LUA_TNUMBER {
                        Some(ffi::lua_tonumber(l, 1))
                    } else {
                        if ffi::lua_isyieldable(l) != 0 {
                            let got = crate::dtmeta::type_name_at_public(l, 1);
                            let msg = format!("invalid argument #1 to 'wait' (number expected, got {got})");
                            ffi::luaL_where(l, 1);
                            ffi::lua_pushlstring(l, msg.as_ptr() as *const std::ffi::c_char, msg.len());
                            drop(msg);
                            ffi::lua_concat(l, 2);
                            ffi::lua_error(l);
                        }
                        None
                    };
                    if let Some(t) = t_opt {
                        if ffi::lua_isyieldable(l) != 0 && !crate::script_profiler::on() {
                            let lua = Lua::get_or_init_from_ptr(l);
                            let tptr = l as usize;
                            let already = lua
                                .with_app_data_ref::<Sched, _>(|s| {
                                    !s.thread_states.is_empty() && s.thread_states.contains_key(&tptr)
                                })
                                .unwrap_or(true);
                            if !already {
                                if let Some(now) = lua.with_app_data_ref::<World, _>(|w| w.time) {
                                    let slot = lua.with_app_data_mut::<Sched, _>(|s| {
                                        let slot = s.alloc_slot();
                                        s.schedule_slot(now, t, l, slot, None);
                                        slot
                                    });
                                    if let Some(slot) = slot {
                                        ffi::luaL_checkstack(l, 2, std::ptr::null());
                                        ffi::lua_pushthread(l);
                                        ffi::lua_rawseti(l, ffi::lua_upvalueindex(2), slot as _);
                                        ffi::lua_settop(l, 0);
                                        lua.with_app_data_mut::<ProfileDepth, _>(|p| {
                                            if !p.0.is_empty() {
                                                p.0.remove(&tptr);
                                            }
                                        });
                                        return ffi::lua_yield(l, 0);
                                    }
                                }
                            }
                        }
                    }
                    ffi::lua_pushvalue(l, ffi::lua_upvalueindex(1));
                    ffi::lua_insert(l, 1);
                    ffi::lua_pcallyieldable(l, n, ffi::LUA_MULTRET, 0)
                }
            }
            unsafe extern "C-unwind" fn task_wait_cont(
                l: *mut mlua::ffi::lua_State,
                status: std::ffi::c_int,
            ) -> std::ffi::c_int {
                unsafe {
                    if status != mlua::ffi::LUA_OK {
                        mlua::ffi::lua_error(l);
                    }
                    mlua::ffi::lua_gettop(l)
                }
            }
            let fast_wait = unsafe {
                lua.exec_raw::<Function>((lua_task_wait, sched_tbl), |l| {
                    mlua::ffi::lua_pushcclosurek(
                        l,
                        task_wait_fast,
                        c"wait".as_ptr(),
                        2,
                        Some(task_wait_cont),
                    );
                })?
            };
            task_tbl.raw_set("wait", fast_wait)?;
        }
        use crate::cmeta::INSTANCE;

// ------------------------------------------ require-by-string .config aliases

#[derive(Default)]
struct AliasConfigCache {
    by_source: HashMap<String, Option<std::rc::Rc<std::collections::BTreeMap<String, String>>>>,
}

const CONFIG_LINT_RULES: &[&str] = &[
    "*", "UnknownGlobal", "DeprecatedGlobal", "GlobalUsedAsLocal", "LocalShadow",
    "SameLineStatement", "MultiLineStatement", "LocalUnused", "FunctionUnused",
    "ImportUnused", "BuiltinGlobalWrite", "PlaceholderRead", "UnreachableCode",
    "UnknownType", "ForRange", "UnbalancedAssignment", "ImplicitReturn",
    "DuplicateLocal", "FormatString", "TableLiteral", "UninitializedLocal",
    "DuplicateFunction", "DeprecatedApi", "TableOperations", "DuplicateCondition",
    "MisleadingAndOr", "CommentDirective", "IntegerParsing", "ComparisonPrecedence",
    "RedundantNativeAttribute",
];

fn alias_c_str(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
}

fn alias_valid_name(name: &[u8]) -> bool {
    if name == b"@" {
        return true;
    }
    if name.is_empty() || name == b"." || name == b".." {
        return false;
    }
    let rest = name.strip_prefix(b"@").unwrap_or(name);
    rest.iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn alias_convertible(v: &Value, depth: usize) -> bool {
    match v {
        Value::Nil | Value::Boolean(_) | Value::Integer(_) | Value::Number(_) | Value::String(_) => true,
        Value::Table(t) if depth < 100 => t.pairs::<Value, Value>().all(|p| match p {
            Ok((k, v)) => {
                matches!(k, Value::String(_) | Value::Integer(_) | Value::Number(_))
                    && alias_convertible(&v, depth + 1)
            }
            Err(_) => false,
        }),
        _ => false,
    }
}

fn alias_parse_table(v: Value) -> Option<std::collections::BTreeMap<String, String>> {
    let Value::Table(root) = v else { return None };
    for pair in root.pairs::<Value, Value>() {
        let (k, val) = pair.ok()?;
        if !matches!(k, Value::String(_) | Value::Integer(_) | Value::Number(_)) || !alias_convertible(&val, 0) {
            return None;
        }
    }
    let Value::Table(luau) = root.raw_get::<Value>("luau").ok()? else {
        return None;
    };
    let mut names = std::collections::BTreeMap::new();
    for pair in luau.pairs::<Value, Value>() {
        let (k, val) = pair.ok()?;
        let Value::String(k) = k else { return None };
        match &*k.as_bytes() {
            b"aliases" => {
                let Value::Table(at) = val else { return None };
                let mut entries: Vec<(Vec<u8>, String)> = Vec::new();
                for ap in at.pairs::<Value, Value>() {
                    let (Value::String(nm), Value::String(path)) = ap.ok()? else {
                        return None;
                    };
                    let nm = alias_c_str(&nm.as_bytes()).to_vec();
                    if !alias_valid_name(&nm) {
                        return None;
                    }
                    entries.push((
                        nm,
                        String::from_utf8_lossy(alias_c_str(&path.as_bytes())).into_owned(),
                    ));
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (nm, path) in entries {
                    names
                        .entry(String::from_utf8_lossy(&nm).to_ascii_lowercase())
                        .or_insert(path);
                }
            }
            b"languagemode" => match &val {
                Value::String(m) if matches!(&*m.as_bytes(), b"strict" | b"nonstrict" | b"nocheck") => {}
                _ => return None,
            },
            b"lint" => {
                let Value::Table(lt) = val else { return None };
                for lp in lt.pairs::<Value, Value>() {
                    let (Value::String(rule), Value::Boolean(_)) = lp.ok()? else {
                        return None;
                    };
                    if !CONFIG_LINT_RULES.iter().any(|k| k.as_bytes() == &*rule.as_bytes()) {
                        return None;
                    }
                }
            }
            b"globals" => {
                let Value::Table(gt) = val else { return None };
                let len = gt.raw_len();
                let mut count = 0usize;
                for gp in gt.pairs::<Value, Value>() {
                    let (Value::Integer(idx), Value::String(_)) = gp.ok()? else {
                        return None;
                    };
                    if idx < 1 || idx as usize > len {
                        return None;
                    }
                    count += 1;
                }
                if count != len {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(names)
}

fn alias_config_env(lua: &Lua) -> mlua::Result<Table> {
    const GLOBALS: &[&str] = &[
        "_VERSION", "assert", "bit32", "buffer", "coroutine", "error", "gcinfo",
        "getfenv", "getmetatable", "ipairs", "math", "newproxy", "next", "pairs",
        "pcall", "rawequal", "rawget", "rawlen", "rawset", "select", "setfenv",
        "setmetatable", "string", "table", "tonumber", "tostring", "type",
        "unpack", "utf8", "vector", "xpcall",
    ];
    let g = lua.globals();
    let env = lua.create_table()?;
    for name in GLOBALS {
        env.raw_set(*name, g.raw_get::<Value>(*name)?)?;
    }
    for (lib, names) in [
        ("os", &["clock", "date", "difftime", "time"][..]),
        ("debug", &["info", "traceback"][..]),
    ] {
        let kept = lua.create_table()?;
        if let Value::Table(full) = g.raw_get::<Value>(lib)? {
            for n in names {
                kept.raw_set(*n, full.raw_get::<Value>(*n)?)?;
            }
        }
        env.raw_set(lib, kept)?;
    }
    env.raw_set("print", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
    let game_typeof = g.raw_get::<Function>("typeof")?;
    let cfg_typeof = lua.create_function(move |lua, v: Value| match v {
        Value::Vector(_) => Ok(Value::String(lua.create_string("vector")?)),
        other => game_typeof.call::<Value>(other),
    })?;
    env.raw_set("typeof", cfg_typeof)?;
    env.raw_set("_G", env.clone())?;
    env.set_readonly(true);
    Ok(env)
}

fn eval_alias_config(lua: &Lua, source: &str) -> Option<std::rc::Rc<std::collections::BTreeMap<String, String>>> {
    if lua.app_data_ref::<AliasConfigCache>().is_none() {
        lua.set_app_data(AliasConfigCache::default());
    }
    if let Some(hit) = lua
        .app_data_ref::<AliasConfigCache>()
        .and_then(|c| c.by_source.get(source).cloned())
    {
        return hit;
    }
    let parsed = (|| -> Option<std::rc::Rc<std::collections::BTreeMap<String, String>>> {
        let env = alias_config_env(lua).ok()?;
        let bytecode = mlua::chunk::Compiler::new().compile(source).ok()?;
        let chunk = lua
            .load(&bytecode[..])
            .set_mode(mlua::chunk::ChunkMode::Binary)
            .set_name("config")
            .set_environment(env)
            .into_function()
            .ok()?;
        let th = lua.create_thread(chunk).ok()?;
        let mut ret = th.resume::<MultiValue>(()).ok()?;
        if th.status() != ThreadStatus::Finished || ret.len() != 1 {
            return None;
        }
        alias_parse_table(ret.pop_front()?).map(std::rc::Rc::new)
    })();
    if let Some(mut c) = lua.app_data_mut::<AliasConfigCache>() {
        c.by_source.insert(source.to_string(), parsed.clone());
    }
    parsed
}

fn alias_config_of(lua: &Lua, dir: Ref) -> Option<(Ref, String)> {
    let w = world(lua).ok()?;
    let d = w.d();
    let child = d
        .dom
        .get_by_ref(dir)?
        .children()
        .iter()
        .copied()
        .find(|&c| d.dom.get_by_ref(c).is_some_and(|i| i.name == ".config"))?;
    let inst = d.dom.get_by_ref(child)?;
    if inst.class != "ModuleScript" {
        return None;
    }
    let src = match d.prop(child, "Source") {
        Some(Variant::String(s)) => s,
        _ => String::new(),
    };
    Some((child, src))
}

fn alias_walk(lua: &Lua, start: Ref, rel: &str, full_path: &str) -> Result<Ref, String> {
    let fail = |why: String| format!("error requiring \"{full_path}\": {why}");
    let mut node = start;
    let rest = if let Some(r) = rel.strip_prefix("./") {
        r
    } else if let Some(r) = rel.strip_prefix("../") {
        let w = world(lua).map_err(|_| fail("could not get parent of requiring context".into()))?;
        let p = w.d().dom.get_by_ref(node).map(|i| i.parent()).unwrap_or(Ref::none());
        if p.is_none() {
            return Err(fail("could not get parent of component \"..\"".into()));
        }
        node = p;
        r
    } else {
        rel
    };
    let w = world(lua).map_err(|_| fail("could not get requiring context".into()))?;
    let d = w.d();
    for comp in rest.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            let p = d.dom.get_by_ref(node).map(|i| i.parent()).unwrap_or(Ref::none());
            if p.is_none() {
                return Err(fail("could not get parent of component \"..\"".into()));
            }
            node = p;
        } else {
            // As the direct path's FindFirstChild: no hidden core service for game scripts.
            let hide_core = d.dom.root_ref() == node && security::hides_core_services(lua);
            let c = d.dom.get_by_ref(node).and_then(|i| {
                i.children().iter().copied().find(|&ch| {
                    d.dom.get_by_ref(ch).is_some_and(|ci| {
                        ci.name == comp && !(hide_core && security::is_hidden_service_class(&ci.class))
                    })
                })
            });
            let Some(c) = c else {
                return Err(fail(format!("could not resolve child component \"{comp}\"")));
            };
            node = c;
        }
    }
    Ok(node)
}

fn alias_find(lua: &Lua, start_dir: Ref, lower_name: &str) -> (Option<(String, Ref)>, bool) {
    let mut any_config = false;
    let mut dir = start_dir;
    while dir.is_some() {
        if let Some((cfg, src)) = alias_config_of(lua, dir) {
            any_config = true;
            if let Some(val) = eval_alias_config(lua, &src).and_then(|t| t.get(lower_name).cloned()) {
                return (Some((val, cfg)), any_config);
            }
        }
        dir = world(lua)
            .ok()
            .and_then(|w| w.d().dom.get_by_ref(dir).map(|i| i.parent()))
            .unwrap_or(Ref::none());
    }
    (None, any_config)
}

fn alias_resolve_value(
    lua: &Lua,
    value: &str,
    config: Ref,
    current: &str,
    full_path: &str,
) -> Result<Ref, String> {
    let fail = |why: String| format!("error requiring \"{full_path}\": {why}");
    let dir = world(lua)
        .ok()
        .and_then(|w| w.d().dom.get_by_ref(config).map(|i| i.parent()))
        .unwrap_or(Ref::none());
    if value.starts_with("./") || value.starts_with("../") {
        if dir.is_none() {
            return Err(fail("could not get parent of requiring context".into()));
        }
        return alias_walk(lua, dir, value, full_path);
    }
    let Some(alias) = value.strip_prefix('@') else {
        return Err(fail(format!("could not jump to alias \"{value}\"")));
    };
    let (name, rest) = match alias.find('/') {
        Some(at) => (&alias[..at], &alias[at + 1..]),
        None => (alias, ""),
    };
    match name {
        "game" => {
            let root = world(lua).map_err(|_| fail("could not get requiring context".into()))?.d().dom.root_ref();
            alias_walk(lua, root, rest, full_path)
        }
        "rbx" | "roblox" | "std" => Err(fail(format!("@{name} is not a valid alias (ambiguous)"))),
        _ if name == current => Err(fail(format!("detected alias cycle (@{current} -> @{current})"))),
        _ => {
            let parent_dir = world(lua)
                .ok()
                .and_then(|w| w.d().dom.get_by_ref(dir).map(|i| i.parent()))
                .unwrap_or(Ref::none());
            let (found, any_cfg) = alias_find(lua, parent_dir, name);
            match found {
                Some((v, cfg)) => {
                    let start = alias_resolve_value(lua, &v, cfg, name, full_path)?;
                    alias_walk(lua, start, rest, full_path)
                }
                None => Err(fail(if any_cfg {
                    format!("could not resolve alias \"{name}\"")
                } else {
                    format!("@{name} is not a valid alias")
                })),
            }
        }
    }
}

fn resolve_require_alias(lua: &Lua, ctx: Ref, raw_alias: &str, full_path: &str) -> Result<Ref, String> {
    let fail = |why: String| format!("error requiring \"{full_path}\": {why}");
    let lower = raw_alias.to_ascii_lowercase();
    if matches!(lower.as_str(), "rbx" | "roblox" | "std") {
        if lower == "rbx" {
            if let Ok(w) = world(lua) {
                let d = w.d();
                if let Some(pl) = d.find_child(d.dom.root_ref(), "PlatformLibraries") {
                    if let Some(rbx) = d.find_child(pl, "rbx") {
                        return Ok(rbx);
                    }
                }
            }
        }
        return Err(fail(format!("@{lower} is not a valid alias (ambiguous)")));
    }
    let start_dir = world(lua)
        .ok()
        .and_then(|w| w.d().dom.get_by_ref(ctx).map(|i| i.parent()))
        .unwrap_or(Ref::none());
    let (found, any_cfg) = alias_find(lua, start_dir, &lower);
    match found {
        Some((val, cfg)) => alias_resolve_value(lua, &val, cfg, &lower, full_path),
        None => Err(fail(if any_cfg {
            format!("could not resolve alias \"{lower}\"")
        } else {
            format!("@{lower} is not a valid alias")
        })),
    }
}
        lua.set_named_registry_value(
            "rs_inst_index",
            crate::cmeta::wrap_meta_atom(lua, rs_index_raw, true, &INSTANCE, None)?,
        )?;
        lua.set_named_registry_value("rs_inst_newindex", crate::cmeta::wrap_meta_atom(lua, rs_newindex_raw, true, &crate::cmeta::INSTANCE_NEWINDEX, None)?)?;
        let rs_namecall = lua.create_function(|lua, mut args: MultiValue| {
            // The method name: a C string from lua_namecallatom, read now
            // (cmeta::namecall_fn), before anything else can run.
            let name = match args.pop_front() {
                Some(Value::LightUserData(p)) if !p.0.is_null() => {
                    unsafe { std::ffi::CStr::from_ptr(p.0 as *const std::ffi::c_char) }
                }
                _ => return checked(lua, Err(rt_err("attempt to call a nil value"))),
            };
            let atom = match args.pop_front() {
                Some(Value::Integer(a)) => a as i32,
                _ => -1,
            };
            let name = name.to_str().unwrap_or("");
            namecall(lua, name, atom, args)
        })?;
        lua.set_named_registry_value("rs_inst_namecall", crate::cmeta::namecall(lua, rs_namecall)?)?;
        lua.set_named_registry_value("rs_lua_methods", lua.globals().get::<Table>("__rs_lua_methods")?)?;
        lock_bridge(lua)?;
        // Studio's fast member reads (runtime_routes.rs), once the bridge
        // objects exist. (Not in an Actor's VM: every member access there is
        // checked against its phase, actor_vm::check_read / check_method.)
        if !actor {
            if let Some((fast, data)) = routes::fast_index_fn(lua) {
                let f: Function = lua.named_registry_value("rs_inst_index")?;
                crate::cmeta::set_fast(lua, &f, fast, data)?;
            }
            if let Some((fast, data)) = routes::fast_newindex_fn(lua) {
                let f: Function = lua.named_registry_value("rs_inst_newindex")?;
                crate::cmeta::set_fast(lua, &f, fast, data)?;
            }
            if let Some((fast, data)) = routes::fast_namecall_fn(lua) {
                let f: Function = lua.named_registry_value("rs_inst_namecall")?;
                crate::cmeta::set_fast_call(lua, &f, fast, data)?;
            }
        }

        // Engine services written in Lua (TweenService, Debris, DataStores…).
        let rs_create = lua.create_function(|lua, class: String| {
            let r = ext::create_any(lua, &class)?;
            inst_value(lua, r)
        })?;
        let rs_fire = lua.create_function(|lua, args: MultiValue| {
            let mut it = args.into_iter();
            let target = it
                .next()
                .and_then(|v| opt_inst(&v))
                .ok_or_else(|| rt_err("__rs_fire: Instance expected"))?;
            let name = match it.next() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => return Err(rt_err("__rs_fire: event name expected")),
            };
            world(lua)?.fire(target, &name, it.collect());
            signal_timing::flush_immediate(lua);
            Ok(())
        })?;
        // A KeyframeSequence's poses and keyframes as library.luau's
        // parse_sequence reads them, straight from the tree: walking 84k
        // poses through the API took Place B's first spawn 1.4 s. Returns
        // (joints: name → {t, cf, style, dir} in tree order, frames:
        // {t, name, markers = {{name, value}}}, length); the caller sorts.
        g.set(
            "__rs_kfs_parts",
            lua.create_function(|lua, kfs: LInst| {
                let enum_name = |v: Option<Variant>, e: &str, dflt: &str| match v {
                    Some(Variant::Enum(x)) => LEnumItem::from_value(e, x.to_u32())
                        .map(|i| i.name)
                        .unwrap_or_else(|| dflt.to_string()),
                    _ => dflt.to_string(),
                };
                let num = |v: Option<Variant>, dflt: f64| match v {
                    Some(Variant::Float32(f)) => f as f64,
                    Some(Variant::Float64(f)) => f,
                    Some(Variant::Int32(i)) => i as f64,
                    _ => dflt,
                };
                struct PoseRow {
                    parent: String,
                    name: String,
                    t: f64,
                    cf: Variant,
                    style: String,
                    dir: String,
                }
                let (poses, keyframes) = {
                    let w = world(lua)?;
                    let d = w.d();
                    let mut poses: Vec<PoseRow> = Vec::new();
                    // (time, name, markers)
                    let mut keyframes: Vec<(f64, String, Vec<(String, String)>)> = Vec::new();
                    fn walk(
                        d: &Document,
                        parent: Ref,
                        parent_name: &str,
                        t: f64,
                        out: &mut Vec<PoseRow>,
                        row: &dyn Fn(&Document, Ref, &str, f64) -> Option<PoseRow>,
                    ) {
                        let Some(i) = d.dom.get_by_ref(parent) else { return };
                        for c in i.children() {
                            let Some(ci) = d.dom.get_by_ref(*c) else { continue };
                            if !doc::is_a(&ci.class, "Pose") {
                                continue;
                            }
                            if let Some(r) = row(d, *c, parent_name, t) {
                                out.push(r);
                            }
                            walk(d, *c, &ci.name, t, out, row);
                        }
                    }
                    let row = |d: &Document, p: Ref, parent: &str, t: f64| -> Option<PoseRow> {
                        if num(d.prop(p, "Weight"), 1.0) <= 0.0 {
                            return None;
                        }
                        Some(PoseRow {
                            parent: parent.into(),
                            name: d.dom.get_by_ref(p)?.name.clone(),
                            t,
                            cf: d
                                .prop(p, "CFrame")
                                .unwrap_or(Variant::CFrame(rbx_dom_weak::types::CFrame::identity())),
                            style: enum_name(d.prop(p, "EasingStyle"), "PoseEasingStyle", "Linear"),
                            dir: enum_name(d.prop(p, "EasingDirection"), "PoseEasingDirection", "In"),
                        })
                    };
                    if let Some(ki) = d.dom.get_by_ref(kfs.0) {
                        for k in ki.children() {
                            let Some(kk) = d.dom.get_by_ref(*k) else { continue };
                            if !doc::is_a(&kk.class, "Keyframe") {
                                continue;
                            }
                            let t = num(d.prop(*k, "Time"), 0.0);
                            walk(d, *k, "", t, &mut poses, &row);
                            let markers = kk
                                .children()
                                .iter()
                                .filter_map(|m| d.dom.get_by_ref(*m))
                                .filter(|m| doc::is_a(&m.class, "KeyframeMarker"))
                                .map(|m| {
                                    let v = match d.prop(m.referent(), "Value") {
                                        Some(Variant::String(s)) => s,
                                        _ => String::new(),
                                    };
                                    (m.name.clone(), v)
                                })
                                .collect();
                            keyframes.push((t, kk.name.clone(), markers));
                        }
                    }
                    (poses, keyframes)
                };
                let joints = lua.create_table()?;
                for p in poses {
                    let children: Table = match joints.raw_get::<Option<Table>>(p.parent.as_str())? {
                        Some(children) => children,
                        None => {
                            let children = lua.create_table()?;
                            joints.raw_set(p.parent, children.clone())?;
                            children
                        }
                    };
                    let list: Table = match children.raw_get::<Option<Table>>(p.name.as_str())? {
                        Some(l) => l,
                        None => {
                            let l = lua.create_table()?;
                            children.raw_set(p.name.as_str(), l.clone())?;
                            l
                        }
                    };
                    let e = lua.create_table()?;
                    e.raw_set("t", p.t)?;
                    e.raw_set("cf", variant_to_lua(lua, &p.cf, None)?)?;
                    e.raw_set("style", p.style)?;
                    e.raw_set("dir", p.dir)?;
                    list.raw_push(e)?;
                }
                let frames = lua.create_table()?;
                let mut length = 0.0f64;
                for (t, name, markers) in keyframes {
                    let ms = lua.create_table()?;
                    for (n, v) in markers {
                        let m = lua.create_table()?;
                        m.raw_push(n)?;
                        m.raw_push(v)?;
                        ms.raw_push(m)?;
                    }
                    let f = lua.create_table()?;
                    f.raw_set("t", t)?;
                    f.raw_set("name", name)?;
                    f.raw_set("markers", ms)?;
                    frames.raw_push(f)?;
                    length = length.max(t);
                }
                Ok((joints, frames, length))
            })?,
        )?;
        // The simulated device's whole screen and safe-area corner (the
        // camera projects over the whole screen), and its ten-foot flag:
        // zeros with no device (library.luau cam_basis, IsTenFootInterface).
        g.set(
            "__rs_view_frame",
            lua.create_function(|lua, ()| {
                let w = world(lua)?;
                let dev = w.input.device;
                if !dev.simulated {
                    return Ok((0.0f32, 0.0f32, 0.0f32, 0.0f32, false, false, false));
                }
                let [sw, sh] = dev.screen_or(w.input.view_size);
                Ok((sw, sh, dev.safe[0], dev.safe[1], true, dev.portrait, dev.flags.ten_foot))
            })?,
        )?;
        // A public asset's download state: true (on disk), false (downloading
        // in the background) or the reason it can't be had.
        g.set(
            "__rs_asset_ready",
            lua.create_function(|lua, id: f64| {
                Ok(match rustudio_core::assets::public_prefetch(id as u64) {
                    rustudio_core::assets::Fetch::Ready(_) => Value::Boolean(true),
                    rustudio_core::assets::Fetch::Pending => Value::Boolean(false),
                    rustudio_core::assets::Fetch::Unavailable(e) => Value::String(lua.create_string(&e)?),
                })
            })?,
        )?;
        // debug.profilebegin (+1) / profileend (-1) for the running thread;
        // false for an end with nothing open (library.luau warns).
        g.set(
            "__rs_profile",
            lua.create_function(|lua, (delta, label): (i32, Value)| {
                if crate::script_profiler::on() {
                    if delta > 0 {
                        let label = match &label {
                            Value::String(s) => s.to_string_lossy(),
                            _ => "(unnamed)".to_string(),
                        };
                        crate::script_profiler::marker_begin(&label);
                    } else {
                        crate::script_profiler::marker_end(lua);
                    }
                }
                let th = lua.current_thread().to_pointer() as usize;
                let Some(mut p) = lua.app_data_mut::<ProfileDepth>() else {
                    return Ok(true);
                };
                let d = p.0.get(&th).copied().unwrap_or(0);
                if delta < 0 && d == 0 {
                    return Ok(false);
                }
                // Kept only while open, so the map stays small.
                match (d as i32 + delta).max(0) as u32 {
                    0 => p.0.remove(&th),
                    n => p.0.insert(th, n),
                };
                Ok(true)
            })?,
        )?;
        // MarketplaceService:GetProductInfo's record (library.luau): the
        // JSON text, false while it's being fetched, or nil and the error.
        g.set(
            "__rs_product_info",
            lua.create_function(|lua, (id, kind): (f64, String)| {
                Ok(match rustudio_core::assets::product_info(id as u64, &kind) {
                    rustudio_core::assets::Fetch::Ready(b) => (
                        Value::String(lua.create_string(&b[..])?),
                        Value::Nil,
                    ),
                    rustudio_core::assets::Fetch::Pending => (Value::Boolean(false), Value::Nil),
                    rustudio_core::assets::Fetch::Unavailable(e) => {
                        (Value::Nil, Value::String(lua.create_string(&e)?))
                    }
                })
            })?,
        )?;
        // ParticleEmitter:Emit(n) / :Clear() (n −1) for the viewport's
        // particles (crates/rustudio-render/src/effects.rs), on this DataModel.
        g.set(
            "__rs_particles",
            lua.create_function(|lua, (inst, n): (LInst, f64)| {
                let Some(id) = world(lua)?.doc.as_ref().map(|d| d.id) else {
                    return Ok(());
                };
                if n < 0.0 {
                    rustudio_render::effects::clear(id, inst.0);
                } else {
                    rustudio_render::effects::emit(id, inst.0, n.min(100_000.0) as u32);
                }
                Ok(())
            })?,
        )?;
        g.set(
            "__rs_particles_ff",
            lua.create_function(|lua, (inst, frames): (LInst, f64)| {
                let Some(id) = world(lua)?.doc.as_ref().map(|d| d.id) else {
                    return Ok(());
                };
                if frames > 0.0 {
                    rustudio_render::effects::fast_forward(
                        id,
                        inst.0,
                        frames.min(mech::FX_FAST_FORWARD_MAX_FRAMES as f64) as u32,
                    );
                }
                Ok(())
            })?,
        )?;
        // PhysicsService collision groups (library.luau), in the session's
        // shared table.
        g.set(
            "__rs_cg",
            lua.create_function(|lua, (op, a, b, on): (String, Option<String>, Option<String>, Option<bool>)| {
                let shared = world(lua)?.groups.clone();
                let mut cg = shared.lock().map_err(|_| rt_err("collision groups poisoned"))?;
                let a = a.unwrap_or_default();
                let b = b.unwrap_or_default();
                Ok(match op.as_str() {
                    "register" => {
                        cg.register(&a).map_err(rt_err)?;
                        Value::Number((cg.names().len() - 1) as f64)
                    }
                    "unregister" => {
                        rustudio_core::collision_groups::check_name(&a).map_err(rt_err)?;
                        cg.unregister(&a);
                        Value::Nil
                    }
                    "rename" => {
                        rustudio_core::collision_groups::check_name(&a).map_err(rt_err)?;
                        rustudio_core::collision_groups::check_name(&b).map_err(rt_err)?;
                        cg.rename(&a, &b);
                        Value::Nil
                    }
                    "set" => {
                        // Server only while the game runs.
                        if world(lua)?.side == Side::Client {
                            return Err(rt_err("This API can only be used on the server!"));
                        }
                        cg.set_collidable_checked(&a, &b, on.unwrap_or(true)).map_err(rt_err)?;
                        Value::Nil
                    }
                    "id" => match cg.id(&a) {
                        Some(i) => Value::Number(i as f64),
                        // GetCollisionGroupId.
                        None => return Err(rt_err("Collision group not found.")),
                    },
                    "name" => {
                        // GetCollisionGroupName: ids 0..31.
                        let id = a.parse::<i64>().unwrap_or(-1);
                        if !(0..rustudio_core::collision_groups::MAX_GROUPS as i64).contains(&id) {
                            return Err(rt_err(format!(
                                "The Collision group Id must be between 0 and {}",
                                rustudio_core::collision_groups::MAX_GROUPS
                            )));
                        }
                        let n = cg.names().get(id as usize).cloned().unwrap_or_default();
                        Value::String(lua.create_string(&n)?)
                    }
                    "collidable" => Value::Boolean(cg.collidable(&a, &b)),
                    "registered" => Value::Boolean(cg.is_registered(&a)),
                    "list" => {
                        let t = lua.create_table()?;
                        for (i, n) in cg.names().iter().enumerate() {
                            let e = lua.create_table()?;
                            e.set("name", n.as_str())?;
                            e.set("id", i)?;
                            e.set("mask", (cg.bits(n).1) as f64)?;
                            t.set(i + 1, e)?;
                        }
                        Value::Table(t)
                    }
                    _ => Value::Nil,
                })
            })?,
        )?;
        // A callback's function (plus registrant identity and owning-script
        // slot), for the engine's own invoke code (scripts can't read callbacks:
        // Studio's __index refuses, see `index`).
        g.set(
            "__rs_get_callback",
            lua.create_function(|lua, (inst, key): (LInst, String)| {
                let entry = cache(lua)?.callbacks.get(&(inst.0, key)).cloned();
                Ok(match entry {
                    Some((f, ident, owner)) => MultiValue::from_iter([
                        Value::Function(f),
                        crate::lua_int(ident as i64),
                        crate::lua_int(security::script_slot(lua, owner) as i64),
                    ]),
                    None => MultiValue::from_iter([Value::Nil]),
                })
            })?,
        )?;
        // Invokes a stored callback with the thread identity and owning script
        // that assigned it, returning (true, true, result) on success,
        // (true, false, err) on error, or (false) if no callback is assigned.
        g.set(
            "__rs_call_callback",
            lua.create_function(|lua, args: MultiValue| {
                let mut it = args.into_iter();
                let inst = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("instance expected"))?;
                let key = match it.next() {
                    Some(Value::String(s)) => s.to_str()?.to_string(),
                    _ => return Err(rt_err("callback name expected")),
                };
                let entry = cache(lua)?.callbacks.get(&(inst, key)).cloned();
                let Some((f, ident, owner)) = entry else {
                    return Ok(MultiValue::from_iter([Value::Boolean(false)]));
                };
                let call_args: MultiValue = it.collect();
                let owner_slot = security::script_slot(lua, owner);
                let (prev_id, prev_owner) = security::set_current_ctx(lua, ident, owner_slot);
                let res = f.call::<Value>(call_args);
                security::restore_current_ctx(lua, prev_id, prev_owner);
                match res {
                    Ok(v) => Ok(MultiValue::from_iter([Value::Boolean(true), Value::Boolean(true), v])),
                    Err(e) => Ok(MultiValue::from_iter([
                        Value::Boolean(true),
                        Value::Boolean(false),
                        Value::String(lua.create_string(error_message(&e))?),
                    ])),
                }
            })?,
        )?;
        // Context actions resume on a coroutine with the binder's identity and
        // owning script. The library captures this before it is removed from globals.
        g.set(
            "__rs_call_action",
            lua.create_function(|lua, (ident, owner, f, call_args): (u8, u32, Function, MultiValue)| {
                let th = lua.create_thread(f)?;
                security::set_thread(&th, ident);
                security::set_thread_script_slot(lua, &th, owner);
                match th.resume::<Value>(call_args) {
                    Ok(v) => Ok(MultiValue::from_iter([Value::Boolean(true), v])),
                    Err(e) => Ok(MultiValue::from_iter([
                        Value::Boolean(false),
                        Value::String(lua.create_string(error_message(&e))?),
                    ])),
                }
            })?,
        )?;
        g.set(
            "__rs_get_identity",
            lua.create_function(|lua, ()| Ok(security::current(lua) as i64))?,
        )?;
        g.set(
            "__rs_get_script_owner",
            lua.create_function(|lua, f: Option<Function>| {
                if let Some(ref func) = f {
                    if security::is_engine_function(func) {
                        return Ok(0u32);
                    }
                }
                let slot = security::current_script_slot(lua);
                if slot != 0 {
                    return Ok(slot);
                }
                Ok(f.as_ref()
                    .and_then(script_of_function)
                    .map_or(0, |r| security::script_slot(lua, Some(r))))
            })?,
        )?;
        g.set(
            "__rs_spawn_with_identity",
            lua.create_function(|lua, (name, args): (Value, MultiValue)| {
                let mut it = args.into_iter();
                let ident = match it.next() {
                    Some(Value::Integer(n)) => n as u8,
                    Some(Value::Number(n)) => n as u8,
                    _ => security::GAME,
                };
                let owner = match it.next() {
                    Some(Value::Integer(n)) => n as u32,
                    Some(Value::Number(n)) => n as u32,
                    _ => 0,
                };
                let Some(Value::Function(f)) = it.next() else {
                    return Err(rt_err("__rs_spawn_with_identity: function expected"));
                };
                let call_args: Vec<Value> = it.collect();
                let th = lua.create_thread(f)?;
                security::set_thread(&th, ident);
                security::set_thread_script_slot(lua, &th, owner);
                crate::script_profiler::with_entry(
                    crate::script_profiler::EntryKind::Event,
                    || {
                        let name = match name {
                            Value::String(s) => Some(format!("BindToRenderStep:{}", s.to_string_lossy())),
                            _ => Some("BindToRenderStep".to_owned()),
                        };
                        (None, name)
                    },
                    || resume(lua, &th, call_args),
                );
                Ok(())
            })?,
        )?;
        // Engine-owned values that scripts may only read (Humanoid.MoveDirection
        // from Humanoid:Move): set from the library, read-only or not.
        g.set(
            "__rs_set_raw",
            lua.create_function(|lua, (inst, key, value): (LInst, String, Value)| {
                let (class, _, _) = inst_meta(lua, inst.0)?;
                let Some((canon, dt, _)) = prop_desc(&class, &key) else {
                    return Err(rt_err(format!("{key} is not a valid member of {class}")));
                };
                let existing = world(lua)?.d().prop(inst.0, canon);
                let (ty, en) = match &dt {
                    DataType::Value(t) => (*t, None),
                    DataType::Enum(e) => (VariantType::Enum, Some(e.to_string())),
                    _ => return Err(rt_err(format!("Unable to assign property {key}"))),
                };
                let v = lua_to_variant_for(&class, &key, &value, ty, en.as_deref(), existing.as_ref())?;
                store_prop(lua, inst.0, canon, v)
            })?,
        )?;
        // RaycastParams / OverlapParams / CatalogSearchParams (library.luau):
        // a plain userdata with the library's metatable. typeof reads its
        // `__type`, also as the fastcall builtin in sandboxed scripts; a
        // newproxy's it ignores (Luau's luaT_objtypename).
        let rs_params_object = lua.create_function(|lua, mt: Table| unsafe {
            lua.exec_raw::<Value>(mt, |l| {
                mlua::ffi::lua_newuserdata(l, 0);
                mlua::ffi::lua_insert(l, 1);
                mlua::ffi::lua_setmetatable(l, 1);
            })
        })?;
        let stop_lua_signals: Option<Function> = lua
            .load(include_str!("library.luau"))
            .set_name("=rustudio.library")
            .call((rs_create, rs_fire, rs_params_object, rs_connect.clone()))?;
        lua.set_named_registry_value("rs_actor_enums", g.get::<Value>("Enum")?)?;
        if let Some(stop_fn) = stop_lua_signals {
            lua.set_named_registry_value("rs_stop_lua_signals", stop_fn)?;
        }
        // Studio 0.747: task.synchronize / task.desynchronize require an Actor descendant
        // and (when actually changing phase) a yieldable thread.
        lua.load(
            r#"
            local parallel = setmetatable({}, { __mode = "k" })
            local orig_sync, orig_desync = task.synchronize, task.desynchronize
            -- An Actor's VM knows its phase (actor_vm.rs); the side's VM
            -- tracks what each thread asked for.
            local actor_phase = __rs_actor_in_parallel
            local function in_parallel(co)
                local p = actor_phase()
                if p ~= nil then return p end
                return parallel[co] == true
            end
            local function synchronize(...)
                if not __rs_caller_vm() then
                    error("task.synchronize() may only be called from a script that is a descendant of an Actor", 0)
                end
                local co = coroutine.running()
                if not in_parallel(co) then
                    return
                end
                if not coroutine.isyieldable() then
                    error("thread is not yieldable", 0)
                end
                parallel[co] = nil
                return orig_sync(...)
            end
            local function desynchronize(...)
                if not __rs_caller_vm() then
                    error("task.desynchronize() may only be called from a script that is a descendant of an Actor", 0)
                end
                local co = coroutine.running()
                if in_parallel(co) then
                    return
                end
                if not coroutine.isyieldable() then
                    error("thread is not yieldable", 0)
                end
                parallel[co] = true
                return orig_desync(...)
            end
            task.synchronize = synchronize
            task.desynchronize = desynchronize
            "#,
        )
        .set_name("=rustudio.task_sync")
        .exec()?;
        if let Ok(lm) = g.get::<Table>("__rs_lua_methods") {
            if let Ok(orig) = lm.get::<Function>("SetSharedTable") {
                let wrapped = lua.create_function(move |lua, args: mlua::MultiValue| {
                    let mut vec: Vec<Value> = args.into_iter().collect();
                    if let Some(name_v) = vec.get(1) {
                        let name = string_param(lua, name_v, 1, false, vec.len())?;
                        vec[1] = Value::String(lua.create_string(&name)?);
                    }
                    if let Some(st) = vec.get(2) {
                        crate::sharedtable::mark(st);
                    }
                    orig.call::<mlua::MultiValue>(MultiValue::from_vec(vec))
                })?;
                lm.set("SetSharedTable", wrapped)?;
            }
            if let Ok(orig) = lm.get::<Function>("GetSharedTable") {
                let wrapped = lua.create_function(move |lua, args: mlua::MultiValue| {
                    let mut vec: Vec<Value> = args.into_iter().collect();
                    if let Some(name_v) = vec.get(1) {
                        let name = string_param(lua, name_v, 1, false, vec.len())?;
                        vec[1] = Value::String(lua.create_string(&name)?);
                    }
                    orig.call::<mlua::MultiValue>(MultiValue::from_vec(vec))
                })?;
                lm.set("GetSharedTable", wrapped)?;
            }
            install_udim2_tween_hooks(lua, &lm)?;
        }
        g.set("__rs_call_action", Value::Nil)?;
        g.set("__rs_get_script_owner", Value::Nil)?;
        // UserGameSettings' values, for its property hooks (domains/services).
        let ugs_tbl: Table = g.get("__rs_user_game_settings")?;
        if rustudio_core::rustudio_settings::classic_thumbstick() {
            if let Ok(enums) = g.get::<Table>("Enum") {
                if let Ok(tmm) = enums.get::<Table>("TouchMovementMode") {
                    if let Ok(thumb) = tmm.get::<Value>("Thumbstick") {
                        let _ = ugs_tbl.set("TouchMovementMode", thumb);
                    }
                }
            }
        }
        lua.set_named_registry_value("rs_user_game_settings", ugs_tbl)?;
        editable::install(lua)?;
        domains::install(lua)?;
        instance_handle::install(lua, &g)?;
        crate::dtmeta::install_all(lua)?;
        security::seal(lua)?;

        // Script environments read the public globals through `shared`
        // (crates/rustudio-engine/src/globals_parity.rs: rustudio's own stay out of reach).
        let _ = g;
        crate::globals_parity::install(lua, &self.shared)?;
        Ok(())
    }

    /// Hands the play document (inside its World) to Lua for this frame.
    pub fn enter(&self, world: World) {
        self.lua.set_app_data(world);
        domains::services::on_enter(&self.lua);
    }

    pub fn leave(&self) -> World {
        ext::flush_terrain(&self.lua);
        domains::services::on_leave(&self.lua);
        self.lua.remove_app_data::<World>().expect("world entered")
    }

    pub fn world_mut(&self) -> Option<mlua::AppDataRefMut<'_, World>> {
        self.lua.app_data_mut::<World>()
    }

    /// Defines `game` and `workspace` once the DataModel is in place.
    pub fn bind_globals(&self) -> mlua::Result<()> {
        let lua = &self.lua;
        domains::data::bind_context(lua)?;
        let (root, ws) = {
            let mut w = world(lua)?;
            if w.side == Side::Client && w.mode != RunMode::Edit {
                let root = w.d().dom.root_ref();
                if w.d().find_child(root, "NetworkClient").is_none() {
                    let nc = w
                        .dm()
                        .dom
                        .insert(root, InstanceBuilder::new("NetworkClient").with_name("NetworkClient"));
                    w.dm().mark_tree(nc);
                }
            }
            let d = w.d();
            (d.dom.root_ref(), d.workspace().unwrap_or_else(Ref::none))
        };
        domains::assets_cloud::scene::scan_access(lua,root)?;
        let g = lua.globals();
        g.set("game", inst_value(lua, root)?)?;
        g.set("Game", inst_value(lua, root)?)?;
        g.set("workspace", inst_value(lua, ws)?)?;
        g.set("Workspace", inst_value(lua, ws)?)?;
        // os.clock: Studio's counts from its own process start (2633 s into a
        // long session, measured; Studio clock, not the
        // machine's uptime that Luau's built-in gives on Linux). The fidelity
        // harness sets RUSTUDIO_CLOCK_BASE to Studio's reading at Play start
        // so time-driven game code (Place A's menu camera sway) runs in phase.
        let base = std::env::var("RUSTUDIO_CLOCK_BASE")
            .ok()
            .and_then(|v| v.parse::<f64>().ok());
        let since = process_start();
        // (Phase taken once: Studio's reading at Play start + time() at the
        // first call; from there it runs on the wall clock like Studio's, so
        // it advances inside a frame. Frozen at the frame's time(), Place A's
        // time-sliced map loader never yielded and hit the script timeout.)
        let offset: std::cell::Cell<Option<f64>> = std::cell::Cell::new(None);
        // RUSTUDIO_CPU_CLOCK=1 (benchmarks only): the calling thread's CPU
        // time instead, so per-call costs can be timed on a loaded machine.
        let cpu_clock = std::env::var_os("RUSTUDIO_CPU_CLOCK").is_some();
        // RUSTUDIO_INSTR_CLOCK=1 (benchmarks only): the calling thread's
        // user-space instructions retired, in billions (a loop's time per
        // call in ns reads as instructions per call): stable under load
        // (checks/call-costs).
        let instr_clock = std::env::var_os("RUSTUDIO_INSTR_CLOCK").is_some();
        // RUSTUDIO_GAME_CLOCK=1 (tests only, with RUSTUDIO_FIXED_DT): the
        // game's time, so wall-clock probes are deterministic on a loaded machine.
        let game_clock = std::env::var_os("RUSTUDIO_GAME_CLOCK").is_some() || rustudio_core::sim_clock::on();
        let clock = lua.create_function(move |lua, ()| {
            if game_clock {
                // Each call costs GAME_CLOCK_CALL of virtual script time, so a script that
                // waits by spinning on os.clock (the probes' frame cap) ends its wait, and
                // the frame it spent goes into the next frame's step (`take_game_clock_spent`).
                let mut e = GAME_CLOCK_SPENT.lock().unwrap_or_else(|e| e.into_inner());
                *e += GAME_CLOCK_CALL;
                return Ok(world(lua).map(|w| w.time).unwrap_or(0.0) + 1000.0 + *e);
            }
            if instr_clock {
                return Ok(rustudio_core::bench::instructions() as f64 * 1e-9);
            }
            // (Unix only; elsewhere the wall clock below.)
            #[cfg(unix)]
            if cpu_clock {
                let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
                return Ok(ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9);
            }
            #[cfg(not(unix))]
            let _ = cpu_clock;
            let now = since.elapsed().as_secs_f64();
            Ok(match base {
                Some(b) => {
                    let off = offset.get().unwrap_or_else(|| {
                        let o = b + world(lua).map(|w| w.time).unwrap_or(0.0) - now;
                        offset.set(Some(o));
                        o
                    });
                    now + off
                }
                None => now,
            })
        })?;
        if let Ok(os) = g.get::<Table>("os") {
            os.set_readonly(false);
            os.set("clock", clock)?;
            // on the simulated clock.
            if rustudio_core::sim_clock::on() {
                let date: Function = os.get("date")?;
                let date_wrapped = lua.create_function(move |_, (fmt, t): (Value, Option<f64>)| {
                    let t = t.unwrap_or_else(|| rustudio_core::sim_clock::epoch_secs().floor());
                    date.call::<mlua::MultiValue>((fmt, t))
                })?;
                os.set("date", crate::cmeta::wrap_named(lua, "date", date_wrapped)?)?;
                let orig: Function = os.get("time")?;
                let time_wrapped = lua.create_function(move |_, t: mlua::MultiValue| {
                    if t.is_empty() || matches!(t.front(), Some(Value::Nil)) {
                        Ok(Value::Number(rustudio_core::sim_clock::epoch_secs().floor()))
                    } else {
                        orig.call::<Value>(t)
                    }
                })?;
                os.set("time", crate::cmeta::wrap_named(lua, "time", time_wrapped)?)?;
            }
        }
        crate::globals_parity::sync(lua)?;
        for lib in [
            "string", "table", "math", "bit32", "buffer", "vector", "coroutine",
            "utf8", "os", "debug", "task", "Instance", "SharedTable",
        ] {
            if let Ok(t) = g.raw_get::<Table>(lib) {
                t.set_readonly(true);
            }
        }
        Ok(())
    }

    /// Takes the CoreScripts core_scripts::install put in this side's
    /// DataModel and starts the engine's entry CoreScript, StarterScript
    /// (core_scripts.rs), which adds the others.
    pub fn start_core_scripts(&self, installed: rustudio_core::core_scripts::Installed) -> Result<(), String> {
        if let Ok(mut w) = world(&self.lua) {
            w.core_scripts = installed;
        }
        match start_core_script(&self.lua, "StarterScript", Ref::none()) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err("the data model patch has no StarterScript".into()),
            Err(e) => Err(describe_error(&e)),
        }
    }

    /// Starts a script Play collected, if it is still somewhere it runs, as
    /// in Roblox: Play gathers scripts first and starts them one by one, and
    /// an earlier one can unparent or clone a later one's GUI in between
    /// (Place B' button scripts then ran with script.Parent nil).
    /// One left out stays unstarted, so moving it somewhere it runs starts it.
    pub fn start_collected(&self, r: Ref) {
        if world(&self.lua).is_ok_and(|w| w.runs_here(r)) {
            self.run_script(r);
        }
    }

    /// Starts a Script or LocalScript as a new coroutine.
    pub fn run_script(&self, r: Ref) {
        self.run_script_as(r, security::GAME)
    }


    /// `run_script` at identity `ident` (plugins run at security::PLUGIN).
    pub fn run_script_as(&self, r: Ref, ident: u8) {
        let _flush = FloatFlushGuard::enter();
        let lua = &self.lua;
        // A game script under an Actor runs in that Actor's own VM.
        if ident == security::GAME && !in_actor_vm(lua) {
            if let Ok(Some(actor)) = find_ancestor(lua, r, |i| i.class == "Actor") {
                if actor_scheduler::start(self, actor, r, ident) {
                    return;
                }
            }
        }
        if let Ok(mut w) = world(lua) {
            if !w.started.insert(r) {
                return;
            }
        }
        // Sandboxed containers gate script execution on RunServerScript / RunClientScript.
        if ident == security::GAME {
            let is_server = world(lua).is_ok_and(|w| w.side == Side::Server);
            if !security::script_allowed_in_sandbox(lua, r, is_server) {
                return;
            }
        }
        // Like Studio, the classic free-model "Virus" scripts don't run.
        let flagged = world(lua).ok().and_then(|w| {
            let name = w.d().dom.get_by_ref(r)?.name.to_lowercase();
            name.contains("virus").then(|| w.full_name(r))
        });
        if let Some(full) = flagged {
            if let Ok(mut w) = world(lua) {
                w.output.push((
                    Level::Warn,
                    format!("Script {full} detected as malicious.  Script will not run."),
                ));
            }
            return;
        }
        // A script under an Actor runs in that Actor's VM
        // (globals_parity::actor_vm).
        let actor = world(lua).ok().and_then(|w| {
            let d = w.d();
            let mut cur = d.dom.get_by_ref(r)?.parent();
            while let Some(i) = d.dom.get_by_ref(cur) {
                if i.class == "Actor" {
                    return Some(cur);
                }
                cur = i.parent();
            }
            None
        });
        let started = actor
            .map(|a| crate::globals_parity::actor_vm(lua, a))
            .transpose()
            .and_then(|vm| compile_script(lua, r, vm.as_ref()))
            .and_then(|f| domains::assets_cloud::scene::create_thread(lua, f))
            .inspect(|th| {
                security::set(th, ident);
                security::set_script(lua, th, Some(r));
            });
        match started {
            Ok(th) if rustudio_core::bench::lua_prof_on() => rustudio_core::bench::lua_timed(
                th.to_pointer() as usize,
                || format!("(start) {}", world(lua).map(|w| w.full_name(r)).unwrap_or_default()),
                || resume(lua, &th, vec![]),
            ),
            Ok(th) => crate::script_profiler::with_entry(
                crate::script_profiler::EntryKind::Start,
                || (Some("(main chunk)".into()), None),
                || resume(lua, &th, vec![]),
            ),
            Err(e) => report(lua, &e),
        }
    }

    /// Builds this side's world-query cache (rays, region queries) ahead of
    /// the first script query.
    pub fn warm_queries(&self) {
        ext::warm_queries(&self.lua);
    }

    pub fn fire(&self, r: Ref, name: &str, args: Vec<Value>) {
        if let Some(mut w) = self.lua.app_data_mut::<World>() {
            // A native frame step that follows this RunService event
            // (TweenService, Animator: domains::anim::hook_after).
            let hook = domains::anim::hook_after(w.side, name).map(|h| (h, args.first().cloned()));
            w.fire(r, name, args);
            if let Some((h, dt)) = hook {
                w.queue_hook(r, name, h, dt.unwrap_or(Value::Nil));
            }
        }
    }

    /// Fires a RunService event without its native frame step: Studio runs
    /// stepHumanoid between PreAnimation and the Animator (gameStep
    /// Studio), so Play queues the Animator itself (`queue_frame_hook`).
    pub fn fire_bare(&self, r: Ref, name: &str, args: Vec<Value>) {
        if let Some(mut w) = self.lua.app_data_mut::<World>() {
            w.fire(r, name, args);
        }
    }

    pub fn fire_at_seq(&self, r: Ref, name: &str, args: Vec<Value>, seq: u64) {
        if let Some(mut w) = self.lua.app_data_mut::<World>() {
            w.fire_at_seq(r, name, args, seq);
        }
    }

    /// Runs this side's `kind` callbacks due at simulation `frame`, in
    /// priority order (services.luau `run_binds`), with the simulation flag
    /// set (`in_simulation`); what they fire is dispatched after it is
    /// cleared. Uses an RAII `Drop` guard so `IN_SIMULATION`, `SIM_RUNNING`,
    /// and `FastPaths` are always restored even on panic/unwind.
    pub fn sim_binds(&self, kind: BindKind, frame: u64) {
        struct SimBindGuard<'a> {
            lua: &'a Lua,
            fast: Option<routes::FastPaths>,
        }
        impl Drop for SimBindGuard<'_> {
            fn drop(&mut self) {
                IN_SIMULATION.with(|c| c.set(false));
                SIM_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(fast) = self.fast.take() {
                    fast.on(self.lua);
                }
            }
        }
        if let Some(mut w) = self.world_mut() {
            w.sim.frame = frame;
        }
        let name = match kind {
            BindKind::Animation => "anim",
            BindKind::Simulation => "sim",
        };
        // (Every member write and call takes the full path meanwhile, where
        // sim_access.rs checks it.)
        let fast = routes::FastPaths::off(&self.lua);
        SIM_RUNNING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        IN_SIMULATION.with(|c| c.set(true));
        let _guard = SimBindGuard { lua: &self.lua, fast };
        let r = domains::services::run_sim_binds(&self.lua, name, frame);
        drop(_guard);
        if let Err(e) = r {
            if let Some(mut w) = self.world_mut() {
                w.output.push((Level::Error, describe_error(&e)));
            }
        }
        self.dispatch();
    }

    /// Sets `RunService:IsResimulating()` (`AuroraService + 0x372`,
    //).
    pub fn set_resimulating(&self, on: bool) {
        if let Some(mut w) = self.world_mut() {
            w.predicted.is_resimulating = on;
        }
    }

    /// Fires `RunService.Misprediction(rollbackTime, mispredictions, { ResimulationTime })`
    /// with Studio's exact table layout (,
    //).
    pub fn fire_misprediction(
        &self,
        rollback_time: f64,
        reports: &[crate::prediction::InstanceMisprediction],
        resim_time: f64,
    ) {
        let rs = {
            let Some(w) = self.world_mut() else { return };
            let root = w.d().dom.root_ref();
            w.d().find_child(root, "RunService")
        };
        let Some(rs) = rs else { return };
        let lua = &self.lua;
        let Ok(list) = lua.create_table_with_capacity(reports.len(), 0) else {
            return;
        };
        for (idx, rep) in reports.iter().enumerate() {
            let Ok(entry) = lua.create_table_with_capacity(0, 3) else {
                continue;
            };
            if let Ok(iv) = inst_value(lua, rep.inst) {
                let _ = entry.set("Instance", iv);
            }
            if let Ok(props_tbl) = lua.create_table_with_capacity(0, rep.properties.len()) {
                for (pname, diff) in &rep.properties {
                    if let Ok(pair) = lua.create_table_with_capacity(0, 2) {
                        let pv = diff
                            .predicted
                            .as_ref()
                            .and_then(|v| variant_to_lua(lua, v, None).ok())
                            .unwrap_or(Value::Nil);
                        let av = diff
                            .authoritative
                            .as_ref()
                            .and_then(|v| variant_to_lua(lua, v, None).ok())
                            .unwrap_or(Value::Nil);
                        let _ = pair.set("Predicted", pv);
                        let _ = pair.set("Authoritative", av);
                        let _ = props_tbl.set(pname.as_str(), pair);
                    }
                }
                let _ = entry.set("Properties", props_tbl);
            }
            if let Ok(attrs_tbl) = lua.create_table_with_capacity(0, rep.attributes.len()) {
                for (aname, diff) in &rep.attributes {
                    if let Ok(pair) = lua.create_table_with_capacity(0, 2) {
                        let pv = diff
                            .predicted
                            .as_ref()
                            .and_then(|v| variant_to_lua(lua, v, None).ok())
                            .unwrap_or(Value::Nil);
                        let av = diff
                            .authoritative
                            .as_ref()
                            .and_then(|v| variant_to_lua(lua, v, None).ok())
                            .unwrap_or(Value::Nil);
                        let _ = pair.set("Predicted", pv);
                        let _ = pair.set("Authoritative", av);
                        let _ = attrs_tbl.set(aname.as_str(), pair);
                    }
                }
                let _ = entry.set("Attributes", attrs_tbl);
            }
            let _ = list.set(idx + 1, entry);
        }
        let Ok(info) = lua.create_table_with_capacity(0, 1) else {
            return;
        };
        let _ = info.set("ResimulationTime", resim_time);
        self.fire(
            rs,
            "Misprediction",
            vec![Value::Number(rollback_time), Value::Table(list), Value::Table(info)],
        );
        self.dispatch();
    }

    /// Fires `RunService.Rollback(rollbackTime)`.
    pub fn fire_rollback(&self, rollback_time: f64) {
        let rs = {
            let Some(w) = self.world_mut() else { return };
            let root = w.d().dom.root_ref();
            w.d().find_child(root, "RunService")
        };
        let Some(rs) = rs else { return };
        self.fire(rs, "Rollback", vec![Value::Number(rollback_time)]);
        self.dispatch();
    }

    /// Queues the native frame step that follows `after` (the Animator after
    /// PreAnimation) at this point of the event queue.
    pub fn queue_frame_hook(&self, r: Ref, after: &str, dt: f64) {
        if let Some(mut w) = self.lua.app_data_mut::<World>() {
            if let Some(h) = domains::anim::hook_after(w.side, after) {
                w.queue_hook(r, after, h, Value::Number(dt));
            }
        }
    }

    pub fn inst(&self, r: Ref) -> Value {
        inst_value(&self.lua, r).unwrap_or(Value::Nil)
    }

    /// Returns the client's `PlayerMouse` instance, creating it lazily if no
    /// script has called `LocalPlayer:GetMouse()` yet (e.g. `Tool.Equipped`).
    pub fn ensure_mouse(&self) -> Value {
        let lua = &self.lua;
        let existing = world(lua).ok().and_then(|w| w.input.mouse);
        let m = match existing {
            Some(m) if world(lua).is_ok_and(|w| w.d().exists(m)) => Some(m),
            _ => match ext::create_any(lua, "PlayerMouse") {
                Ok(m) => {
                    if let Ok(mut w) = world(lua) {
                        w.input.mouse = Some(m);
                    }
                    Some(m)
                }
                Err(_) => None,
            },
        };
        m.and_then(|r| inst_value(lua, r).ok()).unwrap_or(Value::Nil)
    }

    /// Creates a fresh per-equip `PlayerMouse` for `Tool.Equipped(mouse)`,
    /// disconnecting any previous equipped tool's mouse first.
    pub fn begin_tool_mouse(&self) -> Value {
        self.end_tool_mouse();
        let lua = &self.lua;
        let m = match ext::create_any(lua, "PlayerMouse") {
            Ok(m) => {
                if let Ok(mut w) = world(lua) {
                    w.input.tool_mouse = Some(m);
                }
                Some(m)
            }
            Err(_) => None,
        };
        m.and_then(|r| inst_value(lua, r).ok()).unwrap_or(Value::Nil)
    }

    /// Disconnects and clears the active `Tool.Equipped` mouse so handlers
    /// bound to it (e.g. classic Gears' `mouse.Button1Down`) stop firing once
    /// the tool is unequipped or dropped.
    pub fn end_tool_mouse(&self) {
        let lua = &self.lua;
        let prev = world(lua).ok().and_then(|mut w| w.input.tool_mouse.take());
        let Some(m) = prev else { return };
        if let Ok(mut s) = signals(lua) {
            if let Some(names) = s.conn_names.remove(&m) {
                for name in names {
                    let key = (m, name);
                    if let Some(arc) = s.conns.remove(&key) {
                        for conn in arc.iter() {
                            s.forget_connection(&key, conn.owner);
                        }
                    }
                }
            }
            s.waiters.retain(|k, _| k.0 != m);
        }
        if let Ok(mut w) = world(lua) {
            w.listening.remove(&m);
        }
    }

    /// Re-anchors pending timers' wall-clock timestamps to now so synchronous
    /// Play bootstrap work (client CoreScripts) before frame 1 does not count
    /// as elapsed wall time against server `task.wait` / `task.delay` timers.
    pub fn reset_timer_walls(&self) {
        if let Ok(mut s) = sched(&self.lua) {
            s.reset_walls(rustudio_core::sim_clock::now());
        }
    }

    /// Advances simulation time and scheduler step counter for a new frame.
    pub fn advance_time(&self, dt: f64) {
        let lua = &self.lua;
        if let Some(mut w) = lua.app_data_mut::<World>() {
            w.time += dt;
        }
        if let Ok(mut s) = sched(lua) {
            s.step += 1;
        }
    }

    /// Advances time: resumes due waits and delays, then dispatches.
    pub fn step(&self, dt: f64) {
        self.advance_time(dt);
        self.step_timers_body(dt);
    }

    /// Runs domain step, pending dispatches, and due timers using the current frame time.
    pub fn step_timers_body(&self, dt: f64) {
        let _flush = FloatFlushGuard::enter();
        let lua = &self.lua;
        let (now, realtime) = {
            let Some(w) = lua.app_data_ref::<World>() else {
                return;
            };
            (w.time, w.realtime)
        };
        // RUSTUDIO_FIXED_DT Play (test runs): no wall clock in what resumes when.
        let fixed_step = !realtime && fixed_dt_env();
        native_drain(lua);
        crate::script_profiler::vm_frame(lua);
        {
            let _s = rustudio_core::bench::scope("rt_domains_step");
            let _ = domains::step(lua, dt);
        }
        // Frame signals (including the camera's RenderStepped callback) must
        // run before task.wait resumes at Heartbeat. Otherwise a script can
        // switch Custom back to Scriptable before the camera gets its frame.
        {
            let _s = rustudio_core::bench::scope("rt_dispatch1");
            self.dispatch();
        }
        let _st = rustudio_core::bench::scope("rt_timers");
        self.resume_due_timers(now, realtime, fixed_step);
        actor_scheduler::timers(lua, dt);
        drop(_st);
        let _s2 = rustudio_core::bench::scope("rt_dispatch2");
        self.dispatch_rounds(1);
        drop(_s2);
        ext::flush_terrain(lua);
    }

    /// An Actor VM's frame: only its due waits and delays (the side's VM
    /// runs the domains and dispatches).
    fn step_actor_timers(&self, _dt: f64) {
        let lua = &self.lua;
        let Some((now, realtime)) = lua.app_data_ref::<World>().map(|w| (w.time, w.realtime)) else { return };
        if let Ok(mut s) = sched(lua) {
            s.step += 1;
        }
        self.resume_due_timers(now, realtime, !realtime && fixed_dt_env());
    }

    /// Resumes the waits and delays due at `now`.
    fn resume_due_timers(&self, now: f64, realtime: bool, fixed_step: bool) {
        let lua = &self.lua;
        {
            let Ok(mut s) = sched(lua) else { return };
            s.extract_due(now, realtime);
        }
        let started = Instant::now();
        let budgeted = !fixed_step && !rustudio_core::sim_clock::on();
        let wall_now = if fixed_step { started } else { rustudio_core::sim_clock::now() };
        // (An Actor's VM resumes each thread through actor_vm::route.)
        let fast_resume = !rustudio_core::bench::lua_prof_on()
            && !crate::script_profiler::on()
            && !rustudio_core::bench::hitch_on()
            && !in_actor_vm(lua);
        let outermost = if fast_resume { begin_budget(lua) } else { false };
        let mut freed_slots = Vec::new();
        let sched_tbl = lua.named_registry_value::<Table>("rs_sched_threads").ok();
        if fast_resume {
            let mut done_slots: Vec<i32> = Vec::new();
            let mut slow_one: Option<(u64, Timer)> = None;
            loop {
                let mut batch_errors: Vec<(*mut mlua::ffi::lua_State, mlua::Error)> = Vec::new();
                unsafe {
                    lua.exec_raw_lua(|raw| {
                        use mlua::ffi;
                        let cur = raw.state();
                        let has_tbl = sched_tbl.as_ref().is_some_and(|t| raw.push(t).is_ok());
                        let tbl_idx = if has_tbl { ffi::lua_gettop(cur) } else { 0 };
                        while let Some((tid, t)) = lua
                            .with_app_data_mut::<Sched, _>(|s| s.pop_ready(&mut freed_slots))
                            .flatten()
                        {
                            if t.legacy || t.child_wait.is_some() || !t.args.as_ref().is_none_or(|a| a.is_empty()) {
                                slow_one = Some((tid, t));
                                break;
                            }
                            let co = t.thread.state();
                            let slot_opt = t.thread.slot();
                            let wait_elapsed = if t.args.is_none() {
                                let real = if fixed_step {
                                    0.0
                                } else {
                                    wall_now.saturating_duration_since(t.wall).as_secs_f64()
                                };
                                Some((now - t.started).max(real))
                            } else {
                                None
                            };
                            let cs = ffi::lua_costatus(cur, co);
                            if cs == ffi::LUA_COSUS {
                                let nargs = if let Some(el) = wait_elapsed {
                                    ffi::luaL_checkstack(co, 2, std::ptr::null());
                                    ffi::lua_pushnumber(co, el);
                                    1
                                } else {
                                    0
                                };
                                let mut nres: std::ffi::c_int = 0;
                                let st = ffi::lua_resume(co, cur, nargs, &mut nres);
                                if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                                    ffi::lua_settop(co, 0);
                                } else {
                                    batch_errors.push((co, raw.rs_pop_error(co, st)));
                                }
                            } else if matches!(cs, ffi::LUA_CONOR | ffi::LUA_CORUN | ffi::LUA_COERR) {
                                batch_errors.push((
                                    co,
                                    mlua::Error::RuntimeError("cannot resume non-suspended coroutine".into()),
                                ));
                            }
                            if let Some(slot) = slot_opt {
                                if has_tbl {
                                    ffi::lua_pushnil(cur);
                                    ffi::lua_rawseti(cur, tbl_idx, slot as _);
                                }
                                done_slots.push(slot);
                            }
                        }
                        if has_tbl {
                            ffi::lua_pop(cur, 1);
                        }
                    });
                }
                if !done_slots.is_empty() {
                    unsafe {
                        lua.with_app_data_mut::<Sched, _>(|s| {
                            for slot in done_slots.drain(..) {
                                s.free_slot(slot);
                            }
                        });
                    }
                }
                for (co, err) in batch_errors {
                    report_frames(lua, &err, thread_frames_state(lua, co));
                }
                let Some((tid, t)) = slow_one.take() else { break };
                if t.legacy && budgeted && started.elapsed() >= LEGACY_TIMER_BUDGET {
                    if let Ok(mut s) = sched(lua) {
                        s.push_back_timer(tid, t);
                        while s.ready.front().is_some_and(|(_, t)| t.legacy) {
                            if let Some((nid, next)) = s.pop_ready(&mut freed_slots) {
                                s.push_back_timer(nid, next);
                            }
                        }
                    }
                    continue;
                }
                if let Some(cw) = t.child_wait {
                    if let Some(th) = t.thread.into_handle() {
                        child_wait_tick(lua, th, cw);
                    }
                    continue;
                }
                let args = t.args.unwrap_or_else(|| {
                    let real = if fixed_step {
                        0.0
                    } else {
                        wall_now.saturating_duration_since(t.wall).as_secs_f64()
                    };
                    let el = (now - t.started).max(real);
                    if t.legacy {
                        vec![Value::Number(el), Value::Number(now)]
                    } else {
                        vec![Value::Number(el)]
                    }
                });
                match t.thread {
                    SchedThread::Handle(th) => resume_thread_timed(lua, &th, args),
                    SchedThread::Slot { state: co, slot } => {
                        resume_state(lua, co, args);
                        if let Some(tbl) = &sched_tbl {
                            let _ = tbl.raw_set(slot, Value::Nil);
                        }
                        if let Ok(mut s) = sched(lua) {
                            s.free_slot(slot);
                        }
                    }
                }
            }
        } else {
            while let Some((tid, t)) = sched(lua).ok().and_then(|mut s| s.pop_ready(&mut freed_slots)) {
                if t.legacy && budgeted && started.elapsed() >= LEGACY_TIMER_BUDGET {
                    if let Ok(mut s) = sched(lua) {
                        s.push_back_timer(tid, t);
                        while s.ready.front().is_some_and(|(_, t)| t.legacy) {
                            if let Some((nid, next)) = s.pop_ready(&mut freed_slots) {
                                s.push_back_timer(nid, next);
                            }
                        }
                    }
                    continue;
                }
                if let Some(cw) = t.child_wait {
                    if let Some(th) = t.thread.into_handle() {
                        child_wait_tick(lua, th, cw);
                    }
                    continue;
                }
                let args = t.args.unwrap_or_else(|| {
                    let real = if fixed_step {
                        0.0
                    } else {
                        wall_now.saturating_duration_since(t.wall).as_secs_f64()
                    };
                    let el = (now - t.started).max(real);
                    if t.legacy {
                        vec![Value::Number(el), Value::Number(now)]
                    } else {
                        vec![Value::Number(el)]
                    }
                });
                match t.thread {
                    SchedThread::Handle(th) => {
                        crate::script_profiler::with_entry(
                            crate::script_profiler::EntryKind::Timer,
                            || (None, None),
                            || resume_thread_timed(lua, &th, args),
                        );
                    }
                    SchedThread::Slot { state: co, slot } => {
                        resume_state(lua, co, args);
                        if let Some(tbl) = &sched_tbl {
                            let _ = tbl.raw_set(slot, Value::Nil);
                        }
                        if let Ok(mut s) = sched(lua) {
                            s.free_slot(slot);
                        }
                    }
                }
            }
        }
        if outermost {
            end_budget(lua);
        }
        clear_sched_slots(lua, &freed_slots);
    }

    /// Frees unparented instances no script can reach any more, as Roblox's
    /// garbage collector does: an instance out of the DataModel goes away
    /// with its subtree once no Lua value of it or of any descendant is left
    /// (Destroy only unparents, locks Parent and drops the connections).
    /// Before this, everything ever made stayed in the DOM: the Death
    /// Machine's tracers, bullet holes and impact parts piled up for as long
    /// as Play ran (a live place, RSS past 24 GB). `pinned` keeps instances the
    /// play session still needs (replication pairs). Looks at no more than
    /// `budget` instances; returns the ones freed, after marking each in the
    /// document's journal so every reader drops it.
    pub fn collect(&self, pinned: &dyn Fn(Ref) -> bool, budget: usize) -> Vec<Ref> {
        let lua = &self.lua;
        crate::sharedtable::prune_originals(lua);
        // Instances an Actor's VM still holds stay, as this VM's own do.
        let (actor_roots, actor_fresh) = actor_scheduler::roots(lua);
        let Some(mut c) = lua.app_data_mut::<Cache>() else {
            return Vec::new();
        };
        let Some(mut w) = lua.app_data_mut::<World>() else {
            return Vec::new();
        };
        if w.doc.is_none() {
            return Vec::new();
        }
        for r in c.fresh.drain(..).chain(actor_fresh) {
            if w.d().dom.get_by_ref(r).is_some_and(|i| i.parent().is_none()) {
                if w.orphans.insert(r) && !w.gc_queue.is_empty() {
                    w.gc_queue.push(r);
                }
            }
        }
        // Many new unparented instances since the last pass: garbage is
        // being made, so the Luau collector is stepped at the fast rate
        // (`gc_step`). A trickle (a GUI script swapping a few labels) isn't.
        let arrived = w.orphans.len().saturating_sub(w.orphans_seen) >= mech::GC_BUSY_ORPHANS;
        w.gc_cut = false;
        if w.orphans.is_empty() {
            w.gc_queue.clear();
            w.orphans_seen = 0;
            w.gc_busy = false;
            return Vec::new();
        }
        if w.gc_queue.is_empty() {
            let World { gc_queue, orphans, .. } = &mut *w;
            gc_queue.extend(orphans.iter().copied());
        }
        let root = w.d().dom.root_ref();
        let mut looked = 0usize;
        let mut freed: Vec<Ref> = Vec::new();
        let mut subtree = Vec::new();
        let mut internal = HashMap::<Ref, usize>::new();
        let started = Instant::now();
        let limit = Duration::from_secs_f64(mech::GC_PASS_MS / 1000.0);
        let deterministic = rbx_dom_weak::deterministic();
        while let Some(r) = w.gc_queue.pop() {
            if looked >= budget {
                w.gc_queue.push(r);
                break;
            }
            if looked > 0 && !deterministic && started.elapsed() >= limit {
                w.gc_queue.push(r);
                w.gc_cut = true;
                break;
            }
            let d = w.d();
            let Some(i) = d.dom.get_by_ref(r) else {
                w.orphans.remove(&r);
                continue;
            };
            if i.parent().is_some() || r == root {
                // Back in a tree (its new root is checked if that leaves).
                w.orphans.remove(&r);
                continue;
            }
            // Stops at the first instance something still holds: usually
            // the root itself (a template a script keeps unparented), so a
            // held subtree costs one lookup, not a walk of all of it. A
            // live Place A match keeps whole map pieces this way: walking them
            // every pass was 45-70 ms twice a second.
            let held = |x: Ref| {
                pinned(x)
                    || actor_roots.contains(&x)
                    || c.slots.get(&x).is_some_and(|slot| {
                        // Slots contain only userdata or nil. Luau's
                        // truth test avoids rooting each checked userdata.
                        c.weak.as_ref().is_some_and(|t| t.raw_get::<bool>(*slot).unwrap_or(false))
                    })
            };
            looked += 1;
            if held(r) {
                continue;
            }
            // The same list also queues the next nodes in breadth-first
            // order. Held roots and most transient leaf instances need
            // no traversal or per-candidate allocation.
            subtree.clear();
            subtree.push(r);
            subtree.extend_from_slice(i.children());
            let mut next = 1;
            while let Some(&x) = subtree.get(next) {
                let Some(child) = d.dom.get_by_ref(x) else {
                    subtree.truncate(next);
                    break;
                };
                looked += 1;
                if held(x) {
                    break;
                }
                subtree.extend_from_slice(child.children());
                next += 1;
            }
            if next != subtree.len() {
                continue;
            }
            // Only incoming references from outside this detached tree keep it
            // alive. A Beam and its Attachments, for example, die together.
            // Reuse scratch space and skip edge counting for unreferenced trees.
            if subtree.iter().any(|x| w.prop_ref_counts.contains_key(x)) {
                internal.clear();
                for owner in &subtree {
                    if let Some(edges) = w.prop_ref_edges.get(owner) {
                        for &(_, target) in edges {
                            *internal.entry(target).or_default() += 1;
                        }
                    }
                }
                if subtree.iter().any(|x| {
                    w.prop_ref_counts.get(x).copied().unwrap_or(0)
                        > internal.get(x).copied().unwrap_or(0)
                }) {
                    continue;
                }
            }
            w.orphans.remove(&r);
            let dm = w.dm();
            for x in &subtree {
                dm.mark_tree(*x);
            }
            dm.dom.destroy(r);
            for x in &subtree {
                if let Some(slot) = c.slots.remove(x) {
                    if let Some(t) = c.weak.as_ref() {
                        let _ = t.raw_set(slot, Value::Nil);
                    }
                    if let Some(t) = c.sigs.as_ref() {
                        let _ = t.raw_set(slot, Value::Nil);
                    }
                }
                w.destroyed.remove(x);
                w.velocities.remove(x);
                w.humanoid_states.remove(x);
                w.states_disabled.remove(x);
                w.desc_rig.remove(x);
                w.listening.remove(x);
                w.forget_layout_listener(*x);
                w.abs_seen.remove(x);
                w.scroll_seen.remove(x);
                w.abs_memo.remove(x);
                w.text_memo.remove(x);
                w.abs_stamps.remove(x);
                w.abs_holders.remove(x);
                w.started.remove(x);
                w.orphans.remove(x);
                w.input.sound_pos.remove(x);
                if let Some(edges) = w.prop_ref_edges.remove(x) {
                    for (_, target) in edges {
                        release_prop_ref(&mut w.prop_ref_counts, target);
                    }
                }
                w.input.sound_len.remove(x);
                w.input.sound_playing.remove(x);
                w.input.sound_paused.remove(x);
                if w.input.gui_layout.remove(x).is_some() && w.input.gui_layout_gen != 0 {
                    w.input.gui_layout_gen = w.input.gui_layout_gen.wrapping_add(1).max(1);
                }
            }
            freed.extend_from_slice(&subtree);
        }
        w.orphans_seen = w.orphans.len();
        w.gc_busy = arrived || freed.len() >= mech::GC_BUSY_ORPHANS;
        if freed.is_empty() {
            return freed;
        }
        w.freed += freed.len() as u64;
        w.structure_changed = true;
        let gone: HashSet<Ref> = freed.iter().copied().collect();
        // (`once_fired` only holds keys that were in `has_once`.)
        if !w.has_once.is_empty() {
            w.has_once.retain(|(r, _)| !gone.contains(r));
            w.once_fired.retain(|(r, _), _| !gone.contains(r));
        }
        c.callbacks.retain(|(r, _), _| !gone.contains(r));
        drop(c);
        drop(w);
        if let Some(mut s) = lua.app_data_mut::<Signals>() {
            for &r in &freed {
                let Some(names) = s.conn_names.remove(&r) else { continue };
                for name in names {
                    let key = (r, name);
                    if let Some(arc) = s.conns.remove(&key) {
                        for conn in arc.iter() {
                            s.forget_connection(&key, conn.owner);
                        }
                    }
                }
            }
            s.waiters.retain(|(r, _), _| !gone.contains(r));
            s.remote_queue.retain(|(r, _), _| !gone.contains(r));
            s.remote_queue_warned.retain(|(r, _)| !gone.contains(r));
        }
        domains::anim::forget_freed(lua, &freed);
        if let Some(mut ix) = lua.app_data_mut::<ChildIndex>() {
            for r in &freed {
                ix.by_parent.remove(r);
            }
        }
        domains::world::forget_collected(lua, &freed);
        freed
    }

    /// Steps the Luau collector by this frame's share of a cycle. Roblox's
    /// collector runs all the time; Luau's runs as scripts allocate, so a
    /// quiet script could keep dead values (and the unparented instances
    /// behind them, which `collect` frees) for long. While many unparented
    /// instances keep arriving or going (`World::gc_busy`), a cycle (and
    /// with it the weak cache's dead entries) takes GC_CYCLE_PASSES
    /// collector intervals whatever the heap's size; while the only ones
    /// watched are those scripts still hold (cached templates: nothing to
    /// free), GC_IDLE_CYCLE_S. The work is spread over the frames, and no
    /// frame does more than Studio's LuauGc job does in one
    /// (GC_FRAME_MAX_KB; a huge heap's cycle takes longer instead): one
    /// step of heap / 2 (up to 16 MB) per pass was a 10-14 ms frame twice a
    /// second in Place E, 16 ms (89 ms at worst) in a Place A match.
    /// Full garbage collection cycle (used on mobile browsers after Play
    /// startup to reclaim script-compilation & bootstrap temporary allocations).
    pub fn gc_collect(&self) {
        let _ = self.lua.gc_collect();
        // Second pass sweeps weak-table entries & userdata finalized by pass 1.
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let _ = self.lua.gc_collect();
    }

    /// Nothing to do while no unparented instance is watched (except on mobile
    /// browsers, where incremental GC keeps transient Luau heap growth flat).
    pub fn gc_step(&self, dt: f64) {
        let lua = &self.lua;
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let mobile = false;
        let Some(busy) = lua
            .app_data_ref::<World>()
            .filter(|w| w.doc.is_some() && (mobile || !w.orphans.is_empty()))
            .map(|w| w.gc_busy)
        else {
            return;
        };
        let heap_kb = (lua.used_memory() / 1024) as f64;
        let kb = if busy {
            let pass_kb = (heap_kb / mech::GC_CYCLE_PASSES as f64)
                .clamp(mech::GC_STEP_MIN_KB as f64, mech::GC_STEP_MAX_KB as f64);
            pass_kb * (dt / mech::GC_INTERVAL).clamp(0.0, 1.0)
        } else {
            heap_kb * (dt / mech::GC_IDLE_CYCLE_S).clamp(0.0, 1.0)
        };
        let frame_max_kb = if cfg!(any(target_os = "ios", target_os = "android")) && heap_kb > 150_000.0 {
            // Allow up to 1 MiB/frame of incremental GC when a large iOS place's
            // Luau heap exceeds 150 MiB so GC keeps pace at 15–30 FPS.
            1024.0
        } else {
            mech::GC_FRAME_MAX_KB
        };
        let kb = kb.ceil().clamp(1.0, frame_max_kb);
        let _ = unsafe {
            lua.exec_raw::<()>((), |state| {
                mlua::ffi::lua_gc(state, mlua::ffi::LUA_GCSTEP, kb as std::ffi::c_int);
            })
        };
    }

    /// Instances with a slot in the Lua value cache (bounded by the ones
    /// alive: a freed instance gives its slot back).
    pub fn lua_slots(&self) -> usize {
        self.lua.app_data_ref::<Cache>().map(|c| c.slots.len()).unwrap_or(0)
    }

    /// An instance the engine itself took out of the tree (a fallen part):
    /// the collector frees it once scripts can't reach it.
    pub fn note_orphan(&self, r: Ref) {
        if let Some(mut c) = self.lua.app_data_mut::<Cache>() {
            c.fresh.push(r);
        }
    }

    /// Lua-side counts for RUSTUDIO_MEMSTATS: (DOM instances reachable from
    /// the root, unparented instances being watched, instances freed so far,
    /// Lua values cached, connections, waiters, timers, Lua heap KB).
    pub fn mem_stats(&self) -> String {
        let lua = &self.lua;
        let (tree, orphans, freed, destroyed) = lua
            .app_data_ref::<World>()
            .and_then(|w| {
                let d = w.doc.as_ref()?;
                Some((d.dom.descendants().count(), w.orphans.len(), w.freed, w.destroyed.len()))
            })
            .unwrap_or_default();
        let (slots, _, cbs) = lua
            .app_data_ref::<Cache>()
            .map(|c| (c.slots.len(), 0usize, c.callbacks.len()))
            .unwrap_or_default();
        let (conns, waiters) = lua
            .app_data_ref::<Signals>()
            .map(|s| (s.conns.values().map(|v| v.len()).sum::<usize>(), s.waiters.values().map(|v| v.len()).sum::<usize>()))
            .unwrap_or_default();
        let (timers, deferred) = lua
            .app_data_ref::<Sched>()
            .map(|s| (s.timer_count(), s.deferred.len()))
            .unwrap_or_default();
        format!(
            "tree={tree} orphans={orphans} freed={freed} destroyed={destroyed} luavals={slots} cbs={cbs} conns={conns} waiters={waiters} timers={timers} deferred={deferred} luakb={}",
            lua.used_memory() / 1024
        )
    }

    /// Runs deferred threads and queued signal fires until both are empty.
    pub fn dispatch(&self) {
        self.dispatch_rounds(mech::MAX_DISPATCH_ROUNDS);
    }

    /// Runs deferred threads and queued signal fires for at most `max_rounds` rounds.
    pub fn dispatch_rounds(&self, max_rounds: usize) {
        let _flush = FloatFlushGuard::enter();
        let lua = &self.lua;
        for _ in 0..max_rounds {
            if let Err(e) = domains::web_social::purchase::drain_disconnects(lua) {
                report(lua, &e);
            }
            actor_vm::drain_foreign_disconnects(lua);
            // Every Actor VM's pending work (messages, fires it listens to,
            // its serial and parallel phases): actor_scheduler.rs.
            let actors_ran = actor_scheduler::pump(lua);
            let starting: Vec<Ref> = lua
                .app_data_mut::<World>()
                .filter(|w| w.actor_owner.is_none())
                .map(|mut w| std::mem::take(&mut w.to_start))
                .unwrap_or_default();
            {
                let _sc = rustudio_core::bench::scope("dis_start");
                for s in starting {
                    let still = world(lua).map(|w| w.runs_here(s)).unwrap_or(false);
                    if still {
                        self.run_script(s);
                    }
                }
            }
            let mut freed_slots = Vec::new();
            let deferred: Vec<(SchedThread, Vec<Value>)> = sched(lua)
                .map(|mut s| s.drain_deferred(&mut freed_slots))
                .unwrap_or_default();
            clear_sched_slots(lua, &freed_slots);
            // Fires made outside any script call (engine steps, input) that
            // the place runs immediately: run them first, at this point.
            {
                let _sc = rustudio_core::bench::scope("dis_immediate");
                signal_timing::flush_immediate(lua);
            }
            let events: Vec<(Ref, rbx_dom_weak::Ustr, Vec<Value>, u64, u32)> = lua
                .app_data_mut::<World>()
                .map(|mut w| std::mem::take(&mut w.events))
                .unwrap_or_default();
            // Threads the immediate fires just deferred (a handler's
            // task.defer) run in this cycle too, as Roblox drains its
            // deferred queue before the invocation point ends.
            let more = || {
                sched(lua).is_ok_and(|s| !s.deferred.is_empty())
                    || lua.app_data_ref::<World>().is_some_and(|w| w.actor_owner.is_none() && !w.to_start.is_empty())
            };
            if deferred.is_empty() && events.is_empty() && !more() && !actors_ran {
                if let Ok(mut s) = signals(lua) {
                    let ancestry = rustudio_core::ukey!("AncestryChanged");
                    for (r, (_, list)) in std::mem::take(&mut s.destroyed_ancestry) {
                        let key = (r, ancestry);
                        for conn in list {
                            s.forget_connection(&key, conn.owner);
                        }
                    }
                }
                return;
            }
            let _sc = rustudio_core::bench::scope("dis_events");
            rustudio_core::bench::add("count: dis_events_n", events.len() as f64, 1);
            for (r, name, args, seq, depth) in events {
                if name.as_str().starts_with('\0') {
                    domains::anim::run_hook(lua, name.as_str(), &args);
                    continue;
                }
                signal_timing::deliver_deferred(lua, r, name, args, seq, depth);
            }
            drop(_sc);
            let _sc = rustudio_core::bench::scope("dis_deferred");
            if !deferred.is_empty() {
                let fast_def = !rustudio_core::bench::lua_prof_on()
                    && !crate::script_profiler::on()
                    && !rustudio_core::bench::hitch_on()
                    && !in_actor_vm(lua);
                let sched_tbl = lua.named_registry_value::<Table>("rs_sched_threads").ok();
                let outermost = if fast_def { begin_budget(lua) } else { false };
                let mut done_slots: Vec<i32> = Vec::new();
                if fast_def && deferred.iter().all(|(_, a)| a.is_empty()) {
                    let mut batch_errors: Vec<(*mut mlua::ffi::lua_State, mlua::Error)> = Vec::new();
                    unsafe {
                        lua.exec_raw_lua(|raw| {
                            use mlua::ffi;
                            let cur = raw.state();
                            let has_tbl = sched_tbl.as_ref().is_some_and(|t| raw.push(t).is_ok());
                            let tbl_idx = if has_tbl { ffi::lua_gettop(cur) } else { 0 };
                            for (th, _args) in deferred {
                                let co = th.state();
                                let slot_opt = th.slot();
                                let cs = ffi::lua_costatus(cur, co);
                                if cs == ffi::LUA_COSUS {
                                    let mut nres: std::ffi::c_int = 0;
                                    let st = ffi::lua_resume(co, cur, 0, &mut nres);
                                    if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                                        ffi::lua_settop(co, 0);
                                    } else {
                                        batch_errors.push((co, raw.rs_pop_error(co, st)));
                                    }
                                } else if matches!(cs, ffi::LUA_CONOR | ffi::LUA_CORUN | ffi::LUA_COERR) {
                                    batch_errors.push((
                                        co,
                                        mlua::Error::RuntimeError("cannot resume non-suspended coroutine".into()),
                                    ));
                                }
                                if let Some(slot) = slot_opt {
                                    if has_tbl {
                                        ffi::lua_pushnil(cur);
                                        ffi::lua_rawseti(cur, tbl_idx, slot as _);
                                    }
                                    done_slots.push(slot);
                                }
                            }
                            if has_tbl {
                                ffi::lua_pop(cur, 1);
                            }
                        });
                    }
                    for (co, err) in batch_errors {
                        report_frames(lua, &err, thread_frames_state(lua, co));
                    }
                    if !done_slots.is_empty() {
                        unsafe {
                            lua.with_app_data_mut::<Sched, _>(|s| {
                                for slot in done_slots {
                                    s.free_slot(slot);
                                }
                            });
                        }
                    }
                } else {
                    for (th, args) in deferred {
                        match th {
                            SchedThread::Handle(th) => {
                                crate::script_profiler::with_entry(
                                    crate::script_profiler::EntryKind::Deferred,
                                    || (None, None),
                                    || resume_thread_timed(lua, &th, args),
                                );
                            }
                            SchedThread::Slot { state: co, slot } => {
                                resume_state(lua, co, args);
                                done_slots.push(slot);
                            }
                        }
                    }
                    if !done_slots.is_empty() {
                        if let Some(tbl) = &sched_tbl {
                            for &slot in &done_slots {
                                let _ = tbl.raw_set(slot, Value::Nil);
                            }
                        }
                        if let Ok(mut s) = sched(lua) {
                            for slot in done_slots {
                                s.free_slot(slot);
                            }
                        }
                    }
                }
                if outermost {
                    end_budget(lua);
                }
            }
            drop(_sc);
        }
        if max_rounds >= mech::MAX_DISPATCH_ROUNDS {
            if let Some(mut w) = lua.app_data_mut::<World>() {
                w.output.push((
                    Level::Warn,
                    "Too many chained signal fires in one frame; the rest run next frame".into(),
                ));
            }
        }
    }

    /// Fires an event and immediately delivers its deferred listeners before
    /// draining any remaining deferred threads/events (used for Heartbeat).
    pub fn fire_event_now_then_dispatch(&self, r: Ref, name: &str, args: Vec<Value>) {
        self.fire(r, name, args);
        let events: Vec<(Ref, rbx_dom_weak::Ustr, Vec<Value>, u64, u32)> = self
            .lua
            .app_data_mut::<World>()
            .map(|mut w| std::mem::take(&mut w.events))
            .unwrap_or_default();
        for (er, ename, eargs, seq, depth) in events {
            if ename.as_str().starts_with('\0') {
                domains::anim::run_hook(&self.lua, ename.as_str(), &eargs);
                continue;
            }
            signal_timing::deliver_deferred(&self.lua, er, ename, eargs, seq, depth);
        }
        self.dispatch();
    }
}

/// The Luau frames of a thread stopped by an error, innermost first:
/// (chunk name, line, function name), read with Luau's own
/// `debug.traceback(thread)` ("Name:3 function f" / "Name:6" / "[C] function
/// error"). C frames and rustudio's own chunks are left out, as Studio's
/// stack printer skips frames without a line.
fn thread_frames(lua: &Lua, th: &Thread) -> Vec<(String, u32, Option<String>)> {
    // debug.traceback(thread) uses this VM function with level zero for
    // a stopped thread. Read it directly so reporting an error never calls
    // a Lua global or converts the thread through a second Lua invocation.
    let _scope = rustudio_core::bench::scope("script_traceback");
    // SAFETY: exec_raw puts the supplied Thread on the protected call's
    // stack. The native formatter leaves its result above that argument.
    let tb = unsafe {
        lua.exec_raw::<String>(th.clone(), |state| {
            let thread = mlua::ffi::lua_tothread(state, 1);
            let level = i32::from(state == thread);
            mlua::ffi::luaL_traceback_(state, thread, std::ptr::null(), level);
            mlua::ffi::lua_remove(state, 1);
        })
    };
    tb.map(|s| s.lines().filter_map(parse_frame).collect()).unwrap_or_default()
}

fn thread_frames_state(lua: &Lua, thread: *mut mlua::ffi::lua_State) -> Vec<(String, u32, Option<String>)> {
    let _scope = rustudio_core::bench::scope("script_traceback");
    let tb = unsafe {
        lua.exec_raw::<String>((), |state| {
            let level = i32::from(state == thread);
            mlua::ffi::luaL_traceback_(state, thread, std::ptr::null(), level);
        })
    };
    tb.map(|s| s.lines().filter_map(parse_frame).collect()).unwrap_or_default()
}

/// Whether this is an Actor's VM (actor_vm.rs): its threads resume
/// through `resume` (actor_vm::route), never a raw fast path.
#[inline(always)]
pub(crate) fn in_actor_vm(lua: &Lua) -> bool {
    unsafe { lua.with_fast_slot_ref::<SLOT_WORLD, World, _>(|w| w.actor_owner.is_some()) }
        .unwrap_or_else(|| lua.app_data_ref::<actor_vm::Local>().is_some())
}

/// The `Thread` handle of suspended coroutine `co`.
fn thread_of_state(lua: &Lua, co: *mut mlua::ffi::lua_State) -> mlua::Result<Thread> {
    unsafe {
        lua.exec_raw::<Thread>((), |l| {
            mlua::ffi::luaL_checkstack(co, 1, std::ptr::null());
            mlua::ffi::lua_pushthread(co);
            mlua::ffi::lua_xmove(co, l, 1);
        })
    }
}

fn resume_state(lua: &Lua, co: *mut mlua::ffi::lua_State, args: Vec<Value>) {
    use mlua::ffi;
    if in_actor_vm(lua) {
        match thread_of_state(lua, co) {
            Ok(th) => resume(lua, &th, args),
            Err(e) => report(lua, &e),
        }
        return;
    }
    let outermost = begin_budget(lua);
    let err_opt = unsafe {
        lua.exec_raw_lua(|raw| {
            let cur = raw.state();
            let cs = ffi::lua_costatus(cur, co);
            if cs != ffi::LUA_COSUS {
                return if matches!(cs, ffi::LUA_CONOR | ffi::LUA_CORUN | ffi::LUA_COERR) {
                    Some(mlua::Error::RuntimeError("cannot resume non-suspended coroutine".into()))
                } else {
                    None
                };
            }
            let nargs = args.len() as std::ffi::c_int;
            if nargs > 0 {
                ffi::luaL_checkstack(co, nargs + 2, std::ptr::null());
                for v in &args {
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
            }
            let mut nres: std::ffi::c_int = 0;
            let st = ffi::lua_resume(co, cur, nargs, &mut nres);
            if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                ffi::lua_settop(co, 0);
                None
            } else {
                Some(raw.rs_pop_error(co, st))
            }
        })
    };
    if outermost {
        end_budget(lua);
    }
    if let Some(err) = err_opt {
        report_frames(lua, &err, thread_frames_state(lua, co));
    }
}

fn parse_frame(l: &str) -> Option<(String, u32, Option<String>)> {
    let l = l.trim();
    let (loc, func) = match l.split_once(" function ") {
        Some((a, f)) => (a, Some(f.trim().to_string()).filter(|f| !f.is_empty())),
        None => (l, None),
    };
    let (path, line) = loc.rsplit_once(':')?;
    let line = line.trim().parse().ok()?;
    (!path.starts_with('[') && !path.starts_with("rustudio.")).then(|| (path.to_string(), line, func))
}

fn report(lua: &Lua, e: &mlua::Error) {
    report_frames(lua, e, Vec::new());
}

/// Output for a script error, as Studio prints it: the error,
/// then in blue "Stack Begin", one "Script '{}', Line {} - function {}" (or
/// "Script '{}', Line {}" when the frame has no function name) per Luau
/// frame, "Stack End". With no frames known, the error's own "Name:line".
fn report_frames(lua: &Lua, e: &mlua::Error, mut frames: Vec<(String, u32, Option<String>)>) {
    let _scope = rustudio_core::bench::scope("script_error_report");
    let raw_msg = describe_error(e);
    let msg = if raw_msg.is_empty()
        || matches!(raw_msg.as_str(), "nil" | "true" | "false" | "<nil>")
        || raw_msg.starts_with("table: 0x")
        || raw_msg.starts_with("userdata: 0x")
        || raw_msg.starts_with("function: 0x")
        || raw_msg.starts_with("thread: 0x")
        || raw_msg.starts_with("buffer: 0x")
        || raw_msg.starts_with("<table ")
        || raw_msg.starts_with("<userdata ")
        || raw_msg.starts_with("<function ")
        || raw_msg.starts_with("<thread ")
        || raw_msg.starts_with("<buffer ")
        || raw_msg.starts_with("vector(")
    {
        "Error occurred, no output from Luau.".to_string()
    } else {
        raw_msg
    };
    if frames.is_empty() {
        if let Some((path, line)) = error_origin(&msg) {
            frames.push((path.to_string(), line, None));
        } else if let Some((path, line)) = callback_origin(e) {
            frames.push((path, line, None));
        }
    }
    let fallback_script = security::current_script(lua);
    let target = {
        let Some(mut w) = lua.app_data_mut::<World>() else { return };
        if w.mode == RunMode::Edit {
            w.output.push((Level::Error, msg.clone()));
            let mark = STACK_MARK;
            w.output.push((Level::Info, format!("{mark}Stack Begin")));
            for (path, line, func) in &frames {
                let text = match func {
                    Some(f) => format!("Script '{path}', Line {line} - function {f}"),
                    None => format!("Script '{path}', Line {line}"),
                };
                w.output.push((Level::Info, format!("{mark}{text}  —  {path}:{line}")));
            }
            w.output.push((Level::Info, format!("{mark}Stack End")));
        } else {
            let mut combined = format!("{msg}\n    Stack Begin");
            for (path, line, func) in &frames {
                match func {
                    Some(f) => combined.push_str(&format!("\n    Script '{path}', Line {line} - function {f}")),
                    None => combined.push_str(&format!("\n    Script '{path}', Line {line}")),
                }
            }
            combined.push_str("\n    Stack End");
            w.output.push((Level::Error, combined));
        }
        // ScriptContext.Error(message, stackTrace, script): the script from
        // the message's "Full.Name:line:" prefix when it resolves.
        w.doc.as_ref().and_then(|d| {
            let root = d.dom.root_ref();
            let sc = d.find_child(root, "ScriptContext")?;
            if !w.listening.contains(&sc) {
                rustudio_core::telemetry::fired("Error");
                return None;
            }
            // An engine error has no prefix: the innermost frame's script.
            let path = match error_origin(&msg) {
                Some((p, _)) => p,
                None => frames.first().map(|f| f.0.as_str()).unwrap_or(""),
            };
            if path.is_empty() {
                return Some((sc, fallback_script.filter(|&r| d.exists(r))));
            }
            let mut cur = root;
            let mut found = !path.is_empty();
            for name in path.split('.') {
                let next = d
                    .dom
                    .get_by_ref(cur)
                    .and_then(|parent| {
                        parent
                            .children()
                            .iter()
                            .copied()
                            .find(|&c| d.dom.get_by_ref(c).is_some_and(|ch| ch.name == name))
                    })
                    .or_else(|| d.find_child(cur, name));
                match next {
                    Some(c) => cur = c,
                    None => {
                        found = false;
                        break;
                    }
                }
            }
            Some((sc, found.then_some(cur)))
        })
    };
    if let Some((sc, script)) = target {
        // The stack trace as Studio passes it: "Full.Name, line N\n" per
        // frame (" - function f" when named).
        let trace: String = frames
            .iter()
            .map(|(path, line, func)| match func {
                Some(f) => format!("{path}, line {line} - function {f}\n"),
                None => format!("{path}, line {line}\n"),
            })
            .collect();
        let args = (|| -> mlua::Result<Vec<Value>> {
            Ok(vec![
                Value::String(lua.create_string(&msg)?),
                Value::String(lua.create_string(&trace)?),
                match script {
                    Some(s) => inst_value(lua, s)?,
                    None => Value::Nil,
                },
            ])
        })();
        if let (Ok(args), Some(mut w)) = (args, lua.app_data_mut::<World>()) {
            w.fire(sc, "Error", args);
        }
    }
}

/// A bench key for a name (event, global).
fn name_key(name: &str) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    h.finish() as usize
}

/// "Chunk:line" where a function is defined (bench labels).
fn function_label(f: &Function) -> String {
    let i = f.info();
    format!(
        "{}:{}",
        i.short_src.or(i.source).unwrap_or_default().trim_start_matches('='),
        i.line_defined.unwrap_or(0)
    )
}

/// "Chunk:line" where a suspended thread is waiting (bench labels): the
/// first frame outside rustudio's own chunks (wait / task.wait). A thread
/// not started yet (a signal's handler, a spawned function) has no frames:
/// it is named by the function waiting on its stack, where it is defined.
fn thread_label(lua: &Lua, th: &Thread) -> String {
    let Ok(info) = lua
        .globals()
        .get::<Table>("debug")
        .and_then(|d| d.get::<Function>("info"))
    else {
        return "(resume) ?".to_string();
    };
    for level in 1..6 {
        match info.call::<(Option<String>, Option<i64>)>((th.clone(), level, "sl")) {
            Ok((Some(src), line))
                if !src.trim_start_matches('=').starts_with("rustudio.") && !src.starts_with('[') =>
            {
                return format!("(resume) {}:{}", src.trim_start_matches('='), line.unwrap_or(0));
            }
            Ok((Some(_), _)) => continue,
            _ => break,
        }
    }
    unstarted_label(th).unwrap_or_else(|| "(resume) ?".to_string())
}

/// The function at the bottom of a thread's stack, "chunk:line defined",
/// when it is Lua outside rustudio's chunks.
fn unstarted_label(th: &Thread) -> Option<String> {
    // SAFETY: a Thread's pointer is its lua_State, alive while `th` is; the
    // index stays within its stack and getinfo only reads.
    unsafe {
        let l = th.to_pointer() as *mut mlua::ffi::lua_State;
        let n = mlua::ffi::lua_gettop(l);
        if n < 1 {
            return None;
        }
        let mut ar: mlua::ffi::lua_Debug = std::mem::zeroed();
        if mlua::ffi::lua_getinfo(l, -n, c"sl".as_ptr(), &mut ar) == 0 || ar.source.is_null() {
            return None;
        }
        let src = std::ffi::CStr::from_ptr(ar.source).to_string_lossy();
        let src = src.trim_start_matches(['=', '@']);
        (!src.starts_with('[') && !src.starts_with("rustudio.")).then(|| format!("(resume) {src}:{}", ar.linedefined))
    }
}

thread_local! {
    /// A CoreScript thread is being resumed (its time counts once in
    /// `lua_core`).
    static CORE_RESUMING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `resume`, timed per thread while a bench runs. A new thread is labelled
/// before it runs: once resumed it may have finished, and a finished
/// thread's stack names nothing ("(resume) ?").
fn resume_thread_timed(lua: &Lua, th: &Thread, args: Vec<Value>) {
    if rustudio_core::bench::lua_prof_on() && th.status() == ThreadStatus::Resumable {
        let key = th.to_pointer() as usize;
        let pre = (!rustudio_core::bench::lua_seen(key)).then(|| thread_label(lua, th));
        rustudio_core::bench::lua_timed(key, || pre.filter(|l| l != "(resume) ?").unwrap_or_else(|| thread_label(lua, th)), || resume(lua, th, args))
    } else {
        resume(lua, th, args)
    }
}

/// One frame's tick of a WaitForChild still waiting (`ChildWait`), run where
/// the prelude's Lua ticker ran (a timer due each frame): resumes the waiting
/// thread only when what it checks on waking is due (the child there by name,
/// the timeout passed, the warning's time come) instead of resuming a ticker
/// and the waiter every frame, then ticks again next frame while it waits.
/// A waiter that died waiting (task.cancel, an error) loses its ChildAdded
/// connection, as the ticker disconnected it.
fn child_wait_tick(lua: &Lua, th: Thread, mut cw: Box<ChildWait>) {
    if !sched(lua).is_ok_and(|s| s.child_waits.contains(&cw.id)) {
        return;
    }
    let dead = |th: &Thread| matches!(th.status(), ThreadStatus::Finished | ThreadStatus::Error);
    if th.status() == ThreadStatus::Resumable {
        let Ok((time, edit)) = world(lua).map(|w| (w.time, w.mode == RunMode::Edit)) else { return };
        // (time() as the waiter reads it: 0 in the edit DataModel)
        let elapsed = if edit { 0.0 } else { time } - cw.start;
        let warn = matches!(cw.timeout, ChildWaitTimeout::None) && !cw.warned && elapsed >= cw.warn_after;
        let due = warn
            || match cw.timeout {
                ChildWaitTimeout::After(t) => elapsed >= t,
                ChildWaitTimeout::Invalid => true,
                ChildWaitTimeout::None => false,
            }
            // (FindFirstChild as the waiter calls it: at its identity, which
            // decides whether a hidden service answers on `game`; an error
            // is the waiter's to raise)
            || security::with_main_identity(lua, security::of(&th), || find_named_child(lua, cw.parent, &cw.key))
                .map_or(true, |c| c.is_some());
        if due {
            cw.warned |= warn;
            crate::script_profiler::with_entry(
                crate::script_profiler::EntryKind::Timer,
                || (None, None),
                || resume_thread_timed(lua, &th, Vec::new()),
            );
        }
    }
    let Ok(mut s) = sched(lua) else { return };
    if !s.child_waits.contains(&cw.id) {
        return;
    }
    if dead(&th) {
        s.child_waits.remove(&cw.id);
        drop(s);
        let _ = match &cw.conn {
            Value::UserData(u) => mlua::ObjectLike::call_method::<()>(u, "Disconnect", ()),
            Value::Table(t) => mlua::ObjectLike::call_method::<()>(t, "Disconnect", ()),
            _ => Ok(()),
        };
        return;
    }
    let Ok(now) = world(lua).map(|w| w.time) else { return };
    s.schedule_child_wait(now, th, cw);
}

/// Fixed AppData slot indices for O(1) VM-thread access via `Lua::rs_fast_app_*`.
pub(crate) const SLOT_WORLD: usize = 0;
pub(crate) const SLOT_CACHE: usize = 1;
pub(crate) const SLOT_SIGNALS: usize = 2;
pub(crate) const SLOT_SCHED: usize = 3;
pub(crate) const SLOT_REENTRY: usize = 4;
pub(crate) const SLOT_BUDGET: usize = 5;
pub(crate) const SLOT_CHILD_INDEX: usize = 6;
pub(crate) const SLOT_FAST_POOL: usize = 7;

/// Starts the script timeout budget if not already active; returns `true` if outermost.
#[inline]
pub(crate) fn begin_budget(lua: &Lua) -> bool {
    unsafe {
        lua.with_fast_slot_mut::<SLOT_BUDGET, Budget, _>(|b| {
            let first = b.start.is_none();
            if first {
                b.start = Some(Instant::now());
            }
            first
        })
        .unwrap_or(false)
    }
}

/// Clears the script timeout budget (for the outermost caller).
#[inline]
pub(crate) fn end_budget(lua: &Lua) {
    unsafe {
        lua.with_fast_slot_mut::<SLOT_BUDGET, Budget, _>(|b| {
            b.start = None;
            b.timed_out = false;
        });
    }
}

/// Starts the script timeout budget directly from a raw `lua_State`.
#[inline]
pub(crate) unsafe fn begin_budget_raw(l: *mut mlua::ffi::lua_State) -> bool {
    Lua::rs_fast_app_mut::<SLOT_BUDGET, Budget, _>(l, |b| {
        let first = b.start.is_none();
        if first {
            b.start = Some(Instant::now());
        }
        first
    })
    .unwrap_or(false)
}

/// Clears the script timeout budget directly from a raw `lua_State`.
#[inline]
pub(crate) unsafe fn end_budget_raw(l: *mut mlua::ffi::lua_State) {
    Lua::rs_fast_app_mut::<SLOT_BUDGET, Budget, _>(l, |b| {
        b.start = None;
        b.timed_out = false;
    });
}

/// Fast direct C `LSignal:Connect(fn)` / `LSignal:Once(fn)` path bypassing the Lua
/// prelude wrapper and `cmeta::simple_namecall`. Pushes inline tagged `LConn` (`CONN_TAG`)
/// onto `l` and returns `true` on success; returns `false` to fall back to the full path.
pub(crate) unsafe fn connect_signal_fast(
    lua: &Lua,
    l: *mut mlua::ffi::lua_State,
    r: Ref,
    uname: rbx_dom_weak::Ustr,
    once: bool,
) -> bool {
    if unsafe { security::is_sandboxed_state(l) } {
        return false;
    }
    let name = uname.as_str();
    // Fast-accept common unrestricted non-remote signals without touching security/remote tables.
    if !matches!(
        name,
        "Event"
            | "Heartbeat"
            | "RenderStepped"
            | "Stepped"
            | "Changed"
            | "ChildAdded"
            | "ChildRemoved"
            | "AncestryChanged"
            | "DescendantAdded"
            | "DescendantRemoving"
    ) && (security::is_restricted_event(name) || is_remote_event_signal(name))
    {
        return false;
    }
    let ident = unsafe { security::ident_of_state(l) };
    let f_script = unsafe { script_of_function_at(l, 2) };
    // A function whose env has a user `script` Instance is never an engine chunk:
    // skip `lua_getinfo` completely in the 99% user-script case.
    let is_eng = if f_script.is_some() {
        false
    } else {
        unsafe { security::is_engine_function_at(l, 2) }
    };
    let owner = if is_eng {
        None
    } else {
        unsafe { security::script_of_state(lua, l) }.or(f_script)
    };
    let env = if is_eng {
        None
    } else {
        unsafe { crate::globals_parity::current_thread_env_at(lua, l, 2) }
    };
    let Some(f) = (unsafe { Lua::rs_func_from_stack(l, 2) }) else {
        return false;
    };
    let key = (r, uname);
    let id = unsafe {
        Lua::rs_fast_app_mut::<SLOT_SIGNALS, Signals, _>(l, |s| {
            s.next_id += 1;
            let id = s.next_id;
            let arc = s.conns.entry(key).or_default();
            let list = std::sync::Arc::make_mut(arc);
            let first = list.is_empty();
            list.push(Conn { id, func: f, f_script, owner, once, ident, env, parallel: false });
            s.note_connection(&key, owner);
            if first {
                s.note_name(r, uname);
            }
            id
        })
    };
    let Some(id) = id else { return false };
    unsafe {
        Lua::rs_fast_app_mut::<SLOT_WORLD, World, _>(l, |w| {
            w.conn_seq = id;
            w.item_changed |= uname == rustudio_core::ukey!("ItemChanged");
            if once {
                w.has_once.insert((r, uname));
            }
            // (Every touch event, and FlagStand.FlagCaptured: the check is
            // note_touch_interest's.)
            w.note_touch_interest(r, name);
            w.note_listener(r, true);
            w.note_actor_listener(r, name, id);
        });
        if mlua::ffi::lua_checkstack(l, 2) == 0 {
            return false;
        }
        let p = mlua::ffi::lua_newuserdatataggedwithmetatable(
            l,
            std::mem::size_of::<LConn>(),
            crate::ltypes::CONN_TAG,
        ) as *mut LConn;
        p.write_unaligned(LConn { key, id });
    }
    true
}

/// Starts closing this side's DataModel, as a Roblox server does when it
/// shuts down (Studio: Stop): each game:BindToClose callback runs on its own
/// thread, at its registrant's identity, with the close reason. The session
/// keeps stepping until close_pending is false or the shutdown deadline.
pub fn begin_close(lua: &Lua, reason: &str) -> mlua::Result<()> {
    let callbacks = {
        let mut w = world(lua)?;
        if w.closing {
            return Ok(());
        }
        w.closing = true;
        std::mem::take(&mut w.close_callbacks)
    };
    let reason: Value = lua
        .load(format!("return Enum.CloseReason.{reason}"))
        .set_name("=rustudio.close")
        .eval()
        .unwrap_or(Value::Nil);
    for (f, ident) in callbacks {
        let th = domains::assets_cloud::scene::create_thread(lua, f)?;
        security::set(&th, ident);
        world(lua)?.close_threads.push(th.clone());
        resume(lua, &th, vec![reason.clone()]);
    }
    Ok(())
}

/// Whether a BindToClose callback is still running (yielded).
pub fn close_pending(lua: &Lua) -> bool {
    world(lua).is_ok_and(|w| w.close_threads.iter().any(|t| t.status() == ThreadStatus::Resumable))
}

/// Resumes a coroutine under the script timeout, routing errors to Output.
pub fn resume(lua: &Lua, th: &Thread, args: Vec<Value>) {
    use mlua::ffi;
    let co = th.state();
    let costatus = unsafe {
        lua.exec_raw_lua(|raw| ffi::lua_costatus(raw.state(), co))
    };
    if costatus != ffi::LUA_COSUS {
        if matches!(costatus, ffi::LUA_CONOR | ffi::LUA_CORUN | ffi::LUA_COERR) {
            report_frames(
                lua,
                &mlua::Error::RuntimeError("cannot resume non-suspended coroutine".into()),
                thread_frames(lua, th),
            );
        }
        return;
    }
    // An Actor's VM runs each thread in the phase it asked for: one wanting
    // the other phase waits for it (actor_vm::route).
    let args = if in_actor_vm(lua) {
        match actor_vm::route(lua, th, args) {
            Ok(Some(args)) => args,
            Ok(None) => return,
            Err(e) => {
                report(lua, &e);
                return;
            }
        }
    } else {
        args
    };
    let outermost = begin_budget(lua);
    let hitch = rustudio_core::bench::hitch_on().then(Instant::now);
    let label = hitch.map(|_| thread_label(lua, th));
    if hitch.is_some() && outermost {
        rustudio_core::bench::hitch_api_take();
    }
    unsafe {
        lua.with_app_data_mut::<ProfileDepth, _>(|p| {
            if !p.0.is_empty() {
                p.0.remove(&(th.to_pointer() as usize));
            }
        });
    }
    let prof = crate::script_profiler::begin_resume(lua, th);
    let core = (rustudio_core::bench::lua_prof_on() && security::of(th) == security::CORE && !CORE_RESUMING.replace(true))
        .then(|| rustudio_core::bench::scope("lua_core"));
    let r: mlua::Result<()> = if hitch.is_none() && prof.is_none() {
        let st = unsafe {
            lua.exec_raw_lua(|raw| {
                let cur = raw.state();
                let nargs = args.len() as std::ffi::c_int;
                if nargs > 0 {
                    ffi::luaL_checkstack(co, nargs + 2, std::ptr::null());
                    for v in &args {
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
                }
                let mut nres: std::ffi::c_int = 0;
                let st = ffi::lua_resume(co, cur, nargs, &mut nres);
                if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                    ffi::lua_settop(co, 0);
                }
                st
            })
        };
        if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
            Ok(())
        } else {
            Err(unsafe {
                lua.exec_raw_lua(|raw| {
                    let ty = ffi::lua_type(co, -1);
                    if matches!(ty, ffi::LUA_TSTRING | ffi::LUA_TNUMBER | ffi::LUA_TUSERDATA) {
                        let err = raw.rs_pop_error(co, st);
                        if ty == ffi::LUA_TUSERDATA && matches!(&err, mlua::Error::RuntimeError(m) if m.starts_with("(error object is a ")) {
                            mlua::Error::RuntimeError("Error occurred, no output from Luau.".into())
                        } else {
                            err
                        }
                    } else {
                        ffi::lua_pop(co, 1);
                        mlua::Error::RuntimeError("Error occurred, no output from Luau.".into())
                    }
                })
            })
        }
    } else {
        th.resume::<()>(MultiValue::from_vec(args))
    };
    if core.is_some() {
        CORE_RESUMING.set(false);
    }
    drop(core);
    if let Some(p) = prof {
        crate::script_profiler::end_resume(p, th.status() != ThreadStatus::Resumable);
    }
    if let (Some(t0), Some(l)) = (hitch, label) {
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if ms > 10.0 {
            let after = thread_label(lua, th);
            let err = r.as_ref().err().map(|e| describe_error(e)).unwrap_or_default();
            eprintln!("HITCH resume {ms:.1} ms {l} / after {after} {err:.200}");
            if outermost && ms > 300.0 {
                for (k, t, n) in rustudio_core::bench::hitch_api_take().into_iter().take(12) {
                    eprintln!("HITCH   {t:.1} ms {n}x {k}");
                }
            }
        }
    }
    if outermost {
        end_budget(lua);
    }
    if let Err(e) = r {
        report_frames(lua, &e, thread_frames(lua, th));
    }
}
/// Releases one tracked Instance property reference.
fn release_prop_ref(counts: &mut HashMap<Ref, usize>, target: Ref) {
    if let std::collections::hash_map::Entry::Occupied(mut count) = counts.entry(target) {
        if *count.get() == 1 {
            count.remove();
        } else {
            *count.get_mut() = count.get().saturating_sub(1);
        }
    }
}

/// A place script's chunk name: `@` + its full name. Instance names are
/// place-controlled, so they must never land in the `=` namespace that
/// security::internal_chunk trusts as rustudio's own (a ModuleScript named
/// `rustudio.x` parented to nil). Luau shows `@` and `=` names alike
/// (short_src: errors, tracebacks, debug.info "s") up to LUA_IDSIZE; past it
/// `@` would keep the tail, so cut to the 255 bytes `=` shows.
pub(crate) fn place_chunk_name(full_name: &str) -> String {
    let mut end = full_name.len().min(255);
    while !full_name.is_char_boundary(end) {
        end -= 1;
    }
    format!("@{}", &full_name[..end])
}

/// Whether a source asks for native code (`--!native` among the hot
/// comments at its top; a rough look at the first lines, for the
/// `[startup]` summary only).
fn native_marked(source: &str) -> bool {
    let mut end = source.len().min(512);
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    source[..end]
        .lines().take_while(|l| l.trim_start().is_empty() || l.trim_start().starts_with("--")).any(|l| l.contains("--!native"))
}

/// The --!native scripts loaded without their native code yet: a big
/// game's 67 native modules (1.4 MB of Luau) went through the code
/// generator inside Play's start; they run interpreted for their first
/// frames instead and native_drain builds them a few milliseconds a
/// frame (Luau attaches the code to the protos, so the closures made at
/// the load take it up at their next call).
#[derive(Default)]
struct NativeQueue {
    on: bool,
    items: Vec<(Function, usize)>,
    built: usize,
    bytes: usize,
    took: std::time::Duration,
    frames: u32,
}

/// Native code for queued scripts, within a frame's budget (at least one
/// a frame): called at the start of every Runtime::step.
fn native_drain(lua: &Lua) {
    const BUDGET: std::time::Duration = std::time::Duration::from_millis(3);
    let Some(mut q) = lua.app_data_mut::<NativeQueue>() else { return };
    if q.items.is_empty() {
        return;
    }
    let t0 = Instant::now();
    q.frames += 1;
    while let Some((f, bytes)) = q.items.pop() {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        lua.compile_native(&f);
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let _ = &f;
        q.built += 1;
        q.bytes += bytes;
        if t0.elapsed() >= BUDGET {
            break;
        }
    }
    q.took += t0.elapsed();
    if q.items.is_empty() {
        rustudio_core::load_trace::native_built(q.built, q.bytes, q.took, q.frames);
        q.built = 0;
        q.bytes = 0;
        q.took = std::time::Duration::ZERO;
        q.frames = 0;
    }
}

/// Compiles a script's Source with `script` bound in its own environment,
/// in Luau VM `vm` (`globals_parity::actor_vm`; None: the main one).
fn compile_script(lua: &Lua, r: Ref, vm: Option<&Table>) -> mlua::Result<Function> {
    let (source, name, core) = {
        let w = world(lua)?;
        let src = match w.d().prop(r, "Source") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        // A name with a NUL in it (an Place B script) can't be a chunk
        // name; Studio runs the script all the same.
        (src, w.full_name(r).replace('\0', ""), w.core_scripts.modules.get(&r).cloned())
    };
    let memory_category=domains::assets_cloud::scene::begin(lua,r)?;
    let result=(|| {
    // `_G`, `shared`, `script`, locked, reading through to `shared` (the
    // public globals) and flagged safe for Luau's fast paths (fastcall
    // builtins, pairs/ipairs loops, pcall), as Roblox's sandboxed script
    // envs are; Luau clears it itself if the script calls getfenv/setfenv.
    let env = crate::globals_parity::new_env_in(lua, Some(inst_value(lua, r)?), vm)?;
    // A Script inside a loaded plugin's tree also gets `plugin`.
    domains::script_env(lua, r, &env)?;
    // CoreScript modules and plugin scripts don't share game scripts' _G
    // and shared.
    if core.is_some() || !matches!(env.raw_get::<Value>("plugin")?, Value::Nil) {
        crate::globals_parity::use_privileged_globals(lua, &env)?;
    }
    // A module from Studio's data model patch (CorePackages, RobloxGui's
    // Modules): Roblox's own bytecode.
    if let Some(b) = core {
        return lua.load(&b[..]).set_mode(mlua::chunk::ChunkMode::Binary)
            .set_name(place_chunk_name(&name))
            .set_environment(env)
            .into_function();
    }
    // Big sources compile once (the other side of Play, the next run):
    // bytecode_cache.rs.
    let t0 = Instant::now();
    let cached = crate::bytecode_cache::get(&source);
    let (bytes, was_cached, native) = (source.len(), cached.is_some(), native_marked(&source));
    // (NativeQueue: a --!native script loads interpreted and is built in
    // the frames after)
    let defer = native && lua.app_data_ref::<NativeQueue>().is_some_and(|q| q.on);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    if defer {
        lua.enable_jit(false);
    }
    // Weak-value per-VM chunk-sharing cache (matches Studio: identical module
    // source text keeps the first live compiled chunk's name until GC frees it).
    let chunk_protos: Option<Table> = match vm {
        Some(vmt) => match vmt.raw_get::<Value>("__chunk_protos") {
            Ok(Value::Table(t)) => Some(t),
            _ => {
                let t = lua.create_table()?;
                let mt = lua.create_table()?;
                mt.raw_set("__mode", "v")?;
                let _ = t.set_metatable(Some(mt));
                let _ = vmt.raw_set("__chunk_protos", t.clone());
                Some(t)
            }
        },
        None => match lua.named_registry_value::<Table>("rs_chunk_protos") {
            Ok(t) => Some(t),
            Err(_) => {
                let t = lua.create_table()?;
                let mt = lua.create_table()?;
                mt.raw_set("__mode", "v")?;
                let _ = t.set_metatable(Some(mt));
                let _ = lua.set_named_registry_value("rs_chunk_protos", t.clone());
                Some(t)
            }
        },
    };
    let shared_chunk_name = chunk_protos.as_ref().and_then(|t| {
        t.raw_get::<Value>(source.as_str()).ok().and_then(|v| match v {
            Value::Function(prev) => prev.info().short_src,
            _ => None,
        })
    });
    let chunk_label = match &shared_chunk_name {
        Some(prev_name) => place_chunk_name(prev_name),
        None => place_chunk_name(&name),
    };
    let f = match cached {
        Some(b) => lua.load(&b[..]).set_mode(mlua::chunk::ChunkMode::Binary)
            .set_name(chunk_label)
            .set_environment(env)
            .into_function(),
        None => lua.load(&source)
            .set_name(chunk_label)
            .set_environment(env)
            .into_function(),
    };
    if let (Ok(func), None, Some(t)) = (&f, &shared_chunk_name, &chunk_protos) {
        let _ = t.raw_set(source.as_str(), func.clone());
    }
    if defer {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        lua.enable_jit(true);
        if let (Ok(f), Some(mut q)) = (&f, lua.app_data_mut::<NativeQueue>()) {
            q.items.push((f.clone(), bytes));
        }
    }
    // (the `[startup]` summary of a Play's compiling: load_trace.rs)
    rustudio_core::load_trace::note_compile(bytes, was_cached, native, t0.elapsed());
    f
    })();
    domains::assets_cloud::scene::restore(lua,memory_category)?;
    result
}

/// `debug.loadmodule(module)`: compiles a ModuleScript into a fresh chunk with
/// its own sandboxed environment and returns `(fn, nil, cleanup)` (or `(nil, err)`
/// on compile failure). Disabled at game-script identity (matching Studio when
/// `FFlagEnableLoadModule` is off); enabled at elevated identities (`>= COMMAND`).
pub(crate) fn load_module_for_debug(lua: &Lua, args: Variadic<Value>) -> mlua::Result<MultiValue> {
    if security::current(lua) == security::GAME {
        return Err(rt_err("debug.loadmodule is not enabled."));
    }
    if args.len() != 1 {
        return Err(rt_err("Attempted to call loadmodule with invalid argument(s)."));
    }
    let Some(r) = opt_inst(&args[0]) else {
        return Err(rt_err("Attempted to call loadmodule with invalid argument(s)."));
    };
    let (is_mod, source, name) = {
        let w = world(lua)?;
        let Some(i) = w.d().dom.get_by_ref(r) else {
            return Err(rt_err("Attempted to call loadmodule with invalid argument(s)."));
        };
        if i.class.as_str() != "ModuleScript" {
            (false, String::new(), String::new())
        } else {
            let src = match w.d().prop(r, "Source") {
                Some(Variant::String(s)) => s,
                _ => String::new(),
            };
            (true, src, w.full_name(r).replace('\0', ""))
        }
    };
    if !is_mod {
        return Err(rt_err("Attempted to call loadmodule with invalid argument(s)."));
    }
    let env = crate::globals_parity::new_env_in(lua, Some(inst_value(lua, r)?), None)?;
    domains::script_env(lua, r, &env)?;
    match lua
        .load(source)
        .set_name(place_chunk_name(&name))
        .set_environment(env)
        .into_function()
    {
        Ok(f) => {
            let cleanup = lua.create_function(|_, ()| Ok(()))?;
            Ok(MultiValue::from_iter([
                Value::Function(f),
                Value::Nil,
                Value::Function(cleanup),
            ]))
        }
        Err(e) => {
            let msg = match &e {
                mlua::Error::SyntaxError { message, .. } => {
                    let m = message.strip_prefix("syntax error: ").unwrap_or(message);
                    m.strip_prefix("[string \"").map_or_else(|| m.to_string(), |_| m.to_string())
                }
                other => other.to_string(),
            };
            Ok(MultiValue::from_iter([
                Value::Nil,
                Value::String(lua.create_string(&msg)?),
            ]))
        }
    }
}

/// Starts the CoreScript `name` of Studio's data model patch
/// (`PatchRoot.CoreScripts`, core_scripts.rs) as a CoreScript instance under
/// `parent` (none: parentless, as the engine's own StarterScript), at the
/// CoreScript identity. Its chunk is `=` + its full name, the names Roblox
/// reports (`StarterScript`, `CoreGui.RobloxGui.CoreScripts/<Name>`) and
/// security::internal_chunk knows. None when the patch has no such script.
pub(crate) fn start_core_script(lua: &Lua, name: &str, parent: Ref) -> mlua::Result<Option<Ref>> {
    let (r, code, full) = {
        let mut w = world(lua)?;
        let Some(code) = w.core_scripts.scripts.get(name).cloned() else { return Ok(None) };
        let r = w.dm().dom.insert(parent, InstanceBuilder::new("CoreScript").with_name(name));
        if parent.is_none() {
            w.orphans.insert(r);
        } else {
            w.dm().mark_tree(r);
        }
        w.structure_changed = true;
        w.started.insert(r);
        let full = w.full_name(r);
        (r, code, full)
    };
    let env = crate::globals_parity::new_privileged_env(lua, Some(inst_value(lua, r)?))?;
    let f = lua.load(&code[..]).set_mode(mlua::chunk::ChunkMode::Binary).set_name(format!("={full}")).set_environment(env).into_function()?;
    let th = domains::assets_cloud::scene::create_thread(lua, f)?;
    security::set(&th, security::CORE);
    security::set_script(lua, &th, Some(r));
    resume(lua, &th, vec![]);
    Ok(Some(r))
}

// ------------------------------------------------------- client ↔ server

/// Coroutines waiting in InvokeServer / InvokeClient, by request id.
#[derive(Default)]
struct Invokes {
    waiting: HashMap<u64, Thread>,
    /// Target `Player` ref for server-side `InvokeClient` calls so disconnecting
    /// a player can resume waiting callers with an error instead of hanging.
    targets: HashMap<u64, Ref>,
    next: u64,
}

const INVOKE_PRELUDE: &str = r##"
local yield, running = coroutine.yield, coroutine.running
function __rs_lua_methods.InvokeServer(self, ...)
    __rs_member_check(self, "RemoteFunction", "InvokeServer")
    if __rs_has_peer() then
        __rs_invoke_server(self, running(), nil, ...)
        return yield()
    end
    local cb, ident, owner = __rs_get_callback(self, "OnServerInvoke")
    while not cb do
        task.wait()
        cb, ident, owner = __rs_get_callback(self, "OnServerInvoke")
    end
    return __rs_invoke_callback(cb, ident, owner, game:GetService("Players").LocalPlayer, ...)
end
function __rs_lua_methods.InvokeClient(self, player, ...)
    __rs_member_check(self, "RemoteFunction", "InvokeClient")
    if typeof(player) ~= "Instance" or not player:IsA("Player") then
        error("Unable to cast value to Object", 2)
    end
    if not __rs_has_peer() then
        error("InvokeClient can only be called from the server", 2)
    end
    __rs_invoke_server(self, running(), player, ...)
    return yield()
end
-- Client side of InvokeClient: like Roblox, the call is held until
-- OnClientInvoke is set.
function __rs_serve_client_invoke(remote, id, ...)
    local cb, ident, owner = __rs_get_callback(remote, "OnClientInvoke")
    while not cb do
        task.wait()
        if remote.Parent == nil then return end
        cb, ident, owner = __rs_get_callback(remote, "OnClientInvoke")
    end
    local ok, res = __rs_run_invoke_cb(cb, ident, owner, ...)
    if ok then
        __rs_invoke_reply(id, true, nil, table.unpack(res, 2, res.n))
    else
        __rs_invoke_reply(id, false, nil, res)
    end
end
-- Server side of InvokeServer: held until OnServerInvoke is set, as Roblox
-- queues it (the client's call stays yielded meanwhile).
function __rs_serve_invoke(remote, player, id, ...)
    local cb, ident, owner = __rs_get_callback(remote, "OnServerInvoke")
    while not cb do
        task.wait()
        if remote.Parent == nil then return end
        cb, ident, owner = __rs_get_callback(remote, "OnServerInvoke")
    end
    local ok, res = __rs_run_invoke_cb(cb, ident, owner, player, ...)
    if ok then
        __rs_invoke_reply(id, true, player, table.unpack(res, 2, res.n))
    else
        __rs_invoke_reply(id, false, player, res)
    end
end
"##;

impl Runtime {
    /// Marks this runtime as one side of a two-DataModel Play session.
    pub fn install_side(&self) -> mlua::Result<()> {
        let lua = &self.lua;
        lua.set_app_data(Invokes::default());
        let g = lua.globals();
        g.set(
            "__rs_has_peer",
            lua.create_function(|lua, ()| Ok(world(lua)?.has_peer))?,
        )?;
        let invoke_server_fn = lua.create_function(|lua, args: MultiValue| {
            let r = (|| -> mlua::Result<MultiValue> {
                let mut it = args.into_iter();
                let remote = it
                    .next()
                    .and_then(|v| opt_inst(&v))
                    .ok_or_else(|| rt_err("InvokeServer: bad remote"))?;
                let th = match it.next() {
                    Some(Value::Thread(t)) => t,
                    _ => return Err(rt_err("InvokeServer must be called from a script thread")),
                };
                let target = it.next().and_then(|v| opt_inst(&v));
                if target.is_some() && world(lua)?.side != Side::Server {
                    return Err(rt_err("InvokeClient can only be called from the server"));
                }
                let rest: Vec<Value> = it.collect();
                let payload = export_args(rest.iter())?;
                let id = {
                    let mut inv = lua
                        .app_data_mut::<Invokes>()
                        .ok_or_else(|| rt_err("invokes missing"))?;
                    inv.next += 1;
                    let id = inv.next;
                    inv.waiting.insert(id, th);
                    if let Some(t) = target.filter(|r| r.is_some()) {
                        inv.targets.insert(id, t);
                    }
                    id
                };
                world(lua)?.outbox.push(RemoteMsg {
                    inst: remote,
                    target,
                    kind: RemoteKind::Invoke(id),
                    args: payload,
                });
                Ok(MultiValue::new())
            })();
            checked(lua, r)
        })?;
        g.set("__rs_invoke_server", crate::cmeta::wrap(lua, invoke_server_fn, true)?)?;
        g.set(
            "__rs_invoke_reply",
            lua.create_function(|lua, args: MultiValue| {
                let mut it = args.into_iter();
                let id = it.next().and_then(|v| num(&v)).unwrap_or(0.0) as u64;
                let ok = matches!(it.next(), Some(Value::Boolean(true)));
                let target = it.next().and_then(|v| opt_inst(&v));
                let rest: Vec<Value> = it.collect();
                let (reply_ok, payload) = match export_args(rest.iter()) {
                    Ok(p) => (ok, p),
                    Err(e) => (false, vec![Xfer::Str(error_message(&e).into_bytes().into_boxed_slice())]),
                };
                world(lua)?.outbox.push(RemoteMsg {
                    inst: Ref::none(),
                    target,
                    kind: RemoteKind::Reply(id, reply_ok),
                    args: payload,
                });
                Ok(())
            })?,
        )?;
        lua.load(INVOKE_PRELUDE).set_name("=rustudio.invoke").exec()
    }

    /// Fires `event` on a remote here, with arguments from the other side.
    pub fn deliver_event(
        &self,
        remote: Ref,
        event: &str,
        player: Option<Ref>,
        args: &[Xfer],
        map: &dyn Fn(Ref) -> Option<Ref>,
    ) {
        let lua = &self.lua;
        let mut vals = Vec::new();
        if let Some(p) = player {
            vals.push(self.inst(p));
        }
        for a in args {
            match import(lua, a, map) {
                Ok(v) if matches!(v, Value::Table(_) | Value::Buffer(_)) => {
                    match table_copy::capture_value(lua, &v, 0) {
                        Ok(sent) => vals.push(sent),
                        Err(_) => vals.push(v),
                    }
                }
                Ok(v) => vals.push(v),
                Err(e) => report(lua, &e),
            }
        }
        // Roblox queues reliable RemoteEvent invocations arriving before any
        // script connects to OnClientEvent / OnServerEvent (up to 256 per
        // remote), flushing them FIFO when a listener attaches.
        // UnreliableRemoteEvent never queues.
        if is_remote_event_signal(event) {
            let is_reliable = lua
                .app_data_ref::<World>()
                .is_some_and(|w| w.d().dom.get_by_ref(remote).is_some_and(|i| i.class == "RemoteEvent"));
            if is_reliable {
                let key = (remote, ustr(event));
                let mut warn_overflow = false;
                let mut queued = false;
                if let Some(mut s) = lua.app_data_mut::<Signals>() {
                    let has_listener = s.conns.get(&key).is_some_and(|v| !v.is_empty())
                        || s.waiters.get(&key).is_some_and(|v| !v.is_empty());
                    let has_pending = s.remote_queue.get(&key).is_some_and(|q| !q.is_empty());
                    if !has_listener || has_pending {
                        let q = s.remote_queue.entry(key).or_default();
                        if q.len() < REMOTE_QUEUE_LIMIT {
                            q.push_back(std::mem::take(&mut vals));
                        } else if s.remote_queue_warned.insert(key) {
                            warn_overflow = true;
                        }
                        queued = true;
                    }
                }
                if warn_overflow {
                    if let Some(mut w) = lua.app_data_mut::<World>() {
                        let full = w.full_name(remote);
                        w.output.push((
                            Level::Warn,
                            format!(
                                "Remote event invocation queue exhausted for {full}; did you forget to implement {event}?"
                            ),
                        ));
                    }
                }
                if queued {
                    return;
                }
            }
        }
        self.fire(remote, event, vals);
    }

    /// Runs OnServerInvoke for a client's InvokeServer.
    pub fn serve_invoke(
        &self,
        remote: Ref,
        player: Ref,
        id: u64,
        args: &[Xfer],
        map: &dyn Fn(Ref) -> Option<Ref>,
    ) {
        let lua = &self.lua;
        let run = || -> mlua::Result<()> {
            let f: Function = lua.globals().get("__rs_serve_invoke")?;
            let th = domains::assets_cloud::scene::create_thread(lua,f)?;
            let mut vals = vec![
                self.inst(remote),
                self.inst(player),
                Value::Number(id as f64),
            ];
            for a in args {
                vals.push(import(lua, a, map)?);
            }
            crate::script_profiler::with_entry(
                crate::script_profiler::EntryKind::Remote,
                || (None, None),
                || resume(lua, &th, vals),
            );
            Ok(())
        };
        if let Err(e) = run() {
            report(lua, &e);
        }
    }

    /// Runs OnClientInvoke for the server's InvokeClient (the reply waits
    /// until a callback is set).
    pub fn serve_client_invoke(
        &self,
        remote: Ref,
        id: u64,
        args: &[Xfer],
        map: &dyn Fn(Ref) -> Option<Ref>,
    ) {
        let lua = &self.lua;
        let run = || -> mlua::Result<()> {
            let f: Function = lua.globals().get("__rs_serve_client_invoke")?;
            let th = domains::assets_cloud::scene::create_thread(lua,f)?;
            let mut vals = vec![self.inst(remote), Value::Number(id as f64)];
            for a in args {
                vals.push(import(lua, a, map)?);
            }
            crate::script_profiler::with_entry(
                crate::script_profiler::EntryKind::Remote,
                || (None, None),
                || resume(lua, &th, vals),
            );
            Ok(())
        };
        if let Err(e) = run() {
            report(lua, &e);
        }
    }

    /// Resumes the InvokeServer / InvokeClient caller with the other side's answer.
    pub fn finish_invoke(
        &self,
        id: u64,
        ok: bool,
        args: &[Xfer],
        map: &dyn Fn(Ref) -> Option<Ref>,
    ) {
        let lua = &self.lua;
        let Some(th) = lua.app_data_mut::<Invokes>().and_then(|mut i| {
            let t = i.waiting.get(&id).cloned();
            i.waiting.retain(|k, _| *k != id);
            i.targets.remove(&id);
            t
        }) else {
            return;
        };
        if ok {
            let vals: Vec<Value> = args
                .iter()
                .filter_map(|a| import(lua, a, map).ok())
                .collect();
            crate::script_profiler::with_entry(
                crate::script_profiler::EntryKind::Remote,
                || (None, None),
                || resume(lua, &th, vals),
            );
        } else {
            let msg = match args.first() {
                Some(Xfer::Str(s)) => String::from_utf8_lossy(s).into_owned(),
                _ => "remote invoke failed".into(),
            };
            if th.status() == ThreadStatus::Resumable {
                if let Err(e) = th.resume_error::<MultiValue>(msg) {
                    report(lua, &e);
                }
            }
        }
    }

    /// Fails all pending server-side `InvokeClient` coroutines targeting `player`
    /// (called when a client disconnects mid-session).
    pub fn fail_invokes_for_player(&self, player: Ref, reason: &str) {
        if player.is_none() {
            return;
        }
        let ids: Vec<u64> = self
            .lua
            .app_data_ref::<Invokes>()
            .map(|i| {
                i.targets
                    .iter()
                    .filter_map(|(&id, &t)| (t == player).then_some(id))
                    .collect()
            })
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        let err_args = [Xfer::Str(reason.as_bytes().into())];
        for id in ids {
            self.finish_invoke(id, false, &err_args, &|_| None);
        }
    }

    /// Sets a property the way a script would (Humanoid.Health → Died etc.).
    /// Runs a library global (`__rs_…`) in a new thread, like task.spawn:
    /// it may yield; errors go to Output.
    pub fn spawn_global(&self, name: &str, args: Vec<Value>) {
        let Ok(f) = self.lua.globals().get::<Function>(name) else {
            return;
        };
        match domains::assets_cloud::scene::create_thread(&self.lua,f) {
            Ok(th) if rustudio_core::bench::lua_prof_on() => rustudio_core::bench::lua_timed(
                name_key(name),
                || format!("(rustudio) {name}"),
                || resume(&self.lua, &th, args),
            ),
            Ok(th) => resume(&self.lua, &th, args),
            Err(e) => report(&self.lua, &e),
        }
    }

    pub fn set(&self, r: Ref, key: &str, v: Value) {
        if let Err(e) = newindex(&self.lua, r, key, v) {
            report(&self.lua, &e);
        }
    }

    /// Replication: sets a property as the server did (fires Changed here).
    pub fn apply_prop(&self, r: Ref, name: &str, v: Variant) {
        self.apply_prop_opts(r, name, v, true)
    }

    /// A server's side of a property its client sent (the owner's Humanoid
    /// MoveDirection, its Player.GameplayPaused…): stored with Changed as
    /// `apply_prop` does, and not queued back to that client, as a Roblox
    /// replicator never echoes a peer's own change to it (the client keeps
    /// its newer value instead of having it overwritten a frame later).
    pub fn apply_prop_from_client(&self, r: Ref, name: &str, v: Variant) {
        let before = self.world_mut().map_or(0, |w| w.rep.len());
        self.apply_prop(r, name, v);
        if let Some(mut w) = self.world_mut() {
            let mut i = 0;
            w.rep.retain(|op| {
                i += 1;
                i <= before || !matches!(op, RepOp::Prop(x, n) if *x == r && n.as_str() == name)
            });
        }
    }

    /// A replicated Ref property whose target was still in flight when the
    /// instance was copied (`replicate::flush_refs`): both sides arrived
    /// from the server, which already posed them, so the joint assembly
    /// pose walk is wasted (one whole-assembly walk per weld of a
    /// streaming map).
    pub fn apply_prop_arrived(&self, r: Ref, name: &str, v: Variant) {
        self.apply_prop_opts(r, name, v, false)
    }

    fn apply_prop_opts(&self, r: Ref, name: &str, v: Variant, pose_joints: bool) {
        // A Humanoid's Health from the server fires HealthChanged here, and
        // Died when it reaches 0 (Roblox fires both on the clients too).
        let health = (name == "Health")
            .then(|| {
                let w = world(&self.lua).ok()?;
                let d = w.d();
                if d.class_of(r).as_deref() != Some("Humanoid") {
                    return None;
                }
                let old = match d.prop(r, "Health") {
                    Some(Variant::Float32(h)) => h,
                    _ => match d.prop(r, "MaxHealth") {
                        Some(Variant::Float32(m)) => m.max(0.0),
                        _ => 100.0,
                    },
                };
                match v {
                    Variant::Float32(h) => Some((old, h)),
                    _ => None,
                }
            })
            .flatten();
        let character = match (name, &v) {
            ("Character", Variant::Ref(c)) if c.is_some() => Some(*c),
            _ => None,
        };
        // Workspace's groups from the server become the session's table
        // (Roblox: `WorldRoot::deprecatedSetCollisionGroupDataCallback`
        // decodes them into the client's CollisionGroups).
        if let ("CollisionGroupData", Variant::BinaryString(data), Ok(w)) = (name, &v, world(&self.lua)) {
            if w.d().class_of(r).is_some_and(|c| c == "Workspace") {
                w.groups.lock().unwrap().load_data(data.as_ref());
            }
        }
        let stored = if pose_joints {
            store_prop(&self.lua, r, name, v)
        } else {
            store_prop_arrived(&self.lua, r, name, v)
        };
        if let Err(e) = stored {
            report(&self.lua, &e);
        }
        // The LocalPlayer's Character set: the LocalScripts already in that
        // model start now, as in Roblox (a server may stream the character
        // in before it sets the property); ones that arrive later start as
        // they arrive (set_parent).
        if let (Some(c), Ok(mut w)) = (character, world(&self.lua)) {
            if w.d().exists(c) {
                w.queue_scripts(c);
            }
        }
        if let (Some((old, new)), Ok(mut w)) = (health, world(&self.lua)) {
            if new != old {
                w.fire(r, "HealthChanged", vec![Value::Number(new as f64)]);
                if new <= 0.0 && old > 0.0 {
                    w.fire(r, "Died", vec![]);
                }
            }
        }
    }

    /// Replication / stitching: resets a client-only property absent on the
    /// server back to its class default (fires Changed).
    pub fn reset_prop_default(&self, r: Ref, name: &str) {
        let lua = &self.lua;
        let removed = world(lua).ok().and_then(|mut w| {
            let key = ustr(name);
            let i = w.dm().dom.get_by_ref_mut(r)?;
            i.properties.remove(&key)?;
            w.dm().mark_prop(r, key);
            Some(())
        });
        if removed.is_some() {
            if let (Ok(s), Ok(mut w)) = (lua.create_string(name), world(lua)) {
                w.fire(r, "Changed", vec![Value::String(s)]);
                w.fire(r, &format!("Changed:{name}"), vec![]);
            }
        }
    }

    /// Replication: sets or clears one attribute as the server did, preserving
    /// every other attribute (including client-local ones).
    pub fn apply_attr(&self, r: Ref, name: &str, v: Option<Variant>) {
        if world(&self.lua).ok().is_none_or(|w| !w.d().exists(r)) {
            return;
        }
        if let Err(e) = set_attr(&self.lua, r, name, v) {
            report(&self.lua, &e);
        }
    }

    /// Replication: adds or removes one CollectionService tag as the server
    /// did, preserving every other tag (including client-local ones).
    pub fn apply_tag(&self, r: Ref, tag: &str, present: bool) {
        if world(&self.lua).ok().is_none_or(|w| !w.d().exists(r)) {
            return;
        }
        let res = if present {
            ext::add_tag(&self.lua, r, tag)
        } else {
            ext::remove_tag(&self.lua, r, tag)
        };
        if let Err(e) = res {
            report(&self.lua, &e);
        }
    }

    /// Replication: renames as the server did.
    pub fn apply_name(&self, r: Ref, name: &str) {
        let lua = &self.lua;
        let changed = world(lua).ok().and_then(|mut w| {
            let i = w.dm().dom.get_by_ref_mut(r)?;
            if i.name == name {
                return None;
            }
            i.name = name.to_string();
            w.dm().mark_prop(r, ustr("Name"));
            Some(())
        });
        if changed.is_some() {
            if let (Ok(s), Ok(mut w)) = (lua.create_string("Name"), world(lua)) {
                w.fire(r, "Changed", vec![Value::String(s)]);
                w.fire(r, "Changed:Name", vec![]);
            }
        }
    }

    /// Replication: reparents as the server did (fires ChildAdded etc.).
    pub fn apply_parent(&self, r: Ref, parent: Ref) {
        if let Err(e) = set_parent(&self.lua, r, parent) {
            report(&self.lua, &e);
        }
    }

    pub(crate) fn apply_parent_replicated(&self, r: Ref, parent: Ref) {
        if let Err(e) = set_parent_opts(&self.lua, r, parent, true, true, domains::world::part::EnterPose::Replicated, false) {
            report(&self.lua, &e);
        }
    }

    /// Detaches a batch of streamed leaf parts directly under Workspace.
    /// Their hierarchy signals still queue in replication order.
    pub(crate) fn stream_out_workspace_parts(&self, parts: &[Ref]) -> bool {
        let Some(mut world) = self.world_mut() else {
            return false;
        };
        let document = world.d();
        let Some(workspace) = document.workspace() else {
            return false;
        };
        // A primary part loss, a tool, or a script under a departing part can
        // require work between individual parent changes.
        if matches!(document.prop(workspace, "PrimaryPart"), Some(Variant::Ref(r)) if r.is_some())
            || parts.iter().any(|&r| {
                document.dom.get_by_ref(r).is_none_or(|instance| {
                    instance.parent() != workspace
                        || !instance.children().is_empty()
                        || !doc::is_a(&instance.class, "BasePart")
                })
            })
        {
            return false;
        }
        let departing: rustc_hash::FxHashSet<_> = parts.iter().copied().collect();
        world.dm().dom.detach_matching_children(workspace, |r| departing.contains(&r));
        for &r in parts {
            world.orphans.insert(r);
            world.record(RepOp::Parent(r));
            world.dm().mark_tree(r);
        }
        world.structure_changed = true;
        drop(world);

        for &r in parts {
            if let Err(e) = fire_parent_signals(&self.lua, r, workspace, Ref::none(), vec![r]) {
                report(&self.lua, &e);
            }
        }
        true
    }

    /// A property the editor (or undo, Team Create, a file sync) changed
    /// outside Lua, already in the document: Changed (a ValueBase's new
    /// value for Value) and its GetPropertyChangedSignal fire, as for a
    /// script's write (the plugin host's edit sync).
    pub fn notify_prop(&self, r: Ref, name: &str) {
        notify_prop_in(&self.lua, r, name)
    }

    /// An instance the editor moved, created (`old` none) or removed (`new`
    /// none) outside Lua, already done in the document: the hierarchy
    /// signals fire as for a script's Parent write. `descendants`: the
    /// moved subtree below `r`.
    pub fn notify_parent(&self, r: Ref, old: Ref, new: Ref, descendants: Vec<Ref>) {
        if let Ok(mut w) = world(&self.lua) {
            if new.is_none() {
                w.orphans.remove(&r);
            }
        }
        if let Err(e) = fire_parent_signals(&self.lua, r, old, new, descendants) {
            report(&self.lua, &e);
        }
    }

    /// Ends a running script as disabling it does: its connections go and
    /// its threads never resume (plugin unload).
    pub fn stop_script(&self, r: Ref) {
        stop_script(&self.lua, r);
    }

    /// Ends every thread and connection running code of these scripts
    /// (ModuleScripts too), wherever on its stack (the plugin host's unload).
    pub fn stop_code_of(&self, scripts: &HashSet<Ref>) {
        stop_code_of(&self.lua, scripts);
    }

    /// Reports an error to Output as a script error is (the plugin host).
    pub fn report_error(&self, e: &mlua::Error) {
        report(&self.lua, e);
    }

    /// Replication: the server destroyed `r` (Destroying fires here too,
    /// Parent locks, connections go), as Studio's client does on a
    /// DestroyInstance item.
    pub fn apply_destroy(&self, r: Ref) {
        if let Err(e) = destroy_inst(&self.lua, r) {
            report(&self.lua, &e);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptDiag {
    pub severity: DiagSeverity,
    /// 1-based inclusive start line.
    pub line: usize,
    /// 1-based inclusive start column (byte offset within line + 1).
    pub col: usize,
    /// 1-based inclusive end line.
    pub end_line: usize,
    /// 1-based exclusive end column.
    pub end_col: usize,
    pub message: String,
}

#[repr(C)]
struct LuauParseErrorItem {
    begin_line: u32,
    begin_column: u32,
    end_line: u32,
    end_column: u32,
    message: *const std::ffi::c_char,
}

unsafe extern "C" {
    fn luau_parse_errors(
        source: *const std::ffi::c_char,
        size: usize,
        cb: extern "C" fn(*mut std::ffi::c_void, *const LuauParseErrorItem),
        userdata: *mut std::ffi::c_void,
    );
}

extern "C" fn collect_luau_parse_error(
    userdata: *mut std::ffi::c_void,
    item: *const LuauParseErrorItem,
) {
    if userdata.is_null() || item.is_null() {
        return;
    }
    let out = unsafe { &mut *(userdata as *mut Vec<ScriptDiag>) };
    let it = unsafe { &*item };
    let message = if it.message.is_null() {
        "Syntax error".to_string()
    } else {
        unsafe { std::ffi::CStr::from_ptr(it.message) }
            .to_string_lossy()
            .into_owned()
    };
    let line = (it.begin_line as usize).max(1);
    let col = (it.begin_column as usize).max(1);
    let end_line = (it.end_line as usize).max(line);
    let end_col = (it.end_column as usize).max(1);
    if !out.iter().any(|d| d.line == line && d.col == col && d.message == message) {
        out.push(ScriptDiag {
            severity: DiagSeverity::Error,
            line,
            col,
            end_line,
            end_col,
            message,
        });
    }
}

/// Scans for high-signal Luau deprecation warnings (e.g. bare `wait`, `spawn`,
/// `delay` calls outside strings/comments) without false positives on member
/// calls (`task.wait`) or declarations (`local function wait`).
fn collect_static_warnings(source: &str, out: &mut Vec<ScriptDiag>) {
    let b = source.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut line_start = 0usize;
    let mut prev_word = String::new();
    let mut prev_punct: Option<u8> = None;

    let is_id_start = |c: u8| c.is_ascii_alphabetic() || c == b'_';
    let is_id_cont = |c: u8| c.is_ascii_alphanumeric() || c == b'_';

    while i < n {
        let c = b[i];
        if c == b'\n' {
            i += 1;
            line += 1;
            line_start = i;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments: `--[[...]]` or `-- ...`
        if c == b'-' && i + 1 < n && b[i + 1] == b'-' {
            i += 2;
            if i < n && b[i] == b'[' {
                let mut eq = 0usize;
                let mut j = i + 1;
                while j < n && b[j] == b'=' {
                    eq += 1;
                    j += 1;
                }
                if j < n && b[j] == b'[' {
                    i = j + 1;
                    while i < n {
                        if b[i] == b'\n' {
                            line += 1;
                            line_start = i + 1;
                        } else if b[i] == b']' {
                            let mut k = i + 1;
                            let mut close_eq = 0usize;
                            while k < n && b[k] == b'=' && close_eq < eq {
                                close_eq += 1;
                                k += 1;
                            }
                            if close_eq == eq && k < n && b[k] == b']' {
                                i = k + 1;
                                break;
                            }
                        }
                        i += 1;
                    }
                    continue;
                }
            }
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Quoted strings
        if c == b'"' || c == b'\'' || c == b'`' {
            let q = c;
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    if b[i + 1] == b'\n' {
                        line += 1;
                        line_start = i + 2;
                    }
                    i += 2;
                    continue;
                }
                if b[i] == b'\n' {
                    line += 1;
                    line_start = i + 1;
                }
                if b[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_word.clear();
            prev_punct = None;
            continue;
        }
        // Long bracket strings `[[...]]`
        if c == b'[' {
            let mut eq = 0usize;
            let mut j = i + 1;
            while j < n && b[j] == b'=' {
                eq += 1;
                j += 1;
            }
            if j < n && b[j] == b'[' {
                i = j + 1;
                while i < n {
                    if b[i] == b'\n' {
                        line += 1;
                        line_start = i + 1;
                    } else if b[i] == b']' {
                        let mut k = i + 1;
                        let mut close_eq = 0usize;
                        while k < n && b[k] == b'=' && close_eq < eq {
                            close_eq += 1;
                            k += 1;
                        }
                        if close_eq == eq && k < n && b[k] == b']' {
                            i = k + 1;
                            break;
                        }
                    }
                    i += 1;
                }
                prev_word.clear();
                prev_punct = None;
                continue;
            }
        }
        // Identifiers
        if is_id_start(c) {
            let start = i;
            i += 1;
            while i < n && is_id_cont(b[i]) {
                i += 1;
            }
            let word = &source[start..i];
            let mut look = i;
            while look < n && (b[look] == b' ' || b[look] == b'\t') {
                look += 1;
            }
            let is_call = look < n && b[look] == b'(';
            let is_member_or_decl = matches!(prev_punct, Some(b'.' | b':'))
                || matches!(prev_word.as_str(), "function" | "local" | "const");
            if is_call && !is_member_or_decl {
                let replacement = match word {
                    "wait" => Some("task.wait"),
                    "spawn" => Some("task.spawn"),
                    "delay" => Some("task.delay"),
                    _ => None,
                };
                if let Some(repl) = replacement {
                    let col = start - line_start + 1;
                    out.push(ScriptDiag {
                        severity: DiagSeverity::Warning,
                        line,
                        col,
                        end_line: line,
                        end_col: col + word.len(),
                        message: format!("Deprecated global '{word}'; use '{repl}' instead"),
                    });
                }
            }
            prev_word.clear();
            prev_word.push_str(word);
            prev_punct = None;
            continue;
        }
        prev_word.clear();
        prev_punct = Some(c);
        i += 1;
    }
}

/// Full script diagnostics for the script editor: every syntax error from
/// Luau's recovering parser, compiler-only errors (when parsing succeeds),
/// and static deprecation warnings.
pub fn check_diagnostics(source: &str, name: &str) -> Vec<ScriptDiag> {
    luau_flags();
    let mut diags = Vec::new();
    unsafe {
        luau_parse_errors(
            source.as_ptr() as *const std::ffi::c_char,
            source.len(),
            collect_luau_parse_error,
            (&mut diags as *mut Vec<ScriptDiag>) as *mut std::ffi::c_void,
        );
    }
    if diags.is_empty() {
        let lua = Lua::new();
        if let Err(err) = lua.load(source).set_name(format!("={name}")).into_function() {
            let raw = describe_error(&err);
            let (line, message) = if let Some(rest) = raw.strip_prefix(name).and_then(|r| r.strip_prefix(':')) {
                let mut parts = rest.splitn(2, ':');
                let ln = parts.next().and_then(|n| n.trim().parse::<usize>().ok()).unwrap_or(1);
                let msg = parts.next().map(|s| s.trim()).filter(|s| !s.is_empty()).unwrap_or(&raw);
                (ln, msg.to_string())
            } else {
                (1, raw)
            };
            diags.push(ScriptDiag {
                severity: DiagSeverity::Error,
                line,
                col: 1,
                end_line: line,
                end_col: 1,
                message,
            });
        }
    }
    collect_static_warnings(source, &mut diags);
    diags.sort_by_key(|d| (d.line, d.col, matches!(d.severity, DiagSeverity::Warning)));
    diags
}

/// Compile-only check for the script editor: (line, message) of the first
/// syntax error.
pub fn check_syntax(source: &str, name: &str) -> Option<(usize, String)> {
    check_diagnostics(source, name)
        .into_iter()
        .find(|d| d.severity == DiagSeverity::Error)
        .map(|d| (d.line, format!("{name}:{}: {}", d.line, d.message)))
}

#[cfg(test)]
#[path = "actor_tests.rs"]
mod actor_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &str) -> Vec<(Level, String)> {
        run_in_place(Document::new_place(), src)
    }

    fn run_in_place(mut d: Document, src: &str) -> Vec<(Level, String)> {
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..120 {
            rt.step(1.0 / 60.0);
        }
        rt.leave().output
    }

    /// MeshSize reads the size a union was made at (InitialSize), not its
    /// Size, and isn't 0 when the property itself never arrived (it is
    /// neither saved nor replicated) [Studio: TriangleMeshPartProp's MeshSize
    /// is getInitialSize].
    #[test]
    fn mesh_size_reads_the_initial_size() {
        use rbx_dom_weak::types::Vector3;
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        d.dom.insert(ws, InstanceBuilder::new("UnionOperation").with_name("U")
            .with_property("Size", Vector3::new(3.0, 4.0, 25.0))
            .with_property("InitialSize", Vector3::new(3.0, 4.0, 19.375)));
        let out = run_in_place(d, r#"
            print("MESH", tostring(workspace.U.MeshSize))
        "#);
        assert!(out.iter().any(|(_, s)| s.starts_with("MESH 3, 4, 19.375")), "{out:?}");
    }

    /// Vector2 and Vector3 take `lerp` as well as `Lerp` (Studio: 2, 3 and
    /// 2, 3, 4 halfway from (1, 2) to (3, 4) and (1, 2, 3) to (3, 4, 5)).
    #[test]
    fn vectors_lerp_in_lowercase_too() {
        let out = run(r#"
            print("V2", tostring(Vector2.new(1, 2):lerp(Vector2.new(3, 4), 0.5)))
            print("V3", tostring(Vector3.new(1, 2, 3):lerp(Vector3.new(3, 4, 5), 0.5)))
        "#);
        assert!(out.iter().any(|(_, s)| s.starts_with("V2 2, 3")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("V3 2, 3, 4")), "{out:?}");
    }

    /// Instances compare by identity, with no __eq in their metatable (as
    /// Roblox's): one Lua value per instance, so `==`, rawequal and
    /// table.find agree, and a different instance is never equal.
    #[test]
    fn instances_compare_by_identity_without_eq() {
        let out = run(r#"
            local a, b = Instance.new("Folder"), Instance.new("Folder")
            a.Parent = workspace
            local list = {b, workspace, a}
            print("EQ", a == workspace:FindFirstChild("Folder"), rawequal(game.Workspace, workspace), a == b, a ~= b)
            print("FIND", table.find(list, a), table.find(list, game:GetService("Workspace")), table.find(list, Instance.new("Folder")))
        "#);
        assert!(out.iter().any(|(_, s)| s.starts_with("EQ true true false true ")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("FIND 3 2 nil ")), "{out:?}");
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let ws: mlua::AnyUserData = rt.lua.load("return workspace").eval().unwrap();
        assert!(ws.metatable().unwrap().get::<Value>("__eq").unwrap().is_nil());
    }

    /// Vector3 methods called as `v:M(...)` (dtmeta's namecall fast path)
    /// answer what the same methods read off the value and called answer
    /// (the Rust implementation), errors included.
    #[test]
    fn vector3_namecall_fast_path_matches_the_methods() {
        let out = run(r#"
            local a, b = Vector3.new(1, -2, 0.5), Vector3.new(-3, 4, 0)
            local function same(x, y) return x == y or (x ~= x and y ~= y) end
            local checks = {
                {a:Dot(b), a.Dot(a, b)}, {a:Cross(b), a.Cross(a, b)}, {a:Lerp(b, 0.25), a.Lerp(a, b, 0.25)},
                {a:lerp(b, 0.75), a.lerp(a, b, 0.75)}, {a:Abs(), a.Abs(a)}, {a:Floor(), a.Floor(a)}, {a:Ceil(), a.Ceil(a)},
                {a:Sign(), a.Sign(a)}, {Vector3.zero:Sign(), Vector3.zero.Sign(Vector3.zero)}, {a:Min(b), a.Min(a, b)},
                {a:Max(b), a.Max(a, b)}, {a:Angle(b), a.Angle(a, b)}, {a:FuzzyEq(a + Vector3.new(1e-6, 0, 0)), true},
                {a:FuzzyEq(b, 10), a.FuzzyEq(a, b, 10)}, {a:FuzzyEq(b), false},
            }
            for i, c in checks do assert(same(c[1], c[2]), "check " .. i .. ": " .. tostring(c[1]) .. " vs " .. tostring(c[2])) end
            local ok, e1 = pcall(function() return a:Dot(5) end)
            local ok2, e2 = pcall(function() return a.Dot(a, 5) end)
            assert(not ok and not ok2, "Dot(5) fails")
            print("V3FAST ok")
        "#);
        assert!(out.iter().any(|(_, s)| s.starts_with("V3FAST ok")), "{out:?}");
    }

    /// Enum property reads hand out the one EnumItem per item (the same
    /// value as Enum.Material.X, rawequal, one table key), stored or
    /// default; a default CFrame and a stored one read as CFrames.
    #[test]
    fn enum_and_cframe_reads_keep_identity_and_values() {
        let out = run(r#"
            local p = Instance.new("Part")
            assert(rawequal(p.Material, Enum.Material.Plastic), "default Material")
            p.Material = Enum.Material.Neon
            assert(rawequal(p.Material, Enum.Material.Neon) and rawequal(p.Material, p.Material), "stored Material")
            local t = {[Enum.Material.Neon] = 1}
            assert(t[p.Material] == 1, "one table key")
            assert(typeof(p.CFrame) == "CFrame" and p.CFrame == CFrame.new(), "default CFrame")
            p.CFrame = CFrame.new(1, 2, 3) * CFrame.Angles(0, 1, 0)
            local got, want = p.CFrame, CFrame.new(1, 2, 3) * CFrame.Angles(0, 1, 0)
            assert(typeof(got) == "CFrame" and got.Position == want.Position and (got.LookVector - want.LookVector).Magnitude < 1e-5, "stored CFrame")
            assert(typeof(p.Size) == "Vector3" and typeof(p.Anchored) == "boolean", "Size / Anchored defaults")
            p.Size, p.Anchored = Vector3.new(3, 1, 5), true
            assert(p.Size == Vector3.new(3, 1, 5) and p.Anchored == true, "Size / Anchored stored")
            print("ENUMCF ok")
        "#);
        assert!(out.iter().any(|(_, s)| s.starts_with("ENUMCF ok")), "{out:?}");
    }

    /// A class neither the reflection database nor the API dump lists (a
    /// place saved by a newer Studio, an internal class) is still an
    /// Instance [Roblox docs: Instance]: it has Instance's members.
    #[test]
    fn an_unlisted_class_has_instance_members() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let odd = d.dom.insert(ws, InstanceBuilder::new("NoSuchClassInTheDump").with_name("Odd"));
        d.dom.insert(odd, InstanceBuilder::new("Folder").with_name("Inner"));
        let out = run_in_place(d, r#"
            local odd = workspace:WaitForChild("Odd")
            print("unlisted", odd:IsA("BasePart"), odd:FindFirstChild("Inner") ~= nil, #odd:GetChildren(), odd:GetFullName())
        "#);
        assert!(out.iter().any(|(_, t)| t.starts_with("unlisted false true 1 Workspace.Odd")), "{out:?}");
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
    }

    /// Text cut mid-character by `string.sub` (a display name shortened to
    /// fit) is taken where Roblox takes any bytes: in names and string
    /// properties the whole characters stay; an attribute keeps every byte
    /// (attribute_value: games keep `buffer.tostring` output in one).
    #[test]
    fn properties_names_and_attributes_take_non_utf8_strings() {
        let out = run(r#"
            local bad = "abcdef\xE2\x80" .. "..."
            local f = Instance.new("Folder", workspace)
            local v = Instance.new("StringValue", f)
            v.Value = bad
            v.Name = bad
            f:SetAttribute("a", bad)
            local bytes = buffer.tostring(buffer.fromstring(string.pack("<dd", 1, -2.5)))
            f:SetAttribute("b", bytes)
            print("utf8", v.Value, v.Name, f:GetAttribute("a") == bad, f:FindFirstChild(bad) == v,
                f:GetAttribute("b") == bytes, #f:GetAttribute("b"), typeof(f:GetAttribute("b")))
        "#);
        assert!(out.iter().any(|(_, t)| t.starts_with("utf8 abcdef... abcdef... true true true 16 string")), "{out:?}");
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
    }

    /// TextFits before a label's first layout measures its text against its
    /// box (Roblox answers at once; SettingsHub's version footer turns
    /// TextScaled on for a label whose TextFits is false right after making
    /// it).
    #[test]
    fn text_fits_before_the_first_layout() {
        let out = run(r#"
            local sg = Instance.new("ScreenGui", workspace)
            local roomy = Instance.new("TextLabel")
            roomy.Size = UDim2.fromOffset(300, 50)
            roomy.TextSize = 14
            roomy.Text = "Version 1"
            roomy.Parent = sg
            local tight = Instance.new("TextLabel")
            tight.Size = UDim2.fromOffset(10, 5)
            tight.TextSize = 14
            tight.Text = "A line of text far wider than its box"
            tight.Parent = sg
            print("fits", roomy.TextFits, tight.TextFits)
        "#);
        assert!(out.iter().any(|(_, t)| t.starts_with("fits true false")), "{out:?}");
    }

    /// The Developer Console's Script Profiler tab: ClientStart / ClientStop
    /// then ClientRequestData answers on OnNewData with the player and a
    /// session in the console's JSON form, and DeserializeJSON turns the
    /// wire form's FunctionIds / NodeIds into Children with self Duration.
    #[test]
    fn script_profiler_service_answers_the_console() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let r = security::with_main_identity(&rt.lua, security::CORE, || {
            rt.lua
                .load(r#"
                    local sp = game:GetService("ScriptProfilerService")
                    local me = Instance.new("Folder")
                    sp.OnNewData:Connect(function(player, json)
                        local d = sp:DeserializeJSON(json)
                        print("data", player == me, d.Version, #d.Nodes, d.SessionEndTime >= d.SessionStartTime)
                    end)
                    sp:ClientStart(me, 1000)
                    sp:ClientStop(me)
                    sp:ClientRequestData(me)
                    local d = sp:DeserializeJSON('{"Version":2,"Categories":[{"Name":"Heartbeat","NodeId":1}],'
                        .. '"Nodes":[{"TotalDuration":10,"FunctionIds":[1,2],"NodeIds":[2,3]},{"TotalDuration":4},{"TotalDuration":5}],'
                        .. '"Functions":[{"Name":"a","TotalDuration":4},{"Name":"b","TotalDuration":5}]}')
                    print("tree", d.Nodes[1].Children[1], d.Nodes[1].Children[2], d.Nodes[1].Duration,
                        d.Nodes[2].Children, d.Nodes[2].Duration, d.Nodes[1].FunctionIds, sp:DeserializeJSON(nil))
                "#)
                .set_name("=core")
                .exec()
        });
        assert!(r.is_ok(), "{r:?}");
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, t)| t.starts_with("tree 2 3 1 nil 4 nil nil")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("data true 2 0 true")), "{out:?}");
    }

    /// Bytecode whose loader raises an error (a constant table keyed by a
    /// constant not loaded yet: "table index is nil") fails to load, with
    /// native code on. The loader used to report success with the message
    /// where the closure goes, and the native compile of that "closure"
    /// segfaulted (a game's LocalScript whose bytecode had been mangled into
    /// UTF-8 text).
    #[test]
    fn a_loader_error_fails_the_load_with_native_code_on() {
        let mut bytes = crate::bytecode_cache::compiler().compile("--!native\nlocal t = {zz = {}} return t").unwrap();
        // The table constant {zz}: LBC_CONSTANT_TABLE (5) or
        // LBC_CONSTANT_TABLE_WITH_CONSTANTS (8), one key, constant 0 ("zz"),
        // right after the "zz" string constant (3, string 1). Point its key
        // at the table's own slot (1), still nil while it is built.
        let at = bytes.windows(5).position(|w| w[..2] == [3, 1] && (w[2] == 5 || w[2] == 8) && w[3..] == [1, 0]).expect("the {zz} constant");
        bytes[at + 4] = 1;
        let lua = Lua::new();
        lua.enable_jit(true);
        let err = lua.load(&bytes[..]).set_mode(mlua::chunk::ChunkMode::Binary).set_name("=T").into_function().unwrap_err();
        assert!(err.to_string().contains("T: table index is nil"), "{err}");
        // The stack is as it was: a good chunk loads and runs after.
        let good = crate::bytecode_cache::compiler().compile("--!native\nreturn 1 + 2").unwrap();
        assert_eq!(lua.load(&good[..]).set_mode(mlua::chunk::ChunkMode::Binary).eval::<i32>().unwrap(), 3);
    }

    /// Damaged bytecode fails to load instead of crashing the process. A
    /// place file stored a game's compiled LocalScript as text through a
    /// lossy UTF-8 conversion (each invalid byte became EF BF BD); the
    /// loader read string and proto ids out of range and Play died with
    /// SIGSEGV in loadsafe [verified: gdb, an offline Play of a 10.5k
    /// instance place, 2026-12-05]. Every truncation of a good chunk fails
    /// too, and no single damaged byte crashes the loader.
    #[test]
    fn damaged_bytecode_fails_the_load() {
        let source = r##"
            local t = {a = 0.1, b = "héllo \u{2713}", c = {1, 2, 3}, [4] = vector.create(1, 2, 3)}
            local function f(x, ...) return x * 1.7 + select("#", ...), t.a, math.floor(x) end
            local g = function() return f(2.5, t.b, t.c) end
            return g(), workspace and workspace.Name, string.format("%d", 1e6)
        "##;
        let good = crate::bytecode_cache::compiler().compile(source).unwrap();
        let lua = Lua::new();
        lua.enable_jit(false);
        let load = |b: &[u8]| lua.load(b).set_mode(mlua::chunk::ChunkMode::Binary).set_name("=T").into_function();
        let lossy = String::from_utf8_lossy(&good).into_owned().into_bytes();
        assert_ne!(lossy, good, "the chunk has non-UTF-8 bytes");
        let err = load(&lossy).unwrap_err().to_string();
        assert!(err.contains("T: malformed bytecode"), "{err}");
        for n in 1..good.len() {
            assert!(load(&good[..n]).is_err(), "a chunk cut at {n} loads");
        }
        for i in 0..good.len() {
            for v in [0x00, 0x7f, 0x80, 0xff] {
                let mut b = good.clone();
                b[i] = v;
                let _ = load(&b);
            }
        }
        // The stack is as it was: the good chunk loads and runs after.
        let (_, ws, n): (f64, mlua::Value, String) = load(&good).unwrap().call(()).unwrap();
        assert!(ws.is_nil());
        assert_eq!(n, "1000000");
    }

    /// Properties newer than the bundled reflection database resolve their enum
    /// or primitive type from `api-dump.json` via `dump_prop_desc`, allowing
    /// typed reads/writes and rejecting wrong-type assignments.
    #[test]
    fn dump_only_enum_and_primitive_properties_resolve_from_api_dump() {
        let api = rustudio_core::api::get().expect("bundled api-dump.json");
        let db = doc::db();
        let in_db = |class: &str, prop: &str| {
            db.classes
                .get(class)
                .is_some_and(|c| db.superclasses_iter(c).any(|cls| cls.properties.contains_key(prop)))
        };

        // Find a writable, creatable dump-only Enum property with >= 2 enum items.
        let mut enum_case: Option<(String, String, String, String)> = None;
        // Find a writable, creatable dump-only Primitive (bool or float) property.
        let mut prim_case: Option<(String, String, String)> = None;

        for class_name in &api.class_order {
            let class = &api.classes[class_name];
            if !class.creatable {
                continue;
            }
            for prop_name in &class.order {
                let m = &class.members[prop_name];
                if m.kind != rustudio_core::api::Kind::Property || m.read_only || m.security != "None" {
                    continue;
                }
                if in_db(class_name, prop_name) {
                    continue;
                }
                if let Some((cat, ty)) = m.value_type.as_ref() {
                    if enum_case.is_none() && cat == "Enum" {
                        if let Some(items) = api.enums.get(ty) {
                            if let Some((item_name, _)) = items.iter().find(|(_, v)| *v != 0).or_else(|| items.first()) {
                                enum_case = Some((class_name.clone(), prop_name.clone(), ty.clone(), item_name.clone()));
                            }
                        }
                    }
                    if prim_case.is_none()
                        && cat == "Primitive"
                        && matches!(ty.as_str(), "float" | "double" | "int" | "int64")
                    {
                        prim_case = Some((class_name.clone(), prop_name.clone(), ty.clone()));
                    }
                }
                if enum_case.is_some() && prim_case.is_some() {
                    break;
                }
            }
            if enum_case.is_some() && prim_case.is_some() {
                break;
            }
        }

        let (e_cls, e_prop, e_ty, e_item) = enum_case.expect("expected at least one dump-only enum property");
        assert!(matches!(prop_desc(&e_cls, &e_prop), Some((_, DataType::Enum(t), false)) if t == e_ty));
        let out = run(&format!(
            r#"
            local inst = Instance.new("{e_cls}")
            inst.{e_prop} = Enum.{e_ty}.{e_item}
            assert(typeof(inst.{e_prop}) == "EnumItem", typeof(inst.{e_prop}))
            assert(inst.{e_prop} == Enum.{e_ty}.{e_item}, tostring(inst.{e_prop}))
            local ok = pcall(function() inst.{e_prop} = Enum.Material.Grass end)
            print("enum-ok:" .. tostring(not ok))
            "#
        ));
        let text = out.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("enum-ok:true"), "{e_cls}.{e_prop}: {text}");

        let (p_cls, p_prop, p_ty) = prim_case.expect("expected at least one dump-only primitive property");
        assert!(matches!(prop_desc(&p_cls, &p_prop), Some((_, DataType::Value(_), false))));
        let (good_val, bad_val) = if matches!(p_ty.as_str(), "int" | "int64") {
            ("7", "\"not a number\"")
        } else {
            ("0.5", "\"not a number\"")
        };
        let out = run(&format!(
            r#"
            local inst = Instance.new("{p_cls}")
            inst.{p_prop} = {good_val}
            assert(inst.{p_prop} == {good_val}, tostring(inst.{p_prop}))
            local ok = pcall(function() inst.{p_prop} = {bad_val} end)
            print("prim-ok:" .. tostring(not ok))
            "#
        ));
        let text = out.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("prim-ok:true"), "{p_cls}.{p_prop}: {text}");
    }

    #[test]
    fn camera_zoom_limits_clamp_the_property_being_set() {
        let mut doc = Document::new_place();
        let players = doc.find_child(doc.dom.root_ref(), "Players").unwrap();
        doc.dom.insert(players, InstanceBuilder::new("Player").with_name("TestPlayer"));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(doc, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            for _, instance in {game:GetService("StarterPlayer"), game.Players.TestPlayer} do
                instance.CameraMinZoomDistance = 1
                instance.CameraMaxZoomDistance = 50
                instance.CameraMinZoomDistance = 75
                assert(instance.CameraMinZoomDistance == 50 and instance.CameraMaxZoomDistance == 50)
                instance.CameraMaxZoomDistance = 25
                assert(instance.CameraMinZoomDistance == 50 and instance.CameraMaxZoomDistance == 50)
                instance.CameraMinZoomDistance = 10
                instance.CameraMaxZoomDistance = "25"
                assert(instance.CameraMinZoomDistance == 10 and instance.CameraMaxZoomDistance == 25)
            end
        "#).exec().unwrap();
    }

    /// A Cancel callback that binds its own name again while BindAction
    /// replaces it leaves one action of that name, which UnbindAction
    /// removes (as before #147).
    #[test]
    fn a_cancel_callback_rebinding_its_name_leaves_no_stale_action() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local CAS = game:GetService("ContextActionService")
            local once = true
            local function f(_, state)
                if state == Enum.UserInputState.Cancel and once then
                    once = false
                    CAS:BindAction("A", f, false)
                end
            end
            CAS:BindAction("A", f, false)
            CAS:BindAction("A", f, false)
            CAS:UnbindAction("A")
            assert(next(CAS:GetBoundActionInfo("A")) == nil, "GetBoundActionInfo")
            assert(CAS:GetAllBoundActionInfo().A == nil, "GetAllBoundActionInfo still lists A")
        "#).exec().unwrap();
    }

    /// A Bool action released because it moved to another InputContext reads
    /// true while its key is held afterwards, and a later tree change doesn't
    /// release it (as before #147: Pressed and StateChanged(true) fire, so
    /// GetState false contradicted them).
    #[test]
    fn an_input_action_released_by_a_context_move_presses_again() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local ctx1 = Instance.new("InputContext", workspace)
            local ctx2 = Instance.new("InputContext", workspace)
            local a = Instance.new("InputAction")
            a.Type = Enum.InputActionType.Bool
            Instance.new("InputBinding", a).KeyCode = Enum.KeyCode.Space
            a.Parent = ctx1
            _G.a, _G.ctx2, _G.log = a, ctx2, {}
            a.Released:Connect(function() table.insert(_G.log, "Released") end)
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        rt.lua.load("_G.a:Fire(true) _G.a.Parent = _G.ctx2").exec().unwrap();
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            assert(_G.a:GetState() == false, "the move released it")
            _G.log = {}
            __rs_input_event("Begin", "Keyboard", "Space", 0, 0, 0, 0, 0, false)
            assert(_G.a:GetState() == true, "Space held")
            Instance.new("Part", workspace)
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            assert(_G.a:GetState() == true and #_G.log == 0, `after a tree change: {_G.a:GetState()} {table.concat(_G.log, ",")}`)
        "#).exec().unwrap();
    }

    /// Instance.Capabilities reads from a game script as a
    /// SecurityCapabilities [verified: Studio 0.750, Script and LocalScript].
    #[test]
    fn a_game_script_reads_instance_capabilities() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let got: String = security::with_main_identity(&rt.lua, security::GAME, || {
            rt.lua.load(r#"
                local f, m = Instance.new("Folder"), Instance.new("Model")
                return typeof(f.Capabilities) .. " " .. typeof(m.Capabilities)
            "#).set_name("=Workspace.Script").eval()
        }).unwrap();
        assert_eq!(got, "SecurityCapabilities SecurityCapabilities");
    }

    #[test]
    fn a_held_input_action_keeps_its_state_through_garbage_collection() {
        // The action is looked up by name each time and no script holds it:
        // its state outlives a collection (it read 0 with W still held).
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local ctx = Instance.new("InputContext", workspace)
            ctx.Name = "Ctx"
            local throttle = Instance.new("InputAction", ctx)
            throttle.Name = "Throttle"
            throttle.Type = Enum.InputActionType.Direction1D
            Instance.new("InputBinding", throttle).Up = Enum.KeyCode.W
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"__rs_input_event("Begin", "Keyboard", "W", 0, 0, 0, 0, 0, false)"#).exec().unwrap();
        rt.lua.load("assert(workspace.Ctx.Throttle:GetState() == 1)").exec().unwrap();
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        rt.lua.load(r#"assert(workspace.Ctx.Throttle:GetState() == 1, "after a collection: " .. tostring(workspace.Ctx.Throttle:GetState()))"#)
            .exec()
            .unwrap();
        // A destroyed action's state goes.
        rt.lua.load("workspace.Ctx.Throttle:Destroy()").exec().unwrap();
        rt.step(1.0 / 60.0);
    }

    #[test]
    fn input_actions_keep_gamepad_sticks_and_other_held_bindings() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local ctx = Instance.new("InputContext", workspace)
            ctx.Name = "TestInputContext"
            local move = Instance.new("InputAction", ctx)
            move.Name = "Move"
            move.Type = Enum.InputActionType.Direction2D
            local stick = Instance.new("InputBinding", move)
            stick.KeyCode = Enum.KeyCode.Thumbstick1
            stick.Deadzone = NumberRange.new(0, 1)
            stick.ResponseCurve = 2
            local keyboard = Instance.new("InputBinding", move)
            keyboard.Up = Enum.KeyCode.W

            local jump = Instance.new("InputAction", ctx)
            jump.Name = "Jump"
            local button = Instance.new("InputBinding", jump)
            button.KeyCode = Enum.KeyCode.ButtonA
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            local move = workspace.TestInputContext.Move
            local jump = workspace.TestInputContext.Jump
            local presses, releases = 0, 0
            jump.Pressed:Connect(function() presses += 1 end)
            jump.Released:Connect(function() releases += 1 end)

            local function input(state, device, key, x)
                __rs_input_event(state, device, key, x or 0, 0, 0, 0, 0, false)
            end
            input("Change", "Gamepad1", "Thumbstick1", .5)
            assert(move:GetState() == Vector2.new(.25, 0), tostring(move:GetState()))
            __rs_input_frame_end(1/60)
            input("Begin", "Keyboard", "W")
            assert(move:GetState() == Vector2.new(.25, 1))
            input("Change", "Gamepad1", "Thumbstick1", 0)
            assert(move:GetState() == Vector2.new(0, 1))
            input("End", "Keyboard", "W")
            assert(move:GetState() == Vector2.zero)
            input("Begin", "Gamepad1", "ButtonA")
            input("Begin", "Gamepad2", "ButtonA")
            input("End", "Gamepad1", "ButtonA")
            assert(jump:GetState())
            input("End", "Gamepad2", "ButtonA")
            assert(not jump:GetState())
            task.defer(function() assert(presses == 1 and releases == 1) end)
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn uis_get_keys_pressed_and_cas_mouse_movement_change() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        w.keys_down.insert("LeftShift".into());
        w.keys_down.insert("X".into());
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local UIS = game:GetService("UserInputService")
            local CAS = game:GetService("ContextActionService")
            local pressed = UIS:GetKeysPressed()
            assert(#pressed == 2, "expected 2 pressed keys, got " .. tostring(#pressed))
            local names = {}
            for _, io in ipairs(pressed) do
                assert(io.UserInputType == Enum.UserInputType.Keyboard)
                assert(io.UserInputState == Enum.UserInputState.Begin)
                table.insert(names, io.KeyCode.Name)
            end
            table.sort(names)
            assert(names[1] == "LeftShift" and names[2] == "X", table.concat(names, ","))

            -- MouseMovement Begin before binding must not block dynamically bound
            -- MouseMovement actions (F3X FreeDragging pattern).
            __rs_input_event("Begin", "MouseMovement", "Unknown", 10, 10, 0, 0, 0, false)
            local moves = 0
            CAS:BindAction("StartDrag", function(_, state)
                if state == Enum.UserInputState.Begin then
                    CAS:BindAction("WatchDrag", function(_, mstate)
                        if mstate == Enum.UserInputState.Change then
                            moves += 1
                        end
                        return Enum.ContextActionResult.Pass
                    end, false, Enum.UserInputType.MouseMovement)
                end
                return Enum.ContextActionResult.Pass
            end, false, Enum.UserInputType.MouseButton1)
            __rs_input_event("Begin", "MouseButton1", "Unknown", 10, 10, 0, 0, 0, false)
            __rs_input_event("Change", "MouseMovement", "Unknown", 20, 15, 0, 10, 5, false)
            assert(moves == 1, "expected newly bound MouseMovement action to hear Change, got " .. tostring(moves))
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn input_actions_follow_ui_button_presses() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local gui = Instance.new("ScreenGui", workspace)
            gui.Name = "TestGui"
            local text = Instance.new("TextButton", gui)
            text.Name = "Text"
            local image = Instance.new("ImageButton", gui)
            image.Name = "Image"
            local ctx = Instance.new("InputContext", workspace)
            ctx.Name = "TestInputContext"
            local closed = Instance.new("InputContext", workspace)
            closed.Name = "Closed"
            closed.Enabled = false
            counts = {}
            local function action(parent, name, button, key)
                local a = Instance.new("InputAction", parent)
                a.Name = name
                local b = Instance.new("InputBinding", a)
                b.UIButton = button
                if key then b.KeyCode = key end
                counts[name] = { 0, 0 }
                a.Pressed:Connect(function() counts[name][1] += 1 end)
                a.Released:Connect(function() counts[name][2] += 1 end)
                return a
            end
            action(ctx, "Open", text, Enum.KeyCode.E)
            action(ctx, "Fire", image)
            action(ctx, "Off", text).Enabled = false
            action(closed, "Shut", text)
            action(ctx, "Jump", nil, Enum.KeyCode.Space)
            function state(name)
                return (workspace.TestInputContext:FindFirstChild(name) or workspace.Closed:FindFirstChild(name)):GetState()
            end
            function input(st, device, key)
                __rs_input_event(st, device, key, 0, 0, 0, 0, 0, device ~= "Keyboard")
            end
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        let button = |name: &str| rt.lua.load(format!("return workspace.TestGui.{name}")).eval::<Value>().unwrap();
        let ui = |name: &str, down: bool| domains::gui_input::ui_button(&rt.lua, button(name), down);
        let check = |src: &str| rt.lua.load(format!("assert({src})")).exec().unwrap();

        ui("Text", true);
        check(r#"state("Open") and not state("Fire") and not state("Off") and not state("Shut") and not state("Jump")"#);
        // The key bound with it neither presses nor lets go again.
        check(r#"(function() input("Begin", "Keyboard", "E") input("End", "Keyboard", "E") return state("Open") end)()"#);
        ui("Text", false);
        check(r#"not state("Open")"#);
        // Held while the mouse is down; let go with no MouseButton1Up (the
        // button was hidden) when the left button comes up.
        ui("Image", true);
        check(r#"state("Fire") and not state("Open")"#);
        check(r#"(function() input("End", "MouseButton1", "Unknown") return not state("Fire") end)()"#);
        ui("Image", false);
        // A button destroyed mid-press lets its action go.
        ui("Image", true);
        check(r#"state("Fire")"#);
        rt.lua.load("workspace.TestGui.Image:Destroy()").exec().unwrap();
        rt.step(1.0 / 60.0);
        check(r#"not workspace.TestInputContext.Fire:GetState()"#);
        rt.step(1.0 / 60.0);
        check(r#"counts.Open[1] == 1 and counts.Open[2] == 1"#);
        check(r#"counts.Fire[1] == 2 and counts.Fire[2] == 2"#);
        check(r#"counts.Off[1] == 0 and counts.Shut[1] == 0 and counts.Jump[1] == 0"#);
        let out = rt.leave().output;
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn cancelled_thread_waiting_on_a_signal_never_resumes() {
        // A tween loop (`… RenderStepped:Wait()`) cancelled by the next
        // tween: only the new one may write.
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local rs = game:GetService("RunService")
            local current
            local function tween(to)
                if current then task.cancel(current) end
                current = task.spawn(function()
                    for _ = 1, 3 do
                        value = to
                        rs.RenderStepped:Wait()
                    end
                    value = to
                end)
            end
            tween(104)
            first = current
            tween(49)
        "#).exec().unwrap();
        let rs = { let w = world(&rt.lua).unwrap(); w.d().find_child(w.d().dom.root_ref(), "RunService").unwrap() };
        for _ in 0..5 {
            rt.fire(rs, "RenderStepped", vec![Value::Number(1.0 / 60.0)]);
            let v: f64 = rt.lua.load("return value").eval().unwrap();
            assert_eq!(v, 49.0, "the cancelled tween wrote");
        }
        let status: String = rt.lua.load("return coroutine.status(first)").eval().unwrap();
        assert_eq!(status, "dead");
        let out = rt.leave().output;
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn render_callbacks_run_before_waiting_tasks_resume() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local seen = false
            game:GetService("RunService").RenderStepped:Connect(function() seen = true end)
            task.spawn(function() task.wait(); assert(seen, "render callback ran after task.wait") end)
        "#).exec().unwrap();
        let rs = { let w = world(&rt.lua).unwrap(); w.d().find_child(w.d().dom.root_ref(), "RunService").unwrap() };
        rt.fire(rs, "RenderStepped", vec![Value::Number(1.0 / 60.0)]);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn timers_keep_legacy_cadence_and_can_cancel_another_due_task() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            result = {}
            local function mark(name)
                table.insert(result, name)
            end
            local cancelled
            task.delay(0, function()
                task.cancel(cancelled)
                mark("task")
                task.wait()
                mark("again")
            end)
            cancelled = task.delay(0, function() mark("cancelled") end)
            spawn(function() mark("spawn") end)
            task.spawn(function()
                wait()
                mark("wait")
            end)
        "#).exec().unwrap();
        let state = || rt.lua.load("return table.concat(result, ',')").eval::<String>().unwrap();
        rt.step(1.0 / 60.0);
        assert_eq!(state(), "task");
        rt.step(1.0 / 60.0);
        assert_eq!(state(), "task,spawn,wait,again");
    }

    #[test]
    fn playing_an_unloaded_sound_keeps_its_play_request() {
        let probe = r#"
            local sound = Instance.new("Sound", workspace)
            local missingId = "rbxasset://sounds/rustudio-test-file-does-not-exist.ogg"
            local played, loaded = 0, 0
            sound.Played:Connect(function(id)
                played += 1
                assert(id == missingId)
                assert(sound.Playing == (not immediate))
                assert(not sound.IsLoaded and sound.TimeLength == 0)
            end)
            sound.Loaded:Connect(function() loaded += 1 end)
            sound.SoundId = missingId
            assert(not sound.Playing and not sound.IsLoaded and sound.TimeLength == 0)
            sound:Play()
            assert(sound.Playing and not sound.IsLoaded and sound.TimeLength == 0)
            assert(played == (if immediate then 1 else 0) and loaded == 0)
            task.wait()
            assert(sound.Playing and not sound.IsLoaded and sound.TimeLength == 0)
            assert(played == 1 and loaded == 0)
            task.wait(0.25)
            assert(sound.Playing and not sound.IsLoaded and sound.TimeLength == 0)
            assert(played == 1 and loaded == 0)
            print("sound request checked")
        "#;
        for (signal_behavior, immediate) in [(1, true), (2, false)] {
            let mut d = Document::new_place();
            let workspace = d.workspace().unwrap();
            d.dom.get_by_ref_mut(workspace).unwrap().properties.insert(
                ustr("SignalBehavior2"),
                Variant::Enum(rbx_dom_weak::types::Enum::from_u32(signal_behavior)),
            );
            let out = run_in_place(d, &format!("local immediate = {immediate}\n{probe}"));
            assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
            assert!(out.iter().any(|(_, msg)| msg.starts_with("sound request checked")), "{out:?}");
        }
    }

    #[test]
    fn controlled_textbox_observes_committed_typing_without_echoing_the_caret() {
        use signal_timing::SignalMode;

        for signal_mode in [SignalMode::Immediate, SignalMode::Deferred] {
            let rt = Runtime::new().unwrap();
            let mut w = World::new(Document::new_place(), RunMode::Play);
            w.side = Side::Client;
            w.signal_mode = signal_mode;
            rt.enter(w);
            rt.bind_globals().unwrap();
            rt.step(1.0 / 60.0);
            let r: Ref = opt_inst(&rt.lua.load(r#"
                local gui = Instance.new("ScreenGui", game:GetService("StarterGui"))
                box = Instance.new("TextBox", gui)
                box.ClearTextOnFocus = true
                box.TextEditable = true
                box.Text = "old"
                box:CaptureFocus()
                assert(box:IsFocused(), "CaptureFocus did not focus the TextBox")
                assert(box.Text == "" and box.CursorPosition == 1, "CaptureFocus did not clear Text")
                events = {}
                for _, prop in {"Text", "CursorPosition", "SelectionStart"} do
                    box:GetPropertyChangedSignal(prop):Connect(function()
                        table.insert(events, string.format("%s:%s:%d:%d",
                            prop, box.Text, box.CursorPosition, box.SelectionStart))
                    end)
                end
                box:GetPropertyChangedSignal("Text"):Connect(function()
                    -- A controlled component reads the edit and renders those props back.
                    local text, caret, selection = box.Text, box.CursorPosition, box.SelectionStart
                    box.Text = text
                    box.CursorPosition = caret
                    box.SelectionStart = selection
                end)
                return box
            "#).eval::<Value>().unwrap()).unwrap();
            rt.dispatch();
            crate::gui::share().tb_script_sel.retain(|(box_ref, ..)| *box_ref != r);

            domains::gui_input::apply_textbox_edit(&rt.lua, r, Some("a".into()), Some(2), None);
            rt.dispatch();
            rt.lua.load(r#"
                assert(table.concat(events, ",") == "CursorPosition:a:2:-1,Text:a:2:-1")
            "#).exec().unwrap();
            assert!(!crate::gui::share().tb_script_sel.iter().any(|(box_ref, ..)| *box_ref == r));

            rt.lua.load(r#"
                box:GetPropertyChangedSignal("Text"):Connect(function()
                    box.CursorPosition = 1
                end)
            "#).exec().unwrap();
            domains::gui_input::apply_textbox_edit(&rt.lua, r, Some("ab".into()), Some(3), None);
            rt.dispatch();
            rt.lua.load("assert(box.Text == 'ab' and box.CursorPosition == 1)").exec().unwrap();
            let mut gui = crate::gui::share();
            assert!(gui.tb_script_sel.contains(&(r, Some(1), None)));
            gui.focus = None;
            gui.focus_req.retain(|req| *req != Some(r));
            gui.tb_cursor.remove(&r);
            gui.tb_sel.remove(&r);
            gui.tb_script_sel.retain(|(box_ref, ..)| *box_ref != r);
        }
    }

    #[test]
    fn same_brightness_leaves_the_journal_and_signals_untouched() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let exec = |source| rt.lua.load(source).exec().unwrap();
        let journal_end = || world(&rt.lua).unwrap().d().journal_end();
        exec(r#"
            light = Instance.new("PointLight", workspace)
            changes = 0
            light.Changed:Connect(function(name)
                if name == "Brightness" then changes += 1 end
            end)
        "#);
        let before = journal_end();
        exec("light.Brightness = light.Brightness");
        rt.dispatch();
        exec("assert(changes == 0)");
        assert_eq!(before, journal_end());
        exec("light.Brightness = light.Brightness + 0.25");
        rt.dispatch();
        exec("assert(changes == 1)");
        assert_eq!(before + 1, journal_end());
        exec("light.Brightness = light.Brightness");
        rt.dispatch();
        exec("assert(changes == 1)");
        assert_eq!(before + 1, journal_end());
    }

    #[test]
    fn children_arrays_are_independent_and_keep_instance_identity() {
        let out = run(r#"
            local folder = Instance.new("Folder")
            local empty = folder:GetChildren()
            empty[1] = folder
            assert(#folder:GetChildren() == 0)
            local child = Instance.new("Part", folder)
            assert(folder:GetChildren()[1] == child and empty[1] == folder)
            local singleton = folder:GetChildren()
            singleton[1] = nil
            assert(folder:GetChildren()[1] == child and #singleton == 0)
            local other = Instance.new("Model", folder)
            local children = folder:GetChildren()
            assert(#children == 2 and children[1] == child and children[2] == other)
            assert(child:IsA("BasePart") and not other:IsA("BasePart"))
            assert(not child:IsA("a class that doesn't exist"))
        "#);
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    /// WaitForChild resumes from the child's arrival, before the handlers
    /// of what is added after it in the same step: the gun's handler, waiting
    /// on its ToolWeld, finishes before the knife's, which comes whole right
    /// after (a game that equips whichever tool's handler is built first).
    /// Polled once a frame, the knife's ran first. The timeout and a
    /// renamed child still end the wait.
    #[test]
    fn wait_for_child_resumes_when_the_child_arrives() {
        let out = run(r#"
            local bp = Instance.new("Folder")
            bp.Name = "Backpack"
            bp.Parent = workspace
            local order = {}
            bp.ChildAdded:Connect(function(tool)
                tool:WaitForChild("ToolWeld")
                table.insert(order, tool.Name)
            end)
            local gun = Instance.new("Folder")
            gun.Name = "Gun"
            gun.Parent = bp
            task.wait()
            task.wait()
            local weld = Instance.new("Motor6D")
            weld.Name = "ToolWeld"
            weld.Parent = gun
            local knife = Instance.new("Folder")
            knife.Name = "Knife"
            local kweld = Instance.new("Motor6D")
            kweld.Name = "ToolWeld"
            kweld.Parent = knife
            knife.Parent = bp
            task.wait()
            task.wait()
            print("order " .. table.concat(order, ","))
            print("timeout " .. tostring(workspace:WaitForChild("Nope", 0.1)))
            local f = Instance.new("Folder")
            f.Name = "x"
            f.Parent = workspace
            task.delay(0.1, function() f.Name = "Renamed" end)
            print("renamed " .. workspace:WaitForChild("Renamed").Name)
        "#);
        let has = |want: &str| out.iter().any(|(_, s)| s.starts_with(want));
        assert!(has("order Gun,Knife "), "{out:?}");
        assert!(has("timeout nil "), "{out:?}");
        assert!(has("renamed Renamed "), "{out:?}");
    }

    /// The last handler leaving an instance stops it being listened to
    /// (writes take the quiet path again); a remaining one keeps it.
    #[test]
    fn disconnecting_the_last_handler_stops_listening() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let env = crate::globals_parity::harness_env(&rt.lua).unwrap();
        let p: Value = rt
            .lua
            .load(
                r#"local l = Instance.new("TextLabel")
                l.Parent = workspace
                local n = 0
                local a = l:GetPropertyChangedSignal("Text"):Connect(function() n += 1 end)
                local b = l.Changed:Connect(function() end)
                a:Disconnect()
                l.Text = "x"
                _G.keep = function() return n, b end
                return l"#,
            )
            .set_environment(env.clone())
            .eval()
            .unwrap();
        let r = opt_inst(&p).unwrap();
        assert!(world(&rt.lua).unwrap().listening.contains(&r));
        rt.lua.load(r#"local _, b = _G.keep() b:Disconnect()"#).set_environment(env).exec().unwrap();
        assert!(!world(&rt.lua).unwrap().listening.contains(&r));
        rt.leave();
    }

    /// String properties written from the stack (`typed_write`) store,
    /// fire and read back as the full path does; WaitForChild on a child
    /// that is there answers it at once.
    #[test]
    fn string_writes_and_present_wait_for_child_match_the_full_path() {
        let out = run(r#"
            local l = Instance.new("TextLabel")
            l.Parent = workspace
            local seen = {}
            l:GetPropertyChangedSignal("Text"):Connect(function() table.insert(seen, l.Text) end)
            l.Text = "a"
            l.Text = "a"
            l.Text = "b\255c"
            local v = Instance.new("StringValue")
            v.Value = "x"
            l.Name = "Label"
            print("seen " .. table.concat(seen, ",") .. " " .. #l.Text .. " " .. v.Value)
            print("wfc " .. tostring(workspace:WaitForChild("Label") == l) .. " " .. tostring(workspace:WaitForChild("Label", 1) == l))
            print("bad " .. tostring(pcall(function() return workspace:WaitForChild(nil) end)))
        "#);
        let has = |want: &str| out.iter().any(|(_, s)| s.starts_with(want));
        assert!(has("seen a,bc 2 x"), "{out:?}");
        assert!(has("wfc true true"), "{out:?}");
        assert!(has("bad false"), "{out:?}");
    }

    /// Handler threads are reused only when nothing can tell: a thread a
    /// handler stored (coroutine.running) stays its own and dead, an error
    /// or a yield inside a handler leaves later handlers and the yielded
    /// one unaffected.
    #[test]
    fn reused_handler_threads_are_invisible() {
        let out = run(r#"
            local be = Instance.new("BindableEvent")
            local kept, order = {}, {}
            be.Event:Connect(function(k)
                if k == "keep" then table.insert(kept, coroutine.running()) end
                if k == "err" then error("boom") end
                if k == "yield" then task.wait() table.insert(order, "resumed") end
                table.insert(order, k)
            end)
            for _, k in {"plain", "keep", "plain", "err", "plain", "keep", "yield", "plain", "plain"} do
                be:Fire(k)
            end
            task.wait()
            task.wait()
            print("kept " .. #kept .. " " .. tostring(kept[1] ~= kept[2]) .. " "
                .. coroutine.status(kept[1]) .. " " .. coroutine.status(kept[2]))
            print("order " .. table.concat(order, ","))
            print("main " .. tostring(coroutine.running() ~= nil))
        "#);
        let has = |want: &str| out.iter().any(|(_, s)| s.starts_with(want));
        assert!(has("kept 2 true dead dead"), "{out:?}");
        assert!(has("order plain,keep,plain,plain,keep,plain,plain,resumed,yield"), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.contains("boom")), "{out:?}");
        assert!(has("main true"), "{out:?}");
    }

    /// A pending WaitForChild is checked natively once a frame: it warns
    /// once at 5 s, a child that arrives wakes it, and one cancelled while
    /// waiting leaves no tick behind once its tick sees it dead.
    #[test]
    fn wait_for_child_ticks_natively() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                r#"
                    task.spawn(function() workspace:WaitForChild("Never") end)
                    local gone = task.spawn(function() workspace:WaitForChild("Gone") end)
                    task.cancel(gone)
                    task.spawn(function() print("got " .. workspace:WaitForChild("Later").Name) end)
                    task.wait(0.2)
                    local f = Instance.new("Folder")
                    f.Name = "Later"
                    f.Parent = workspace
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..390 {
            rt.step(1.0 / 60.0);
        }
        let (waits, ticks) = {
            let s = rt.lua.app_data_ref::<Sched>().unwrap();
            (s.child_waits.len(), s.child_wait_timer_count())
        };
        let out = rt.leave().output;
        let warned = out.iter().filter(|(_, s)| s.starts_with("Infinite yield possible on 'Workspace:WaitForChild(\"Never\")'")).count();
        assert_eq!(warned, 1, "{out:?}");
        assert!(!out.iter().any(|(_, s)| s.contains("\"Gone\"")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("got Later")), "{out:?}");
        assert_eq!((waits, ticks), (1, 1), "only the endless wait still ticks");
    }

    #[test]
    fn native_attribute_reads_keep_luau_types() {
        let out = run(r#"
            local light = Instance.new("PointLight")
            light:SetAttribute("BaseBrightness", 0.625)
            light:SetAttribute("Enabled", false)
            local seed = Vector3.new(1, 2, 3)
            light:SetAttribute("FlickerSeed", seed)
            assert(light:GetAttribute("BaseBrightness") == 0.625)
            assert(light:GetAttribute("Enabled") == false)
            assert(light:GetAttribute("FlickerSeed") == seed)
            light:SetAttribute("BaseBrightness", nil)
            assert(light:GetAttribute("BaseBrightness") == nil)
        "#);
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn value_changed_delivers_typed_value_and_property_signal_has_no_arguments() {
        let out = run(r##"
            local n = Instance.new("NumberValue")
            n.Changed:Connect(function(v) assert(type(v) == "number"); print("value", 1-v) end)
            n:GetPropertyChangedSignal("Value"):Connect(function(...) assert(select("#", ...) == 0); print("property") end)
            n.Value = .25
        "##);
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("value 0.75 ")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("property ")), "{out:?}");
    }

    #[test]
    fn basics() {
        let out = run("local p = Instance.new(\"Part\")\n\
            p.Name = \"X\"\n\
            p.Size = Vector3.new(2, 3, 4)\n\
            p.Parent = workspace\n\
            local hits = 0\n\
            p.Changed:Connect(function(prop) hits += 1 end)\n\
            p.Transparency = 0.5\n\
            print(workspace:FindFirstChild(\"X\") == p, p.Size.Y, typeof(p), p:IsA(\"BasePart\"))\n\
            local t = task.wait(0.5)\n\
            print(\"waited\", t >= 0.49, hits)\n\
            print(tostring(CFrame.new(1, 2, 3) * Vector3.new(1, 0, 0)), Enum.Material.Neon.Value)\n\
            local ok, err = pcall(function() return p.Nope end)\n\
            print(ok, err)\n\
            error(\"boom\")\n");
        let text: Vec<&str> = out.iter().map(|(_, s)| s.as_str()).collect();
        assert!(text[0].starts_with("true 3 Instance true"), "{text:?}");
        assert!(text[0].contains("ServerScriptService.T:8"), "{text:?}");
        assert!(text[1].starts_with("waited true 1"), "{text:?}");
        assert!(text[2].starts_with("2, 2, 3 288"), "{text:?}");
        assert!(
            text[3].contains("Nope is not a valid member of Part"),
            "{text:?}"
        );
        assert!(
            out[4].0 == Level::Error && out[4].1.contains("ServerScriptService.T:14: boom"),
            "{out:?}"
        );
    }

    /// Model pivots as a Studio gave them (2026-11-15, the same
    /// script in execute_luau): a PrimaryPart destroyed or parented out of
    /// its model is cleared at once and the pivot stays where the part's
    /// was; PivotTo then moves the WorldPivot with the parts.
    #[test]
    fn pivot_follows_pivot_to_and_lost_primary_part() {
        let out = run("local m = Instance.new(\"Model\")\n\
            local c = Instance.new(\"Part\") c.Name = \"Center\" c.Anchored = true c.Position = Vector3.new(0, 900, 0) c.Parent = m\n\
            local a = Instance.new(\"Part\") a.Anchored = true a.Position = Vector3.new(0, 900, 60) a.Parent = m\n\
            m.PrimaryPart = c m.Parent = workspace\n\
            local k = m:Clone() k.Parent = workspace\n\
            k.Center:Destroy()\n\
            print(\"A\", k.PrimaryPart, k:GetPivot().Position)\n\
            k:PivotTo(CFrame.new(0, 400, 300))\n\
            k:PivotTo(CFrame.new(10, 400, 300))\n\
            print(\"B\", k:GetPivot().Position, k.Part.Position)\n\
            local k2 = m:Clone() k2.Parent = workspace\n\
            k2.Center.Parent = workspace\n\
            print(\"C\", k2.PrimaryPart, k2:GetPivot().Position)\n\
            local k3 = m:Clone() k3.Center:Destroy()\n\
            print(\"D\", k3.PrimaryPart)\n");
        let text: Vec<&str> = out.iter().map(|(_, s)| s.as_str()).collect();
        assert!(text[0].starts_with("A nil 0, 900, 0"), "{text:?}");
        assert!(text[1].starts_with("B 10, 400, 300 10, 400, 360"), "{text:?}");
        assert!(text[2].starts_with("C nil 0, 900, 0"), "{text:?}");
        assert!(text[3].starts_with("D nil"), "{text:?}");
    }

    #[test]
    fn legacy_primary_part_methods_use_the_part_cframe() {
        let out = run(r#"
            local model = Instance.new("Model", workspace)
            local root = Instance.new("Part", model)
            local sibling = Instance.new("Part", model)
            local spawn = CFrame.new(-305.21, 182.035, 222.9)
            local ok, err = pcall(model.GetPrimaryPartCFrame, model)
            assert(not ok and string.find(err, "no PrimaryPart has been set", 1, true))
            ok, err = pcall(model.SetPrimaryPartCFrame, model, spawn)
            assert(not ok and string.find(err, "no PrimaryPart has been set", 1, true))

            root.CFrame = CFrame.new(305.367, 122.1, 99.9) * CFrame.Angles(0.45, 0.584, -0.83)
            local offset = Vector3.new(0, 3, 2)
            sibling.CFrame = root.CFrame * CFrame.new(offset)
            root.PivotOffset = CFrame.new(5, 2, -1)
            model.PrimaryPart = root
            model:SetPrimaryPartCFrame(spawn)
            assert(root.CFrame == spawn, "primary did not land at the spawn CFrame")
            assert(model:GetPrimaryPartCFrame() == root.CFrame)
            assert((sibling.Position - spawn:PointToWorldSpace(offset)).Magnitude < 0.001)
            assert(model:GetPivot() == spawn * root.PivotOffset)
            print("legacy primary part frame")
        "#);
        assert!(
            out.iter().any(|(level, line)| *level == Level::Info && line.starts_with("legacy primary part frame")),
            "{out:?}"
        );
    }

    /// A BasePart's pivot is CFrame · PivotOffset (Roblox): PivotTo puts that
    /// point on the target, so the part's CFrame is target · PivotOffset⁻¹.
    #[test]
    fn part_pivot_to_and_get_pivot_use_the_pivot_offset() {
        let out = run(r#"
            local function near(a, b) return (a.Position - b.Position).Magnitude < 1e-3 and (a.LookVector - b.LookVector).Magnitude < 1e-4 and (a.UpVector - b.UpVector).Magnitude < 1e-4 end
            local p = Instance.new("Part", workspace)
            p.Anchored = true
            p.PivotOffset = CFrame.new(0, 17.34, 0) * CFrame.Angles(0, 0.5, 0)
            local target = CFrame.new(120, 60, 0) * CFrame.Angles(0, 1.2, 0)
            p:PivotTo(target)
            assert(near(p.CFrame, target * p.PivotOffset:Inverse()), "PivotTo: " .. tostring(p.CFrame))
            assert(near(p:GetPivot(), target), "GetPivot: " .. tostring(p:GetPivot()))
            p.CFrame = CFrame.new(1, 2, 3)
            assert(near(p:GetPivot(), CFrame.new(1, 2, 3) * p.PivotOffset), "GetPivot after CFrame")
            print("part pivot offset")
        "#);
        assert!(
            out.iter().any(|(level, line)| *level == Level::Info && line.starts_with("part pivot offset")),
            "{out:?}"
        );
    }

    /// PivotTo and GetBoundingBox keep a model's part list between calls:
    /// parts added (deep or shallow), removed, or carried out inside a
    /// folder between calls are seen at the next call.
    #[test]
    fn kept_model_part_lists_follow_tree_changes() {
        let out = run(r#"
            local function near(v, w) return (v - w).Magnitude < 1e-4 end
            local m = Instance.new("Model")
            local a = Instance.new("Part") a.Anchored = true a.Size = Vector3.new(4, 1, 2) a.Position = Vector3.new(0, 0, 0) a.Parent = m
            local f = Instance.new("Folder") f.Parent = m
            local b = Instance.new("Part") b.Anchored = true b.Size = Vector3.new(4, 1, 2) b.Position = Vector3.new(4, 0, 0) b.Parent = f
            m.PrimaryPart = a m.Parent = workspace
            m:PivotTo(CFrame.new(0, 10, 0))
            assert(near(b.Position, Vector3.new(4, 10, 0)), "b " .. tostring(b.Position))
            local inner = Instance.new("Folder") inner.Parent = f
            local c = Instance.new("Part") c.Anchored = true c.Size = Vector3.new(4, 1, 2) c.Position = Vector3.new(0, 10, 8) c.Parent = inner
            m:PivotTo(CFrame.new(0, 20, 0))
            assert(near(c.Position, Vector3.new(0, 20, 8)), "c " .. tostring(c.Position))
            local _, size = m:GetBoundingBox()
            assert(near(size, Vector3.new(8, 1, 10)), "size " .. tostring(size))
            f.Parent = workspace
            m:PivotTo(CFrame.new(0, 30, 0))
            assert(near(b.Position, Vector3.new(4, 20, 0)) and near(c.Position, Vector3.new(0, 20, 8)), "carried out")
            _, size = m:GetBoundingBox()
            assert(near(size, Vector3.new(4, 1, 2)), "size after " .. tostring(size))
            a:Destroy()
            local d = Instance.new("Part") d.Anchored = true d.Position = Vector3.new(0, 30, 0) d.Parent = m
            m:PivotTo(CFrame.new(0, 40, 0))
            assert(near(d.Position, Vector3.new(0, 40, 0)), "d " .. tostring(d.Position))
            print("model part lists ok")
        "#);
        assert!(
            out.iter().any(|(level, line)| *level == Level::Info && line.starts_with("model part lists ok")),
            "{out:?}"
        );
    }

    /// An error lists its Luau frames the way Studio's Output does.
    #[test]
    fn error_stack_lines() {
        let out = run("local function inner()\n\terror(\"deep\")\nend\nlocal function outer()\n\tinner()\nend\nouter()\n");
        let combined = out
            .iter()
            .find_map(|(lvl, s)| (*lvl == Level::Error && s.contains("Stack Begin")).then_some(s.as_str()))
            .expect("stack");
        let lines: Vec<&str> = combined.lines().collect();
        assert_eq!(
            &lines[1..],
            &[
                "    Stack Begin",
                "    Script 'ServerScriptService.T', Line 2 - function inner",
                "    Script 'ServerScriptService.T', Line 5 - function outer",
                "    Script 'ServerScriptService.T', Line 7",
                "    Stack End",
            ],
            "{lines:?}"
        );
    }

    #[test]
    fn modules_and_signals() {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        d.dom.insert(
            rs,
            InstanceBuilder::new("ModuleScript")
                .with_name("Lib")
                .with_property(
                    "Source",
                    "return { add = function(a, b) return a + b end }".to_string(),
                ),
        );
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                "local Lib = require(game:GetService('ReplicatedStorage'):WaitForChild('Lib'))\n\
                 local ev = Instance.new('BindableEvent')\n\
                 task.delay(0.1, function() ev:Fire('hi', 7) end)\n\
                 local a, b = ev.Event:Wait()\n\
                 print(Lib.add(2, 3), a, b)"
                    .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..30 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, s)| s.starts_with("5 hi 7")), "{out:?}");
    }

    #[test]
    fn timeout() {
        let out = run("while true do end");
        assert!(
            out.iter().any(|(_, s)| s.contains("Script timeout")),
            "{out:?}"
        );
    }

    /// An attribute's name is any string a script picks, so the signal keys
    /// built from it ("AttributeChanged:<name>": SetAttribute's fire on a
    /// listened instance, GetAttributeChangedSignal) stay out of the
    /// process-wide ustr table, which frees nothing (#147 interned every
    /// one). They still fire, wait, disconnect and print their names.
    #[test]
    fn attribute_signal_keys_are_not_interned() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local f = Instance.new("Folder")
            f.Parent = workspace
            log = {}
            f.AttributeChanged:Connect(function(name) table.insert(log, name) end)
            f:GetAttributeChangedSignal("sigkey_kept"):Connect(function() table.insert(log, "kept") end)
            task.spawn(function()
                f:GetAttributeChangedSignal("sigkey_waited"):Wait()
                table.insert(log, "waited")
            end)
            for i = 1, 50 do
                f:SetAttribute("sigkey_fired_" .. i, true)
                local c = f:GetAttributeChangedSignal("sigkey_conn_" .. i):Connect(function() end)
                c:Disconnect()
                assert(not c.Connected)
            end
            f:SetAttribute("sigkey_kept", true)
            f:SetAttribute("sigkey_waited", true)
            shown = tostring(f:GetAttributeChangedSignal("sigkey_kept"))
        "#).exec().unwrap();
        rt.dispatch();
        let mut log: Vec<String> = rt.lua.load("return {table.unpack(log, 51)}").eval().unwrap();
        log.sort();
        assert_eq!(log, ["kept", "sigkey_kept", "sigkey_waited", "waited"]);
        let shown: String = rt.lua.load("return shown").eval().unwrap();
        assert_eq!(shown, "Signal sigkey_keptAttributeChanged");
        let interned: Vec<String> = (1..=50)
            .flat_map(|i| [format!("AttributeChanged:sigkey_fired_{i}"), format!("AttributeChanged:sigkey_conn_{i}")])
            .chain(["AttributeChanged:sigkey_kept".into(), "AttributeChanged:sigkey_waited".into()])
            .filter(|k| rbx_dom_weak::Ustr::from_existing(k).is_some())
            .collect();
        assert!(interned.is_empty(), "{} keys interned for good, e.g. {:?}", interned.len(), interned.first());
    }

    /// The slots script-named signals are keyed by go back for reuse once
    /// nothing listens on them and no signal object holds them: a script
    /// that listens to ever new attribute names keeps a bounded set.
    #[test]
    fn script_named_signal_slots_are_reused() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            f = Instance.new("Folder")
            f.Parent = workspace
            hits = {}
            f:GetAttributeChangedSignal("keep"):Connect(function() hits.keep = (hits.keep or 0) + 1 end)
        "#).exec().unwrap();
        for batch in 0..10 {
            rt.lua
                .load(format!(
                    r#"for i = 1, 200 do f:GetAttributeChangedSignal("n{batch}_" .. i):Connect(function() end):Disconnect() end"#
                ))
                .exec()
                .unwrap();
            rt.lua.gc_collect().unwrap();
        }
        rt.lua.load(r#"
            f:GetAttributeChangedSignal("late"):Connect(function() hits.late = (hits.late or 0) + 1 end)
            f:SetAttribute("keep", 1)
            f:SetAttribute("late", 1)
            f:SetAttribute("n0_1", 1)
        "#).exec().unwrap();
        rt.dispatch();
        let hits: (i64, i64) = rt.lua.load("return hits.keep, hits.late").eval().unwrap();
        assert_eq!(hits, (1, 1));
        let slots = rt.world_mut().unwrap().dyn_sigs.slots;
        assert!(slots < 1000, "2000 names took {slots} slots");
    }

    /// A reused slot reaches only the new name's listeners: the old
    /// name's connection stays disconnected and its Disconnect touches
    /// nothing.
    #[test]
    fn a_reused_signal_slot_reaches_only_the_new_name() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            f = Instance.new("Folder")
            f.Parent = workspace
            hits = {}
            stale = f:GetAttributeChangedSignal("stale"):Connect(function() hits.stale = true end)
            stale:Disconnect()
        "#).exec().unwrap();
        let slot = rt.world_mut().unwrap().dyn_sigs.get("AttributeChanged:stale").unwrap();
        rt.lua.gc_collect().unwrap();
        sweep_dyn_sig_names(&rt.lua);
        rt.lua.load(r#"
            f:GetAttributeChangedSignal("fresh"):Connect(function() hits.fresh = true end)
        "#).exec().unwrap();
        assert_eq!(rt.world_mut().unwrap().dyn_sigs.get("AttributeChanged:fresh"), Some(slot));
        assert_eq!(rt.world_mut().unwrap().dyn_sigs.get("AttributeChanged:stale"), None);
        rt.lua.load(r#"
            assert(not stale.Connected, "the old connection reads connected")
            stale:Disconnect()
            f:SetAttribute("stale", 1)
            f:SetAttribute("fresh", 1)
        "#).exec().unwrap();
        rt.dispatch();
        let hits: (bool, bool) = rt.lua.load("return hits.stale == true, hits.fresh == true").eval().unwrap();
        assert_eq!(hits, (false, true));
    }

    /// `:Once` fire cutoffs are kept only for signals with a :Once
    /// connection and go with the instance's last listener.
    #[test]
    fn once_bookkeeping_goes_with_the_last_listener() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            f = Instance.new("Folder")
            f.Parent = workspace
            f.Changed:Once(function() end)
            f.Name = "x"
            local a = f:GetAttributeChangedSignal("a"):Once(function() end)
            f:SetAttribute("b", 1)
            a:Disconnect()
        "#).exec().unwrap();
        rt.dispatch();
        let f = opt_inst(&rt.lua.load("return f").eval::<Value>().unwrap()).unwrap();
        let w = rt.world_mut().unwrap();
        assert!(!w.has_once.iter().any(|k| k.0 == f), "has_once kept {f:?}");
        assert!(!w.once_fired.keys().any(|k| k.0 == f), "once_fired kept {f:?}");
    }

    /// The `:Once` bookkeeping (`World::has_once`, `once_fired`) goes with
    /// an instance when the collector frees it (#147 never pruned it).
    #[test]
    fn once_bookkeeping_is_freed_with_collected_instances() {
        let rt = Runtime::new().unwrap();
        // Deferred: each part is destroyed with its :Once connection still
        // waiting and a fire of it queued, so both tables hold it.
        let mut w = World::new(Document::new_place(), RunMode::Run);
        w.signal_mode = signal_timing::SignalMode::Deferred;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let sizes = || rt.world_mut().map(|w| (w.has_once.len(), w.once_fired.len())).unwrap();
        let before = sizes();
        rt.lua.load(r#"
            for i = 1, 200 do
                local p = Instance.new("Part")
                p.Parent = workspace
                p.Changed:Once(function() end)
                p.Name = "x" .. i
                p:Destroy()
            end
        "#).exec().unwrap();
        rt.dispatch();
        assert_eq!(sizes(), (before.0 + 200, before.1 + 200), "the parts took :Once connections and fired");
        // Unbudgeted passes until one ends without a cut: no wall clock.
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        let mut passes = 0;
        loop {
            let _ = rt.collect(&|_| false, usize::MAX);
            passes += 1;
            if !rt.world_mut().unwrap().gc_cut {
                break;
            }
            assert!(passes < 10_000, "the passes never finish");
        }
        assert!(rt.world_mut().is_some_and(|w| w.orphans.is_empty()), "the destroyed parts were freed");
        assert_eq!(sizes(), before);
    }
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    fn run(src: &str) -> Vec<(Level, String)> {
        run_in(Document::new_place(), src)
    }

    /// `run` with a Player in Players (scripts can't create one).
    fn run_with_player(src: &str) -> Vec<(Level, String)> {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = match d.find_child(root, "Players") {
            Some(p) => p,
            None => d.dom.insert(root, InstanceBuilder::new("Players").with_name("Players")),
        };
        d.dom.insert(players, InstanceBuilder::new("Player").with_name("Player"));
        run_in(d, src)
    }

    fn run_in(mut d: Document, src: &str) -> Vec<(Level, String)> {
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..120 {
            // Tweens advance on Heartbeat, as in a play session.
            let rs = rt
                .world_mut()
                .and_then(|w| w.d().find_child(w.d().dom.root_ref(), "RunService"));
            if let Some(rs) = rs {
                rt.fire(rs, "Heartbeat", vec![Value::Number(1.0 / 60.0)]);
            }
            rt.step(1.0 / 60.0);
        }
        rt.leave().output
    }

    /// Round 12's members, against Roblox's documented results.
    #[test]
    fn round12_api_members() {
        let out = run("local r = workspace:Spherecast(Vector3.new(50, 20, 50), 2, Vector3.new(0, -50, 0))\n\
            print('sphere', r.Instance.Name, math.floor(r.Position.Y * 100 + 0.5) / 100, r.Normal.Y, math.floor(r.Distance * 100 + 0.5) / 100)\n\
            local b = workspace:Blockcast(CFrame.new(50, 20, 50), Vector3.new(4, 4, 4), Vector3.new(0, -50, 0))\n\
            print('block', b.Instance.Name, math.floor(b.Distance * 100 + 0.5) / 100)\n\
            local p = Instance.new('Part'); p.Anchored = true; p.Size = Vector3.new(4, 4, 4); p.Position = Vector3.new(-50, 2, 0); p.Parent = workspace\n\
            local c = p:GetClosestPointOnSurface(Vector3.new(-40, 3, 0))\n\
            print('closest', c.X, c.Y, c.Z)\n\
            local m = Instance.new('Model'); p.Parent = m; m.Parent = workspace\n\
            print('pivot', m.WorldPivot.Position.X)\n\
            local sg = Instance.new('ScreenGui', game:GetService('StarterGui')); local f = Instance.new('Frame', sg)\n\
            print('tween', f:TweenSize(UDim2.new(0, 100, 0, 50), 'Out', 'Quad', 0.1), f:TweenSize(UDim2.new(0, 10, 0, 5), 'Out', 'Quad', 0.1, false))\n\
            local r15h = Instance.new('Humanoid'); local ra = Instance.new('Part'); ra.Name = 'RightHand'; local ut = Instance.new('Part'); ut.Name = 'UpperTorso'\n\
            print('limb', r15h:GetLimb(Instance.new('Part')).Name, r15h:GetLimb(ra).Name, r15h:GetLimb(ut).Name)\n\
            print('groups', workspace:GetMaxCollisionGroups(), game:GetService('PhysicsService'):GetCollisionGroupName(0))\n\
            print('sun', math.floor(game.Lighting:GetSunDirection().Magnitude * 100 + 0.5) / 100)\n\
            print('job', game.JobId == '', game.PlaceId)\n\
            local keep = Instance.new('Folder'); local drop = Instance.new('Part', keep); drop.Archivable = false; Instance.new('Part', keep)\n\
            print('archivable', #keep:Clone():GetChildren())\n\
            print('limits', select(2, pcall(workspace.Spherecast, workspace, Vector3.zero, 300, Vector3.new(0, -1, 0))))\n\
            print('limits', select(2, pcall(workspace.Spherecast, workspace, Vector3.zero, 1, Vector3.new(0, -2000, 0))))\n\
            print('limits', select(2, pcall(workspace.Spherecast, workspace, Vector3.zero, -1, Vector3.new(0, -1, 0))))\n");
        let text: Vec<&str> = out.iter().map(|(_, t)| t.as_str()).collect();
        let has = |s: &str| text.iter().any(|t| t.starts_with(s));
        assert!(has("sphere Baseplate 0 1 18"), "{text:?}");
        assert!(has("block Baseplate 18"), "{text:?}");
        assert!(has("closest -48 3 0"), "{text:?}");
        assert!(has("pivot -50"), "{text:?}");
        assert!(has("tween true false"), "{text:?}");
        assert!(has("limb Unknown RightArm Torso"), "{text:?}");
        assert!(has("groups 32 Default"), "{text:?}");
        assert!(has("sun 1"), "{text:?}");
        assert!(has("job true 0"), "{text:?}");
        assert!(has("archivable 1"), "{text:?}");
        // Studio's own messages: max radius 256 = ShapecastMaxSize 512 / 2.
        let lim = |s: &str| text.iter().any(|t| t.starts_with("limits") && t.contains(s));
        assert!(lim("The maximum radius is 256.000000."), "{text:?}");
        assert!(lim("Attempt to shapecast with distance 2000.000000. The maximum distance is 1024."), "{text:?}");
        assert!(lim("Invalid Radius. Must be greater than or equal to 0, got -1.000000."), "{text:?}");
    }

    #[test]
    fn humanoid_health_and_legacy_names() {
        let out = run("local h = Instance.new(\"Humanoid\")\n\
            print(h.Health, h.MaxHealth, h.WalkSpeed)\n\
            print(script.parent == script.Parent, game.workspace == workspace, workspace:findFirstChild(\"Baseplate\") ~= nil)\n\
            local p = Instance.new(\"Part\", workspace)\n\
            local c = p:clone()\n\
            print(c.className, #workspace:getChildren() > 0, p:isA(\"BasePart\"))\n\
            p:remove()\n\
            print(p.Parent)\n\
            local r = Ray.new(Vector3.new(0, 50, 0), Vector3.new(0, -100, 0))\n\
            local hit, pos = workspace:FindPartOnRay(r)\n\
            print(hit and hit.Name, math.floor(pos.Y + 0.5))\n\
            local res = workspace:Raycast(Vector3.new(0, 50, 0), Vector3.new(0, -100, 0))\n\
            print(res.Instance.Name, res.Normal.Y)\n\
            local cs = game:GetService(\"CollectionService\")\n\
            cs:AddTag(workspace.Baseplate, \"Floor\")\n\
            print(#cs:GetTagged(\"Floor\"), workspace.Baseplate:HasTag(\"Floor\"))\n\
            local hs = game:GetService(\"HttpService\")\n\
            print(hs:JSONEncode({a = 1}), hs:JSONDecode('[1,2,3]')[3])\n\
            local t = game:GetService(\"TweenService\"):Create(workspace.Baseplate, TweenInfo.new(0.2), {Transparency = 1})\n\
            t.Completed:Connect(function(state) print(\"tween\", state.Name, workspace.Baseplate.Transparency) end)\n\
            t:Play()\n\
            local part = Instance.new(\"Part\", workspace)\n\
            game:GetService(\"Debris\"):AddItem(part, 0.5)\n\
            delay(1, function() print(\"debris\", part.Parent) end)\n\
            local okds, errds = pcall(function() return game:GetService(\"DataStoreService\"):GetDataStore(\"x\"):GetAsync(\"k\") end)\n\
            print(okds, string.find(tostring(errds), \"publish this place\") ~= nil)\n\
            print(typeof(NumberSequence.new(1)), typeof(Region3.new(Vector3.new(), Vector3.one)), ypcall ~= nil, version() ~= nil)\n");
        let text: Vec<String> = out
            .iter()
            .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
            .collect();
        let errors: Vec<&(Level, String)> =
            out.iter().filter(|(l, _)| *l == Level::Error).collect();
        assert!(errors.is_empty(), "{out:?}");
        assert_eq!(text[0], "100 100 16", "{text:?}");
        assert_eq!(text[1], "true true true", "{text:?}");
        assert_eq!(text[2], "Part true true", "{text:?}");
        assert_eq!(text[3], "nil", "{text:?}");
        assert_eq!(text[4], "SpawnLocation 1", "{text:?}");
        assert_eq!(text[5], "SpawnLocation 1", "{text:?}");
        assert_eq!(text[6], "1 true", "{text:?}");
        assert_eq!(text[7], "{\"a\":1} 3", "{text:?}");
        assert!(
            text.iter().any(|t| t == "false true"),
            "unpublished DataStore errors like Studio: {text:?}"
        );
        assert!(
            text.iter().any(|t| t == "NumberSequence Region3 true true"),
            "{text:?}"
        );
        assert!(text.iter().any(|t| t == "tween Completed 1"), "{text:?}");
        assert!(text.iter().any(|t| t == "debris nil"), "{text:?}");
    }

    /// What version-7f4fdf0456f844a4's CoreScripts read: SocialLibraries'
    /// TestStyle `Enum.Font.GothamSemibold` (a LegacyName of GothamMedium,
    /// value 18 [verified: that version's API-Dump.json]) and GraphQL's
    /// `require(script.Parent.language.source)`, a child module, since
    /// "source" is no member of ModuleScript there.
    #[test]
    fn legacy_font_name_and_a_child_named_source() {
        let out = run("print(Enum.Font.GothamSemibold == Enum.Font.GothamMedium, Enum.Font.GothamSemibold.Value)\n\
            local m = Instance.new(\"ModuleScript\")\n\
            local s = Instance.new(\"ModuleScript\")\n\
            s.Name = \"source\"\n\
            s.Parent = m\n\
            print(m.source == s)\n");
        let text: Vec<String> = out.iter().map(|(_, t)| t.split("  —").next().unwrap_or("").to_string()).collect();
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(text, ["true 18", "true"], "{out:?}");
    }

    /// Require by string (another admin script's `require("./String")`) and a
    /// types-only module that ends `return nil` (round 25).
    #[test]
    fn require_by_string_and_nil_modules() {
        let module = |name: &str, src: &str| {
            InstanceBuilder::new("ModuleScript")
                .with_name(name)
                .with_property("Source", src.to_string())
        };
        let mut d = Document::new_place();
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let src = "local a = require('@self/A')\n\
            print('req', a.s, a.b, a.t == nil, a.t2 == nil)\n\
            print('missing', select(2, pcall(function() return require('@self/Missing') end)))\n\
            print('noret', select(2, pcall(function() return require('@self/NoRet') end)))\n\
            print('prefix', select(2, pcall(function() return require('A') end)))";
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src.to_string())
                .with_child(
                    module("A", "return { s = require('./S'), b = require('@self/B'), t = require('@self/Types'), t2 = require('@self/Types') }")
                        .with_child(module("B", "return require('../S') .. '+b'"))
                        .with_child(module("Types", "export type X = number\nreturn nil")),
                )
                .with_child(module("S", "return 'sib'"))
                .with_child(module("NoRet", "local x = 1")),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        let text: Vec<&str> = out.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.iter().any(|t| t.starts_with("req sib sib+b true true")), "{text:?}");
        assert!(
            text.iter().any(|t| t.starts_with("missing") && t.contains("could not resolve child component \"Missing\"")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|t| t.starts_with("noret") && t.contains("did not return exactly one value")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|t| t.starts_with("prefix") && t.contains("must start with a valid prefix")),
            "{text:?}"
        );
    }

    /// A `.config` alias to `@game/CoreGui` resolves like the direct path, so
    /// a game script cannot require a CoreGui module through it. Studio 0.750
    /// (measured in Play) hides CoreGui from game scripts (GetService,
    /// FindService and game.CoreGui all give nil).
    #[test]
    fn config_alias_does_not_reach_hidden_core_services() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = match d.find_child(root, "CoreGui") {
            Some(c) => c,
            None => d.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")),
        };
        d.dom.insert(
            cg,
            InstanceBuilder::new("ModuleScript").with_name("Probe").with_property("Source", "return 'leaked'".to_string()),
        );
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript")
                .with_name(".config")
                .with_property("Source", "return { luau = { aliases = { core = '@game/CoreGui' } } }".to_string()),
        );
        let out = run_in(
            d,
            "print('alias', pcall(function() return require('@core/Probe') end))\n\
             print('direct', pcall(function() return require('@game/CoreGui/Probe') end))",
        );
        let text: Vec<&str> = out.iter().map(|(_, t)| t.as_str()).collect();
        for (tag, path) in [("alias", "@core/Probe"), ("direct", "@game/CoreGui/Probe")] {
            let want = format!("{tag} false error requiring \"{path}\": could not resolve child component \"CoreGui\"");
            assert!(text.iter().any(|t| t.starts_with(&want)), "{tag}: {text:?}");
        }
    }

    #[test]
    fn require_rbx_alias_resolves_platform_libraries() {
        assert!(doc::is_service("PlatformLibraries"));
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let pl = d.dom.insert(root, InstanceBuilder::new("PlatformLibraries").with_name("PlatformLibraries"));
        let rbx = d.dom.insert(pl, InstanceBuilder::new("Folder").with_name("rbx"));
        let aa = d.dom.insert(
            rbx,
            InstanceBuilder::new("ModuleScript")
                .with_name("AvatarAbilities")
                .with_property("Source", "return { version = '1.1.0', sub = require('@self/Sub') }".to_string()),
        );
        d.dom.insert(
            aa,
            InstanceBuilder::new("ModuleScript")
                .with_name("Sub")
                .with_property("Source", "return 'ok'".to_string()),
        );
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Main").with_property(
                "Source",
                "local aa = require('@rbx/AvatarAbilities')\n\
                 print('rbx', aa.version, aa.sub)\n\
                 print('miss', select(2, pcall(function() return require('@rbx/DoesNotExist') end)))"
                    .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        let text: Vec<&str> = out.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.iter().any(|t| t.starts_with("rbx 1.1.0 ok")), "{text:?}");
        assert!(
            text.iter().any(|t| t.starts_with("miss") && t.contains("Unsupported rbx library 'DoesNotExist'")),
            "{text:?}"
        );
    }

    /// Scripts under an Actor run in a VM of their own: its `_G` and
    /// `shared`, and its own run of each module they require (and the
    /// modules those require), shared by the Actor's scripts.
    #[test]
    fn actor_scripts_have_their_own_vm() {
        let module = |name: &str, src: &str| {
            InstanceBuilder::new("ModuleScript").with_name(name).with_property("Source", src.to_string())
        };
        let script = |name: &str, src: &str| {
            InstanceBuilder::new("Script").with_name(name).with_property("Source", src.to_string())
        };
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        d.dom.insert(
            sss,
            module("L", "shared.loads = (shared.loads or 0) + 1\n\
                local par = pcall(function() game.Changed:ConnectParallel(function() end) end)\n\
                return { n = shared.loads, main = shared.Main, inner = require(script.Inner), par = par }")
                .with_child(module("Inner", "return { main = shared.Main }")),
        );
        let main = d.dom.insert(
            sss,
            script("Main", "shared.Main = true; _G.g = 1\n\
                local m = require(script.Parent.L)\n\
                shared.mainmod = m\n\
                print('main', m.n, m.main, m.inner.main, m.par)"),
        );
        let actor = d.dom.insert(sss, InstanceBuilder::new("Actor").with_name("A"));
        let x = d.dom.insert(
            actor,
            script("X", "local m = require(game.ServerScriptService.L)\n\
                print('actor', m.n, m.main, m.inner.main, _G.g, shared.mainmod, script:GetActor() == script.Parent, m.par)"),
        );
        let y = d.dom.insert(actor, script("Y", "local m = require(game.ServerScriptService.L)\nprint('same', m.n, shared.loads)"));
        // A main-VM script asking after the Actor loaded it, from a
        // spawned thread: the main VM's result.
        let z = d.dom.insert(
            sss,
            script("Z", "task.spawn(function() local m = require(script.Parent.L) print('mainagain', m.n, m == shared.mainmod) end)"),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        for s in [main, x, y, z] {
            rt.run_script(s);
        }
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        let text: Vec<&str> = out.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.iter().any(|t| t.starts_with("main 1 true true false")), "{text:?}");
        assert!(text.iter().any(|t| t.starts_with("actor 1 nil nil nil nil true true")), "{text:?}");
        assert!(text.iter().any(|t| t.starts_with("mainagain 1 true")), "{text:?}");
        assert!(text.iter().any(|t| t.starts_with("same 1 1")), "{text:?}");
    }

    /// A ViewportFrame keeps a copy of its CurrentCamera's view, also for a
    /// Camera nothing parents, kept up as the camera changes and reset when
    /// the frame loses it (`mirror_vf_camera`).
    #[test]
    fn viewport_frames_copy_their_cameras_view() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_property("Source", r#"
                local vf = Instance.new("ViewportFrame")
                vf.Name = "View"
                vf.Parent = workspace
                local cam = Instance.new("Camera")
                cam.FieldOfView = 20
                vf.CurrentCamera = cam
                cam.CFrame = CFrame.new(1, 2, 3)
                local other = Instance.new("ViewportFrame")
                other.Name = "Other"
                other.Parent = workspace
                other.CurrentCamera = cam
                other.CurrentCamera = nil
                _G.cam = cam
            "#.to_string()),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let w = rt.leave();
        let d = w.d();
        let ws = d.workspace().unwrap();
        let view = |name: &str| {
            let f = d.dom.get_by_ref(ws).unwrap().children().iter().copied().find(|c| d.dom.get_by_ref(*c).unwrap().name == name).unwrap();
            let pos = match d.prop(f, "CameraCFrame") {
                Some(Variant::CFrame(cf)) => [cf.position.x, cf.position.y, cf.position.z],
                other => panic!("{other:?}"),
            };
            let fov = match d.prop(f, "CameraFieldOfView") {
                Some(Variant::Float32(r)) => r.to_degrees().round(),
                other => panic!("{other:?}"),
            };
            (pos, fov)
        };
        assert_eq!(view("View"), ([1.0, 2.0, 3.0], 20.0));
        assert_eq!(view("Other"), ([0.0, 0.0, 0.0], 70.0));
    }

    /// A disabled script starts when a script enables it (round 26:
    /// Place B Newer's music GUI Handler), once.
    #[test]
    fn enabling_a_script_starts_it() {
        let mut d = Document::new_place();
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("Later")
                .with_property("Disabled", true)
                .with_property("Source", "print('later ran')".to_string()),
        );
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                "local l = script.Parent.Later\nprint('before', l.Enabled)\nl.Enabled = true\nl.Enabled = false\nl.Enabled = true\nprint('state', l.Enabled, l.Disabled)"
                    .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        let ran = out.iter().filter(|(_, t)| t.starts_with("later ran")).count();
        assert_eq!(ran, 1, "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("before false")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("state true false")), "{out:?}");
    }

    /// An event is a userdata, typeof "RBXScriptSignal", and a bool property takes any
    /// value by truthiness, as in Roblox (round 26:
    /// another admin script's Flux connects FocusLost by typeof, binds Visible to a number).
    #[test]
    fn signal_typeof() {
        let mut d = Document::new_place();
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                "local b = Instance.new('TextBox')\n\
                 local p = {FocusLost = function() end, Text = 'x'}\n\
                 for k, v in p do\n\
                     if typeof(b[k]) == 'RBXScriptSignal' then b[k]:Connect(v) else b[k] = v end\n\
                 end\n\
                 print('types', type(b.FocusLost), tostring(b.FocusLost), b.FocusLost == b.FocusLost, typeof(b.FocusLost), typeof(b.FocusLost:Connect(print)), typeof({}), typeof(b), b.Text)\n\
                 b.Visible = 0; local a = b.Visible; b.Visible = nil\n\
                 print('bool', a, b.Visible)"
                    .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(
            out.iter()
                .any(|(_, t)| t.starts_with("types userdata Signal FocusLost true RBXScriptSignal RBXScriptConnection table Instance x")),
            "{out:?}"
        );
        assert!(out.iter().any(|(_, t)| t.starts_with("bool true false")), "{out:?}");
    }

    /// A legacy Script in a player's PlayerGui runs on the server, as in
    /// Studio (round 26: Place B Newer's "server version" label).
    #[test]
    fn player_gui_scripts_run() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = match d.find_child(root, "Players") {
            Some(p) => p,
            None => d.dom.insert(root, InstanceBuilder::new("Players").with_name("Players")),
        };
        let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Player"));
        let gui = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        d.dom.insert(
            gui,
            InstanceBuilder::new("Script")
                .with_name("version")
                .with_property("Disabled", true)
                .with_property("Source", "print('gui script ran')".to_string()),
        );
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                "game.Players.Player.PlayerGui.version.Enabled = true".to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, t)| t.starts_with("gui script ran")), "{out:?}");
    }

    #[test]
    fn replicated_character_starts_only_local_scripts_once_in_either_order() {
        for character_first in [false, true] {
            let mut d = Document::new_place();
            let root = d.dom.root_ref();
            let players = d.find_child(root, "Players").unwrap();
            let player = d.dom.insert(players, InstanceBuilder::new("Player"));
            let other = d.dom.insert(players, InstanceBuilder::new("Player"));
            d.dom.get_by_ref_mut(players).unwrap().properties
                .insert(ustr("LocalPlayer"), Variant::Ref(player));
            let workspace = d.workspace().unwrap();
            let character = d.dom.insert(workspace, InstanceBuilder::new("Model"));
            let script_parent = if character_first { root } else { character };
            let script = d.dom.insert(script_parent, InstanceBuilder::new("LocalScript")
                .with_property("Source", "print('character script ran')".to_string()));
            d.dom.insert(character, InstanceBuilder::new("LocalScript")
                .with_property("Disabled", true)
                .with_property("Source", "error('disabled character script ran')".to_string()));
            let rt = Runtime::new().unwrap();
            let mut w = World::new(d, RunMode::Play);
            w.side = Side::Client;
            rt.enter(w);
            rt.bind_globals().unwrap();
            rt.apply_prop(other, "Character", Variant::Ref(character));
            assert!(world(&rt.lua).unwrap().to_start.is_empty());
            rt.apply_prop(player, "Character", Variant::Ref(character));
            if character_first {
                rt.apply_parent(script, character);
            }
            // Repeated replication before dispatch must still execute once.
            rt.apply_prop(player, "Character", Variant::Ref(character));
            assert!(world(&rt.lua).unwrap().to_start.iter().all(|r| *r == script));
            rt.dispatch();
            rt.apply_prop(player, "Character", Variant::Ref(character));
            rt.dispatch();
            let out = rt.leave().output;
            assert_eq!(out.len(), 1, "{out:?}");
            assert!(out[0].1.starts_with("character script ran"), "{out:?}");
        }
    }

    /// Round 26's library gaps from Place D's second admin script and Place B's
    /// an admin script, on the client: settings() refused to a game script,
    /// TextService filtering refused on the client, a CoreGuiType by name,
    /// and a humanoid model with its Animator.
    #[test]
    fn script_library_gaps() {
        let mut d = Document::new_place();
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
        let s = d.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript").with_name("T").with_property(
                "Source",
                "print('settings', pcall(settings))\n\
                 print('filter', pcall(function() return game:GetService('TextService'):FilterStringAsync('hello', 1) end))\n\
                 local sg = game:GetService('StarterGui')\n\
                 sg:SetCoreGuiEnabled('Chat', false)\n\
                 print('coregui', sg:GetCoreGuiEnabled('Chat'), sg:GetCoreGuiEnabled(Enum.CoreGuiType.Chat), sg:GetCoreGuiEnabled(Enum.CoreGuiType.Backpack))\n\
                 local m = game:GetService('Players'):CreateHumanoidModelFromUserId(1)\n\
                 print('animator', m.Humanoid:FindFirstChild('Animator') ~= nil)"
                    .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            rt.step(1.0 / 60.0);
            let done = world(&rt.lua)
                .ok()
                .is_some_and(|w| w.output.iter().any(|(_, t)| t.starts_with("animator ")));
            if done || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let out = rt.leave().output;
        let has = |p: &str| out.iter().any(|(_, t)| t.starts_with(p));
        assert!(
            has("settings false The current thread cannot call 'settings' (lacking capability Plugin)"),
            "{out:?}"
        );
        // Server-only in Roblox: a LocalScript gets the engine's error.
        assert!(has("filter false Must only be called from server scripts"), "{out:?}");
        assert!(has("coregui false false true"), "{out:?}");
        assert!(has("animator true"), "{out:?}");
    }

    /// an admin script's client anti-tamper, condensed (Client.Core.Anti and
    /// Shared.Service ReadOnly): settings() refused inside a metamethod
    /// (rt0001 kicked every Play), Instance/Enum metamethods are unnamed C
    /// functions raising the same string each time, and a Lua-written
    /// method called with the wrong self says "Expected ':' not '.'".
    #[test]
    fn adonis_tamper_checks() {
        let mut d = Document::new_place();
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
        let src = r#"
            local ro = setmetatable({}, { __index = function() return pcall(settings) end })
            print("ro", ro.x)
            local function mm(f)
                local m
                xpcall(f, function() m = debug.info(2, "f") end)
                local ok1, e1 = pcall(m)
                local ok2, e2 = pcall(m)
                local parts = { debug.info(m, "s"), debug.info(m, "l"), debug.info(m, "n") == "",
                    debug.info(m, "a"), ok1, type(e1), rawequal(e1, e2) }
                for i, v in parts do parts[i] = tostring(v) end
                return table.concat(parts, " ")
            end
            print("idx", mm(function() local c = game.____________ end))
            print("nidx", mm(function() game.____________ = 5 end))
            print("ncall", mm(function() game:____________() end))
            print("eidx", mm(function() local c = Enum.HumanoidStateType.____________ end))
            print("rf", pcall(Instance.new("RemoteFunction").InvokeServer, workspace))
        "#;
        let s = d.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("T")
                .with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        let text: Vec<String> = out
            .iter()
            .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
            .collect();
        for want in [
            "ro false",
            "idx [C] -1 true 0 false string true",
            "nidx [C] -1 true 0 false string true",
            "ncall [C] -1 true 0 false string true",
            "eidx [C] -1 true 0 false string true",
            "rf false Expected ':' not '.' calling member function InvokeServer",
        ] {
            assert!(text.iter().any(|t| t.starts_with(want)), "{want}: {text:?}");
        }
    }

    /// Client Play DataModels start with a NetworkClient service so client
    /// scripts (e.g. Adonis's Client module) can call `game:GetService("NetworkClient")`
    /// without hitting the Plugin-only creation check; Server DataModels do not.
    #[test]
    fn network_client_present_on_client_not_server() {
        let server_doc = Document::new_place();
        let (mut client_doc, _) = crate::replicate::initial_client(&server_doc, "c".into());
        assert!(
            client_doc.find_child(client_doc.dom.root_ref(), "NetworkClient").is_some(),
            "initial_client must create NetworkClient"
        );
        let sp = client_doc.find_child(client_doc.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = client_doc.find_child(sp, "StarterPlayerScripts").unwrap();
        let c_script = client_doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript").with_name("C").with_property(
                "Source",
                r#"
                    local nc = game:GetService("NetworkClient")
                    local conn = nc.ChildRemoved:Connect(function() end)
                    local found = game:FindService("NetworkClient")
                    local ok_new, err_new = pcall(Instance.new, "NetworkClient")
                    print("client", nc.ClassName, nc == found, conn.Connected, ok_new, err_new)
                "#
                .to_string(),
            ),
        );
        let crt = Runtime::new().unwrap();
        let mut cw = World::new(client_doc, RunMode::Play);
        cw.side = Side::Client;
        crt.enter(cw);
        crt.bind_globals().unwrap();
        crt.run_script(c_script);
        crt.step(1.0 / 60.0);
        let cout: Vec<String> = crt
            .leave()
            .output
            .into_iter()
            .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
            .collect();
        assert!(
            cout.iter().any(|t| {
                t == "client NetworkClient true true false Unable to create an Instance of type \"NetworkClient\""
            }),
            "client output: {cout:?}"
        );

        let mut sdoc = Document::new_place();
        let sss = sdoc.find_child(sdoc.dom.root_ref(), "ServerScriptService").unwrap();
        let s_script = sdoc.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("S").with_property(
                "Source",
                r#"
                    local ok_get, err_get = pcall(function() return game:GetService("NetworkClient") end)
                    local ok_find, val_find = pcall(function() return game:FindService("NetworkClient") end)
                    print("server", ok_get, err_get, ok_find, val_find)
                "#
                .to_string(),
            ),
        );
        let srt = Runtime::new().unwrap();
        let sw = World::new(sdoc, RunMode::Play);
        srt.enter(sw);
        srt.bind_globals().unwrap();
        srt.run_script(s_script);
        srt.step(1.0 / 60.0);
        let sout: Vec<String> = srt
            .leave()
            .output
            .into_iter()
            .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
            .collect();
        assert!(
            sout.iter().any(|t| {
                t == "server false The current thread cannot create 'NetworkClient' (lacking capability Plugin) true nil"
            }),
            "server output: {sout:?}"
        );
    }

    /// Engine errors caught by pcall are the engine's text without a
    /// position (round 26). (GetProductInfo, once tested here, is
    /// web_social_http's now: domains/web_social.rs tests it.)
    #[test]
    fn engine_error_text() {
        let mut d = Document::new_place();
        let sss = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let src = "print('member', pcall(function() return workspace.Nope end))\n\
            print('dot', pcall(function() game:GetService('Players'):FindFirstChildOfClass('Player').Kick(workspace, 'x') end))\n\
            print('wskick', pcall(function() workspace:Kick('x') end))\n\
            local tr = game:GetService('LocalizationService'):GetTranslatorForLocaleAsync('en-us')\n\
            print('tr', tr.ClassName, tr.LocaleId, tr:Translate(game, 'hi'), tr:GetPropertyChangedSignal('LocaleId'):Connect(print).Connected)\n\
            print('ds', pcall(function() return game:GetService('DataStoreService'):GetDataStore('x'):GetAsync('k') end))";
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src.to_string()),
        );
        // Game scripts can't make a Player (WritePlayer); the test places one.
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        d.dom.insert(players, InstanceBuilder::new("Player").with_name("P"));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..10 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        let text: Vec<String> = out
            .iter()
            .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
            .collect();
        assert!(
            text.iter().any(|t| t == "member false Nope is not a valid member of Workspace \"Workspace\""),
            "{text:?}"
        );
        assert!(text.iter().any(|t| t == "tr Translator en-us hi true"), "{text:?}");
        // an admin script's anti-kick check, word for word.
        assert!(
            text.iter().any(|t| t == "dot false Expected ':' not '.' calling member function Kick"),
            "{text:?}"
        );
        assert!(
            text.iter().any(|t| t == "wskick false Kick is not a valid member of Workspace \"Workspace\""),
            "{text:?}"
        );
        assert!(
            text.iter().any(|t| t == "ds false You must publish this place to the web to access DataStore."),
            "{text:?}"
        );
    }
    /// ClearAllChildren destroys the last child first, as Studio's
    /// Instance::clearAllChildren; Destroy cuts the whole
    /// subtree loose, parent before children, and locks every Parent.
    #[test]
    fn clear_all_children_last_first_and_destroy_detaches_all() {
        let out = run("local f = Instance.new('Folder', workspace)\n\
            for _, n in {'A', 'B', 'C'} do local x = Instance.new('Folder') x.Name = n x.Parent = f end\n\
            local order = {}\n\
            workspace.DescendantRemoving:Connect(function(d) table.insert(order, d.Name) end)\n\
            f:ClearAllChildren()\n\
            task.wait()\n\
            print('order', table.concat(order, ','))\n\
            local m = Instance.new('Model')\n\
            local a = Instance.new('Folder', m) local b = Instance.new('Folder', a) local c = Instance.new('Part', b)\n\
            for i = 1, 50 do Instance.new('Part', m) end\n\
            m.Parent = workspace\n\
            m:Destroy()\n\
            print('detached', m.Parent == nil, a.Parent == nil, b.Parent == nil, c.Parent == nil, #m:GetChildren(), #a:GetChildren(), #b:GetChildren())\n\
            print('locked', pcall(function() c.Parent = workspace end))\n\
            print('again', pcall(function() b:Destroy() end))\n");
        assert!(out.iter().any(|(_, t)| t.starts_with("order C,B,A")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("detached true true true true 0 0 0")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("locked false")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("again true")), "{out:?}");
    }

    /// Destroy takes a subtree apart from the inside, so the parent lock on
    /// classes such as PlayerGui (which refuses a script's Parent write)
    /// does not stop it: with Immediate SignalBehavior and a listener under
    /// the PlayerGui, a server script's Player:Destroy() used to fail with
    /// "Cannot change Parent of type PlayerGui" and leave the PlayerGui
    /// attached (#147). The lock guards script Parent writes; Destroy is the
    /// engine's (rustudio before #147 completed this Destroy; not checked
    /// in Studio).
    #[test]
    fn destroy_takes_apart_a_class_locked_descendant() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = match d.find_child(root, "Players") {
            Some(p) => p,
            None => d.dom.insert(root, InstanceBuilder::new("Players").with_name("Players")),
        };
        let player = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Player"));
        d.dom.insert(player, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let out = run_in(d, r#"
            local p = game:GetService("Players"):FindFirstChildOfClass("Player")
            local pg = p:FindFirstChild("PlayerGui")
            local g = Instance.new("ScreenGui")
            g.Parent = pg
            local moveErr
            g.AncestryChanged:Connect(function()
                if moveErr == nil then
                    moveErr = select(2, pcall(function() pg.Parent = workspace end))
                end
            end)
            local ok, err = pcall(function() p:Destroy() end)
            print("DESTROY", ok, err, p.Parent, pg.Parent, g.Parent == pg)
            print("MOVE", moveErr)
        "#);
        assert!(out.iter().any(|(_, s)| s.starts_with("DESTROY true nil nil nil false")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.contains("MOVE") && s.contains("Cannot change Parent of type PlayerGui")), "{out:?}");
    }

    /// Regressions for #93 and #98: DataModel services and Workspace.Terrain
    /// cannot be reparented (including via InsertService:Insert) or destroyed,
    /// `Destroying` does not fire on rejected service destroys, and
    /// ClearAllChildren on `game` / `workspace` skips them.
    #[test]
    fn services_and_terrain_are_parent_locked_and_survive_clear_all_children() {
        let out = run(r#"
            local extra = Instance.new("Folder")
            extra.Name = "Stray"
            extra.Parent = game
            local p = Instance.new("Part")
            p.Name = "TempPart"
            p.Parent = workspace

            local lighting = game:GetService("Lighting")
            local terrain = workspace.Terrain

            local destroying_fired = 0
            lighting.Destroying:Connect(function() destroying_fired += 1 end)
            workspace.Destroying:Connect(function() destroying_fired += 1 end)

            -- Direct Destroy() on Terrain and Services fails with Roblox errors.
            local ok_td, err_td = pcall(function() terrain:Destroy() end)
            local ok_ld, err_ld = pcall(function() lighting:Destroy() end)
            local ok_wd, err_wd = pcall(function() workspace:Destroy() end)
            -- Reparenting / Remove / InsertService:Insert on Services and Terrain fail.
            local ok_lp, err_lp = pcall(function() lighting.Parent = workspace end)
            local ok_tp, err_tp = pcall(function() terrain.Parent = nil end)
            local ok_ins, err_ins = pcall(function() game:GetService("InsertService"):Insert(lighting) end)
            local ok_rem = pcall(function() lighting:Remove() end)

            -- game:ClearAllChildren() removes non-service children and keeps services.
            game:ClearAllChildren()
            -- workspace:ClearAllChildren() removes parts and keeps Terrain.
            workspace:ClearAllChildren()
            task.wait()

            print("td", ok_td, err_td)
            print("ld", ok_ld, err_ld)
            print("wd", ok_wd, err_wd)
            print("lp", ok_lp, err_lp)
            print("tp", ok_tp, err_tp)
            print("ins", ok_ins, err_ins)
            print("rem", ok_rem)
            print("destroying", destroying_fired)
            print("alive",
                game:FindFirstChild("Stray") == nil,
                game:FindFirstChild("Lighting") == lighting,
                lighting.Parent == game,
                game:FindFirstChild("Workspace") == workspace,
                workspace:FindFirstChild("TempPart") == nil,
                workspace:FindFirstChild("Terrain") == terrain,
                terrain.Parent == workspace
            )
        "#);
        assert!(out.iter().any(|(_, t)| t.contains("td false Cannot Destroy() Terrain")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.contains("ld false Cannot change Parent of type Lighting")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.contains("wd false The Parent property of Workspace is locked")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.contains("lp false Cannot change Parent of type Lighting")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.contains("tp false Cannot change Parent of type Terrain")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.contains("ins false Cannot change Parent of type Lighting")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("rem false")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("destroying 0")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("alive true true true true true true true")), "{out:?}");
    }

    /// class_signals: DescendantAdded / Removing on game for the watched
    /// classes only (IsA), on parenting in, reparenting and Destroy.
    #[test]
    fn class_signals_fire_only_for_watched_classes() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let (added, removing) = class_signals(&rt.lua, vec!["ProximityPrompt".into(), "HandleAdornment".into()]).unwrap();
        rt.lua.globals().set("added_sig", added).unwrap();
        rt.lua.globals().set("removing_sig", removing).unwrap();
        rt.lua.load("_G.log = {}\n\
            added_sig:Connect(function(i) table.insert(_G.log, '+' .. i.Name) end)\n\
            removing_sig:Connect(function(i) table.insert(_G.log, '-' .. i.Name) end)\n\
            local m = Instance.new('Model') m.Name = 'M'\n\
            for i = 1, 20 do Instance.new('Part', m) end\n\
            local pp = Instance.new('ProximityPrompt') pp.Name = 'PP' pp.Parent = m.Part\n\
            local box = Instance.new('BoxHandleAdornment') box.Name = 'Box' box.Parent = m\n\
            m.Parent = workspace\n\
            local f = Instance.new('Folder', workspace) m.Parent = f\n\
            f:Destroy()").exec().unwrap();
        rt.step(1.0 / 60.0);
        let log: String = rt.lua.load("table.sort(_G.log) return table.concat(_G.log, ',')").eval().unwrap();
        assert_eq!(log, "+Box,+Box,+PP,+PP,-Box,-Box,-PP,-PP");
    }

    #[test]
    fn destroyed_parent_nil_is_idempotent() {
        let out = run("local root = Instance.new('Folder', workspace)\n\
            local p = Instance.new('Part', root)\n\
            root:Destroy()\n\
            print('detached', p.Parent == nil)\n\
            print('nilparent', pcall(function() p.Parent = nil end))\n\
            print('reparent', pcall(function() p.Parent = workspace end))\n");
        assert!(out.iter().any(|(_, t)| t.starts_with("detached true")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("nilparent true")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("reparent false")), "{out:?}");
    }

    #[test]
    fn destroying_model_retires_its_scripts_from_surviving_signals() {
        assert_model_scripts_retire("workspace.Npc:Destroy()");
    }

    #[test]
    fn moving_model_to_replicated_storage_retires_legacy_scripts() {
        assert_model_scripts_retire("workspace.Npc.Parent = game:GetService('ReplicatedStorage')");
    }

    fn assert_model_scripts_retire(action: &str) {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Npc"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let worker = d.dom.insert(model, InstanceBuilder::new("Script").with_property("Source", r#"
            local model = script.Parent
            local run = game:GetService("RunService")
            _G.npc_connection = run.Heartbeat:Connect(function()
                assert(model.Humanoid)
            end)
            task.spawn(function()
                task.wait(1)
                warn("retired NPC resumed")
            end)
            task.delay(1, function() warn("retired NPC delay fired") end)
        "#.to_owned()));
        let observer_source = format!(r#"
            local run = game:GetService("RunService")
            local count = 0
            local live = run.Heartbeat:Connect(function() count += 1 end)
            task.wait(0.25)
            assert(_G.npc_connection.Connected)
            assert(count > 0)
            {action}
            assert(not _G.npc_connection.Connected)
            local before = count
            task.wait(1.25)
            assert(live.Connected and count > before)
            print("NPC script stopped")
        "#);
        let observer = d.dom.insert(ws, InstanceBuilder::new("Script").with_property("Source", observer_source));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(worker);
        rt.run_script(observer);
        for _ in 0..120 {
            let run = world(&rt.lua).ok().and_then(|w| w.d().find_child(w.d().dom.root_ref(), "RunService")).unwrap();
            rt.fire(run, "Heartbeat", vec![]);
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, text)| text.starts_with("NPC script stopped")), "{out:?}");
        assert!(out.iter().all(|(level, _)| *level == Level::Info), "{out:?}");
    }

    /// Tagged instances entering / leaving the DataModel fire the tag's
    /// InstanceAdded / InstanceRemoved signals (Place A's box, upgrade machine and
    /// perk lights track replicated map pieces this way); AddTag outside
    /// the DataModel fires nothing until it is parented in. DescendantAdded
    /// fires for every descendant of the moved instance.
    #[test]
    fn tag_signals_follow_data_model_membership() {
        let out = run("local CS = game:GetService('CollectionService')\n\
            local added, removed, desc = {}, {}, {}\n\
            CS:GetInstanceAddedSignal('Box'):Connect(function(i) table.insert(added, i.Name) end)\n\
            CS:GetInstanceRemovedSignal('Box'):Connect(function(i) table.insert(removed, i.Name) end)\n\
            workspace.DescendantAdded:Connect(function(i) table.insert(desc, i.Name) end)\n\
            local m = Instance.new('Model'); m.Name = 'M'\n\
            local p = Instance.new('Part'); p.Name = 'Lid'; p.Parent = m\n\
            p:AddTag('Box')\n\
            print('before', #added)\n\
            m.Parent = workspace\n\
            task.wait()\n\
            print('added', table.concat(added, ','))\n\
            print('desc', table.concat(desc, ','))\n\
            local c = m:Clone(); c.Name = 'C'; c:FindFirstChild('Lid').Name = 'Lid2'; c.Parent = workspace\n\
            m.Parent = nil\n\
            task.wait()\n\
            print('added2', table.concat(added, ','))\n\
            print('removed', table.concat(removed, ','))\n");
        assert!(out.iter().any(|(_, t)| t.starts_with("before 0")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("added Lid")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("desc M,Lid")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("added2 Lid,Lid2")), "{out:?}");
        assert!(out.iter().any(|(_, t)| t.starts_with("removed Lid")), "{out:?}");
    }

    /// A profileend whose begin was before a yield warns, as in Studio
    /// (round 26); a balanced pair doesn't. Player:Move without a
    /// character warns once. Destroy twice is fine.
    #[test]
    fn profile_markers_and_move_warnings() {
        // (A game script can't Instance.new a Player: WritePlayer.)
        let out = run_with_player("debug.profilebegin('a')\n\
            debug.profileend()\n\
            debug.profilebegin('b')\n\
            task.wait()\n\
            debug.profileend()\n\
            local p = game:GetService('Players'):GetPlayers()[1]\n\
            p:Move(Vector3.new(1, 0, 0))\n\
            p:Move(Vector3.new(1, 0, 0))\n\
            local f = Instance.new('Folder')\n\
            local l = Instance.new('PointLight', f)\n\
            f:Destroy()\n\
            print('twice', pcall(l.Destroy, l))\n");
        // Destroying a destroyed instance's descendant is a no-op.
        assert!(out.iter().any(|(_, t)| t.starts_with("twice true")), "{out:?}");
        let warns: Vec<&String> = out.iter().filter(|(l, _)| *l == Level::Warn).map(|(_, t)| t).collect();
        assert_eq!(
            warns.iter().filter(|t| t.starts_with("debug.profileEnd() - No active profile annotation. At: Stack Begin")).count(),
            1,
            "{warns:?}"
        );
        assert_eq!(
            warns.iter().filter(|t| t.starts_with("Player:Move called, but player currently has no character.")).count(),
            1,
            "{warns:?}"
        );
    }
}

#[cfg(test)]
#[path = "selftest/attachment_runtime.rs"]
mod attachment_tests;

#[cfg(test)]
#[path = "selftest/bridge.rs"]
mod bridge_tests;

#[cfg(test)]
#[path = "selftest/text_font.rs"]
mod text_font_tests;

#[cfg(test)]
#[path = "selftest/query_descendants.rs"]
mod query_descendants_tests;

/// `Runtime::notify_prop` from inside Lua (ChangeHistoryService's undo,
/// src/plugin_host/api_history.rs): Changed for a property changed outside
/// the script's own write.
pub fn notify_prop_in(lua: &Lua, r: Ref, name: &str) {
    let Ok(mut w) = world(lua) else { return };
    let root = w.d().dom.root_ref();
    if !w.listening.contains(&r) && !w.listening.contains(&root) {
        return;
    }
    let class = w.d().class_of(r);
    let value_changed = name == "Value" && class.is_some_and(|c| doc::is_a(&c, "ValueBase"));
    let v = if value_changed {
        let v = w.d().prop(r, name);
        drop(w);
        v.and_then(|v| variant_to_lua(lua, &v, None).ok()).unwrap_or(Value::Nil)
    } else {
        drop(w);
        match lua.create_string(name) {
            Ok(s) => Value::String(s),
            Err(_) => return,
        }
    };
    if let Ok(mut w) = world(lua) {
        w.fire(r, "Changed", vec![v]);
        w.fire(r, &format!("Changed:{name}"), vec![]);
    }
}

#[cfg(test)]
mod weld_offset_tests {
    use super::*;

    /// Runs `src` as a server Script in Play, with `setup` adding to the place first.
    fn run(setup: impl FnOnce(&mut Document), src: &str) -> Vec<(Level, String)> {
        let mut d = Document::new_place();
        setup(&mut d);
        let root = d.dom.root_ref();
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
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

    /// Studio 0.747 (a Studio server): a
    /// WeldConstraint takes its parts' offset when it becomes active (both
    /// parts in the Workspace) and keeps it while out of the Workspace; a
    /// weld made outside the Workspace holds its parts where they are when
    /// they enter it; Enabled or Part0/Part1 set again takes a new offset.
    /// rustudio snapped every such weld to an identity offset.
    #[test]
    fn weld_constraint_offset_is_taken_when_active() {
        let out = run(|_| {}, r#"
            local RS = game:GetService("ReplicatedStorage")
            local function mk(parent)
                local f = Instance.new("Model")
                local a = Instance.new("Part") a.Name = "A" a.Anchored = true a.CFrame = CFrame.new(0, 500, 0) a.Parent = f
                local b = Instance.new("Part") b.Name = "B" b.Anchored = true b.CFrame = CFrame.new(3, 500, 0) b.Parent = f
                f.Parent = parent
                return f, a, b
            end
            local function weld(a, b) local w = Instance.new("WeldConstraint") w.Part0 = a w.Part1 = b w.Parent = b return w end
            local function off(f) return string.format("%.2f", (f.A.CFrame:Inverse() * f.B.CFrame).Position.X) end
            local r = {}
            local f, a, b = mk(RS) weld(a, b) b.CFrame = CFrame.new(7, 500, 0) f.Parent = workspace
            table.insert(r, off(f))
            local t, ta, tb = mk(RS) weld(ta, tb) tb.CFrame = CFrame.new(9, 500, 0)
            local c = t:Clone() c.Parent = workspace
            table.insert(r, off(c))
            local g, ga, gb = mk(workspace) weld(ga, gb) g.Parent = RS gb.CFrame = CFrame.new(11, 500, 0) g.Parent = workspace
            table.insert(r, off(g))
            local h, ha, hb = mk(workspace) weld(ha, hb) h.Parent = RS
            local hc = h:Clone() hc.B.CFrame = CFrame.new(13, 500, 0) hc.Parent = workspace
            table.insert(r, off(hc))
            local k, ka, kb = mk(workspace) local kw = weld(ka, kb) k.Parent = RS kb.CFrame = CFrame.new(15, 500, 0)
            kw.Enabled = false kw.Enabled = true k.Parent = workspace
            table.insert(r, off(k))
            print("OFFSETS", table.concat(r, " "))
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "OFFSETS"), "7.00 9.00 3.00 3.00 15.00", "{out:?}");
    }

    /// a game's hunter rigs were built in ReplicatedStorage: their welds are
    /// saved with State 1 and an identity CFrame0 (what a Studio save writes
    /// for a weld that was never active). A clone parented into the
    /// Workspace keeps its trim where the template has it. A weld saved
    /// active (State 3) still puts a moved part back (a game's lantern).
    #[test]
    fn saved_never_active_weld_keeps_the_parts_where_they_are() {
        let cf = |x: f32, y: f32| Variant::CFrame(rbx_dom_weak::types::CFrame::new(rbx_dom_weak::types::Vector3::new(x, y, 0.0), rbx_dom_weak::types::Matrix3::identity()));
        let at = |x: f32| cf(x, 50.0);
        let out = run(|d| {
            let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
            for (name, state, c0) in [("Never", 1i32, 0.0f32), ("Active", 3i32, 2.0f32)] {
                let m = d.dom.insert(rs, InstanceBuilder::new("Model").with_name(name));
                let a = d.dom.insert(m, InstanceBuilder::new("Part").with_name("Torso").with_property("Anchored", true).with_property("CFrame", at(0.0)));
                let b = d.dom.insert(m, InstanceBuilder::new("Part").with_name("Stain").with_property("Anchored", true).with_property("CFrame", at(0.45)));
                d.dom.insert(b, InstanceBuilder::new("WeldConstraint")
                    .with_property("Part0", Variant::Ref(a))
                    .with_property("Part1", Variant::Ref(b))
                    .with_property("State", state)
                    .with_property("CFrame0", cf(c0, 0.0)));
            }
        }, r#"
            local RS = game:GetService("ReplicatedStorage")
            local function off(m) return string.format("%.2f", (m.Torso.CFrame:Inverse() * m.Stain.CFrame).Position.X) end
            local never = RS.Never:Clone() never.Parent = workspace
            local active = RS.Active:Clone() active.Parent = workspace
            print("SAVED", off(never), off(active))
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SAVED"), "0.45 2.00", "{out:?}");
    }

    #[test]
    fn run_service_resolves_by_roblox_name() {
        let out = run(|_| {}, r#"
            local a = game["Run Service"]
            local b = game:FindFirstChild("Run Service")
            local c = game:WaitForChild("Run Service")
            local d = game:GetService("RunService")
            local folder = Instance.new("Folder")
            assert(a == d and b == d and c == d, "Run Service alias")
            assert(folder:FindFirstChild("Run Service") == nil, "only on DataModel")
            print("RUN_SVC", a.ClassName)
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "RUN_SVC"), "RunService", "{out:?}");
    }

    #[test]
    fn legacy_datamodel_service_indexing() {
        let out = run(|_| {}, r#"
            local cp = game.ContentProvider
            assert(cp == game:GetService("ContentProvider"), "ContentProvider dot")
            assert(game:FindFirstChild("ContentProvider") == cp, "ContentProvider FindFirstChild")
            assert(game:WaitForChild("ContentProvider") == cp, "ContentProvider WaitForChild")
            assert(game.BadgeService == game:GetService("BadgeService"), "BadgeService dot")
            assert(game.TweenService == game:GetService("TweenService"), "TweenService dot")
            assert(game.JointsService == game:GetService("JointsService"), "JointsService dot")
            assert(game["Teleport Service"] == game:GetService("TeleportService"), "Teleport Service alias")
            assert(game["Script Context"] == game:GetService("ScriptContext"), "Script Context alias")
            assert(game:FindFirstChild("CoreGui") == nil, "CoreGui hidden")
            assert(game:FindFirstChild("StudioService") == nil, "StudioService hidden")
            assert(game:FindFirstChild("DebuggerManager") == nil, "DebuggerManager hidden")
            assert(game:FindFirstChild("PluginDebugService") == nil, "PluginDebugService hidden")
            assert(game:FindFirstChild("ScriptEditorService") == nil, "ScriptEditorService hidden")
            assert(game:FindFirstChild("PluginGuiService") == nil, "PluginGuiService hidden")
            assert(game:FindFirstChild("DataStoreService") == nil, "DataStoreService on-demand")
            local ok_cg = pcall(function() return game.CoreGui end)
            local ok_ss = pcall(function() return game.StudioService end)
            local ok_dm = pcall(function() return game.DebuggerManager end)
            local ok_pds = pcall(function() return game.PluginDebugService end)
            local ok_se = pcall(function() return game.ScriptEditorService end)
            local ok_ds = pcall(function() return game.DataStoreService end)
            assert(not ok_cg and not ok_ss and not ok_dm and not ok_pds and not ok_se and not ok_ds, "restricted/on-demand services not indexable")
            local folder = Instance.new("Folder")
            assert(folder:FindFirstChild("ContentProvider") == nil, "only on DataModel")
            local ok_f = pcall(function() return folder.ContentProvider end)
            assert(not ok_f, "folder.ContentProvider errors")
            assert(UserSettings().GameSettings.SavedQualityLevel == Enum.SavedQualitySetting.Automatic, "SavedQualityLevel default")
            local ok_setql, err_setql = pcall(function()
                UserSettings().GameSettings.SavedQualityLevel = Enum.SavedQualitySetting.QualityLevel10
            end)
            assert(not ok_setql and string.find(err_setql, "lacking capability RobloxScript"),
                "SavedQualityLevel write denied from identity 2: " .. tostring(err_setql))
            local ok_set, err_set = pcall(settings)
            assert(not ok_set and string.find(err_set, "lacking capability Plugin"), "settings still denied")
            print("LEGACY_SVC", cp.ClassName)
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "LEGACY_SVC"), "ContentProvider", "{out:?}");
    }

    /// UICorner's per-corner radii are real properties: a corner nothing set
    /// reads the corner radius, a set one keeps its value, and CornerRadius
    /// sets all four (Foundation's `.radius-circle ::UICorner` sets them).
    #[test]
    fn ui_corner_radii_per_corner() {
        let out = run(|_| {}, r#"
            local c = Instance.new("UICorner")
            local a = tostring(c.TopLeftRadius)
            c.TopLeftRadius = UDim.new(0.5, 0)
            local b = tostring(c.TopLeftRadius) .. "/" .. tostring(c.BottomRightRadius)
            c.CornerRadius = UDim.new(0, 4)
            local d = tostring(c.TopLeftRadius) .. "/" .. tostring(c.BottomRightRadius)
            print("CORNERS", a, b, d)
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "CORNERS"), "0, 8 0.5, 0/0, 8 0, 4/0, 4", "{out:?}");
    }

    /// A RobloxScript member rustudio doesn't implement yet is a typed stub
    /// for a CoreScript (CoreScripts call
    /// `SystemThemeService:isSystemThemeAvailable` while they start) and
    /// still a capability error for a game script.
    #[test]
    fn core_script_members_are_stubs_for_core_scripts_only() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        let run_as = |ident: u8, src: &str| -> mlua::Result<String> {
            let f = rt.lua.load(src).into_function()?;
            let th = rt.lua.create_thread(f)?;
            crate::runtime::security::set(&th, ident);
            th.resume::<String>(())
        };
        let src = r#"
            local ok, v = pcall(function()
                return game:GetService("SystemThemeService"):isSystemThemeAvailable()
            end)
            return tostring(ok) .. " " .. tostring(v)
        "#;
        assert_eq!(run_as(crate::runtime::security::CORE, src).unwrap(), "true false");
        let game = run_as(crate::runtime::security::GAME, src).unwrap();
        assert!(game.starts_with("false ") && game.contains("lacking capability"), "{game}");
    }

    /// MemStorageService's `GUAC:<UserId>:<bundle>` keys answer the GUAC
    /// bundle (the app-policy bundle), "" for one that can't be read.
    #[test]
    fn guac_policy_key_reads_the_bundle() {
        let policy = r#"{"EligibleForCapturesFeature":true,"EnableCapturesBulkManagement":true,"EnableShareCaptureCTA":true,"CatalogShow3dView":true,"SearchBar":true}"#;
        crate::runtime::domains::services::core_members::set_guac_for_test("app-policy", policy);
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        let f = rt.lua.load(r#"
            local ms = game:GetService("MemStorageService")
            return ms:GetItem("GUAC:7:app-policy"), ms:GetItem("GUAC:7:other")
        "#).into_function().unwrap();
        let th = rt.lua.create_thread(f).unwrap();
        crate::runtime::security::set(&th, crate::runtime::security::CORE);
        let (got, other) = th.resume::<(String, String)>(()).unwrap();
        assert_eq!(got, policy);
        assert_eq!(other, "");
    }

    /// Studio's R6 model from a description: PrimaryPart Head, with the
    /// Animate LocalScript (when a Studio install gives the script).
    #[test]
    fn created_r6_model_is_studio_shaped() {
        let out = run(|_| {}, r#"
            local m = game:GetService("Players"):CreateHumanoidModelFromDescription(Instance.new("HumanoidDescription"), Enum.HumanoidRigType.R6)
            print("PRIMARY", m.PrimaryPart and m.PrimaryPart.Name)
            print("ANIMATE", m:FindFirstChild("Animate") ~= nil)
        "#);
        assert_eq!(line(&out, "PRIMARY"), "Head", "{out:?}");
        if rustudio_core::default_scripts::studio_dir().is_some() {
            assert_eq!(line(&out, "ANIMATE"), "true", "{out:?}");
        }
    }

    /// A HumanoidDescription's body part properties live in its
    /// BodyPartDescription children: writing one makes (or updates) that
    /// part's child, and the property reads the child's AssetId (the avatar
    /// editor sets a dynamic head on the Head child only).
    #[test]
    fn body_part_properties_live_in_body_part_descriptions() {
        let out = run(|_| {}, r#"
            local d = Instance.new("HumanoidDescription")
            print("FRESH", #d:GetChildren())
            d.Head = 0
            d.Torso = "48474356"
            local head
            for _, c in d:GetChildren() do
                if c.BodyPart == Enum.BodyPart.Head then head = c end
            end
            head.AssetId = 15093053680
            print("KIDS", #d:GetChildren())
            print("HEAD", d.Head)
            print("TORSO", d.Torso)
        "#);
        assert_eq!(line(&out, "FRESH"), "0", "{out:?}");
        assert_eq!(line(&out, "KIDS"), "2", "{out:?}");
        assert_eq!(line(&out, "HEAD"), "15093053680", "{out:?}");
        assert_eq!(line(&out, "TORSO"), "48474356", "{out:?}");
    }

    /// `game.Workspace` is the Workspace service even when it is renamed (a
    /// game's server can name it a GUID); a child lookup by that name isn't.
    #[test]
    fn game_workspace_survives_a_renamed_workspace() {
        let out = run(
            |d| {
                let ws = d.workspace().unwrap();
                d.dom.get_by_ref_mut(ws).unwrap().name = "30391938d1ce4599".into();
            },
            r#"
            print("SAME", game.Workspace == workspace, game:FindFirstChild("Workspace") == nil)
        "#,
        );
        assert_eq!(line(&out, "SAME"), "true true", "{out:?}");
    }

    /// RunService:setThrottleFramerateEnabled sets what the host paces by,
    /// and getThrottleFramerateEnabled reads it back.
    #[test]
    fn throttle_framerate_round_trips() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        let f = rt.lua.load(r#"
            local rs = game:GetService("RunService")
            rs:setThrottleFramerateEnabled(true)
            local on = rs:getThrottleFramerateEnabled()
            rs:setThrottleFramerateEnabled(false)
            return on, rs:getThrottleFramerateEnabled()
        "#).into_function().unwrap();
        let th = rt.lua.create_thread(f).unwrap();
        crate::runtime::security::set(&th, crate::runtime::security::CORE);
        let got = th.resume::<(bool, bool)>(());
        THROTTLE_FRAMERATE.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(got.unwrap(), (true, false));
    }

    #[test]
    fn hidden_core_services_invisible_to_game_scripts() {
        let out = run(
            |d| {
                let root = d.dom.root_ref();
                let cg = d.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
                d.dom.insert(cg, InstanceBuilder::new("ScreenGui").with_name("RobloxGui"));
                let cp = d.dom.insert(root, InstanceBuilder::new("CorePackages").with_name("CorePackages"));
                d.dom.insert(cp, InstanceBuilder::new("Folder").with_name("Packages"));
            },
            r#"
                assert(game:FindFirstChild("CoreGui") == nil, "CoreGui FFC hidden")
                assert(game:FindFirstChild("CorePackages") == nil, "CorePackages FFC hidden")
                assert(game:FindFirstChildOfClass("CoreGui") == nil, "CoreGui FFCoC hidden")
                assert(game:FindFirstChild("RobloxGui", true) == nil, "RobloxGui recursive hidden")
                assert(game:GetService("CoreGui") == nil, "CoreGui GetService hidden")
                assert(game:GetService("CorePackages") == nil, "CorePackages GetService hidden")
                assert(not pcall(function() return game.CoreGui end), "game.CoreGui hidden")
                assert(not pcall(function() return game.CorePackages end), "game.CorePackages hidden")
                for _, c in game:GetChildren() do
                    assert(c.ClassName ~= "CoreGui" and c.ClassName ~= "CorePackages", "GetChildren hidden")
                end
                for _, d in game:GetDescendants() do
                    assert(d.Name ~= "RobloxGui" and d.Name ~= "Packages" and d.ClassName ~= "CoreGui" and d.ClassName ~= "CorePackages", "GetDescendants hidden")
                end
                print("CORE_HIDDEN", "ok")
            "#,
        );
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "CORE_HIDDEN"), "ok", "{out:?}");
    }

    #[test]
    fn camera_coordinate_frame_alias() {
        let out = run(|_| {}, r#"
            local cam = Instance.new("Camera")
            local sig = 0
            cam:GetPropertyChangedSignal("CFrame"):Connect(function() sig += 1 end)
            cam:GetPropertyChangedSignal("CoordinateFrame"):Connect(function() sig += 10 end)
            local cf = CFrame.new(10, 20, 30)
            cam.CoordinateFrame = cf
            assert(cam.CFrame == cf, "CoordinateFrame write updates CFrame")
            assert(cam.CoordinateFrame == cf, "CoordinateFrame read matches CFrame")
            local cf2 = CFrame.new(1, 2, 3)
            cam.CFrame = cf2
            assert(cam.CoordinateFrame == cf2, "CFrame write updates CoordinateFrame")
            assert(sig == 22, "both CFrame and CoordinateFrame signals fired, got " .. tostring(sig))
            print("CAM_CF_OK", sig)
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "CAM_CF_OK"), "22", "{out:?}");
    }

    #[test]
    fn custom_physical_properties_accepts_nil() {
        let out = run(|_| {}, r#"
            local p = Instance.new("Part")
            p.CustomPhysicalProperties = PhysicalProperties.new(2, 0.4, 0.3)
            assert(p.CustomPhysicalProperties ~= nil)
            p.CustomPhysicalProperties = nil
            assert(p.CustomPhysicalProperties == nil, tostring(p.CustomPhysicalProperties))
            print("CPP", tostring(p.CustomPhysicalProperties))
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "CPP"), "nil", "{out:?}");
    }

    #[test]
    fn invoke_waits_for_the_callback() {
        let out = run(|_| {}, r#"
            local bf = Instance.new("BindableFunction")
            local rf = Instance.new("RemoteFunction")
            local got = {}
            task.spawn(function()
                got[1] = bf:Invoke("hi")
            end)
            task.spawn(function()
                got[2] = rf:InvokeServer(21)
            end)
            task.wait()
            bf.OnInvoke = function(x) return x .. "!" end
            rf.OnServerInvoke = function(_, n) return n * 2 end
            task.wait()
            task.wait()
            print("INV", tostring(got[1]), tostring(got[2]))
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "INV"), "hi! 42", "{out:?}");
    }

    #[test]
    fn stop_script_cancels_pending_invoke_through_module() {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        d.dom.insert(rs, InstanceBuilder::new("RemoteFunction").with_name("GetVal"));
        d.dom.insert(
            rs,
            InstanceBuilder::new("ModuleScript")
                .with_name("Helper")
                .with_property("Source", "return function() return game.ReplicatedStorage.GetVal:InvokeServer() end".to_string()),
        );
        let holder = d.dom.insert(sss, InstanceBuilder::new("Folder").with_name("Holder"));
        let scr = d.dom.insert(
            holder,
            InstanceBuilder::new("Script")
                .with_name("Caller")
                .with_property(
                    "Source",
                    "local helper = require(game.ReplicatedStorage.Helper)\nlocal v = helper()\nprint('RESUMED', tostring(v), tostring(script.Parent))\n".to_string(),
                ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.has_peer = true;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.install_side().unwrap();
        rt.run_script(scr);
        let req_id = rt.lua.app_data_ref::<Invokes>().and_then(|i| i.waiting.keys().next().copied());
        assert!(req_id.is_some(), "InvokeServer should register a pending invoke");
        rt.apply_destroy(holder);
        rt.finish_invoke(req_id.unwrap(), true, &[Xfer::Str(b"ok".as_slice().into())], &|r| Some(r));
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert!(!out.iter().any(|(_, s)| s.contains("RESUMED")), "destroyed script should not resume after invoke: {out:?}");
    }

    #[test]
    fn native_script_loads_deferred_and_drains_on_step() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_property(
                "Source",
                "--!native\nlocal function sum(n) local t = 0 for i = 1, n do t += i end return t end\nprint('NAT', sum(10))\n".to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let queued = rt.lua.app_data_ref::<NativeQueue>().map_or(0, |q| q.items.len());
        let on = rt.lua.app_data_ref::<NativeQueue>().is_some_and(|q| q.on);
        if on {
            assert_eq!(queued, 1, "--!native script queued for deferred native build");
        }
        rt.step(1.0 / 60.0);
        let remaining = rt.lua.app_data_ref::<NativeQueue>().map_or(0, |q| q.items.len());
        assert_eq!(remaining, 0, "native queue drained on step");
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "NAT"), "55", "{out:?}");
    }

    #[test]
    fn topbar_inset_safe_insets_and_set_core_topbar_enabled() {
        let mut d = Document::new_place();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        let pg = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let sg = d.dom.insert(
            pg,
            InstanceBuilder::new("ScreenGui")
                .with_name("TopbarGui")
                .with_property("ScreenInsets", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(3))),
        );
        let s = d.dom.insert(
            pg,
            InstanceBuilder::new("LocalScript").with_property(
                "Source",
                r#"
                    local gs = game:GetService("GuiService")
                    local sg = game:GetService("StarterGui")
                    local gui = script.Parent.TopbarGui
                    local changed = 0
                    gs:GetPropertyChangedSignal("TopbarInset"):Connect(function() changed += 1 end)
                    local r1 = gs.TopbarInset
                    assert(r1.Min.X == 128 and r1.Height == 58 and r1.Max.X == 1000, tostring(r1))
                    local area = gs:GetInsetArea(Enum.ScreenInsets.TopbarSafeInsets)
                    assert(area.Min.X == 128 and area.Min.Y == -58 and area.Max.Y == 0, tostring(area))
                    assert(gui.AbsolutePosition.X == 128 and gui.AbsolutePosition.Y == -58, tostring(gui.AbsolutePosition))
                    assert(gui.AbsoluteSize.X == 872 and gui.AbsoluteSize.Y == 58, tostring(gui.AbsoluteSize))
                    assert(sg:GetCore("TopbarEnabled") == true)
                    sg:SetCore("TopbarEnabled", false)
                    assert(sg:GetCore("TopbarEnabled") == false)
                    task.wait()
                    sg:SetCoreGuiEnabled(Enum.CoreGuiType.Chat, false)
                    task.wait()
                    local r2 = gs.TopbarInset
                    assert(r2.Min.X == 72 and r2.Height == 58 and changed >= 1, tostring(r2) .. " ch=" .. tostring(changed))
                    print("TOPBAR", r1.Min.X, r2.Min.X, changed)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        w.input.view_size = [1000.0, 600.0];
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..5 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        let _ = sg;
        assert!(w.topbar_off, "TopbarEnabled=false reflected in World::topbar_off");
        let out = w.output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("TOPBAR 128 72")), "{out:?}");
    }

    /// Box reads of undrawn objects are kept between reads (`ext::abs_now`'s
    /// memo) while nothing changed, and a change above them (an ancestor's
    /// Size / Position, or its text) is in the next read, as Studio lays out
    /// on the read.
    #[test]
    fn kept_box_reads_follow_a_change_above() {
        let mut d = Document::new_place();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        let pg = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let s = d.dom.insert(
            pg,
            InstanceBuilder::new("LocalScript").with_property(
                "Source",
                r#"
                    local sg = Instance.new("ScreenGui")
                    local outer = Instance.new("Frame")
                    outer.Size = UDim2.new(0, 400, 0, 200)
                    outer.Position = UDim2.new(0, 10, 0, 20)
                    outer.Parent = sg
                    local inner = Instance.new("Frame")
                    inner.Size = UDim2.new(0.5, 0, 0.5, 0)
                    inner.Position = UDim2.new(0.5, 0, 0, 5)
                    inner.Parent = outer
                    local label = Instance.new("TextLabel")
                    label.Size = UDim2.new(1, 0, 0.5, 0)
                    label.Text = ""
                    label.Parent = inner
                    sg.Parent = script.Parent
                    local function box(o) return tostring(o.AbsolutePosition) .. " " .. tostring(o.AbsoluteSize) end
                    local a1, a2 = box(label), box(label)
                    assert(a1 == a2, a1 .. " / " .. a2)
                    assert(label.AbsoluteSize.X == 200 and label.AbsoluteSize.Y == 50, a1)
                    local y0 = label.AbsolutePosition.Y
                    assert(label.AbsolutePosition.X == 210 and inner.AbsolutePosition.Y == y0, a1)
                    outer.Size = UDim2.new(0, 600, 0, 200)
                    assert(label.AbsoluteSize.X == 300 and label.AbsolutePosition.X == 310, box(label))
                    outer.Position = UDim2.new(0, 10, 0, 40)
                    assert(label.AbsolutePosition.Y == y0 + 20, box(label))
                    assert(inner.AbsolutePosition.Y == y0 + 20, box(inner))
                    local t0 = label.TextBounds
                    assert(t0 == label.TextBounds and t0.X == 0, tostring(t0))
                    label.Text = "Hello"
                    assert(label.TextBounds.Y > 0, tostring(label.TextBounds))
                    print("KEPT", box(label))
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        w.input.view_size = [1000.0, 600.0];
        // (A host-numbered drawn layout, as Play hands over: reads are kept.)
        w.input.gui_layout_gen = 1;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let w = rt.leave();
        assert!(!w.abs_memo.is_empty(), "the reads were kept");
        let out = w.output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("KEPT")), "{out:?}");
    }

    /// A game script's GetCore waits for a CoreScript handler that yields
    /// (GetBlockedUserIds asks the web) and gets its answer; before, the
    /// handler ran from Rust and its yield failed, and the caller's thread
    /// was then resumed out of turn every frame.
    #[test]
    fn get_core_waits_for_a_yielding_handler() {
        let mut d = Document::new_place();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        let pg = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let s = d.dom.insert(
            pg,
            InstanceBuilder::new("LocalScript").with_property(
                "Source",
                r#"
                    local sg = game:GetService("StarterGui")
                    local resumed = 0
                    task.spawn(function()
                        local v = sg:GetCore("SlowList")
                        resumed += 1
                        print("GOT", typeof(v), v[1], sg:GetCore("TopbarEnabled"))
                    end)
                    task.wait(0.2)
                    print("RESUMED", resumed)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let f = rt.lua.load(r#"
            game:GetService("StarterGui"):RegisterGetCore("SlowList", function()
                task.wait()
                return { 42 }
            end)
        "#).into_function().unwrap();
        let th = rt.lua.create_thread(f).unwrap();
        crate::runtime::security::set(&th, crate::runtime::security::CORE);
        th.resume::<()>(()).unwrap();
        rt.run_script(s);
        for _ in 0..20 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("GOT table 42 true ")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("RESUMED 1 ")), "{out:?}");
    }

    /// A game script's SetCore reaches a CoreScript handler at the
    /// CoreScript's identity: the chat CoreScript's CoreGuiChatConnections
    /// handler calls GetEngineFeature (LocalUser), which failed "The current
    /// thread cannot call 'GetEngineFeature'" on the caller's thread. A
    /// handler's error reaches the caller in Roblox's words.
    #[test]
    fn set_core_runs_its_handler_at_the_registrants_identity() {
        let mut d = Document::new_place();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        let pg = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let s = d.dom.insert(
            pg,
            InstanceBuilder::new("LocalScript").with_property(
                "Source",
                r#"
                    local sg = game:GetService("StarterGui")
                    print("SET", pcall(function() sg:SetCore("Probe", 7) end))
                    print("ID", pcall(function() return game:GetEngineFeature("X") end))
                    local ok, e = pcall(function() sg:SetCore("Broken", 1) end)
                    print("BROKEN", ok, e)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let f = rt.lua.load(r#"
            local sg = game:GetService("StarterGui")
            sg:RegisterSetCore("Probe", function(v)
                print("HANDLER", v, game:GetEngineFeature("X"))
            end)
            sg:RegisterSetCore("Broken", function() error("nope", 0) end)
        "#).into_function().unwrap();
        let th = rt.lua.create_thread(f).unwrap();
        crate::runtime::security::set(&th, crate::runtime::security::CORE);
        th.resume::<()>(()).unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, s)| s.starts_with("HANDLER 7 false")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("SET true")), "{out:?}");
        // (the game script itself still lacks the capability)
        assert!(out.iter().any(|(_, s)| s.starts_with("ID false") && s.contains("lacking capability")), "{out:?}");
        assert!(
            out.iter().any(|(_, s)| s.starts_with("BROKEN false SetCore: Unexpected error while invoking callback: nope")),
            "{out:?}"
        );
    }

    /// With the CoreScripts running, SetCore / GetCore of a name no
    /// CoreScript has registered yet fails as in Roblox, so a game's
    /// `repeat pcall(SetCore, "ResetButtonCallback", be) until ok` keeps
    /// trying until the settings CoreScript registers the name and then
    /// hands it the game's BindableEvent (which the reset button fires).
    /// It used to "succeed" at once and the callback was lost. Without the
    /// CoreScripts an unknown name stays a no-op.
    #[test]
    fn set_core_waits_for_the_core_script_to_register() {
        let script = r#"
            local sg = game:GetService("StarterGui")
            local be = Instance.new("BindableEvent")
            be.Event:Connect(function() print("RESET fired") end)
            print("GET", pcall(function() return sg:GetCore("ResetButtonCallback") end))
            print("SETERR", pcall(function() sg:SetCore("ResetButtonCallback", be) end))
            local tries = 0
            repeat
                tries += 1
                local ok = pcall(function() sg:SetCore("ResetButtonCallback", be) end)
                task.wait()
            until ok
            print("SET after", tries)
        "#;
        let run_with = |core_scripts: bool| {
            let mut d = Document::new_place();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
            let pg = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
            let s = d.dom.insert(pg, InstanceBuilder::new("LocalScript").with_property("Source", script.to_string()));
            let rt = Runtime::new().unwrap();
            let mut w = World::new(d, RunMode::Play);
            w.side = Side::Client;
            if core_scripts {
                w.core_scripts.scripts.insert("Probe".into(), std::sync::Arc::from(&b""[..]));
            }
            rt.enter(w);
            rt.bind_globals().unwrap();
            rt.run_script(s);
            for _ in 0..3 {
                rt.step(1.0 / 60.0);
            }
            // The settings CoreScript registers the name and, as its reset
            // button does, fires the callback it was given.
            let f = rt.lua.load(r#"
                game:GetService("StarterGui"):RegisterSetCore("ResetButtonCallback", function(v)
                    if typeof(v) == "Instance" then v:Fire() end
                end)
            "#).into_function().unwrap();
            let th = rt.lua.create_thread(f).unwrap();
            crate::runtime::security::set(&th, crate::runtime::security::CORE);
            th.resume::<()>(()).unwrap();
            for _ in 0..3 {
                rt.step(1.0 / 60.0);
            }
            rt.leave().output
        };
        let out = run_with(true);
        assert!(
            out.iter().any(|(_, s)| s.starts_with("GET false GetCore: ResetButtonCallback has not been registered by the CoreScripts")),
            "{out:?}"
        );
        assert!(
            out.iter().any(|(_, s)| s.starts_with("SETERR false SetCore: ResetButtonCallback has not been registered by the CoreScripts")),
            "{out:?}"
        );
        assert!(out.iter().any(|(_, s)| s.starts_with("SET after") && !s.starts_with("SET after 1")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("RESET fired")), "{out:?}");
        // No CoreScripts: the engine's own answer, at once (nothing fires it).
        let out = run_with(false);
        assert!(out.iter().any(|(_, s)| s.starts_with("GET true")), "{out:?}");
        assert!(out.iter().any(|(_, s)| s.starts_with("SET after 1")), "{out:?}");
    }

    #[test]
    fn get_last_input_type_defaults_to_device_kind() {
        let out = run(|_| {}, r#"
            local uis = game:GetService("UserInputService")
            print("UIT", tostring(uis:GetLastInputType()))
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "UIT"), "Enum.UserInputType.Keyboard", "{out:?}");
    }

    #[test]
    fn collection_service_only_indexes_live_datamodel_members() {
        let out = run(|_| {}, r#"
            local tags = game:GetService("CollectionService")
            local folder = Instance.new("Folder")
            local part = Instance.new("Part", folder)
            assert(#tags:GetTagged("LifecycleProbe") == 0)
            part:AddTag("LifecycleProbe")
            assert(#tags:GetTagged("LifecycleProbe") == 0)
            folder.Parent = workspace
            assert(tags:GetTagged("LifecycleProbe")[1] == part)
            folder.Parent = nil
            assert(#tags:GetTagged("LifecycleProbe") == 0)
            assert(part:HasTag("LifecycleProbe"))
            folder.Parent = workspace
            assert(#tags:GetTagged("LifecycleProbe") == 1)
            folder:Destroy()
            assert(#tags:GetTagged("LifecycleProbe") == 0)
        "#);
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn hsv_extrapolation_and_packed_part_color_match_studio() {
        let out = run(|_| {}, r#"
            local part = Instance.new("Part", workspace)
            local function close(a, b)
                return math.abs(a.R - b.R) < 1e-5
                    and math.abs(a.G - b.G) < 1e-5
                    and math.abs(a.B - b.B) < 1e-5
            end
            assert(close(Color3.fromHSV(1, 1, 1), Color3.new(1, 0, 0)))
            assert(close(Color3.fromHSV(-0.25, 1, 1), Color3.new()))
            local c = Color3.fromHSV(2, 3, 4)
            assert(close(c, Color3.new(4, -8, -80)))
            part.Color = c
            assert(close(part.Color, Color3.fromRGB(252, 8, 80)))
            part.Color = Color3.fromHSV(0.8, 0.6, 0.9)
            assert(close(part.Color, Color3.fromRGB(201, 91, 229)))
            part.Color = Color3.fromHSV(66, 70, 248)
            assert(close(part.Color, Color3.fromRGB(8, 216, 128)))
        "#);
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    }

    #[test]
    fn legacy_collision_groups_warn_once_and_apply_changes() {
        let out = run(|_| {}, r#"
            local physics = game:GetService("PhysicsService")
            local part = Instance.new("Part", workspace)
            local first = physics:CreateCollisionGroup("LegacyFirst")
            local second = physics:CreateCollisionGroup("LegacySecond")
            assert(type(first) == "number" and first == physics:GetCollisionGroupId("LegacyFirst"))
            assert(second == first + 1 and second == physics:GetCollisionGroupId("LegacySecond"))
            assert(physics:RegisterCollisionGroup("Modern") == nil)
            assert(physics:GetCollisionGroupName(first) == "LegacyFirst")
            assert(physics:GetCollisionGroupName(second) == "LegacySecond")
            physics:SetPartCollisionGroup(part, "LegacyFirst")
            physics:SetPartCollisionGroup(part, "LegacySecond")
            assert(physics:IsCollisionGroupRegistered("LegacyFirst"))
            assert(part.CollisionGroup == "LegacySecond")
        "#);
        assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
        for warning in [
            "CreateCollisionGroup is deprecated, please use RegisterCollisionGroup instead.",
            "SetPartCollisionGroup is deprecated, please use BasePart.CollisionGroup instead.",
            "GetCollisionGroupName is deprecated.",
        ] {
            assert_eq!(
                out.iter()
                    .filter(|(level, msg)| *level == Level::Warn && msg.starts_with(warning))
                    .count(),
                1,
                "{out:?}"
            );
        }
    }

    #[test]
    fn get_humanoid_description_populates_clothing_and_accessories() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let sss = d.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("S").with_property(
                "Source",
                r#"
                local Players = game:GetService("Players")
                local desc = Players:GetHumanoidDescriptionFromUserId(42)
                print("DESC", desc.Shirt, desc.Pants, desc.Face, desc.HatAccessory, desc.ShouldersAccessory, desc.BackAccessory)
                local c = desc:Clone()
                print("CLONE", c.Shirt, c.HatAccessory, c.BackAccessory)
                "#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.avatar = Some(crate::avatar::AvatarLook {
            user_id: 42,
            r15: true,
            colors: crate::rig::BodyColors::default(),
            scales: crate::rig::Scales::default(),
            proportion: 0.0,
            body_type: 0.0,
            shirt: None,
            pants: None,
            tshirt: None,
            face: None,
            shirt_id: Some(1001),
            pants_id: Some(1002),
            tshirt_id: None,
            face_id: Some(1003),
            head_id: None,
            body_part_ids: Vec::new(),
            accessory_ids: vec![
                ("Hat".into(), 2001),
                ("Hat".into(), 2002),
                ("ShoulderAccessory".into(), 2003),
                ("BackAccessory".into(), 2004),
            ],
            accessory_meta: Vec::new(),
            accessories: Vec::new(),
            body_parts: Vec::new(),
            head: Vec::new(),
            animations: Vec::new(),
            emotes: Vec::new(),
            spawn_effect: None,
            skipped: Vec::new(),
        });
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "DESC"), "1001 1002 1003 2001,2002 2003 2004", "{out:?}");
        assert_eq!(line(&out, "CLONE"), "1001 2001,2002 2004", "{out:?}");
    }

    #[test]
    fn failed_animation_load_warns_with_sanitized_id() {
        let out = run(|_| {}, r#"
            local m = Instance.new("Model", workspace)
            local h = Instance.new("Humanoid", m)
            local animator = Instance.new("Animator", h)
            local anim = Instance.new("Animation")
            anim.AnimationId = "invalid://missing-clip"
            animator:LoadAnimation(anim)
        "#);
        assert!(
            out.iter().any(|(l, s)| *l == Level::Warn && s.contains("Failed to load animation - sanitized ID: invalid://missing-clip")),
            "{out:?}"
        );
    }

    #[test]
    fn falling_part_velocity_uses_live_motion_over_stored_zero() {
        let mut d = Document::new_place();
        let part = d.dom.insert(
            d.workspace().unwrap(),
            InstanceBuilder::new("Part").with_name("Falling")
                .with_property("Velocity", rbx_types::Vector3::new(0.0, 0.0, 0.0)),
        );
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(sss, InstanceBuilder::new("Script").with_property(
            "Source", "local p = workspace.Falling; print('FALL', p.Velocity.Y, p.AssemblyLinearVelocity.Y)".to_string(),
        ));
        let mut w = World::new(d, RunMode::Play);
        w.velocities.insert(part, Vec3::new(0.0, -113.0, 0.0));
        let rt = Runtime::new().unwrap();
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(script);
        let out = rt.leave().output;
        assert_eq!(line(&out, "FALL").split_whitespace().collect::<Vec<_>>(), ["-113", "-113"], "{out:?}");
    }

    #[test]
    fn part_velocity_includes_angular_lever_arm() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let part = d.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Corner")
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(10.0, 2.0, 0.0),
                    rbx_types::Matrix3::identity(),
                ))),
        );
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("Probe")
                .with_property(
                    "Source",
                    r#"
                    local p = workspace:WaitForChild("Corner")
                    local v, av = p.Velocity, p.AssemblyLinearVelocity
                    print(string.format("VEL %.2f %.2f %.2f | %.2f %.2f %.2f", v.X, v.Y, v.Z, av.X, av.Y, av.Z))
                    "#
                    .to_string(),
                ),
        );
        let doc_id = d.id;
        let mut w = World::new(d, RunMode::Run);
        w.velocities.insert(part, Vec3::new(1.0, 2.0, 3.0));
        let mut stats = rustudio_physics::physics::live::Stats::default();
        // spin = (0, 0, 2) rad/s about COM (0, 2, 0), part at (10, 2, 0) => spin x r = (0, 20, 0)
        stats.spin.insert(part, (Vec3::new(0.0, 0.0, 2.0), Vec3::new(0.0, 2.0, 0.0)));
        rustudio_physics::physics::live::publish(doc_id, stats);
        let rt = Runtime::new().unwrap();
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = rt.leave().output;
        rustudio_physics::physics::live::publish(doc_id, Default::default());
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "VEL"), "1.00 22.00 3.00 | 1.00 2.00 3.00", "{out:?}");
    }

    #[test]
    fn get_player_by_user_id_coerces_numeric_strings() {
        let out = run(
            |d| {
                let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
                d.dom.insert(
                    players,
                    InstanceBuilder::new("Player")
                        .with_name("Alice")
                        .with_property("UserId", 123456789i64),
                );
            },
            r#"
            local Players = game:GetService("Players")
            local p1 = Players:GetPlayerByUserId(123456789)
            local p2 = Players:GetPlayerByUserId("123456789")
            local ok, err = pcall(Players.GetPlayerByUserId, Players, "not-a-number")
            print("RES", p1 and p1.Name, p2 and p2.Name, ok, err)
            "#,
        );
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "RES"), "Alice Alice false Unable to cast string to User", "{out:?}");
    }

    #[test]
    fn collection_service_get_tagged_excludes_non_datamodel() {
        let out = run(
            |_| {},
            r#"
            local CS = game:GetService("CollectionService")
            local p = Instance.new("Part")
            CS:AddTag(p, "Coin")
            local n0 = #CS:GetTagged("Coin")
            p.Parent = workspace
            local n1 = #CS:GetTagged("Coin")
            p.Parent = nil
            local n2 = #CS:GetTagged("Coin")
            p.Parent = workspace
            local n3 = #CS:GetTagged("Coin")
            p:Destroy()
            local n4 = #CS:GetTagged("Coin")
            print("COUNTS", n0, n1, n2, n3, n4)
            "#,
        );
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "COUNTS"), "0 1 0 1 0", "{out:?}");
    }

    #[test]
    fn collection_service_get_all_tags_tracks_add_remove_and_destroy() {
        let out = run(
            |_| {},
            r#"
            local CS = game:GetService("CollectionService")
            local a = Instance.new("Part")
            local b = Instance.new("Part")
            a.Parent = workspace
            b.Parent = workspace
            CS:AddTag(a, "Beta")
            CS:AddTag(a, "Alpha")
            CS:AddTag(b, "Beta")
            local t1 = table.concat(CS:GetAllTags(), ",")
            CS:RemoveTag(a, "Alpha")
            local t2 = table.concat(CS:GetAllTags(), ",")
            a:Destroy()
            local t3 = table.concat(CS:GetAllTags(), ",")
            b:Destroy()
            local t4 = table.concat(CS:GetAllTags(), ",")
            print("TAGS", t1, "|", t2, "|", t3, "|", t4)
            "#,
        );
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "TAGS"), "Alpha,Beta | Beta | Beta |", "{out:?}");
    }

    #[test]
    fn require_module_error_prints_stack_trace() {
        let out = run(
            |d| {
                let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
                d.dom.insert(
                    rs,
                    InstanceBuilder::new("ModuleScript")
                        .with_name("Inner")
                        .with_property("Source", "local x = 1\nerror('boom inner')\nreturn x"),
                );
                d.dom.insert(
                    rs,
                    InstanceBuilder::new("ModuleScript")
                        .with_name("Outer")
                        .with_property("Source", "local i = require(script.Parent.Inner)\nreturn i"),
                );
            },
            r#"
            require(game.ReplicatedStorage.Outer)
            "#,
        );
        let texts: Vec<&str> = out.iter().map(|(_, s)| s.as_str()).collect();
        assert!(
            texts.iter().any(|s| s.contains("Script 'ReplicatedStorage.Inner', Line 2")),
            "missing inner module stack frame: {texts:?}"
        );
        assert!(
            texts.iter().any(|s| s.contains("Script 'ReplicatedStorage.Outer', Line 1")),
            "missing outer module stack frame: {texts:?}"
        );
    }

    #[test]
    fn remote_event_queues_invocations_before_connect_and_flushes_fifo() {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        let reliable = d.dom.insert(
            rs,
            InstanceBuilder::new("RemoteEvent").with_name("Reliable"),
        );
        let unreliable = d.dom.insert(
            rs,
            InstanceBuilder::new("UnreliableRemoteEvent").with_name("Unreliable"),
        );
        let cap_re = d.dom.insert(
            rs,
            InstanceBuilder::new("RemoteEvent").with_name("Capped"),
        );
        let script = d.dom.insert(
            rs,
            InstanceBuilder::new("LocalScript")
                .with_name("Client")
                .with_property(
                    "Source",
                    r#"
                    local RS = game:GetService("ReplicatedStorage")
                    local reliable = RS.Reliable
                    local unreliable = RS.Unreliable
                    local capped = RS.Capped

                    local log = {}
                    reliable.OnClientEvent:Once(function(v)
                        table.insert(log, "once:" .. tostring(v))
                    end)
                    task.spawn(function()
                        local v = reliable.OnClientEvent:Wait()
                        table.insert(log, "wait:" .. tostring(v))
                    end)
                    local c1
                    c1 = reliable.OnClientEvent:Connect(function(v)
                        table.insert(log, "c1:" .. tostring(v))
                        assert(c1 ~= nil, "connection handle should be assigned before callback")
                    end)
                    reliable.OnClientEvent:Connect(function(v)
                        table.insert(log, "c2:" .. tostring(v))
                    end)

                    local uCount = 0
                    unreliable.OnClientEvent:Connect(function()
                        uCount += 1
                    end)

                    local capCount = 0
                    capped.OnClientEvent:Connect(function()
                        capCount += 1
                    end)

                    task.wait(0.05)
                    print("LOG", table.concat(log, ","))
                    print("UNRELIABLE", uCount)
                    print("CAPPED", capCount)
                    "#,
                ),
        );

        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();

        let nomap = |_: Ref| None;
        // Deliver 4 invocations to reliable before any listener connects.
        for n in 1..=4 {
            rt.deliver_event(reliable, "OnClientEvent", None, &[Xfer::Num(n as f64)], &nomap);
        }
        // UnreliableRemoteEvent must drop pre-connect invocations.
        rt.deliver_event(unreliable, "OnClientEvent", None, &[Xfer::Num(99.0)], &nomap);
        // Overflow queue past REMOTE_QUEUE_LIMIT (256) to check cap + single warning.
        for n in 0..(REMOTE_QUEUE_LIMIT + 10) {
            rt.deliver_event(cap_re, "OnClientEvent", None, &[Xfer::Num(n as f64)], &nomap);
        }

        rt.run_script(script);
        rt.dispatch();
        // Now deliver a live 5th invocation; both c1 and c2 should see it.
        rt.deliver_event(reliable, "OnClientEvent", None, &[Xfer::Num(5.0)], &nomap);
        rt.dispatch();
        for _ in 0..10 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(
            line(&out, "LOG"),
            "once:1,wait:2,c1:3,c1:4,c2:5,c1:5",
            "{out:?}"
        );
        assert_eq!(line(&out, "UNRELIABLE"), "0", "{out:?}");
        assert_eq!(line(&out, "CAPPED"), REMOTE_QUEUE_LIMIT.to_string(), "{out:?}");
        let warns: Vec<&str> = out
            .iter()
            .filter(|(l, _)| *l == Level::Warn)
            .map(|(_, s)| s.as_str())
            .collect();
        assert_eq!(warns.len(), 1, "expected exactly one overflow warning: {warns:?}");
        assert!(warns[0].contains("Remote event invocation queue exhausted"), "{warns:?}");
    }

    #[test]
    fn key_code_string_maps_symbols_and_letters() {
        let out = run(|_| {}, r#"
            local UIS = game:GetService("UserInputService")
            local cases = {
                { Enum.KeyCode.Slash, "/" },
                { Enum.KeyCode.BackSlash, "\\" },
                { Enum.KeyCode.Semicolon, ";" },
                { Enum.KeyCode.Quote, "'" },
                { Enum.KeyCode.Comma, "," },
                { Enum.KeyCode.Period, "." },
                { Enum.KeyCode.LeftBracket, "[" },
                { Enum.KeyCode.RightBracket, "]" },
                { Enum.KeyCode.Backquote, "`" },
                { Enum.KeyCode.Tilde, "~" },
                { Enum.KeyCode.Minus, "-" },
                { Enum.KeyCode.Equals, "=" },
                { Enum.KeyCode.A, "A" },
                { Enum.KeyCode.One, "1" },
                { Enum.KeyCode.KeypadPlus, "+" },
                { Enum.KeyCode.Escape, "" },
            }
            for _, c in cases do
                local got = UIS:GetStringForKeyCode(c[1])
                assert(got == c[2], c[1].Name .. " expected '" .. c[2] .. "' got '" .. tostring(got) .. "'")
            end
            print("OK")
        "#);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "OK"), "", "{out:?}");
    }

    #[test]
    fn prop_ref_keeps_unparented_instance_alive() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        d.dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let sss = d.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let s1 = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("S1").with_property(
                "Source",
                r#"
                local btn = Instance.new("TextButton")
                btn.Name = "RefBtn"
                btn.Parent = workspace
                do
                    local sel = Instance.new("ImageLabel")
                    sel.Name = "VRSelector"
                    btn.SelectionImageObject = sel
                end
                "#.to_string(),
            ),
        );
        let s2 = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("S2").with_property(
                "Source",
                r#"
                local btn = workspace:FindFirstChild("RefBtn")
                local kept = btn and btn.SelectionImageObject
                assert(kept ~= nil and kept.Name == "VRSelector", "orphan ref collected")
                print("OK")
                "#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(s1);
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        rt.collect(&|_| false, 1000);
        rt.run_script(s2);
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "OK"), "", "{out:?}");
    }

    #[test]
    fn detached_beam_tree_only_survives_external_references() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(sss, InstanceBuilder::new("Script").with_property("Source", r#"
            local holder = Instance.new("ObjectValue", workspace)
            for _, name in {"Free", "Held"} do
                local part = Instance.new("Part", workspace)
                part.Name = name
                local a = Instance.new("Attachment", part)
                local beam = Instance.new("Beam", part)
                beam.Attachment0 = a
                beam.Attachment1 = Instance.new("Attachment", part)
                if name == "Held" then holder.Value = a end
                part.Parent = nil
            end
        "#.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        rt.collect(&|_| false, 1000);
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        let names: Vec<_> = w.orphans.iter().filter_map(|r| w.d().dom.get_by_ref(*r))
            .map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Held"]);
    }

    /// Unparented instances a script keeps (templates in a table) don't hold
    /// up the collector: each pass, cut at its budget, starts where the last
    /// one stopped, so the unreachable ones behind them are freed in time.
    /// (Every pass started over at the same held instances and never got
    /// past them.)
    #[test]
    fn collector_passes_go_on_past_held_instances() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("S").with_property(
                "Source",
                r#"
                _G.kept = {}
                for i = 1, 50 do
                    local f = Instance.new("Folder")
                    f.Name = "Held"
                    table.insert(_G.kept, f)
                end
                for i = 1, 5 do
                    Instance.new("Folder").Name = "Free"
                end
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        for _ in 0..60 {
            rt.collect(&|_| false, 3);
        }
        // (the 50 held Folders are still watched; the 5 others were freed)
        let names: Vec<String> = {
            let w = rt.world_mut().unwrap();
            let d = w.d();
            w.orphans.iter().filter_map(|r| d.dom.get_by_ref(*r)).map(|i| i.name.clone()).collect()
        };
        assert_eq!(names.len(), 50, "{names:?}");
        assert!(names.iter().all(|n| n == "Held"), "{names:?}");
    }

    /// A destroyed map is freed over several collector passes: each pass
    /// stops at mech::GC_PASS_MS and the next one goes on, until every piece
    /// is gone.
    #[test]
    fn collector_passes_stop_at_their_time_budget_and_go_on() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua
            .load(
                r#"
                for m = 1, 2000 do
                    local model = Instance.new("Model")
                    for p = 1, 25 do
                        Instance.new("Part").Parent = model
                    end
                    model.Parent = workspace
                    model:Destroy()
                end
                "#,
            )
            .exec()
            .unwrap();
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        let cut = |rt: &Runtime| rt.world_mut().unwrap().gc_cut;
        let started = Instant::now();
        let first = rt.collect(&|_| false, mech::GC_BUDGET).len();
        let first_ms = started.elapsed().as_secs_f64() * 1000.0;
        // 2000 models of 25 parts, each model and its parts.
        let total = 2000 * 26;
        assert!(cut(&rt), "a {total}-instance pass ran {first_ms:.1} ms uncut");
        assert!(first < total, "{first} instances freed in one pass");
        let mut freed = first;
        let mut passes = 1;
        while cut(&rt) {
            freed += rt.collect(&|_| false, mech::GC_BUDGET).len();
            passes += 1;
            assert!(passes < 10_000, "the passes never finish");
        }
        assert_eq!(freed, total, "after {passes} passes");
    }

    #[test]
    fn scrolling_frame_canvas_position_clamps_on_write() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let sg = d.dom.insert(root, InstanceBuilder::new("ScreenGui").with_name("G"));
        let sf = d.dom.insert(
            sg,
            InstanceBuilder::new("ScrollingFrame")
                .with_name("S")
                .with_property("Size", Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                    rbx_dom_weak::types::UDim::new(0.0, 200),
                    rbx_dom_weak::types::UDim::new(0.0, 100),
                )))
                .with_property("CanvasSize", Variant::UDim2(rbx_dom_weak::types::UDim2::new(
                    rbx_dom_weak::types::UDim::new(0.0, 0),
                    rbx_dom_weak::types::UDim::new(0.0, 150),
                ))),
        );
        let s = d.dom.insert(
            sg,
            InstanceBuilder::new("LocalScript").with_name("T").with_property(
                "Source",
                r#"
                local sf = game:FindFirstChild("S", true)
                sf.CanvasPosition = Vector2.new(50, 999)
                assert(sf.CanvasPosition == Vector2.new(0, 50), tostring(sf.CanvasPosition))
                sf.CanvasSize = UDim2.fromOffset(0, 60)
                sf.CanvasPosition = Vector2.new(0, 500)
                assert(sf.CanvasPosition == Vector2.new(0, 0), tostring(sf.CanvasPosition))
                print("OK")
                "#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.input.gui_layout.insert(
            sf,
            crate::gui::GuiBox {
                pos: [0.0, 0.0],
                size: [200.0, 100.0],
                rot: 0.0,
                text: None,
                text_fits: false,
                canvas: Some([200.0, 150.0]),
                window: Some([200.0, 100.0]),
                canvas_fit: Some(crate::gui::CanvasFit {
                    basis: [200.0, 100.0],
                    floor: [200.0, 100.0],
                    scale: 1.0,
                }),
            },
        );
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script_as(s, security::CORE);
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "OK"), "", "{out:?}");
    }

    #[test]
    fn stats_item_display_name_and_core_action_identity() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let stats = d.dom.insert(root, InstanceBuilder::new("Stats").with_name("Stats"));
        let perf = d.dom.insert(stats, InstanceBuilder::new("Folder").with_name("PerformanceStats"));
        d.dom.insert(perf, InstanceBuilder::new("StatsItem").with_name("Memory"));
        let s = d.dom.insert(
            root,
            InstanceBuilder::new("LocalScript").with_name("T").with_property(
                "Source",
                r#"
                local Stats = game:GetService("Stats")
                local CAS = game:GetService("ContextActionService")
                local mem = Stats.PerformanceStats.Memory
                assert(mem.DisplayName == "Memory", tostring(mem.DisplayName))
                local got = nil
                CAS:BindAction("CoreTestAction", function(_, st)
                    if st == Enum.UserInputState.Begin then
                        got = Stats:GetBrowserTrackerId()
                    end
                end, false, Enum.KeyCode.Period)
                __rs_input_event("Begin", "Keyboard", "Period", 0, 0, 0, 0, 0, false)
                assert(got == "0", "got=" .. tostring(got))
                print("OK")
                "#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script_as(s, security::CORE);
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "OK"), "", "{out:?}");
    }

    #[test]
    fn fire_and_smoke_defaults_clamps_and_fast_forward() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let s = d.dom.insert(
            ws,
            InstanceBuilder::new("Script").with_name("FireSmokeTest").with_property(
                "Source",
                r#"
                local part = Instance.new("Part")
                part.Parent = workspace

                local fire = Instance.new("Fire")
                assert(fire.Enabled == true, "Fire.Enabled")
                assert(math.abs(fire.Size - 5) < 1e-5, "Fire.Size=" .. tostring(fire.Size))
                assert(math.abs(fire.size - 5) < 1e-5, "Fire.size=" .. tostring(fire.size))
                assert(math.abs(fire.Heat - 9) < 1e-5, "Fire.Heat=" .. tostring(fire.Heat))
                assert(math.abs(fire.TimeScale - 1) < 1e-5, "Fire.TimeScale")
                assert(math.abs(fire.LocalTransparencyModifier - 0) < 1e-5, "Fire.LTM")
                assert(math.abs(fire.Color.R - 236/255) < 1e-3, "Fire.Color.R")
                assert(math.abs(fire.Color.G - 139/255) < 1e-3, "Fire.Color.G")
                assert(math.abs(fire.Color.B - 70/255) < 1e-3, "Fire.Color.B")
                assert(math.abs(fire.SecondaryColor.R - 139/255) < 1e-3, "Fire.SecondaryColor.R")
                assert(math.abs(fire.SecondaryColor.G - 80/255) < 1e-3, "Fire.SecondaryColor.G")
                assert(math.abs(fire.SecondaryColor.B - 55/255) < 1e-3, "Fire.SecondaryColor.B")

                fire.Size = 100
                assert(math.abs(fire.Size - 30) < 1e-5, "Fire.Size max clamp")
                fire.Size = -5
                assert(math.abs(fire.Size - 2) < 1e-5, "Fire.Size min clamp")
                fire.size = 12
                assert(math.abs(fire.Size - 12) < 1e-5, "Fire.size alias write")
                fire.Heat = 99
                assert(math.abs(fire.Heat - 25) < 1e-5, "Fire.Heat max clamp")
                fire.Heat = -99
                assert(math.abs(fire.Heat - -25) < 1e-5, "Fire.Heat min clamp")
                fire.LocalTransparencyModifier = 1.5
                assert(math.abs(fire.LocalTransparencyModifier - 1) < 1e-5, "Fire.LTM clamp")
                fire.Parent = part
                local ok_ff, err_ff = pcall(function() fire:FastForward(30) end)
                assert(not ok_ff and string.find(tostring(err_ff), "lacking capability RobloxScript", 1, true),
                    "expected RobloxScript capability check, got: " .. tostring(err_ff))

                local smoke = Instance.new("Smoke")
                assert(smoke.Enabled == true, "Smoke.Enabled")
                assert(math.abs(smoke.Size - 1) < 1e-5, "Smoke.Size=" .. tostring(smoke.Size))
                assert(math.abs(smoke.Opacity - 0.5) < 1e-5, "Smoke.Opacity=" .. tostring(smoke.Opacity))
                assert(math.abs(smoke.RiseVelocity - 1) < 1e-5, "Smoke.RiseVelocity=" .. tostring(smoke.RiseVelocity))
                assert(math.abs(smoke.TimeScale - 1) < 1e-5, "Smoke.TimeScale")
                assert(math.abs(smoke.LocalTransparencyModifier - 0) < 1e-5, "Smoke.LTM")
                assert(smoke.Color == Color3.new(1, 1, 1), "Smoke.Color")

                smoke.Size = 0
                assert(math.abs(smoke.Size - 0.1) < 1e-5, "Smoke.Size min clamp")
                smoke.Size = 999
                assert(math.abs(smoke.Size - 100) < 1e-5, "Smoke.Size max clamp")
                smoke.Opacity = -2
                assert(math.abs(smoke.Opacity - 0) < 1e-5, "Smoke.Opacity min clamp")
                smoke.Opacity = 3
                assert(math.abs(smoke.Opacity - 1) < 1e-5, "Smoke.Opacity max clamp")
                smoke.RiseVelocity = -40
                assert(math.abs(smoke.RiseVelocity - -25) < 1e-5, "Smoke.RiseVelocity min clamp")
                smoke.RiseVelocity = 40
                assert(math.abs(smoke.RiseVelocity - 25) < 1e-5, "Smoke.RiseVelocity max clamp")
                smoke.Parent = part

                print("OK")
                "#.to_string(),
            ),
        );
        let core_s = d.dom.insert(
            ws,
            InstanceBuilder::new("LocalScript").with_name("FireSmokeCoreFF").with_property(
                "Source",
                r#"
                local part = Instance.new("Part")
                part.Parent = workspace
                local fire = Instance.new("Fire")
                fire.Parent = part
                fire:FastForward(30)
                local smoke = Instance.new("Smoke")
                smoke.Parent = part
                smoke:FastForward(60)
                local sp = Instance.new("Sparkles")
                sp.Parent = part
                sp:FastForward(15)
                local pe = Instance.new("ParticleEmitter")
                pe.Parent = part
                pe:FastForward(15)
                print("CORE_OK")
                "#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.run_script_as(core_s, security::CORE);
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "OK"), "", "{out:?}");
        assert_eq!(line(&out, "CORE_OK"), "", "{out:?}");
    }

    /// Two scripts inside one model both register respawn handlers through a
    /// shared ModuleScript (the Godelz RPG BanditRegistration + BanditAI
    /// pattern). When the first resumed handler destroys the model, the second
    /// script's due `wait()` thread is cancelled instead of spawning a second
    /// copy, while a top-level background loop in a required ModuleScript
    /// survives the destruction of the script that first required it.
    #[test]
    fn destroyed_script_cancels_module_connected_callbacks_and_preserves_module_top_level() {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript").with_name("BgMod").with_property(
                "Source",
                r#"
                local M = { ticks = 0 }
                local co = coroutine.create(function()
                    while true do
                        M.ticks += 1
                        wait(0.05)
                    end
                end)
                coroutine.resume(co)
                return M
                "#
                .to_string(),
            ),
        );
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript").with_name("Handler").with_property(
                "Source",
                r#"
                local RunService = game:GetService("RunService")
                local Handler = { entries = {}, respawns = 0, leaks = 0 }
                function Handler.watch(model)
                    local hum = model:FindFirstChildOfClass("Humanoid")
                    hum.Died:Connect(function()
                        wait(0.1)
                        for _, e in ipairs(Handler.entries) do
                            if e.original == model then
                                if model.Parent == workspace then
                                    model:Destroy()
                                end
                                local clone = e.template:Clone()
                                clone.Parent = workspace
                                Handler.respawns += 1
                                Handler.watch(clone)
                                e.original = clone
                                break
                            end
                        end
                    end)
                end
                function Handler.register(model)
                    local tpl = model:Clone()
                    for _, s in ipairs(tpl:GetChildren()) do
                        if s:IsA("Script") then s:Destroy() end
                    end
                    table.insert(Handler.entries, { original = model, template = tpl })
                    Handler.watch(model)
                end
                function Handler.startLeak(model)
                    RunService.Heartbeat:Connect(function()
                        Handler.leaks += 1
                    end)
                end
                return Handler
                "#
                .to_string(),
            ),
        );
        let bandit = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Bandit"));
        d.dom.insert(bandit, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        let reg = d.dom.insert(
            bandit,
            InstanceBuilder::new("Script").with_name("Reg").with_property(
                "Source",
                r#"
                local _ = require(game.ServerScriptService.BgMod)
                local H = require(game.ServerScriptService.Handler)
                H.register(script.Parent)
                "#
                .to_string(),
            ),
        );
        let ctrl = d.dom.insert(
            bandit,
            InstanceBuilder::new("Script").with_name("Ctrl").with_property(
                "Source",
                r#"
                local H = require(game.ServerScriptService.Handler)
                H.register(script.Parent)
                H.startLeak(script.Parent)
                "#
                .to_string(),
            ),
        );
        let driver = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Driver").with_property(
                "Source",
                r#"
                local Bg = require(game.ServerScriptService.BgMod)
                local H = require(game.ServerScriptService.Handler)
                wait(0.05)
                -- Kill #1
                workspace.Bandit.Humanoid:TakeDamage(999)
                wait(0.25)
                local count1 = 0
                for _, c in ipairs(workspace:GetChildren()) do
                    if c.Name == "Bandit" then count1 += 1 end
                end
                local leaksAfter1 = H.leaks
                local bg1 = Bg.ticks
                wait(0.15)
                local leaksAfterWait = H.leaks
                local bg2 = Bg.ticks
                -- Kill #2 (verifies respawned bandit still respawns once)
                workspace.Bandit.Humanoid:TakeDamage(999)
                wait(0.25)
                local count2 = 0
                for _, c in ipairs(workspace:GetChildren()) do
                    if c.Name == "Bandit" then count2 += 1 end
                end
                print("RES", count1, count2, H.respawns, leaksAfterWait - leaksAfter1, bg2 > bg1)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(reg);
        rt.run_script(ctrl);
        rt.run_script(driver);
        let rs_ref = rt.lua.app_data_ref::<World>().unwrap().d().find_child(
            rt.lua.app_data_ref::<World>().unwrap().d().dom.root_ref(),
            "RunService",
        ).unwrap();
        for _ in 0..80 {
            rt.fire(rs_ref, "Heartbeat", vec![Value::Number(1.0 / 60.0)]);
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "RES"), "1 1 2 0 true", "{out:?}");
    }

    /// Measured in Studio 0.749 (2026-12-05):
    /// - `task.cancel` closes suspended/unstarted coroutines (`status == "dead"`,
    ///   `coroutine.resume` fails) and cancels threads parked in `Event:Wait()`.
    /// - `BindableFunction.OnInvoke` attributes signal connections to the
    ///   registrant script (destroying the caller keeps them; destroying the
    ///   registrant disconnects them).
    /// - Destroying the first script that `require()`d a yielding `ModuleScript`
    ///   cancels that script while letting the module finish loading for others.
    /// - Destroying the first script that called `RunService:BindToRenderStep`
    ///   unbinds its own step (`aDelta == 0`) without breaking other bound steps
    ///   (`bDelta > 0`), and signals/delays created inside that step earlier
    ///   still run.
    #[test]
    fn studio_parity_task_cancel_on_invoke_yielding_require_and_render_step() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let rs_ref = d.find_child(d.dom.root_ref(), "RunService").unwrap_or_else(|| {
            d.dom.insert(d.dom.root_ref(), InstanceBuilder::new("RunService").with_name("RunService"))
        });

        // Yielding require test
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript")
                .with_name("YieldMod")
                .with_property("Source", "task.wait(0.08)\nreturn 'YIELD_OK'\n".to_string()),
        );
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript")
                .with_name("YieldRes")
                .with_property("Source", "return { first = 'none', second = 'none' }\n".to_string()),
        );
        let first_req = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("FirstReq").with_property(
                "Source",
                "local R = require(game.ServerScriptService.YieldRes)\nR.first = require(game.ServerScriptService.YieldMod)\n".to_string(),
            ),
        );
        let second_req = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("SecondReq").with_property(
                "Source",
                "task.wait(0.02)\nlocal R = require(game.ServerScriptService.YieldRes)\nR.second = require(game.ServerScriptService.YieldMod)\n".to_string(),
            ),
        );

        // BindableFunction.OnInvoke ownership test
        d.dom.insert(sss, InstanceBuilder::new("BindableFunction").with_name("BF1"));
        d.dom.insert(sss, InstanceBuilder::new("BindableFunction").with_name("BF2"));
        d.dom.insert(sss, InstanceBuilder::new("BindableEvent").with_name("BFEv"));
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript").with_name("BFMod").with_property(
                "Source",
                "local M = { h1 = 0, h2 = 0 }\nfunction M.k1(e) e.Event:Connect(function() M.h1 += 1 end) end\nfunction M.k2(e) e.Event:Connect(function() M.h2 += 1 end) end\nreturn M\n".to_string(),
            ),
        );
        let reg1 = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Reg1").with_property(
                "Source",
                "local M = require(game.ServerScriptService.BFMod)\ngame.ServerScriptService.BF1.OnInvoke = function(e) M.k1(e) return 'ok' end\n".to_string(),
            ),
        );
        let caller1 = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Caller1").with_property(
                "Source",
                "task.wait(0.02)\ngame.ServerScriptService.BF1:Invoke(game.ServerScriptService.BFEv)\n".to_string(),
            ),
        );
        let reg2 = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Reg2").with_property(
                "Source",
                "local M = require(game.ServerScriptService.BFMod)\ngame.ServerScriptService.BF2.OnInvoke = function(e) M.k2(e) return 'ok' end\n".to_string(),
            ),
        );
        let caller2 = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Caller2").with_property(
                "Source",
                "task.wait(0.02)\ngame.ServerScriptService.BF2:Invoke(game.ServerScriptService.BFEv)\n".to_string(),
            ),
        );

        // BindToRenderStep test
        d.dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript").with_name("RSMod").with_property(
                "Source",
                r#"
                local RunService = game:GetService("RunService")
                local M = { a = 0, b = 0, aConn = 0, aDelay = 0, armed = false, be = Instance.new("BindableEvent") }
                function M.bindA()
                    RunService:BindToRenderStep("StepA", 200, function()
                        M.a += 1
                        if not M.armed then
                            M.armed = true
                            M.be.Event:Connect(function() M.aConn += 1 end)
                            task.delay(0.06, function() M.aDelay += 1 end)
                        end
                    end)
                end
                function M.bindB()
                    RunService:BindToRenderStep("StepB", 201, function() M.b += 1 end)
                end
                return M
                "#
                .to_string(),
            ),
        );
        let rs_a = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("RSA")
                .with_property("Source", "require(game.ServerScriptService.RSMod).bindA()\n".to_string()),
        );
        let rs_b = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("RSB")
                .with_property("Source", "require(game.ServerScriptService.RSMod).bindB()\n".to_string()),
        );

        // Driver
        let driver = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Driver").with_property(
                "Source",
                r#"
                local SSS = game.ServerScriptService
                -- task.cancel on Event:Wait() and task.delay()
                local be = Instance.new("BindableEvent")
                local ranWait, ranDelay = false, false
                local thW = task.spawn(function() be.Event:Wait(); ranWait = true end)
                task.cancel(thW)
                local stW = coroutine.status(thW)
                be:Fire()
                local thD = task.delay(0.05, function() ranDelay = true end)
                task.cancel(thD)
                local stD = coroutine.status(thD)
                local resOk = coroutine.resume(thD)

                -- Destroy FirstReq while YieldMod is still waiting
                task.wait(0.04)
                SSS.FirstReq:Destroy()

                -- Destroy Caller1 (keep Reg1) and Reg2 (keep Caller2)
                SSS.Caller1:Destroy()
                SSS.Reg2:Destroy()

                -- Destroy RSA after a few RenderStepped ticks
                local RSM = require(SSS.RSMod)
                local a0, b0 = RSM.a, RSM.b
                SSS.RSA:Destroy()

                task.wait(0.10)
                SSS.BFEv:Fire()
                RSM.be:Fire()
                task.wait(0.04)

                local R = require(SSS.YieldRes)
                local BFM = require(SSS.BFMod)
                print("CANCEL", stW, ranWait, stD, ranDelay, resOk)
                print("INVOKE", BFM.h1, BFM.h2)
                print("YIELD_REQ", R.first, R.second)
                print("RENDER_STEP", a0 > 0, RSM.a - a0, RSM.b - b0 > 0, RSM.aConn, RSM.aDelay)
                "#
                .to_string(),
            ),
        );

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        for s in [first_req, second_req, reg1, caller1, reg2, caller2, rs_a, rs_b, driver] {
            rt.run_script(s);
        }
        for _ in 0..30 {
            rt.fire(rs_ref, "RenderStepped", vec![Value::Number(1.0 / 60.0)]);
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "CANCEL"), "dead false dead false false", "{out:?}");
        assert_eq!(line(&out, "INVOKE"), "1 0", "{out:?}");
        assert_eq!(line(&out, "YIELD_REQ"), "none YIELD_OK", "{out:?}");
        assert_eq!(line(&out, "RENDER_STEP"), "true 0 true 1 1", "{out:?}");
    }

    #[test]
    fn humanoid_died_and_health_changed_do_not_refire_when_already_dead() {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Bandit"));
        let hum = d.dom.insert(
            model,
            InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_property("MaxHealth", 60.0f32)
                .with_property("Health_XML", 60.0f32),
        );
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Test").with_property(
                "Source",
                r#"
                local h = workspace.Bandit.Humanoid
                local died, changed = 0, {}
                h.Died:Connect(function() died += 1 end)
                h.HealthChanged:Connect(function(v) table.insert(changed, v) end)

                -- Same value write does not fire HealthChanged
                h.Health = 60
                -- Non-lethal hit
                h:TakeDamage(25)
                -- Lethal hit
                h:TakeDamage(100)
                -- Extra hits / writes on the dead corpse must not re-fire Died or HealthChanged
                h:TakeDamage(100)
                h:TakeDamage(-25)
                h.Health = 0
                h.Health = -50

                print("HUM", died, #changed, changed[1], changed[2], h.Health)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.dispatch();
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert_eq!(line(&w.output, "HUM"), "1 2 35 0 0", "{:?}", w.output);
        assert_eq!(w.died, vec![hum]);
    }

    #[test]
    fn inspect_player_from_user_id_with_ctx_fires_request_or_falls_back() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let sss = d.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Test").with_property(
                "Source",
                r#"
                local GuiService = game:GetService("GuiService")
                local got_id, got_ctx, got_close = 0, "", 0
                local c1 = GuiService.InspectPlayerFromUserIdWithCtxRequest:Connect(function(uid, ctx)
                    got_id = uid
                    got_ctx = ctx
                end)
                local c2 = GuiService.CloseInspectMenuRequest:Connect(function()
                    got_close += 1
                end)
                GuiService:InspectPlayerFromUserIdWithCtx(12345, "playerList")
                GuiService:CloseInspectMenu()
                task.wait()
                print("REQ", got_id, got_ctx, got_close)
                c1:Disconnect()
                c2:Disconnect()

                -- Without a CoreScript listener, InspectPlayerFromUserIdWithCtx opens the built-in fallback.
                GuiService:InspectPlayerFromUserIdWithCtx(12345, "playerList")
                local open_after = GuiService.MenuIsOpen
                GuiService:CloseInspectMenu()
                local closed_after = GuiService.MenuIsOpen
                print("FALLBACK", open_after, closed_after)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script_as(script, security::CORE);
        for _ in 0..4 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert_eq!(line(&w.output, "REQ"), "12345 playerList 1", "{:?}", w.output);
        assert_eq!(line(&w.output, "FALLBACK"), "true false", "{:?}", w.output);
    }

    #[test]
    fn input_object_inherits_from_instance_and_supports_raw_index() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let sss = d.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Test").with_property(
                "Source",
                r#"
                local __raw_get
                xpcall(function() return game[""] end, function() __raw_get = debug.info(2, "f") end)
                local io = __rs_input_object("Begin", "MouseButton1", "Unknown", 10, 20, 0, 0, 0)
                local changed = 0
                io:GetPropertyChangedSignal("UserInputState"):Connect(function()
                    changed += 1
                end)
                local uit = __raw_get(io, "UserInputType")
                __rs_input_object("End", "MouseButton1", "Unknown", 10, 20, 0, 0, 0)
                task.wait()
                print("IO", typeof(io), io:IsA("Instance"), io:IsA("InputObject"), uit == Enum.UserInputType.MouseButton1, io:IsModifierKeyDown(Enum.ModifierKey.Shift), changed)
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert_eq!(line(&w.output, "IO"), "Instance true true true false 1", "{:?}", w.output);
    }

    #[test]
    fn bone_world_cframe_stays_bind_pose_while_transformed_world_cframe_includes_transform() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let sss = d.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Test").with_property(
                "Source",
                r#"
                local part = Instance.new("Part")
                part.CFrame = CFrame.new(10, 0, 0)
                part.Parent = workspace
                local b1 = Instance.new("Bone")
                b1.CFrame = CFrame.new(0, 2, 0)
                b1.Transform = CFrame.new(0, 5, 0)
                b1.Parent = part
                local b2 = Instance.new("Bone")
                b2.CFrame = CFrame.new(0, 3, 0)
                b2.Transform = CFrame.new(0, 1, 0)
                b2.Parent = b1
                print("BIND", math.round(b2.WorldCFrame.Position.X), math.round(b2.WorldCFrame.Position.Y))
                print("POSED", math.round(b2.TransformedWorldCFrame.Position.X), math.round(b2.TransformedWorldCFrame.Position.Y))
                "#
                .to_string(),
            ),
        );
        let _ = ws;
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.dispatch();
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert_eq!(line(&w.output, "BIND"), "10 5", "{:?}", w.output);
        assert_eq!(line(&w.output, "POSED"), "10 11", "{:?}", w.output);
    }

    #[test]
    fn engine_api_parity() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let _ws = d.dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let sss = d.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Parity").with_property(
                "Source",
                r#"
                -- 1. BindableEvent and BindableFunction deep-copy tables and strip metatables
                local b = Instance.new("BindableEvent")
                local t = setmetatable({{1}}, {__index = {k = 1}})
                local ev_res = ""
                b.Event:Connect(function(x)
                    ev_res = tostring(x == t) .. " " .. tostring(getmetatable(x) ~= nil) .. " " .. tostring(x.k) .. " " .. tostring(x[1] == t[1]) .. " " .. tostring(x[1][1])
                end)
                b:Fire(t)
                print("BE", ev_res)

                local bf = Instance.new("BindableFunction")
                bf.OnInvoke = function(x)
                    return x == t, getmetatable(x) ~= nil, x.k, setmetatable({v = 42}, {__index = {m = 9}})
                end
                local eq, has_mt, k, ret = bf:Invoke(t)
                print("BF", eq, has_mt, k, getmetatable(ret) ~= nil, ret.v, ret.m)

                -- 1b. Bindable cyclic tables error, buffers copy, and Invoke snapshots before waiting
                local cyc = {}
                cyc.self = cyc
                local ok_cf, err_cf = pcall(function() b:Fire(cyc) end)
                local ok_ci, err_ci = pcall(function() bf:Invoke(cyc) end)
                bf.OnInvoke = function() return cyc end
                local ok_cr, err_cr = pcall(function() bf:Invoke() end)
                print("CYC",
                    not ok_cf and tostring(err_cf):find("tables cannot be cyclic", 1, true) ~= nil,
                    not ok_ci and tostring(err_ci):find("tables cannot be cyclic", 1, true) ~= nil,
                    not ok_cr and tostring(err_cr):find("tables cannot be cyclic", 1, true) ~= nil
                )

                local src_buf = buffer.fromstring("abc")
                bf.OnInvoke = function(buf)
                    buffer.writeu8(buf, 0, string.byte("X"))
                    return buf
                end
                local out_buf = bf:Invoke(src_buf)
                buffer.writeu8(out_buf, 1, string.byte("Y"))
                local be_buf_ok = false
                local b2 = Instance.new("BindableEvent")
                b2.Event:Connect(function(buf)
                    buffer.writeu8(buf, 2, string.byte("Z"))
                    be_buf_ok = buffer.tostring(buf) == "abZ"
                end)
                b2:Fire(src_buf)
                print("BUF", buffer.tostring(src_buf), buffer.tostring(out_buf), be_buf_ok)

                local delayed = Instance.new("BindableFunction")
                local payload = { n = 1 }
                task.spawn(function()
                    print("SNAP", delayed:Invoke(payload))
                end)
                payload.n = 99
                delayed.OnInvoke = function(arg) return arg.n end

                -- 2. Setting Name to same value does not fire Changed
                local p = Instance.new("Part")
                local name_fires = 0
                p:GetPropertyChangedSignal("Name"):Connect(function() name_fires += 1 end)
                p.Name = "Part"
                p.Name = "NewName"
                p.Name = "NewName"
                print("NAME", name_fires)

                -- 3. Vector3.zero.Unit is NaN
                local u = Vector3.zero.Unit
                print("UNIT", u.X ~= u.X, u.Y ~= u.Y, u.Z ~= u.Z)

                -- 4. BasePart.Size clamps to [0.001, 2048]
                p.Size = Vector3.zero
                local lo_ok = math.abs(p.Size.X - 0.001) < 1e-5 and math.abs(p.Size.Y - 0.001) < 1e-5 and math.abs(p.Size.Z - 0.001) < 1e-5
                p.Size = Vector3.new(-5, 5000, 10)
                local hi_ok = math.abs(p.Size.X - 0.001) < 1e-5 and math.abs(p.Size.Y - 2048) < 1e-5 and math.abs(p.Size.Z - 10) < 1e-5
                print("SIZE", lo_ok, hi_ok)

                -- 5. IntValue rounds
                local iv = Instance.new("IntValue")
                iv.Value = 3.7
                local pos_r = iv.Value
                iv.Value = -3.7
                local neg_r = iv.Value
                print("INT", pos_r, neg_r)

                -- 6. RBX attribute requires CoreScript permission
                local ok_rbx, err_rbx = pcall(function() p:SetAttribute("RBXthing", 1) end)
                print("RBX", ok_rbx, tostring(err_rbx):find("Attempt to assign attribute RBXthing. CoreScript permission required", 1, true) ~= nil)

                -- 7. Orientation has no -0
                p.CFrame = CFrame.Angles(0, math.rad(90), 0)
                print("ORI", tostring(p.Orientation))

                -- 8. Error message parity
                local function err_of(f)
                    local ok, e = pcall(f)
                    return ok, tostring(e)
                end
                local o1, e1 = err_of(function() Instance.new() end)
                local o2, e2 = err_of(function() p.Name = "Part" p.Parent = p end)
                local o3, e3 = err_of(function() p.Material = "NotAMaterial" end)
                local o4, e4 = err_of(function() p:SetAttribute("t", {}) end)
                local o5, e5 = err_of(function() p:SetAttribute("a b", 1) end)
                local o6, e6 = err_of(function() NumberRange.new(2, 1) end)
                print("ERRS",
                    not o1 and e1:find("missing argument #1 to 'new' (string expected)", 1, true) ~= nil,
                    not o2 and e2:find("Attempt to set Part as its own parent", 1, true) ~= nil,
                    not o3 and e3:find('Unable to assign property Material. Invalid value "NotAMaterial" for enum Material', 1, true) ~= nil,
                    not o4 and e4:find("Array is not a supported attribute type", 1, true) ~= nil,
                    not o5 and e5:find('Attribute name contains illegal character \' \' ("a b")', 1, true) ~= nil,
                    not o6 and e6:find("NumberRange: invalid range", 1, true) ~= nil
                )
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.dispatch();
        rt.step(1.0 / 60.0);
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert_eq!(line(&w.output, "BE"), "false false nil false 1", "{:?}", w.output);
        assert_eq!(line(&w.output, "BF"), "false false nil false 42 nil", "{:?}", w.output);
        assert_eq!(line(&w.output, "CYC"), "true true true", "{:?}", w.output);
        assert_eq!(line(&w.output, "BUF"), "abc XYc true", "{:?}", w.output);
        assert_eq!(line(&w.output, "SNAP"), "1", "{:?}", w.output);
        assert_eq!(line(&w.output, "NAME"), "1", "{:?}", w.output);
        assert_eq!(line(&w.output, "UNIT"), "true true true", "{:?}", w.output);
        assert_eq!(line(&w.output, "SIZE"), "true true", "{:?}", w.output);
        assert_eq!(line(&w.output, "INT"), "4 -4", "{:?}", w.output);
        assert_eq!(line(&w.output, "RBX"), "false true", "{:?}", w.output);
        assert_eq!(line(&w.output, "ORI"), "0, 90, 0", "{:?}", w.output);
        assert_eq!(line(&w.output, "ERRS"), "true true true true true true", "{:?}", w.output);
    }

    #[test]
    fn bind_to_close_runs_yielding_callbacks() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Closer").with_property(
                "Source",
                "game:BindToClose(function(reason)
                    print('close begins', reason)
                    task.wait(0.25)
                    print('close saved')
                    print('rebind', pcall(game.BindToClose, game, function() end))
                end)"
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        super::begin_close(&rt.lua, "DeveloperShutdown").unwrap();
        assert!(super::close_pending(&rt.lua), "the callback is waiting");
        let mut frames = 0;
        while super::close_pending(&rt.lua) && frames < 120 {
            rt.step(1.0 / 60.0);
            frames += 1;
        }
        assert!(!super::close_pending(&rt.lua), "finished within {frames} frames");
        let out: Vec<String> = rt.leave().output.into_iter().map(|(_, s)| s).collect();
        let has = |p: &str| out.iter().any(|l| l.starts_with(p));
        assert!(has("close begins Enum.CloseReason.DeveloperShutdown"), "{out:?}");
        assert!(has("close saved"), "{out:?}");
        assert!(has("rebind false BindToClose failed because the model is already being closed."), "{out:?}");
    }

    #[test]
    fn bind_to_close_is_server_only() {
        let mut d = Document::new_place();
        let rt = Runtime::new().unwrap();
        let mut w = World::new(std::mem::replace(&mut d, Document::new_place()), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let err = rt.lua.load("game:BindToClose(function() end)").exec().unwrap_err().to_string();
        assert!(err.contains("BindToClose can only be called on the server."), "{err}");
    }
}

#[cfg(test)]
mod error_and_keycode_tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    #[test]
    fn describe_error_preserves_multiline_script_error_and_strips_mlua_traceback() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("MultiErr").with_property(
                "Source",
                r#"error("error while running root():\n\ninner detail\nline 2", 0)"#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.dispatch();
        let w = rt.leave();
        let errs: Vec<&str> = w
            .output
            .iter()
            .filter(|(l, _)| *l == Level::Error)
            .map(|(_, s)| s.as_str())
            .collect();
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("error while running root():"), "{errs:?}");
        assert!(errs[0].contains("inner detail"), "inner error lines must not be truncated: {errs:?}");
        assert!(errs[0].contains("line 2"), "{errs:?}");
        assert!(!errs[0].contains("stack traceback:"), "mlua traceback suffix must stay stripped: {errs:?}");
    }

    #[test]
    fn get_string_for_key_code_supports_format() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("KeyStr").with_property(
                "Source",
                r#"
                local uis = game:GetService("UserInputService")
                local abbr = Enum.KeyCodeStringFormat.Abbreviated
                local def = Enum.KeyCodeStringFormat.Default
                print("KEYS",
                    uis:GetStringForKeyCode(Enum.KeyCode.Q, abbr),
                    uis:GetStringForKeyCode(Enum.KeyCode.LeftControl, abbr),
                    uis:GetStringForKeyCode(Enum.KeyCode.LeftControl, def) == "",
                    uis:GetStringForKeyCode(Enum.KeyCode.Backspace, abbr),
                    uis:GetStringForKeyCode(Enum.KeyCode.Escape, abbr),
                    uis:GetStringForKeyCode(Enum.KeyCode.LeftShift, abbr),
                    uis:GetStringForKeyCode(Enum.KeyCode.Unknown, abbr) == ""
                )
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.dispatch();
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        let got = w
            .output
            .iter()
            .find_map(|(_, s)| s.strip_prefix("KEYS "))
            .and_then(|s| s.split("  —  ").next())
            .unwrap_or("");
        assert_eq!(got, "Q LCtrl true Bksp Esc LShift true", "{:?}", w.output);
    }
}
