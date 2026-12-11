//! Play's character as Studio's Humanoid (checks/humanoid-physics SPEC.md):
//! a dynamic assembly in the physics world (physics_humanoid.rs) pushed by
//! Studio's own controller (rustudio_physics::humanoid), in Studio's frame order
//! (§0.1, gameStep Studio):
//!
//!   PreAnimation → stepHumanoid (`hum_pre`) → the Animator → Stepped →
//!   PreSimulation → the pose (`hum_pose`) → 240 Hz world steps, each
//!   with the controller's force → the body's pose written (`hum_post`) →
//!   PostSimulation → Heartbeat.
//!
//! The client owns its character: its Humanoid's values and its movers
//! count, and the one simulation of it is this one (the server's copy only
//! receives the pose). (Round 26's kinematic capsule, which this replaced, is
//! in the history before the commit that made this the only path.)

use super::*;
use rustudio_physics::humanoid::{Floor, FrameIn, Humanoid, StepIn};
use rustudio_physics::physics::hum_body::HumCtl;

/// Studio 0.747 puts a Scriptable camera's Focus this many studs ahead of its
/// CFrame before each frame's RenderStepped (`scriptable_camera_focus`).
const SCRIPTABLE_FOCUS_AHEAD: f32 = 20.0;

/// Studio 0.747 puts a Scriptable CurrentCamera's Focus 20 studs ahead of its
/// CFrame between a frame's Heartbeat and the next RenderStepped, whatever a
/// script set it to (probe T24X_focus: Focus set 10 ahead at Heartbeat reads 20
/// ahead at the next frame's first render step; CameraRelative turns the root
/// toward it, `hum_face_camera`). Other camera types keep theirs (the camera
/// scripts set it every frame).
pub(super) fn scriptable_camera_focus(cd: &mut Document) {
    let Some(ws) = cd.workspace() else { return };
    let cam = match cd.prop(ws, "CurrentCamera") {
        Some(Variant::Ref(r)) if cd.exists(r) => r,
        _ => match cd.find_child(ws, "Camera") {
            Some(c) => c,
            None => return,
        },
    };
    if rustudio_render::scene::enum_u32(cd.prop(cam, "CameraType")) != Some(6) {
        return;
    }
    let Some(cf) = rustudio_render::scene::xform_of(cd, cam) else { return };
    let f = Xform { pos: cf.pos + cf.rot * Vec3::new(0.0, 0.0, -SCRIPTABLE_FOCUS_AHEAD), rot: cf.rot };
    if let Some(inst) = cd.dom.get_by_ref_mut(cam) {
        inst.properties.insert(ustr("Focus"), Variant::CFrame(f.to_cframe()));
    }
    cd.mark_prop(cam, ustr("Focus"));
}

/// The controller's state between frames (also kept in the physics world's
/// copy while the body exists; the world can be rebuilt under it).
pub(crate) struct HumDyn {
    pub hum: Humanoid,
    pub had_floor: bool,
    pub floor_part: Option<Ref>,
    /// Joint transforms used for this frame's pose.
    pub(super) transforms: HashMap<Ref, Xform>,
    /// A seat this character began to touch and the frames left until the
    /// server's SeatWeld is back on the client (`SEAT_TOUCH_FRAMES`).
    pub seat_wait: Option<(Ref, u8)>,
    /// The seat this character left last (it alone is refused during the
    /// re-sit cooldown).
    pub seat_left: Option<Ref>,
    /// Seated by a SeatWeld made elsewhere (`update_seat`): a Disabled seat
    /// keeps it, as Roblox ejects only when Disabled is set.
    pub seat_by_weld: bool,
    /// The root's CFrame on the server and on the client as the world's step
    /// starts (`hum_roots_seen`): a side that differs at the publish (`hum_post`)
    /// had a script move it while the world stepped.
    roots_seen: Option<(Option<Xform>, Option<Xform>)>,
    /// Where a script put the root while the batch ran (`hum_script_moves`).
    script_root: Option<Xform>,
}

/// Frames from a character part entering a Seat to the Humanoid being
/// Seated: the client's pose goes to the server, the server's touch makes
/// the SeatWeld, the weld comes back. Studio 0.747 Play (local server), a
/// walking character: its leg's box enters a seat in the frame sampled at
/// 0.300 s and it is Seated at 0.350; an arm at 0.267 → 0.317 (3 frames);
/// T12: the hand passes the seat's face at 0.15, Seated at 0.2125–0.2333.
pub(crate) const SEAT_TOUCH_FRAMES: u8 = 3;

impl Default for HumDyn {
    /// A new character is in the air (it spawns above its SpawnLocation).
    fn default() -> Self {
        let hum = Humanoid { state: State::Freefall, bal_p: rustudio_physics::humanoid::BAL_P_FREEFALL, ..Default::default() };
        HumDyn { hum, had_floor: false, floor_part: None, transforms: HashMap::new(), seat_wait: None, seat_left: None, seat_by_weld: false, roots_seen: None, script_root: None }
    }
}

/// What a frame of the character produced for the events Lua sees.
pub(super) struct HumFrameOut {
    pub humanoid: Ref,
    pub touches: Option<rustc_hash::FxHashSet<(Ref, Ref)>>,
    pub state_change: Option<(State, State)>,
    /// The state changes of this rendered frame's earlier simulation
    /// frames, in order (fixed simulation: `absorb_earlier`).
    pub earlier_state_changes: Vec<(State, State)>,
    pub seat_change: Option<SeatChange>,
    pub move_event: Option<(&'static str, f32)>,
    pub running_speed: Option<f32>,
    pub floor_changed: Option<u32>,
    /// A state change: the Humanoid sets its limbs' CanCollide false again.
    pub limbs_off: bool,
    /// This batch advances a local movement or jump request.
    pub active_input: bool,
}

impl Default for HumFrameOut {
    fn default() -> Self {
        HumFrameOut {
            humanoid: Ref::none(),
            touches: None,
            state_change: None,
            earlier_state_changes: Vec::new(),
            seat_change: None,
            move_event: None,
            running_speed: None,
            floor_changed: None,
            limbs_off: false,
            active_input: false,
        }
    }
}

impl HumFrameOut {
    /// Fixed simulation: what an earlier simulation frame of the same
    /// rendered frame produced, kept for the frame's events (the latest
    /// value of each one-off, every state change in order).
    pub fn absorb_earlier(&mut self, earlier: HumFrameOut) {
        let mut states = earlier.earlier_state_changes;
        states.extend(earlier.state_change);
        states.append(&mut self.earlier_state_changes);
        self.earlier_state_changes = states;
        self.seat_change = self.seat_change.take().or(earlier.seat_change);
        self.move_event = self.move_event.or(earlier.move_event);
        self.running_speed = self.running_speed.or(earlier.running_speed);
        self.floor_changed = self.floor_changed.or(earlier.floor_changed);
        if self.touches.is_none() {
            self.touches = earlier.touches;
        }
        self.limbs_off |= earlier.limbs_off;
        self.active_input |= earlier.active_input;
    }
}

/// States whose transition row tests the floor (events 11 / 12 / 13): the
/// floor sensor runs only in them.
fn senses_floor(s: State) -> bool {
    matches!(s, State::Jumping | State::Freefall | State::Landed | State::Running | State::Climbing)
}

/// States whose row has a ladder event (9 / 10): the ladder sensor runs in
/// them.
fn senses_ladder(s: State) -> bool {
    matches!(s, State::Running | State::Freefall | State::Climbing)
}

impl Game {
    /// The Lua side of the frame before the world steps (Studio's order):
    /// PreAnimation, then (after stepHumanoid, `hum_pre`) the Animator,
    /// Stepped and PreSimulation. `phase` 0 = PreAnimation (the client's
    /// RenderStepped / PreRender first), 1 = the Animator + Stepped +
    /// PreSimulation.
    pub(super) fn lua_pre_physics(&mut self, mode: RunMode, dt: f32, phase: u8) {
        let time = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);
        // Fixed simulation: the Animators step per simulation frame, after
        // the BindToAnimation callbacks (play_fixed_sim.rs).
        let fixed = self.play.as_ref().is_some_and(|s| s.fixed.is_some());
        let root = self.doc.dom.root_ref();
        let srs = self.doc.find_child(root, "RunService");
        let d = Value::Number(dt as f64);
        self.with_side(Side::Server, |rt, _, _| {
            let Some(rs) = srs else { return };
            if phase == 0 {
                rt.fire_bare(rs, "PreAnimation", vec![d.clone()]);
            } else {
                if !fixed {
                    rt.queue_frame_hook(rs, "PreAnimation", dt as f64);
                    rt.dispatch();
                }
                rt.fire(rs, "Stepped", vec![Value::Number(time), d.clone()]);
                rt.dispatch();
                rt.fire(rs, "PreSimulation", vec![d.clone()]);
            }
            rt.dispatch();
        });
        if mode != RunMode::Play {
            return;
        }
        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        for idx in 0..client_count {
            self.swap_client(idx);
            if self.play.as_ref().is_some_and(|s| !s.bg_stepped) {
                continue;
            }
            let crs = self.play.as_ref().and_then(|s| s.other_doc.as_ref()).and_then(|cd| {
                let r = cd.dom.root_ref();
                cd.find_child(r, "RunService")
            });
            self.with_side(Side::Client, |rt, _, _| {
                let Some(rs) = crs else { return };
                if phase == 0 {
                    rt.fire_bare(rs, "PreAnimation", vec![d.clone()]);
                } else {
                    if !fixed {
                        rt.queue_frame_hook(rs, "PreAnimation", dt as f64);
                        rt.dispatch();
                    }
                    rt.fire(rs, "Stepped", vec![Value::Number(time), d.clone()]);
                    rt.dispatch();
                    rt.fire(rs, "PreSimulation", vec![d.clone()]);
                }
                rt.dispatch();
            });
        }
    }

    /// The owning client's writes to its character that the world steps take:
    /// AssemblyLinearVelocity / AssemblyAngularVelocity a client script set (Place A's own
    /// jump), and the client's movers on the character (Place A's LinearVelocity and
    /// AlignOrientation) plus what else the player owns. Read in `hum_pre` and again
    /// after Stepped / PreSimulation (play.rs): Studio solves a value a script wrote
    /// there in that frame's world steps (probe T26_presim_echo: PostSimulation reads
    /// the PreSimulation write back the same frame). Read only before PreSimulation,
    /// Place A' Movement (pmove from AssemblyLinearVelocity each PreSimulation into a
    /// planar LinearVelocity) got every value one frame late: each speed showed on two
    /// frames and friction stopped the player at half rate (T26_presim_pmove: below 20
    /// u/s 0.55 s after release where Studio takes 0.27).
    pub(super) fn hum_client_writes(&mut self, model: Ref) {
        // (Server Authority: the server is authoritative; the client's
        // velocity writes and movers on its copy are not simulated.
        // Estimate.)
        if self.server_authority() {
            return;
        }
        let s = self.play.as_mut().expect("playing");
        let model_c = s.map.s2c.get(&model).copied();
        let reqs: Vec<(Ref, Vec3)> = match s.client.as_mut().and_then(|c| c.world.as_mut()) {
            Some(w) => {
                let mine: Vec<(Ref, Vec3)> = w
                    .velocity_requests
                    .iter()
                    .filter(|(r, _)| s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model)))
                    .copied()
                    .collect();
                w.velocity_requests.retain(|(r, _)| !s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model)));
                mine
            }
            None => Vec::new(),
        };
        if let Some((_, v)) = reqs.last() {
            s.physics.set_humanoid_velocity(model, Some(*v), None);
        }
        // … and AssemblyAngularVelocity (T16: a Ragdoll given a spin).
        if let Some(cid) = s.other_doc.as_ref().map(|d| d.id) {
            let spins = rustudio_physics::physics::live::take_spin_sets_of(cid, |r| {
                s.map.c2s.get(&r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model))
            });
            if let Some((_, w)) = spins.last() {
                s.physics.set_humanoid_velocity(model, None, Some(*w));
            }
        }
        // Movers on assemblies owned by THIS player and on THIS player's character
        // (both client-created and client-edited replicated movers like
        // VectorForce on HumanoidRootPart). Client-owned: a server script's
        // SetNetworkOwner(player), the seat it sits in, and every part a
        // networked server gave this client (NetworkOwnerV3: a seated
        // driver's whole car, whose motors and servos it steps from its own
        // values). Callers clear movers once per frame
        // (`clear_client_movers`) when stepping multiple clients.
        if let (Some(cd), Some(mc)) = (s.other_doc.as_ref(), model_c) {
            let mut owned = rustudio_engine::runtime::domains::world::part::player_owned_roots_of(self.doc.id, s.player);
            owned.extend(s.character.as_ref().and_then(|c| c.seat));
            owned.extend(s.physics.owned().iter().copied());
            s.physics.add_owned_movers(cd, &s.map.s2c, &s.map.c2s, &owned);
            s.physics.owned_joint_edits(&self.doc, cd, &s.map.s2c, &s.map.c2s);
            s.physics.set_client_movers(cd, &s.map.c2s, mc);
        }
    }

    /// RotationType CameraRelative (shift lock, first person): the root
    /// faces the camera's way, at once. Measured in Studio 0.747
    /// (checks/humanoid-physics/feel/traces/studio-yaw.log, studio-yaw2.log;
    /// probes T24X_*): once a frame, after RenderStepped and before PreAnimation,
    /// the root's yaw is set to the heading from Camera.CFrame's position to
    /// Camera.Focus as they are when RenderStepped has ended (a camera script that
    /// sets both, as the PlayerModule does, gets its look; a Scriptable camera's
    /// Focus is the engine's, 20 studs ahead of the CFrame the frame began with,
    /// `scriptable_camera_focus`: T24X_far / _at / _stand / _walk / _strafe lag
    /// 1.0 / 1.0 / 0.5 / 0.492 / 0.232 of the frame's camera turn, T24X_focus 0);
    /// its tilt and angular velocity are left alone; with AutoRotate off or Sit
    /// on it isn't turned; it is in Running, Freefall, PlatformStanding, Physics,
    /// with an anchored root and in first person alike. No servo is involved:
    /// the turn is a pose write. It comes before the frame is drawn, so the drawn
    /// character faces the drawn camera's way (done at the start of the next
    /// frame, every drawn frame showed the root one frame of camera turn behind,
    /// plus whatever the world steps turned it by, e.g. Freefall's air yaw toward
    /// a strafe: 0.13 rad a 60 Hz frame, probe T24_shiftlock_strafe_*).
    /// RUSTUDIO_SOLVER=studio: called right after the client's RenderStepped /
    /// PreRender (play.rs), with the Focus heading; the rapier path keeps the old
    /// call at the start of the next frame with the view camera's look.
    pub(super) fn hum_face_camera(&mut self) {
        // (Server Authority: Roblox's PlayerModule turns the rendered root
        // itself, `applyRenderedRotation`, and the server's root from the
        // ControlState's LookDirection.)
        if self.server_authority() {
            return;
        }
        let Some((humanoid, model, swim_active)) = self.play.as_ref().and_then(|s| {
            let c = s.character.as_ref()?;
            let swim_active = c.state == State::Swimming
                && c.dynamic.hum.v_swim.length_squared() >= rustudio_physics::humanoid::SWIM_ORIENT_MIN_SQ;
            (s.camera_relative && !c.dead && c.seat.is_none()).then_some((c.humanoid, c.model, swim_active))
        }) else {
            return;
        };
        if swim_active {
            return;
        }
        let (_, auto_rotate) = self.client_move_request(humanoid);
        let sit = matches!(self.doc.prop(humanoid, "Sit"), Some(Variant::Bool(true)))
            || matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        if !auto_rotate || sit {
            return;
        }
        if matches!(self.owned_humanoid_prop(humanoid, "EvaluateStateMachine"), Some(Variant::Bool(false))) {
            return;
        }
        // (rapier path: the view camera's look, as before)
        let look = if rustudio_physics::solver::kind() != rustudio_physics::solver::SolverKind::Rapier {
            self.client_camera_heading().unwrap_or_else(|| self.cam.forward())
        } else {
            self.cam.forward()
        };
        if look.x.abs() + look.z.abs() < 1e-4 {
            return;
        }
        let cam_yaw = rustudio_physics::humanoid::yaw_of_look(look);
        let Some(s) = self.play.as_mut() else { return };
        let Some((root_xf, _, _)) = s.physics.humanoid_root_shown(model) else { return };
        // Replication and the client render callbacks run after the body's
        // last step. Turn the newest script pose, using the same precedence
        // as the next physics step.
        let script_root = Self::hum_written_root(&self.doc, s);
        let root_xf = script_root.unwrap_or(root_xf);
        if s.character.as_ref().is_some_and(|c| c.state == State::Swimming) && root_xf.rot.y_axis.y < 0.7 {
            return;
        }
        let facing = -root_xf.rot.z_axis;
        if facing.x.abs() + facing.z.abs() < 1e-4 {
            return;
        }
        let delta = rustudio_physics::humanoid::wrap(cam_yaw - rustudio_physics::humanoid::yaw_of_look(facing));
        if delta.abs() < 1e-7 {
            return;
        }
        let xf = Xform { pos: root_xf.pos, rot: Mat3::from_rotation_y(delta) * root_xf.rot };
        if let Some(root) = script_root {
            s.physics.teleport_humanoid(model, &root);
        }
        s.physics.turn_humanoid(model, delta);
        let Some(ch) = s.character.as_mut() else { return };
        ch.last_root = Some(xf);
        ch.yaw = cam_yaw;
        let mut pose = ch.rig.solve(xf, &ch.dynamic.transforms);
        pose.extend(self.tool_pose(&pose));
        let client_tool = self.client_tool_pose(&pose);
        if let Some(s) = self.play.as_mut() {
            s.write_client_pose(&pose);
            s.write_pose_to_other_clients(&pose);
            if let Some(cdoc) = s.other_doc.as_mut() {
                rig::write_pose(cdoc, &client_tool, None);
            }
        }
        rig::write_pose(&mut self.doc, &pose, None);
    }

    /// An R6 rig's leg length for its full hip (the taller of Left Leg and
    /// Right Leg), read where the character is simulated: the owning
    /// client's copy when it has one. Studio's network owner steps its
    /// character with its own DataModel, so legs a LocalScript builds there
    /// count (a server character that is a Torso and a root; the client
    /// adds the limbs): read on the server, there were none, the full hip
    /// came out 2 studs short and the character sank to its torso.
    fn owned_r6_legs(&self, model: Ref) -> f32 {
        let legs = |d: &Document, m: Ref| {
            ["Left Leg", "Right Leg"]
                .iter()
                .filter_map(|n| d.find_named(m, n))
                .filter_map(|r| rustudio_render::scene::vec3_of(d.prop(r, "Size")))
                .map(|s| s.y)
                .fold(0.0f32, f32::max)
        };
        let client = self
            .play
            .as_ref()
            .and_then(|s| s.other_doc.as_ref().zip(s.map.s2c.get(&model).copied()));
        match client {
            Some((cd, cm)) => legs(cd, cm),
            None => legs(&self.doc, model),
        }
    }

    /// The client's CurrentCamera: its CFrame and Focus.
    fn client_camera(&self) -> Option<(Xform, Option<Xform>)> {
        let cd = self.play.as_ref()?.other_doc.as_ref()?;
        let ws = cd.workspace()?;
        let cam = match cd.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(r)) if cd.exists(r) => r,
            _ => cd.find_child(ws, "Camera")?,
        };
        let cf = rustudio_render::scene::xform_of(cd, cam)?;
        let focus = match cd.prop(cam, "Focus") {
            Some(Variant::CFrame(f)) => Some(Xform::from_cframe(&f)),
            _ => None,
        };
        Some((cf, focus))
    }

    /// The heading CameraRelative turns the root to (`hum_face_camera`): from the
    /// client camera's position to its Focus, else its look.
    fn client_camera_heading(&self) -> Option<Vec3> {
        let (cf, focus) = self.client_camera()?;
        let d = focus.map(|f| f.pos - cf.pos).filter(|d| d.x.abs() + d.z.abs() > 1e-4);
        Some(d.unwrap_or(-cf.rot.z_axis))
    }

    /// The root scripts put on either side since the last published pose.
    /// Studio drops owner poses older than a server CFrame write until the
    /// client acknowledges it.
    fn hum_written_root(doc: &Document, s: &PlaySession) -> Option<Xform> {
        let ch = s.character.as_ref()?;
        let last = ch.last_root?;
        let root = ch.rig.root;
        let server = rustudio_render::scene::xform_of(doc, root);
        // (Server Authority: a client's write to its copy moves nothing.)
        let client = || {
            if s.authority.server {
                return None;
            }
            rustudio_render::scene::xform_of(s.other_doc.as_ref()?, *s.map.s2c.get(&root)?)
        };
        let changed = |xf: &Xform| {
            (xf.pos - last.pos).length() > 1e-4 || !(xf.rot - last.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
        };
        let next = server.filter(changed).or_else(|| client().filter(changed));
        if let Some(xf) = next {
            if rustudio_physics::physics::hum_debug() {
                eprintln!("HUMDBG teleport from {:?} to {:?} (client {:?} server {:?})",
                    last.pos, xf.pos, client().map(|c| c.pos), server.map(|c| c.pos));
            }
        }
        next
    }

    /// Whether the character's owner has it in its Workspace: its own copy
    /// (the client's, when there is one) is a descendant of its Workspace.
    /// Roblox simulates only Workspace's parts [documented: the Workspace
    /// class reference], so a character a LocalScript moves elsewhere
    /// neither moves nor falls, and its owner sends nothing of it. A game
    /// parks its dead player's character in ReplicatedStorage at the
    /// origin until the next round's respawn brings it back [verified:
    /// its CharacterController and a probe]; stepped
    /// there, it fell below FallenPartsDestroyHeight and died for good, and
    /// every later round was lost at its start.
    pub(super) fn owner_has_character(&self, model: Ref) -> bool {
        let client = self
            .play
            .as_ref()
            .filter(|s| !s.authority.server)
            .and_then(|s| s.other_doc.as_ref().zip(s.map.s2c.get(&model).copied()));
        let (doc, mut at) = client.unwrap_or((&self.doc, model));
        let Some(workspace) = doc.workspace() else { return true };
        while let Some(i) = doc.dom.get_by_ref(at) {
            if at == workspace {
                return true;
            }
            at = i.parent();
        }
        false
    }

    /// Whether the character's root is Anchored, or (`joints`) rigidly joined
    /// to an Anchored part, read where the character is simulated: the owning
    /// client's copy when it has one. Studio 0.747 (a playtest, execute_luau on
    /// both sides): with the server's HumanoidRootPart Anchored and the client
    /// setting its own copy's Anchored = false, a client PivotTo 20 studs up fell
    /// back to the floor on the client while the server's copy stayed anchored.
    /// A game with its own character replication anchors the root on the server
    /// and unanchors it on the client that way; read on the server as well, the
    /// body never moved again. A server anchor reaches the client's copy by
    /// replication, a frame later here: in the frame the server anchors the
    /// root, its own value holds the body (Studio 0.747: a server PivotTo of an
    /// Anchored root stays where it was put, `anchored_root_holds_the_character`).
    fn root_anchored(doc: &Document, s: &PlaySession, root: Ref, joints: bool) -> bool {
        let anchored = |d: &Document, r: Ref| {
            matches!(d.prop(r, "Anchored"), Some(Variant::Bool(true)))
                || (joints && rustudio_engine::runtime::domains::world::part::with_graph(d, |g| g.grounded(d, r)))
        };
        match s.map.s2c.get(&root).copied().zip(s.other_doc.as_ref()).filter(|(c, cd)| cd.exists(*c) && !s.authority.server) {
            Some((c, cd)) => {
                anchored(cd, c) || (s.character.as_ref().is_some_and(|ch| ch.server_anchor_fresh) && anchored(doc, root))
            }
            None => anchored(doc, root),
        }
    }

    /// Parts of the player's character that its client has joined into an
    /// assembly of its own, rooted at an Anchored part only the client has (a
    /// game's first-person view model under the Camera, re-pointing the held
    /// Tool's Motor6D from the character's Torso to its own Torso): the
    /// client's joints place them, outward from that root, and the body's pose
    /// no longer reaches their client copies (`write_client_pose`). The owning
    /// client steps its character with its own DataModel, so its joints decide
    /// its assemblies there (Studio 0.747 playtest, client side: a part under
    /// the Camera, Motor6D'd to a part welded to the character's
    /// HumanoidRootPart, joined the character's assembly, root
    /// HumanoidRootPart; an unanchored part under the Camera is simulated).
    /// Written after the body's pose, the view model's tool stood at the
    /// character's Torso. The server's copies keep the server's joints.
    pub(super) fn pose_client_rejoined(&mut self) {
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let (Some(cd), Some(root_c)) = (s.other_doc.as_mut(), s.map.s2c.get(&ch.rig.root).copied()) else {
            ch.client_rejoined.clear();
            return;
        };
        if self.doc.dom.get_by_ref(ch.model).is_none() || cd.dom.get_by_ref(root_c).is_none() {
            ch.client_rejoined.clear();
            return;
        }
        let parts: Vec<(Ref, Ref)> = self
            .doc
            .dom
            .descendants_of(ch.model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| s.map.s2c.get(&i.referent()).map(|c| (i.referent(), *c)))
            .collect();
        let c2s = &s.map.c2s;
        let cdr: &Document = cd;
        let (rejoined, writes) = rustudio_engine::runtime::domains::world::part::with_graph(cdr, |g| {
            let mut rejoined = HashSet::new();
            let mut writes: Vec<(Ref, Xform)> = Vec::new();
            let mut seen: HashSet<Ref> = HashSet::new();
            let anchored = |r: Ref| matches!(cdr.prop(r, "Anchored"), Some(Variant::Bool(true)));
            let cf = |r: Ref| rustudio_render::scene::xform_of(cdr, r);
            let transform = rbx_dom_weak::ustr("Transform");
            for &(_, cp) in &parts {
                if seen.contains(&cp) {
                    continue;
                }
                let members: HashSet<Ref> = g.assembly(cp).into_iter().collect();
                seen.extend(members.iter().copied());
                if members.contains(&root_c) || !g.grounded(cdr, cp) {
                    continue;
                }
                let anchor = g.root(cdr, cp);
                if c2s.contains_key(&anchor) || !anchored(anchor) {
                    continue;
                }
                let Some(at) = cf(anchor) else { continue };
                rejoined.extend(parts.iter().filter(|(_, c)| members.contains(c)).map(|(sr, _)| *sr));
                // Part1 = Part0 · C0 · Transform · C1⁻¹ (client_joints.rs); a
                // WeldConstraint keeps the offset its parts have.
                let mut placed: HashMap<Ref, Xform> = HashMap::from([(anchor, at)]);
                let mut queue = std::collections::VecDeque::from([anchor]);
                while let Some(p) = queue.pop_front() {
                    let pa = placed[&p];
                    for j in g.joints_of(p) {
                        let Some(ji) = cdr.dom.get_by_ref(j) else { continue };
                        if !rustudio_core::body::is_rigid_joint(&ji.class) || !rustudio_core::body::joint_enabled(cdr, j) {
                            continue;
                        }
                        let Some((a, b)) = rustudio_core::body::joint_parts(cdr, j) else { continue };
                        let other = if a == p { b } else if b == p { a } else { continue };
                        if placed.contains_key(&other) || !members.contains(&other) || anchored(other) {
                            continue;
                        }
                        let framed = (ji.class != "WeldConstraint" && ji.class != "RigidConstraint")
                            .then(|| rustudio_core::body::joint_frames_for(cdr, ji))
                            .flatten();
                        let xf = match framed {
                            Some((p0, _, c0, c1)) => {
                                let t = match ji.properties.get(&transform) {
                                    Some(Variant::CFrame(c)) => Xform::from_cframe(c),
                                    _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                                };
                                let c0t = cf_mul(&c0, &t);
                                if p0 == p {
                                    cf_mul(&cf_mul(&pa, &c0t), &cf_inv(&c1))
                                } else {
                                    cf_mul(&cf_mul(&pa, &c1), &cf_inv(&c0t))
                                }
                            }
                            None => {
                                let (Some(now_p), Some(now_o)) = (cf(p), cf(other)) else { continue };
                                cf_mul(&pa, &cf_mul(&cf_inv(&now_p), &now_o))
                            }
                        };
                        placed.insert(other, xf);
                        queue.push_back(other);
                    }
                }
                placed.remove(&anchor);
                writes.extend(placed);
            }
            (rejoined, writes)
        });
        let key = rbx_dom_weak::ustr("CFrame");
        for (r, xf) in writes {
            let same = rustudio_render::scene::xform_of(cd, r)
                .is_some_and(|o| (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5));
            if same {
                continue;
            }
            if let Some(inst) = cd.dom.get_by_ref_mut(r) {
                inst.properties.insert(key, Variant::CFrame(xf.to_cframe()));
            }
            cd.mark_prop(r, key);
        }
        ch.client_rejoined = rejoined;
    }

    /// stepHumanoid: the body, the sensors, the
    /// timers, the transition table and the state's update.
    pub(super) fn hum_pre(&mut self, dt: f32) -> HumFrameOut {
        let mut out = HumFrameOut::default();
        let Some((humanoid, model, root, rig_type)) = self
            .play
            .as_ref()
            .and_then(|s| s.character.as_ref())
            .map(|c| (c.humanoid, c.model, c.rig.root, c.rig_type))
        else {
            return out;
        };
        // The character can leave the DOM (a replicated delete: a round's
        // reset, a death) before the Player's next Character arrives and
        // replaces it here: nothing of it is stepped meanwhile
        // (descendants_of on the removed model panicked the gameplay thread).
        if [model, root, humanoid].iter().any(|r| self.doc.dom.get_by_ref(*r).is_none()) {
            return out;
        }
        // Its owner moved its own copy out of its Workspace: the body holds
        // where it was and nothing of it is stepped (`owner_has_character`).
        if !self.owner_has_character(model) {
            if let Some(s) = self.play.as_mut() {
                let at = s.character.as_ref().and_then(|c| c.last_root);
                s.physics.anchor_humanoid(model, at);
            }
            return out;
        }
        out.humanoid = humanoid;
        {
            let _scope = rustudio_core::bench::scope("hum_body_refresh");
            self.ensure_hum_body(model, root);
        }
        // A script moved the root (PivotTo, CFrame, either side): the body
        // goes there (Roblox moves the whole assembly).
        {
            let s = self.play.as_mut().expect("playing");
            let script_root = Self::hum_written_root(&self.doc, s);
            // An Anchored root or a root rigidly welded to an Anchored part (e.g.
            // Motor6D to a moving anchored craft) holds the body where its root
            // is; seated characters use seat_humanoid.
            let server_anchored = matches!(self.doc.prop(root, "Anchored"), Some(Variant::Bool(true)));
            if let Some(ch) = s.character.as_mut() {
                ch.server_anchor_fresh = server_anchored && !ch.server_anchored;
                ch.server_anchored = server_anchored;
            }
            let unseated = s.character.as_ref().is_some_and(|c| c.seat.is_none());
            let held = Self::root_anchored(&self.doc, s, root, unseated);
            let ch = s.character.as_mut().expect("character");
            if let Some(xf) = script_root {
                s.physics.teleport_humanoid(model, &xf);
                ch.last_root = Some(xf);
            }
            let at = if held {
                rustudio_render::scene::xform_of(&self.doc, root).or(ch.last_root)
            } else {
                None
            };
            if let Some(xf) = at {
                ch.last_root = Some(xf);
            }
            s.physics.anchor_humanoid(model, at);
        }
        // What the client's PreAnimation / RenderStepped wrote (again after PreSimulation:
        // `hum_client_writes`).
        self.hum_client_writes(model);
        // The client's Humanoid values (it owns the character).
        let speed = self.owned_humanoid_f32(humanoid, "WalkSpeed", mech::WALK_SPEED);
        let use_power = matches!(self.owned_humanoid_prop(humanoid, "UseJumpPower"), Some(Variant::Bool(true)));
        let server_gravity = self.play.as_ref().map(|s| s.physics.gravity).unwrap_or(mech::GRAVITY);
        let client_gravity = self.play.as_ref()
            .filter(|s| !s.authority.server)
            .and_then(|s| s.other_doc.as_ref())
            .and_then(|cd| cd.workspace().and_then(|w| rustudio_render::scene::f32_of(cd.prop(w, "Gravity"))))
            .filter(|g| g.is_finite());
        let gravity = client_gravity.unwrap_or(server_gravity);
        // GetJumpVelocity.
        let jump_velocity = if use_power {
            self.owned_humanoid_f32(humanoid, "JumpPower", mech::JUMP_POWER)
        } else {
            ((2.0 * gravity * self.owned_humanoid_f32(humanoid, "JumpHeight", mech::JUMP_HEIGHT)).max(0.0).sqrt()
                / mech::JUMP_TAKEOFF_FACTOR)
                .clamp(0.0, mech::JUMP_SPEED_MAX)
        };
        let max_slope = self.owned_humanoid_f32(humanoid, "MaxSlopeAngle", mech::MAX_SLOPE_DEG);
        let (move_dir, auto_rotate) = self.client_move_request(humanoid);
        let (target, jump_req, at) = self
            .play
            .as_mut()
            .map(|s| {
                (
                    s.game.move_target,
                    std::mem::take(&mut s.game.jump),
                    s.character.as_ref().and_then(|c| c.last_root).map(|x| x.pos).unwrap_or(Vec3::ZERO),
                )
            })
            .unwrap_or((None, false, Vec3::ZERO));
        // The client's Humanoid Jump goes to the server (JumpReplicate) with
        // each set: this step's request stands for it (`replicate_owner_props`).
        if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
            ch.jump_request = jump_req;
        }
        // MoveDirection (H), else Humanoid:MoveTo's (H).
        let mut dir = move_dir;
        let mut mag = move_dir.length().min(1.0);
        if dir != Vec3::ZERO {
            if let Some(s) = self.play.as_mut() {
                s.game.move_target = None;
            }
        } else if let Some(t) = target {
            let mut to = t - at;
            to.y = 0.0;
            if to.length() < mech::MOVE_TO_REACHED {
                if let Some(s) = self.play.as_mut() {
                    s.game.move_target = None;
                }
                self.with_side(Side::Server, |rt, _, _| rt.fire(humanoid, "MoveToFinished", vec![Value::Boolean(true)]));
                dir = Vec3::ZERO;
                mag = 0.0;
            } else {
                dir = to.normalize();
                mag = 1.0;
            }
        }
        // ChangeState from scripts.
        let (forced_req, states_off) = {
            let s = self.play.as_mut().expect("playing");
            (s.game.forced_state.take(), s.game.states_off.clone())
        };
        // Seats (SeatWeld made / removed by the server library, as before).
        let seated_state = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.state == State::Seated);
        // The SeatPart as the frame starts (the server takes the SeatWeld
        // away 7–23 ms after a jump: measure/seat-jump.md; the jump predicate
        // still sees the seat).
        let had_seat = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.seat.is_some());
        // A jump gets a seated character up only when it could jump: its
        // Jumping state enabled and a jump height above 0. Studio 0.749
        // keeps it seated otherwise (SetStateEnabled(Jumping, false), or
        // JumpHeight 0, then Space or Humanoid.Jump: measured), which is how
        // a game turns Space into a car's handbrake.
        let seat_jump = jump_req && seated_state && !states_off.contains("Jumping") && jump_velocity > 0.0;
        out.seat_change = self.update_seat(humanoid, seat_jump, dt);
        let seat_root = self.seat_root_xform();
        let hold = self.character_hold();
        if out.seat_change.as_ref().is_some_and(|sc| sc.active) {
            if let (Some(xf), Some(ch)) = (seat_root, self.play.as_mut().and_then(|s| s.character.as_mut())) {
                ch.last_root = Some(xf);
            }
        }
        let sit = matches!(self.doc.prop(humanoid, "Sit"), Some(Variant::Bool(true)))
            || matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        let platform = matches!(self.doc.prop(humanoid, "PlatformStand"), Some(Variant::Bool(true)))
            || matches!(self.owned_humanoid_prop(humanoid, "PlatformStand"), Some(Variant::Bool(true)));
        // The owner's Health (a LocalScript setting Health = 0 kills its
        // character, as in Studio's T14 probe).
        let health = self.owned_humanoid_f32(humanoid, "Health", 100.0).min(self.humanoid_f32(humanoid, "Health", 100.0));
        let camera_relative = {
            let s = self.play.as_ref().expect("playing");
            // (Server Authority: the server's PlayerModule turns the root to
            // the ControlState's LookDirection itself.)
            (s.camera_relative && !s.authority.server).then(|| {
                let look = self.cam.forward();
                rustudio_physics::humanoid::yaw_of_look(look)
            })
        };
        // The character collides as its HumanoidRootPart's CollisionGroup.
        {
            let s = self.play.as_mut().expect("playing");
            let from = |d: &Document, r: Ref| match d.prop(r, "CollisionGroup") {
                Some(Variant::String(g)) if !g.is_empty() => Some(g),
                _ => None,
            };
            let g = s
                .map
                .s2c
                .get(&root)
                .filter(|_| !s.authority.server)
                .and_then(|c| s.other_doc.as_ref().and_then(|cd| from(cd, *c)))
                .filter(|g| g != rustudio_core::collision_groups::DEFAULT)
                .or_else(|| from(&self.doc, root))
                .unwrap_or_else(|| rustudio_core::collision_groups::DEFAULT.to_string());
            s.physics.char_group = g;
        }
        let mut own: HashSet<Ref> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        if let Some(s) = self.play.as_ref().filter(|s| !s.authority.server) {
            if let (Some(cd), Some(&cm)) = (s.other_doc.as_ref(), s.map.s2c.get(&model)) {
                for i in cd.dom.descendants_of(cm) {
                    let cr = i.referent();
                    if doc::is_a(&i.class, "BasePart") && !s.map.c2s.contains_key(&cr) {
                        own.insert(cr);
                    }
                }
            }
        }
        // The ladder reach scales with the character Model's scale
        // (Studio: Humanoid = its parent, a Model:), not
        // with the head. Studio 0.747, default R15 (Head.Size.Y 1.182): a
        // part's face is climbed from a root centre up to 1.1994 studs away
        // (1.2 × scale 1), a TrussPart from 1.8001 (the broad query).
        let head_y = rustudio_render::scene::f32_of(self.doc.prop(model, "Scale")).unwrap_or(1.0);
        let anchored = self
            .play
            .as_ref()
            .is_some_and(|s| Self::root_anchored(&self.doc, s, root, !seated_state && !had_seat && seat_root.is_none()));
        let hip_height = self.owned_humanoid_f32(humanoid, "HipHeight", 0.0);
        let legs = if rig_type == RigType::R6 { self.owned_r6_legs(model) } else { 0.0 };
        let eval_sm = self.evaluate_state_machine(humanoid);
        let (root_xf, root_v, root_w, shape) = {
            let s = self.play.as_mut().expect("playing");
            s.physics.sync_gravity(&self.doc);
            let grav_override = client_gravity.filter(|&g| (g - s.physics.gravity).abs() > 1e-4);
            s.physics.set_humanoid_gravity(model, grav_override);
            let ch = s.character.as_mut().expect("character");
            let Some((root_xf, root_v, root_w)) = s.physics.humanoid_root(model) else { return out };
            (root_xf, root_v, root_w, ch.shape)
        };
        let rot = glam::Quat::from_mat3(&root_xf.rot);
        // Update any ControllerPartSensors (Floor / Ladder) attached to the
        // character before BindToSimulation runs so LuaCharacterController /
        // AvatarAbilities sees fresh SensedPart, HitFrame, HitNormal, SensedMaterial.
        self.update_controller_sensors(model, root, root_xf, rot, &shape, head_y, &own);
        if !eval_sm {
            let forced = forced_req.filter(|n| !states_off.contains(n)).and_then(|n| State::from_name(&n));
            let s = self.play.as_mut().expect("playing");
            let ch = s.character.as_mut().expect("character");
            let mut hd = std::mem::take(&mut ch.dynamic);
            let mut change: Option<(State, State)> = None;
            if health <= 0.0 && ch.state != State::Dead {
                change = Some((ch.state, State::Dead));
            } else if let Some(st) = forced {
                if st != ch.state {
                    change = Some((ch.state, st));
                }
            }
            if let Some((_, to)) = change {
                ch.state = to;
                hd.hum.state = to;
                ch.ladder_wait = 0;
                ch.last_speed = -1.0;
                out.limbs_off = true;
            }
            out.state_change = change;
            out.active_input = !anchored && health > 0.0 && (mag > 0.0 || jump_req);
            {
                let sp = match ch.state {
                    State::Running => Some(Vec3::new(root_v.x, 0.0, root_v.z).length()),
                    State::Swimming => Some(root_v.length()),
                    State::Climbing => Some(root_v.y),
                    _ => None,
                };
                if let Some(sp) = sp {
                    let sp = if sp.abs() < 0.5 { 0.0 } else { sp };
                    let last = ch.last_speed;
                    let sign = (last < 0.0 && sp > 0.0) || (last > 0.0 && sp < 0.0);
                    if sp.abs() < last.abs() * 0.95 || last.abs() * 1.05 < sp.abs() || sign {
                        ch.last_speed = sp;
                        if ch.state == State::Running {
                            out.running_speed = Some(sp);
                        } else {
                            out.move_event = Some((ch.state.enum_name(), sp));
                        }
                    }
                }
            }
            let state_after = ch.state;
            s.physics.seat_humanoid(model, ch.seat.zip(seat_root));
            let died = matches!(change, Some((_, State::Dead)));
            ch.dynamic = hd;
            if died {
                let set = self
                    .with_side(Side::Server, |rt, _, _| {
                        rt.apply_prop(humanoid, "Health", Variant::Float32(0.0));
                        rt.dispatch();
                    })
                    .is_some();
                if !set {
                    if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                        inst.properties.insert(ustr("Health"), Variant::Float32(0.0));
                    }
                    self.doc.mark_prop(humanoid, ustr("Health"));
                }
                self.record(RepOp::Prop(humanoid, "Health".into()));
                self.kill_character();
                return out;
            }
            if let Some(s) = self.play.as_mut() {
                // Classic Humanoid forces are off; `physics::Physics::controllers`
                // steps any `ControllerManager` on this character at 240 Hz.
                s.physics.set_humanoid_ctl(model, None);
                let air_parts: Vec<Ref> = [self.doc.find_named(model, "Head"), Some(root)].into_iter().flatten().collect();
                s.physics.humanoid_air_friction(model, &air_parts, false);
            }
            if out.limbs_off {
                self.hum_state_collide(model, state_after);
            }
            self.hum_sync_collide(model);
            return out;
        }
        let s = self.play.as_mut().expect("playing");
        let doc = &self.doc;
        let ch = s.character.as_mut().expect("character");
        let mut hd = std::mem::take(&mut ch.dynamic);
        if let Some(c) = s.physics.humanoid_ctl(model) {
            hd.hum = c.hum.clone();
        }
        // Sensors (Studio, per frame): the floor rays, the ladder.
        let state = hd.hum.state;
        let sensors = rustudio_core::bench::scope("hum_sensors");
        let floor: Option<(Floor, Option<Ref>)> = if senses_floor(state) {
            s.physics.humanoid_floor(doc, model, root_xf.pos, rot, &shape, hd.had_floor, &own)
        } else {
            None
        };
        hd.had_floor = floor.is_some();
        hd.floor_part = floor.and_then(|f| f.1);
        if rustudio_physics::physics::hum_debug() {
            eprintln!("HUMFRAME root={:.4},{:.4},{:.4} floor={:?}", root_xf.pos.x, root_xf.pos.y, root_xf.pos.z, floor.map(|f| (f.0.y, f.0.normal, f.0.point)));
        }
        let facing = -root_xf.rot.z_axis;
        let facing = Vec3::new(facing.x, 0.0, facing.z).normalize_or(Vec3::NEG_Z);
        if !senses_ladder(state) {
            ch.ladder_wait = 0;
        } else if ch.ladder_wait > 0 {
            ch.ladder_wait -= 1;
        } else {
            ch.ladder = s.physics.ladder_normal_scaled(
                doc,
                root_xf.pos,
                facing,
                shape.hip + shape.root_size.y * 0.5,
                (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * head_y,
                &own,
            );
            ch.ladder_wait = ladder_interval(state);
            if rustudio_physics::physics::hum_debug() && ch.ladder.is_some() {
                eprintln!("HUMLADDER root={:.3},{:.3},{:.3} facing={:?} height={:.3} reach={:.3} -> {:?}", root_xf.pos.x, root_xf.pos.y, root_xf.pos.z, facing, shape.hip + shape.root_size.y * 0.5, (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * head_y, ch.ladder);
            }
        }
        let ladder = senses_ladder(state) && ch.ladder.is_some() && !states_off.contains("Climbing");
        let (in_water, submerged) = if states_off.contains("Swimming") {
            (false, false)
        } else {
            s.physics.humanoid_water_state(root_xf.pos, root_xf.rot, shape.root_size)
        };
        drop(sensors);
        // The full hip: ½ root.Size.Y, R6's longer leg, HipHeight.
        let full_hip = shape.root_size.y * 0.5 + legs + hip_height;
        let inp = FrameIn {
            dt,
            move_dir: dir,
            move_mag: mag,
            walk_speed: speed,
            auto_rotate,
            camera_relative,
            jump: jump_req,
            jump_velocity,
            sit,
            has_seat: had_seat || seat_root.is_some(),
            platform_stand: platform,
            dead: health <= 0.0,
            anchored,
            floor: floor.map(|f| f.0),
            full_hip,
            cos_max_slope: max_slope.to_radians().cos(),
            ladder,
            in_water,
            submerged,
            scale: head_y,
            root_rot: root_xf.rot,
            root_pos: root_xf.pos,
            root_v,
            root_w,
            torso_up: Some(root_xf.rot.y_axis),
        };
        out.active_input = !anchored && health > 0.0 && (mag > 0.0 || jump_req);
        let controller = rustudio_core::bench::scope("hum_controller");
        // A forced state (ChangeState) replaces this frame's transition.
        // Dead too: Roblox queues any state for the state machine, whose
        // next step enters it, and entering Dead is where the owner resets
        // the character [verified: matches Roblox]. A game's reset button
        // calls ChangeState(Dead).
        let forced = forced_req.filter(|n| !states_off.contains(n)).and_then(|n| State::from_name(&n));
        let change = match forced {
            Some(State::Dead) => Some((hd.hum.state, State::Dead)),
            Some(st) => {
                // ChangeState swaps the state when it is called; the frame's
                // step then runs on the new state (its update, Studio).
                let forced = hd.hum.force_state(st, &inp);
                let o = hd.hum.frame(&inp);
                match (forced, o.changed) {
                    (Some((from, _)), Some((_, to))) => Some((from, to)),
                    (f, c) => f.or(c),
                }
            }
            None => {
                // A state a script disabled (SetStateEnabled false) is never entered.
                let before = hd.hum.clone();
                let o = hd.hum.frame(&inp);
                match o.changed {
                    Some((_, to)) if states_off.contains(to.enum_name()) => {
                        hd.hum = before;
                        hd.hum.timer -= dt;
                        hd.hum.air += dt;
                        None
                    }
                    c => c,
                }
            }
        };
        drop(controller);
        out.state_change = change;
        if change.is_some() {
            out.limbs_off = true;
        }
        // The timestep arbiter answers for the state this
        // frame ends up in and for this frame's targets (H..0x3c0,
        // written by Studio before the state step). Measured in Studio:
        // the frame PlatformStand begins falls 10·g·h² in 4 ticks (a level-2
        // pair: 12·g·h²), a take-off frame's ticks are single ones, and a
        // 180° turn (target 8π > 17 rad/s) is at level 1 from its first tick
        // (probe T3_turn180_cap10: yaw −1.5283 after 16 ticks; level 2 for
        // that frame gives −1.5675).
        let level = match s.physics.humanoid_body(model) {
            Some(b) => hd.hum.level(
                &b,
                s.physics.floor_static(hd.floor_part),
                s.physics.humanoid_touching_moving(model),
                camera_relative.is_some() && auto_rotate,
            ),
            None => 1,
        };
        if let Some((_, to)) = change {
            ch.state = to;
            ch.ladder_wait = 0;
            // A new state's first speed is always told (Studio fires
            // Running(0) in the frame Landed → Running: feel/traces/studio.log).
            ch.last_speed = -1.0;
        }
        // Humanoid.Running / Swimming / Climbing (Studio, called once a
        // frame from the Humanoid's step Studio after the state step,
        // with the velocity the frame started with): Running (state 8) tells
        // the horizontal speed, Swimming (4) the speed, Climbing (12) the
        // signed vertical velocity. A speed under 0.5 (.rdata Studio) is
        // 0; the signal fires when it left the last told value's ±5 % band
        // (< 0.95 × or > 1.05 ×, .rdata Studio) or changed
        // sign, and that value (H, one for all three) is then the last.
        {
            let sp = match hd.hum.state {
                State::Running => Some(Vec3::new(root_v.x, 0.0, root_v.z).length()),
                State::Swimming => Some(root_v.length()),
                State::Climbing => Some(root_v.y),
                _ => None,
            };
            if let Some(sp) = sp {
                let sp = if sp.abs() < 0.5 { 0.0 } else { sp };
                let last = ch.last_speed;
                let sign = (last < 0.0 && sp > 0.0) || (last > 0.0 && sp < 0.0);
                if sp.abs() < last.abs() * 0.95 || last.abs() * 1.05 < sp.abs() || sign {
                    ch.last_speed = sp;
                    if hd.hum.state == State::Running {
                        out.running_speed = Some(sp);
                    } else {
                        out.move_event = Some((hd.hum.state.enum_name(), sp));
                    }
                }
            }
        }
        let ceiling = hd.hum.state == State::Jumping && {
            let head = doc.find_named(model, "Head").and_then(|h| rustudio_render::scene::vec3_of(doc.prop(h, "Size"))).map(|v| v.y);
            s.physics.jump_ceiling(root_xf.pos, rot, shape.root_size, head, &own)
        };
        let step = StepIn {
            floor: floor.map(|f| f.0),
            full_hip,
            cos_max_slope: inp.cos_max_slope,
            ladder,
            jump_velocity,
            accel_scale: 1.0,
            ceiling,
        };
        let state_after = hd.hum.state;
        let ctl = HumCtl { hum: hd.hum.clone(), step, floor_part: hd.floor_part, hrp: root, last: Default::default(), level };
        s.physics.set_humanoid_ctl(model, Some(ctl));
        // Freefall's contact friction rule: Head and RootPart.
        let air_parts: Vec<Ref> = [doc.find_named(model, "Head"), Some(root)].into_iter().flatten().collect();
        s.physics.humanoid_air_friction(model, &air_parts, state_after == State::Freefall);
        // Sitting is a weld into the seat's assembly; so is a weld to a loose
        // part whose assembly the character joins (`weld_hold`).
        s.physics.seat_humanoid(model, hold);
        let died = matches!(change, Some((_, State::Dead)));
        ch.dynamic = hd;
        if died {
            // Dead (event 0): the server's Health follows and the assembly
            // splits (BreakJointsOnDeath).
            // Set the way a script would on the server, so its HealthChanged and Died
            // fire there too (Studio: the server's Humanoid dies about two frames after
            // the owner's, probe T14srv_parts, lane DEATH).
            let set = self
                .with_side(Side::Server, |rt, _, _| {
                    rt.apply_prop(humanoid, "Health", Variant::Float32(0.0));
                    rt.dispatch();
                })
                .is_some();
            if !set {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                    inst.properties.insert(ustr("Health"), Variant::Float32(0.0));
                }
                self.doc.mark_prop(humanoid, ustr("Health"));
            }
            self.record(RepOp::Prop(humanoid, "Health".into()));
            self.kill_character();
            return out;
        }
        if out.limbs_off {
            self.hum_state_collide(model, state_after);
        }
        self.hum_sync_collide(model);
        out
    }

    /// Whether `Humanoid.EvaluateStateMachine` is enabled (true by default).
    fn evaluate_state_machine(&self, humanoid: Ref) -> bool {
        !matches!(self.owned_humanoid_prop(humanoid, "EvaluateStateMachine"), Some(Variant::Bool(false)))
    }

    /// Updates `ControllerPartSensor` instances attached to the character's
    /// `ControllerManager` (or parented under `HumanoidRootPart`) when their
    /// `UpdateType` is `OnRead` (0). Writes results to both the server document
    /// and the client copy so `BindToSimulation` (`AvatarAbilities`) on both
    /// sides observes live `SensedPart`, `HitFrame`, `HitNormal`, `SensedMaterial`.
    fn update_controller_sensors(
        &mut self,
        model: Ref,
        root: Ref,
        root_xf: Xform,
        rot: glam::Quat,
        shape: &rustudio_physics::physics::HumShape,
        scale: f32,
        own: &HashSet<Ref>,
    ) {
        let mut sensors: Vec<Ref> = Vec::new();
        let cm = self.doc.dom.descendants_of(model).find(|i| i.class == "ControllerManager").map(|i| i.referent());
        let sensor_cls = ustr("ControllerPartSensor");
        if let Some(cm) = cm {
            for prop in ["GroundSensor", "ClimbSensor"] {
                if let Some(Variant::Ref(r)) = self.doc.prop(cm, prop) {
                    if self.doc.class_of(r) == Some(sensor_cls) && !sensors.contains(&r) {
                        sensors.push(r);
                    }
                }
            }
        }
        if let Some(root_inst) = self.doc.dom.get_by_ref(root) {
            for &child in root_inst.children() {
                if self.doc.class_of(child) == Some(sensor_cls) && !sensors.contains(&child) {
                    sensors.push(child);
                }
            }
        }
        if sensors.is_empty() {
            return;
        }
        let facing = -root_xf.rot.z_axis;
        let facing = Vec3::new(facing.x, 0.0, facing.z).normalize_or(Vec3::NEG_Z);
        let mut results: Vec<(Ref, Ref, rbx_dom_weak::types::CFrame, rbx_dom_weak::types::Vector3, u32)> =
            Vec::with_capacity(sensors.len());
        {
            let Some(s) = self.play.as_ref() else { return };
            for sensor in sensors {
                // Enum.SensorUpdateType.Manual = 1; OnRead = 0 (default).
                if rustudio_render::scene::enum_u32(self.doc.prop(sensor, "UpdateType")) == Some(1) {
                    continue;
                }
                let mode = rustudio_render::scene::enum_u32(self.doc.prop(sensor, "SensorMode")).unwrap_or(0);
                let search_dist = rustudio_render::scene::f32_of(self.doc.prop(sensor, "SearchDistance")).unwrap_or(0.0);
                match mode {
                    // Enum.SensorMode.Floor (0) | ClassicFloor (2)
                    0 | 2 => {
                        let had = matches!(self.doc.prop(sensor, "SensedPart"), Some(Variant::Ref(r)) if r.is_some());
                        let hit = if search_dist > 0.0 {
                            s.physics.find_floor_len(root_xf.pos, rot, shape.root_size, search_dist, had, own)
                        } else {
                            s.physics.find_floor(root_xf.pos, rot, shape, had, own)
                        };
                        if let Some(f) = hit {
                            let part = f.part.unwrap_or_else(Ref::none);
                            let pt = Vec3::new(f.point.x, f.y, f.point.z);
                            let cf = Xform { pos: pt, rot: Mat3::IDENTITY }.to_cframe();
                            let nrm = rbx_dom_weak::types::Vector3::new(f.normal.x, f.normal.y, f.normal.z);
                            let mat = f.part
                                .and_then(|p| rustudio_render::scene::enum_u32(self.doc.prop(p, "Material")))
                                .unwrap_or(256); // Enum.Material.Plastic
                            results.push((sensor, part, cf, nrm, mat));
                        } else {
                            results.push((
                                sensor,
                                Ref::none(),
                                Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe(),
                                rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
                                1792, // Enum.Material.Air
                            ));
                        }
                    }
                    // Enum.SensorMode.Ladder (1) | ClassicLadder (3)
                    1 | 3 => {
                        let reach = if search_dist > 0.0 {
                            search_dist
                        } else {
                            (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * scale
                        };
                        let height = rustudio_render::scene::f32_of(self.doc.prop(sensor, "LadderSearchOffset"))
                            .filter(|v| *v > 0.0)
                            .unwrap_or(shape.hip + shape.root_size.y * 0.5);
                        if let Some((part, pt, nrm_v)) =
                            s.physics.ladder_hit_scaled(&self.doc, root_xf.pos, facing, height, reach, own)
                        {
                            let cf = Xform { pos: pt, rot: Mat3::IDENTITY }.to_cframe();
                            let nrm = rbx_dom_weak::types::Vector3::new(nrm_v.x, nrm_v.y, nrm_v.z);
                            let mat = rustudio_render::scene::enum_u32(self.doc.prop(part, "Material")).unwrap_or(256);
                            results.push((sensor, part, cf, nrm, mat));
                        } else {
                            results.push((
                                sensor,
                                Ref::none(),
                                Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe(),
                                rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
                                1792,
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        let write_sensor = |d: &mut Document,
                            sensor: Ref,
                            part: Ref,
                            cf: rbx_dom_weak::types::CFrame,
                            nrm: rbx_dom_weak::types::Vector3,
                            mat: u32| {
            let k_part = ustr("SensedPart");
            let k_cf = ustr("HitFrame");
            let k_nrm = ustr("HitNormal");
            let k_mat = ustr("SensedMaterial");
            let v_part = Variant::Ref(part);
            let v_cf = Variant::CFrame(cf);
            let v_nrm = Variant::Vector3(nrm);
            let v_mat = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mat));
            let Some(inst) = d.dom.get_by_ref_mut(sensor) else { return };
            let mut changed = [false; 4];
            if inst.properties.get(&k_part) != Some(&v_part) {
                inst.properties.insert(k_part, v_part);
                changed[0] = true;
            }
            if inst.properties.get(&k_cf) != Some(&v_cf) {
                inst.properties.insert(k_cf, v_cf);
                changed[1] = true;
            }
            if inst.properties.get(&k_nrm) != Some(&v_nrm) {
                inst.properties.insert(k_nrm, v_nrm);
                changed[2] = true;
            }
            if inst.properties.get(&k_mat) != Some(&v_mat) {
                inst.properties.insert(k_mat, v_mat);
                changed[3] = true;
            }
            if changed[0] { d.mark_prop(sensor, k_part); }
            if changed[1] { d.mark_prop(sensor, k_cf); }
            if changed[2] { d.mark_prop(sensor, k_nrm); }
            if changed[3] { d.mark_prop(sensor, k_mat); }
        };
        for (sensor, part, cf, nrm, mat) in results {
            write_sensor(&mut self.doc, sensor, part, cf, nrm, mat);
            if let Some(s) = self.play.as_mut() {
                if let (Some(cs), Some(cd)) = (s.map.s2c.get(&sensor).copied(), s.other_doc.as_mut()) {
                    let cpart = if part.is_some() {
                        s.map.s2c.get(&part).copied().unwrap_or_else(Ref::none)
                    } else {
                        Ref::none()
                    };
                    write_sensor(cd, cs, cpart, cf, nrm, mat);
                }
            }
        }
    }

    /// Applies `ControllerManager` + `ActiveController` (`GroundController`,
    /// `AirController`, `ClimbController`, `SwimController`) to the character's
    /// physics body when `Humanoid.EvaluateStateMachine == false`. Called in
    /// `hum_pre` and again right after `BindToSimulation` in fixed simulation.
    pub(super) fn hum_apply_controller_manager(&mut self, dt: f32) {
        let Some((humanoid, model, root)) = self
            .play
            .as_ref()
            .and_then(|s| s.character.as_ref())
            .map(|c| (c.humanoid, c.model, c.rig.root))
        else {
            return;
        };
        if [model, root, humanoid].iter().any(|r| self.doc.dom.get_by_ref(*r).is_none()) {
            return;
        }
        if !self.owner_has_character(model) || self.evaluate_state_machine(humanoid) {
            return;
        }
        let server_auth = self.server_authority();
        let seated = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.seat.is_some());
        let anchored = self
            .play
            .as_ref()
            .is_some_and(|s| Self::root_anchored(&self.doc, s, root, !seated));
        if anchored || seated {
            if let Some(s) = self.play.as_mut() {
                s.physics.set_humanoid_ctl(model, None);
            }
            return;
        }
        // Resolve the authoritative ControllerManager (server doc in Server
        // Authority, else owning client doc falling back to server doc).
        struct CmSnap {
            ctrl_class: String,
            base_move: f32,
            base_turn: f32,
            moving_dir: Vec3,
            facing_dir: Vec3,
            move_factor: f32,
            turn_factor: f32,
            ground_offset: f32,
            ground_search_dist: f32,
            air_impulse: Vec3,
            ctrl_ref_server: Option<Ref>,
            ctrl_ref_client: Option<Ref>,
        }
        let read_cm = |d: &Document, m: Ref, hip_fallback: f32| -> Option<(CmSnap, Ref)> {
            let cm = d.dom.descendants_of(m).find(|i| i.class == "ControllerManager")?.referent();
            let root_part = match d.prop(cm, "RootPart") {
                Some(Variant::Ref(r)) if r.is_some() && d.exists(r) => r,
                _ => return None,
            };
            if !d.is_ancestor(m, root_part) && root_part != m {
                return None;
            }
            let ctrl = match d.prop(cm, "ActiveController") {
                Some(Variant::Ref(r)) if r.is_some() && d.exists(r) => r,
                _ => return None,
            };
            let ctrl_class = d.class_of(ctrl)?.to_string();
            let base_move = rustudio_render::scene::f32_of(d.prop(cm, "BaseMoveSpeed")).unwrap_or(mech::WALK_SPEED);
            let base_turn = rustudio_render::scene::f32_of(d.prop(cm, "BaseTurnSpeed")).unwrap_or(8.0);
            let moving_dir = rustudio_render::scene::vec3_of(d.prop(cm, "MovingDirection")).unwrap_or(Vec3::ZERO);
            let facing_dir = rustudio_render::scene::vec3_of(d.prop(cm, "FacingDirection")).unwrap_or(Vec3::ZERO);
            let move_factor = rustudio_render::scene::f32_of(d.prop(ctrl, "MoveSpeedFactor")).unwrap_or(1.0);
            let turn_factor = rustudio_render::scene::f32_of(d.prop(ctrl, "TurnSpeedFactor")).unwrap_or(1.0);
            let ground_offset = rustudio_render::scene::f32_of(d.prop(ctrl, "GroundOffset")).unwrap_or(hip_fallback);
            let ground_search_dist = match d.prop(cm, "GroundSensor") {
                Some(Variant::Ref(sr)) if sr.is_some() => {
                    rustudio_render::scene::f32_of(d.prop(sr, "SearchDistance")).unwrap_or(0.0)
                }
                _ => 0.0,
            };
            let air_impulse = if ctrl_class == "AirController" {
                rustudio_render::scene::vec3_of(d.prop(ctrl, "LinearImpulse")).unwrap_or(Vec3::ZERO)
            } else {
                Vec3::ZERO
            };
            Some((
                CmSnap {
                    ctrl_class,
                    base_move,
                    base_turn,
                    moving_dir,
                    facing_dir,
                    move_factor,
                    turn_factor,
                    ground_offset,
                    ground_search_dist,
                    air_impulse,
                    ctrl_ref_server: None,
                    ctrl_ref_client: None,
                },
                ctrl,
            ))
        };
        let hip_height = self.owned_humanoid_f32(humanoid, "HipHeight", 0.0);
        let max_slope = self.owned_humanoid_f32(humanoid, "MaxSlopeAngle", mech::MAX_SLOPE_DEG);
        let scale = rustudio_render::scene::f32_of(self.doc.prop(model, "Scale")).unwrap_or(1.0);
        let cm_snap = if !server_auth {
            let client_cm = self.play.as_ref().and_then(|s| {
                let cd = s.other_doc.as_ref()?;
                let cm_model = *s.map.s2c.get(&model)?;
                let (mut snap, ctrl_c) = read_cm(cd, cm_model, hip_height)?;
                snap.ctrl_ref_client = Some(ctrl_c);
                snap.ctrl_ref_server = s.map.c2s.get(&ctrl_c).copied();
                Some(snap)
            });
            client_cm.or_else(|| {
                let (mut snap, ctrl_s) = read_cm(&self.doc, model, hip_height)?;
                snap.ctrl_ref_server = Some(ctrl_s);
                Some(snap)
            })
        } else {
            read_cm(&self.doc, model, hip_height).map(|(mut snap, ctrl_s)| {
                snap.ctrl_ref_server = Some(ctrl_s);
                snap
            })
        };
        let Some(snap) = cm_snap else {
            if let Some(s) = self.play.as_mut() {
                s.physics.set_humanoid_ctl(model, None);
            }
            return;
        };
        let own: HashSet<Ref> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        let air_parts: Vec<Ref> = [self.doc.find_named(model, "Head"), Some(root)].into_iter().flatten().collect();
        let zero_v3 = Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0));
        if snap.air_impulse.length_squared() > 1e-8 {
            if let Some(cr) = snap.ctrl_ref_server {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(cr) {
                    inst.properties.insert(ustr("LinearImpulse"), zero_v3.clone());
                }
                self.doc.mark_prop(cr, ustr("LinearImpulse"));
            }
            if let Some(s) = self.play.as_mut() {
                if let (Some(cr), Some(cd)) = (snap.ctrl_ref_client, s.other_doc.as_mut()) {
                    if let Some(inst) = cd.dom.get_by_ref_mut(cr) {
                        inst.properties.insert(ustr("LinearImpulse"), zero_v3);
                    }
                    cd.mark_prop(cr, ustr("LinearImpulse"));
                }
            }
        }
        let s = self.play.as_mut().expect("playing");
        let Some((root_xf, root_v, root_w)) = s.physics.humanoid_root(model) else { return };
        if snap.air_impulse.length_squared() > 1e-8 {
            if let Some(mass) = s.physics.humanoid_mass(model).filter(|m| *m > 1e-6) {
                s.physics.set_velocity(root, root_v + snap.air_impulse / mass);
            }
        }
        let ch = s.character.as_mut().expect("character");
        let shape = ch.shape;
        let rot = glam::Quat::from_mat3(&root_xf.rot);
        let mut hd = std::mem::take(&mut ch.dynamic);
        if let Some(c) = s.physics.humanoid_ctl(model) {
            hd.hum = c.hum.clone();
        }
        let state = match snap.ctrl_class.as_str() {
            "GroundController" => State::Running,
            "AirController" => State::Freefall,
            "ClimbController" => State::Climbing,
            "SwimController" => State::Swimming,
            _ => {
                ch.dynamic = hd;
                s.physics.set_humanoid_ctl(model, None);
                return;
            }
        };
        let floor: Option<(Floor, Option<Ref>)> = if state == State::Running {
            if snap.ground_search_dist > 0.0 {
                s.physics.humanoid_floor_with_len(
                    &self.doc,
                    model,
                    root_xf.pos,
                    rot,
                    &shape,
                    snap.ground_search_dist,
                    hd.had_floor,
                    &own,
                )
            } else {
                s.physics.humanoid_floor(&self.doc, model, root_xf.pos, rot, &shape, hd.had_floor, &own)
            }
        } else {
            None
        };
        hd.had_floor = floor.is_some();
        hd.floor_part = floor.and_then(|f| f.1);
        let full_hip = shape.root_size.y * 0.5 + snap.ground_offset;
        let max_turn = (snap.base_turn * snap.turn_factor).max(0.0);
        let facing_flat = Vec3::new(snap.facing_dir.x, 0.0, snap.facing_dir.z);
        let w_target_y = if facing_flat.length_squared() > 1e-6 && max_turn > 0.0 {
            let want = rustudio_physics::humanoid::yaw_of_look(facing_flat);
            let root_yaw = rustudio_physics::humanoid::yaw_of_look(-root_xf.rot.z_axis);
            let err = rustudio_physics::humanoid::wrap(want - root_yaw);
            (err * rustudio_physics::humanoid::TURN_GAIN).clamp(-max_turn, max_turn)
        } else {
            0.0
        };
        let speed = (snap.base_move * snap.move_factor).max(0.0);
        let v_target = if state == State::Swimming {
            let mag = snap.moving_dir.length().min(1.0);
            if mag > 1e-6 { snap.moving_dir.normalize() * (speed * mag) } else { Vec3::ZERO }
        } else {
            let mv = Vec3::new(snap.moving_dir.x, 0.0, snap.moving_dir.z);
            let mag = mv.length().min(1.0);
            if mag > 1e-6 { mv.normalize() * (speed * mag) } else { Vec3::ZERO }
        };
        let inp = FrameIn {
            dt,
            move_dir: snap.moving_dir,
            move_mag: snap.moving_dir.length().min(1.0),
            walk_speed: speed,
            auto_rotate: false,
            camera_relative: None,
            jump: false,
            jump_velocity: 0.0,
            sit: false,
            has_seat: false,
            platform_stand: false,
            dead: false,
            anchored: false,
            floor: floor.map(|f| f.0),
            full_hip,
            cos_max_slope: max_slope.to_radians().cos(),
            ladder: state == State::Climbing,
            in_water: state == State::Swimming,
            submerged: false,
            scale,
            root_rot: root_xf.rot,
            root_pos: root_xf.pos,
            root_v,
            root_w,
            torso_up: Some(root_xf.rot.y_axis),
        };
        hd.hum.configure_controller(state, v_target, w_target_y, &inp);
        let step = StepIn {
            floor: floor.map(|f| f.0),
            full_hip,
            cos_max_slope: inp.cos_max_slope,
            ladder: state == State::Climbing,
            jump_velocity: 0.0,
            accel_scale: 1.0,
            ceiling: false,
        };
        let ctl = HumCtl {
            hum: hd.hum.clone(),
            step,
            floor_part: hd.floor_part,
            hrp: root,
            last: Default::default(),
            level: 1,
        };
        s.physics.set_humanoid_ctl(model, Some(ctl));
        s.physics.humanoid_air_friction(model, &air_parts, state == State::Freefall);
        ch.dynamic = hd;
    }

    /// On a state change the Humanoid sets its limbs' CanCollide according to
    /// the new state (true in Swimming so all body parts participate in water
    /// buoyancy and drag; false in Running / Freefall / Jumping / GettingUp;
    /// Studio probe T17: a limb a script made collide stays so until the next
    /// state change; the HumanoidRootPart is never reset), on both copies.
    fn hum_state_collide(&mut self, model: Ref, state: State) {
        let want = state == State::Swimming;
        let limbs: Vec<Ref> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter(|i| !matches!(i.name.as_str(), "HumanoidRootPart" | "Head" | "Torso" | "UpperTorso" | "LowerTorso"))
            .filter(|i| rustudio_core::body::is_body_part_name(&i.name))
            .map(|i| i.referent())
            .collect();
        for r in limbs {
            let cur = !matches!(self.doc.prop(r, "CanCollide"), Some(Variant::Bool(false)));
            if cur != want {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(r) {
                    inst.properties.insert(ustr("CanCollide"), Variant::Bool(want));
                }
                self.doc.mark_prop(r, ustr("CanCollide"));
            }
            if let Some(s) = self.play.as_mut() {
                if let (Some(c), Some(cd)) = (s.map.s2c.get(&r).copied(), s.other_doc.as_mut()) {
                    let cur = !matches!(cd.prop(c, "CanCollide"), Some(Variant::Bool(false)));
                    if cur != want {
                        if let Some(inst) = cd.dom.get_by_ref_mut(c) {
                            inst.properties.insert(ustr("CanCollide"), Variant::Bool(want));
                        }
                        cd.mark_prop(c, ustr("CanCollide"));
                    }
                }
            }
        }
    }

    /// The colliders follow each part's CanCollide and CollisionGroup (the
    /// owning client's copy).
    fn hum_sync_collide(&mut self, model: Ref) {
        let Some(s) = self.play.as_mut() else { return };
        let client = s.other_doc.as_ref().filter(|_| !s.authority.server);
        let mut collide: HashMap<Ref, bool> = HashMap::new();
        let mut groups: Vec<(Ref, &str)> = Vec::new();
        for i in self.doc.dom.descendants_of(model) {
            if !doc::is_a(&i.class, "BasePart") {
                continue;
            }
            let r = i.referent();
            let mine = client.zip(s.map.s2c.get(&r).copied());
            let v = mine.and_then(|(cd, c)| cd.prop(c, "CanCollide")).or_else(|| self.doc.prop(r, "CanCollide"));
            collide.insert(r, !matches!(v, Some(Variant::Bool(false))));
            let key = ustr("CollisionGroup");
            let g = mine.and_then(|(cd, c)| cd.dom.get_by_ref(c)).and_then(|c| c.properties.get(&key)).or_else(|| i.properties.get(&key));
            groups.push((r, match g {
                Some(Variant::String(g)) if !g.is_empty() => g.as_str(),
                _ => rustudio_core::collision_groups::DEFAULT,
            }));
        }
        if let (Some(cd), Some(&cm)) = (client, s.map.s2c.get(&model)) {
            let key = ustr("CollisionGroup");
            for i in cd.dom.descendants_of(cm) {
                let cr = i.referent();
                if !doc::is_a(&i.class, "BasePart") || s.map.c2s.contains_key(&cr) {
                    continue;
                }
                collide.insert(cr, !matches!(cd.prop(cr, "CanCollide"), Some(Variant::Bool(false))));
                let g = i.properties.get(&key);
                groups.push((cr, match g {
                    Some(Variant::String(g)) if !g.is_empty() => g.as_str(),
                    _ => rustudio_core::collision_groups::DEFAULT,
                }));
            }
        }
        s.physics.sync_humanoid_collide(model, &collide);
        s.physics.sync_humanoid_groups(model, groups);
    }

    /// Where the SeatWeld holds the root: seat · C0 · C1⁻¹.
    pub(super) fn seat_root_xform(&self) -> Option<Xform> {
        let seat = self.play.as_ref()?.character.as_ref()?.seat?;
        let xf = rustudio_render::scene::xform_of(&self.doc, seat)?;
        let weld = self.doc.find_named(seat, "SeatWeld")?;
        let cf = |k: &str| match self.doc.prop(weld, k) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        Some(cf_mul(&cf_mul(&xf, &cf("C0")), &cf_inv(&cf("C1"))))
    }

    /// What holds the character in another assembly this frame: its seat
    /// (`seat_root_xform`), else a rigid joint to a loose part outside it
    /// (`weld_hold`). (the part, where it holds the root)
    pub(super) fn character_hold(&self) -> Option<(Ref, Xform)> {
        let seat = self.play.as_ref()?.character.as_ref()?.seat;
        match seat {
            Some(seat) => self.seat_root_xform().map(|xf| (seat, xf)),
            None => self.weld_hold(),
        }
    }

    /// A rigid joint from a part of the character to a loose part outside
    /// it (a game's Weld from the HumanoidRootPart to the car the character
    /// stands on, made by its LocalScript) makes the two one assembly, as in
    /// Roblox. When that assembly's root is outside the character (Studio's
    /// root rule, `Graph::root`: a car's RootPriority part, a part heavier
    /// than the root), the character is that part's passenger, as in a
    /// seat: it goes where the joint puts it and moves with the part, held
    /// there while something else simulates the part, joined to it when this
    /// world does (`Physics::seat_humanoid`). Read where the character is
    /// simulated, the owning client's copy when it has one (the game's weld
    /// is only there). Without this the character stayed a body of its own:
    /// in PlatformStand it fell through the car's roof, which its weld then
    /// dragged down after it, and popped out of the roof when the weld went.
    /// (the part as this world has it, where it holds the root)
    pub(super) fn weld_hold(&self) -> Option<(Ref, Xform)> {
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        let s = self.play.as_ref()?;
        let ch = s.character.as_ref().filter(|c| !c.dead && c.seat.is_none())?;
        let (model, root) = (ch.model, ch.rig.root);
        let client = s
            .other_doc
            .as_ref()
            .filter(|_| !s.authority.server)
            .and_then(|cd| Some((cd, *s.map.s2c.get(&model)?, *s.map.s2c.get(&root)?)))
            .filter(|(cd, m, r)| cd.exists(*m) && cd.exists(*r));
        let (d, model_d, root_d) = client.unwrap_or((&self.doc, model, root));
        let to_world = |r: Ref| if client.is_some() { s.map.c2s.get(&r).copied() } else { Some(r) };
        let mine = |r: Ref| d.is_ancestor(model_d, r);
        let identity = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let (part, other, frame) = rustudio_engine::runtime::domains::world::part::with_graph(d, |g| {
            if g.grounded(d, root_d) || mine(g.root(d, root_d)) {
                return None;
            }
            let members = g.assembly(root_d);
            members.iter().copied().filter(|p| mine(*p)).find_map(|p| {
                g.joints_of(p).into_iter().find_map(|j| {
                    let ji = d.dom.get_by_ref(j)?;
                    if !rustudio_core::body::is_rigid_joint_inst(d, j) || !rustudio_core::body::joint_enabled(d, j) {
                        return None;
                    }
                    // A seat's SeatWeld is the seat's (`update_seat`): getting
                    // up, the client lets go of it at once while its copy of the
                    // weld lingers until the server's removal arrives.
                    if ji.name == "SeatWeld" && d.class_of(ji.parent()).is_some_and(|c| c == "Seat" || c == "VehicleSeat") {
                        return None;
                    }
                    let (a, b) = rustudio_core::body::joint_parts(d, j)?;
                    let other = if a == p { b } else if b == p { a } else { return None };
                    if mine(other) || !members.contains(&other) {
                        return None;
                    }
                    // other⁻¹ · p: Part1 = Part0 · C0 · Transform · C1⁻¹; a
                    // WeldConstraint keeps the offset its parts have.
                    let frame = match (ji.class != "WeldConstraint").then(|| rustudio_core::body::joint_frames_for(d, ji)).flatten() {
                        Some((p0, _, c0, c1)) => {
                            let t = match ji.properties.get(&rbx_dom_weak::ustr("Transform")) {
                                Some(Variant::CFrame(c)) => Xform::from_cframe(c),
                                _ => identity,
                            };
                            let edge = cf_mul(&cf_mul(&c0, &t), &cf_inv(&c1));
                            if p0 == other { edge } else { cf_inv(&edge) }
                        }
                        None => {
                            let (po, pp) = (rustudio_render::scene::xform_of(d, other)?, rustudio_render::scene::xform_of(d, p)?);
                            cf_mul(&cf_inv(&po), &pp)
                        }
                    };
                    Some((p, other, frame))
                })
            })
        })?;
        // The root from the joined part, as the character is posed.
        let to_root = if part == root_d {
            identity
        } else {
            let (pp, rp) = (rustudio_render::scene::xform_of(d, part)?, rustudio_render::scene::xform_of(d, root_d)?);
            cf_mul(&cf_inv(&pp), &rp)
        };
        let other = to_world(other)?;
        let at = rustudio_render::scene::xform_of(&self.doc, other)?;
        Some((other, cf_mul(&cf_mul(&at, &frame), &to_root)))
    }

    /// Client-only `BasePart`s under the owning client's character model that
    /// are rigidly welded to the character (e.g. a custom gravity sphere collider
    /// welded to `HumanoidRootPart`), returned as `(client_ref, local_xform_from_root)`.
    fn client_extra_parts(
        s: &PlaySession,
        model: Ref,
        root: Ref,
        base_local: &HashMap<Ref, Xform>,
    ) -> Vec<(Ref, Xform)> {
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        if s.authority.server {
            return Vec::new();
        }
        let Some(cd) = s.other_doc.as_ref() else { return Vec::new() };
        let (Some(&cm), Some(&croot)) = (s.map.s2c.get(&model), s.map.s2c.get(&root)) else {
            return Vec::new();
        };
        if !cd.exists(cm) || !cd.exists(croot) {
            return Vec::new();
        }
        let mut client_parts_order: Vec<Ref> = Vec::new();
        let mut client_parts: HashSet<Ref> = HashSet::new();
        let mut joints: Vec<(Ref, bool)> = Vec::new();
        for i in cd.dom.descendants_of(cm) {
            let r = i.referent();
            if doc::is_a(&i.class, "BasePart") {
                if !s.map.c2s.contains_key(&r) && client_parts.insert(r) {
                    client_parts_order.push(r);
                }
            } else if matches!(i.class.as_str(), "Weld" | "Snap" | "ManualWeld" | "Motor6D") {
                if !matches!(cd.prop(r, "Enabled"), Some(Variant::Bool(false))) {
                    joints.push((r, false));
                }
            } else if i.class.as_str() == "WeldConstraint" {
                if !matches!(cd.prop(r, "Enabled"), Some(Variant::Bool(false))) {
                    joints.push((r, true));
                }
            }
        }
        if client_parts.is_empty() || joints.is_empty() {
            return Vec::new();
        }
        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let mut placed: HashMap<Ref, Xform> = HashMap::with_capacity(base_local.len() + client_parts.len() + 1);
        placed.insert(croot, ident);
        for (&sr, &xf) in base_local {
            if let Some(&cr) = s.map.s2c.get(&sr) {
                placed.insert(cr, xf);
            }
        }
        let ref_of = |r: Ref, k: &str| match cd.prop(r, k) {
            Some(Variant::Ref(p)) if p.is_some() => Some(p),
            _ => None,
        };
        let cf_of = |r: Ref, k: &str| match cd.prop(r, k) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
            _ => ident,
        };
        loop {
            let mut progress = false;
            for &(j, is_constraint) in &joints {
                let (Some(p0), Some(p1)) = (ref_of(j, "Part0"), ref_of(j, "Part1")) else { continue };
                let has0 = placed.contains_key(&p0);
                let has1 = placed.contains_key(&p1);
                if has0 == has1 {
                    continue;
                }
                let target = if has0 { p1 } else { p0 };
                if !client_parts.contains(&target) {
                    continue;
                }
                let rel = if is_constraint {
                    let (Some(x0), Some(x1)) = (
                        rustudio_render::scene::xform_of(cd, p0),
                        rustudio_render::scene::xform_of(cd, p1),
                    ) else {
                        continue;
                    };
                    cf_mul(&cf_inv(&x0), &x1)
                } else {
                    let c0 = cf_of(j, "C0");
                    let c1 = cf_of(j, "C1");
                    let tr = if cd.class_of(j).as_deref() == Some("Motor6D") { cf_of(j, "Transform") } else { ident };
                    cf_mul(&cf_mul(&c0, &tr), &cf_inv(&c1))
                };
                let xf = if has0 {
                    cf_mul(&placed[&p0], &rel)
                } else {
                    cf_mul(&placed[&p1], &cf_inv(&rel))
                };
                placed.insert(target, xf);
                progress = true;
            }
            if !progress {
                break;
            }
        }
        client_parts_order
            .into_iter()
            .filter_map(|cr| placed.get(&cr).map(|&xf| (cr, xf)))
            .collect()
    }

    /// Builds the character's body when it has none (spawn, a rebuilt world).
    fn ensure_hum_body(&mut self, model: Ref, root: Ref) {
        let mut seen = 0usize;
        let mut parts: Vec<(Ref, Xform)> = self
            .doc
            .dom
            .descendants_of(model)
            .inspect(|_| seen += 1)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| rustudio_render::scene::xform_of(&self.doc, i.referent()).map(|x| (i.referent(), x)))
            .collect();
        // A tool equipped since the last frame still has its parts where they were
        // (Backpack, ReplicatedStorage…): built there, its handle would sit far off
        // the body and drag the centre of mass (and the turn) with it.
        let held: HashMap<Ref, Xform> = self.tool_pose(&parts).into_iter().collect();
        for (r, x) in parts.iter_mut() {
            if let Some(h) = held.get(r) {
                *x = *h;
            }
        }
        let rig_key = rig::joints_key(&self.doc, model);
        let Some(s) = self.play.as_mut() else { return };
        // A joint that holds its parts now and didn't when the rig was read,
        // or one whose parts or frames changed (a script rescaling the body,
        // replacing a joint, or an AnimationConstraint's attachment arriving
        // after the character was taken): the rig is read again, or the limb
        // past it keeps whatever offset it had and never animates. (A dead
        // character's joints are broken and its parts fall loose:
        // `kill_character`.)
        let mut rig_rebuilt = false;
        if let Some(ch) = s.character.as_mut().filter(|c| !c.dead && c.rig_key != rig_key) {
            ch.rig_key = rig_key;
            ch.rig = Rig::read(&self.doc, model);
            ch.accessories_seen = seen;
            rig_rebuilt = true;
        }
        // Claim late descendants before the physics sync. Otherwise the
        // character body can collide with a duplicate in the loose world: an
        // avatar's CollisionPart (Massless, colliding, welded to the root)
        // that arrives in a later batch than the root. The body's copy of it
        // pressed on its own fixed copy every tick, pushing the standing
        // character back and forth along its facing by 10+ studs.
        let late: Vec<Ref> = parts.iter().map(|(r, _)| *r).filter(|r| !s.physics.skip.contains(r)).collect();
        let any_late = !late.is_empty();
        if any_late {
            s.physics.skip.extend(late.iter().copied());
            if let Some(ch) = s.character.as_mut() {
                ch.carried.extend(late.iter().copied());
            }
            s.physics.refresh(late);
        }
        // And the rig carries it from the body part its joint holds it to (an
        // accessory's AccessoryRigidConstraint, that CollisionPart's Weld), from
        // the frame it and its joint are in the model (a joint can arrive after
        // its part): the journal's redo (play_npc.rs `npc_journal`) missed
        // such a CollisionPart, which then stood where it arrived, a stud off
        // the moving root.
        if let Some(ch) = s.character.as_mut().filter(|c| rig_rebuilt || any_late || c.accessories_seen != seen) {
            ch.accessories_seen = seen;
            if !rig_rebuilt {
                ch.rig.refresh_attached(&self.doc, model);
            }
            if !ch.dead {
                let now: HashSet<Ref> = ch.rig.attached.iter().map(|a| a.handle).collect();
                let mut changed: Vec<Ref> = Vec::new();
                for r in &now {
                    if !s.physics.skip.contains(r) {
                        s.physics.skip.insert(*r);
                        ch.carried.insert(*r);
                        changed.push(*r);
                    }
                }
                let gone: Vec<Ref> = ch
                    .carried
                    .iter()
                    .copied()
                    .filter(|r| !now.contains(r) && !self.doc.is_ancestor(model, *r))
                    .collect();
                for r in gone {
                    ch.carried.remove(&r);
                    s.physics.skip.remove(&r);
                    if self.doc.exists(r) {
                        changed.push(r);
                    }
                }
                if !changed.is_empty() {
                    s.physics.refresh(changed);
                }
            }
        }
        let base_local: HashMap<Ref, Xform> = {
            use rustudio_engine::ltypes::{cf_inv, cf_mul};
            let inv = parts.iter().find(|(r, _)| *r == root).map(|(_, x)| cf_inv(x));
            match inv {
                Some(inv) => parts.iter().map(|&(r, x)| (r, cf_mul(&inv, &x))).collect(),
                None => HashMap::new(),
            }
        };
        let extra_parts = Self::client_extra_parts(s, model, root, &base_local);
        let client_doc_ref = s.other_doc.as_ref().filter(|_| !s.authority.server);
        let overlay = client_doc_ref.map(|cd| rustudio_physics::physics::hum_body::ClientHumOverlay {
            doc: cd,
            s2c: &s.map.s2c,
            extra_parts: &extra_parts,
        });
        if s.physics.has_humanoid(model) {
            s.physics.refresh_humanoid_with_client(&self.doc, model, root, &parts, overlay.as_ref());
            return;
        }
        s.physics.add_humanoid_with_client(&self.doc, model, root, &parts, overlay.as_ref());
        if let Some(ch) = s.character.as_mut() {
            ch.last_root = rustudio_render::scene::xform_of(&self.doc, root);
        }
    }

    /// After the frame's BindToSimulation callbacks (they run after
    /// stepHumanoid): a root they moved (CFrame, PivotTo) is where the world
    /// steps the body from, as a write made before stepHumanoid is. Without
    /// this the step and its pose put the root back where stepHumanoid left
    /// it, so a game that walks a pinned (Anchored) character along a path
    /// from its simulation saw it stand still.
    pub(super) fn hum_sim_root_writes(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(xf) = Self::hum_written_root(&self.doc, s) else { return };
        let Some((model, root, unseated)) = s.character.as_ref().map(|c| (c.model, c.rig.root, c.seat.is_none())) else {
            return;
        };
        let held = Self::root_anchored(&self.doc, s, root, unseated);
        s.physics.teleport_humanoid(model, &xf);
        s.physics.anchor_humanoid(model, held.then_some(xf));
        if let Some(ch) = s.character.as_mut() {
            ch.last_root = Some(xf);
        }
    }

    /// Just before the world steps (after Stepped / PreSimulation's writes reached
    /// it): each side's root as the step starts from. `hum_post` honours a script
    /// write made after this, while the batch is in flight.
    pub(super) fn hum_roots_seen(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let root = ch.rig.root;
        let client = s.map.s2c.get(&root).and_then(|c| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::xform_of(cd, *c)));
        let server = rustudio_render::scene::xform_of(&self.doc, root);
        ch.dynamic.roots_seen = Some((server, client));
    }

    /// A frame's batch ran on the solver's workers (scripts and the harness ran
    /// meanwhile) and is about to land: a side whose root differs from what the
    /// step started from (`hum_roots_seen`) had a script move it; `hum_post` puts
    /// the body there. (Before the batch's own poses are written: a character
    /// welded to a seat is moved by the world itself. A step on the calling thread
    /// leaves no such window and never gets here.)
    pub(super) fn hum_script_moves(&mut self) {
        let Some((count, prev)) = self.play.as_ref().map(|s| (s.client_count, s.active_client)) else { return };
        for idx in 0..count {
            self.swap_client(idx);
            let Some(s) = self.play.as_mut() else { continue };
            let Some(ch) = s.character.as_mut() else { continue };
            let Some((server_was, client_was)) = ch.dynamic.roots_seen.take() else { continue };
            let root = ch.rig.root;
            let client = s
                .map
                .s2c
                .get(&root)
                .filter(|_| !s.authority.server)
                .and_then(|c| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::xform_of(cd, *c)));
            let server = rustudio_render::scene::xform_of(&self.doc, root);
            let moved = |now: Option<Xform>, was: Option<Xform>| match (now, was) {
                (Some(n), Some(w)) => ((n.pos - w.pos).length() > 1e-4 || !(n.rot - w.rot).abs_diff_eq(Mat3::ZERO, 1e-4)).then_some(n),
                _ => None,
            };
            // (The body may have just moved to a server write the client copy hasn't
            // had yet: each side against its own value; the server's write first.)
            ch.dynamic.script_root = moved(server, server_was).or_else(|| moved(client, client_was));
        }
        self.swap_client(prev);
    }

    /// After the Animator and Stepped: the colliders follow the animated
    /// pose (no sweep, no velocity: SPEC §1.4).
    pub(super) fn hum_pose(&mut self) {
        let transforms = self.joint_transforms();
        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        // The equipped tool's parts ride the hand (the RightGrip weld): their
        // colliders follow it relative to the root like the rig's, at rest too,
        // so the assembly's mass and centre of mass count the tool where it is
        // held, not where its parts were before it was equipped.
        let (local, rest) = {
            let Some(ch) = self.play.as_ref().and_then(|s| s.character.as_ref()) else { return };
            let mut local = ch.rig.solve(ident, &transforms);
            let mut rest = ch.rig.solve(ident, &HashMap::new());
            local.extend(self.tool_pose(&local));
            rest.extend(self.tool_pose(&rest));
            (local.into_iter().collect::<HashMap<Ref, Xform>>(), rest.into_iter().collect::<HashMap<Ref, Xform>>())
        };
        let (mut local, mut rest) = (local, rest);
        let Some(s) = self.play.as_mut() else { return };
        let Some((model, root)) = s.character.as_ref().map(|c| (c.model, c.rig.root)) else { return };
        let extra_local = Self::client_extra_parts(s, model, root, &local);
        if !extra_local.is_empty() {
            local.extend(extra_local);
            let extra_rest = Self::client_extra_parts(s, model, root, &rest);
            rest.extend(extra_rest);
        }
        let Some(ch) = s.character.as_mut() else { return };
        s.physics.set_humanoid_pose(ch.model, &local, &rest);
        ch.dynamic.transforms = transforms;
    }

    /// After the world steps: the body's pose written to both DataModels,
    /// FloorMaterial, the Running / Climbing / Swimming speed events.
    pub(super) fn hum_post(&mut self, out: &mut HumFrameOut) {
        let Some(model) = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model) else { return };
        if !self.owner_has_character(model) {
            return;
        }
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let model = ch.model;
        if let Some(c) = s.physics.humanoid_ctl(model) {
            ch.dynamic.hum = c.hum.clone();
        }
        // (As drawn: between two level-2 solves, part-way along the last one.)
        let Some((mut root_xf, v, _w)) = s.physics.humanoid_root_shown(model) else { return };
        // A script moved the root while the world stepped (a server Script or
        // LocalScript resumed between stepHumanoid and the publish, the
        // harness's --luau): its CFrame wins and the body goes there instead of
        // the stepped pose being written over it. Studio keeps a server CFrame /
        // PivotTo of the player's character on both sides: the server tracks the        // CFrame revision it sent, the client acks it and owner poses older than        // the ack are dropped before they reach the body. The server's write is checked first for the same reason.
        ch.dynamic.roots_seen = None;
        if let Some(xf) = ch.dynamic.script_root.take() {
            s.physics.teleport_humanoid(model, &xf);
            root_xf = xf;
        }
        let pose = ch.rig.solve(root_xf, &ch.dynamic.transforms);
        ch.last_root = Some(root_xf);
        ch.body.pos = root_xf.pos - Vec3::Y * ch.root_lift;
        ch.yaw = rustudio_physics::humanoid::yaw_of_look(-root_xf.rot.z_axis);
        ch.velocity = s.physics.humanoid_com_velocity(model).unwrap_or(v);
        ch.body.grounded = ch.dynamic.had_floor;
        let state = ch.state;
        // Humanoid.FloorMaterial: the floor's material in the floor states,
        // else Air (Seated, PlatformStanding, FallingDown…).
        let floor = match ch.dynamic.floor_part.filter(|_| senses_floor(state) && ch.dynamic.had_floor) {
            None => mech::MATERIAL_AIR,
            Some(p) if self.doc.class_of(p).is_some_and(|k| k == "Terrain") => s
                .physics
                .terrain_material_under(root_xf.pos - Vec3::Y * (ch.shape.hip + ch.shape.root_size.y * 0.5) + Vec3::Y * 0.1)
                .and_then(|m| rustudio_engine::ltypes::LEnumItem::from_name("Material", rustudio_core::terrain::material_name(m)))
                .map(|e| e.value)
                .unwrap_or(256),
            // (A part only the client has: its document's.)
            Some(p) => rustudio_render::scene::enum_u32(self.doc.prop(p, "Material"))
                .or_else(|| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::enum_u32(cd.prop(p, "Material"))))
                .unwrap_or(256),
        };
        if floor != ch.floor_material {
            ch.floor_material = floor;
            out.floor_changed = Some(floor);
        }
        out.touches = Some(s.physics.humanoid_touching(model));
        let fell = root_xf.pos.y < s.physics.fallen_height;
        let mut pose = pose;
        pose.extend(self.tool_pose(&pose));
        let client_tool = self.client_tool_pose(&pose);
        if let Some(s) = self.play.as_mut() {
            s.write_client_pose(&pose);
            s.write_pose_to_other_clients(&pose);
            if let Some(cdoc) = s.other_doc.as_mut() {
                rig::write_pose(cdoc, &client_tool, None);
            }
        }
        rig::write_pose(&mut self.doc, &pose, None);
        let humanoid = out.humanoid;
        if let Some(m) = out.floor_changed {
            let v = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(m));
            if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                inst.properties.insert(ustr("FloorMaterial"), v.clone());
            }
            self.doc.mark_prop(humanoid, ustr("FloorMaterial"));
            if let Some(s) = self.play.as_mut() {
                s.write_prop_to_all_clients(humanoid, "FloorMaterial", v);
            }
        }
        if fell {
            if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                inst.properties.insert(ustr("Health"), Variant::Float32(0.0));
            }
            self.doc.mark_prop(humanoid, ustr("Health"));
            self.record(RepOp::Prop(humanoid, "Health".into()));
            self.kill_character();
        }
    }
}

impl PlaySession {
    /// The body's pose (server refs) onto the client's copies, but for the parts
    /// the client has joined into an assembly of its own (`pose_client_rejoined`).
    pub(super) fn write_client_pose(&mut self, pose: &[(Ref, Xform)]) {
        let Some(cd) = self.other_doc.as_mut() else { return };
        match self.character.as_ref().filter(|c| !c.client_rejoined.is_empty()) {
            Some(c) => {
                let kept: Vec<(Ref, Xform)> = pose.iter().filter(|(r, _)| !c.client_rejoined.contains(r)).copied().collect();
                rig::write_pose(cd, &kept, Some(&self.map.s2c));
            }
            None => rig::write_pose(cd, pose, Some(&self.map.s2c)),
        }
    }
}

#[cfg(test)]
mod anchored_root_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio 0.747: a server PivotTo of the player's character with its
    /// HumanoidRootPart Anchored stays where it was put (5 studs up, in
    /// Freefall) while anchored; unanchored it falls back to the floor. The
    /// controller used to drop it (and walk it) regardless of Anchored.
    #[test]
    fn anchored_root_holds_the_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        let found = game.run_luau(Side::Server, r#"
            local plr = game:GetService("Players"):GetPlayers()[1]
            local ch = plr and plr.Character
            assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
            local root = ch.HumanoidRootPart
            _G.anch = { root = root, y0 = root.Position.Y }
            root.Anchored = true
            ch:PivotTo(root.CFrame + Vector3.new(30, 5, 0))
            _G.anch.y1 = root.Position.Y
        "#);
        assert_eq!(found, None);
        tick(&mut game, 90);
        assert_eq!(
            game.run_luau(Side::Server, "local a = _G.anch; assert(math.abs(a.root.Position.Y - a.y1) < 1e-3, 'moved to ' .. a.root.Position.Y)"),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.anch.root.Anchored = false"), None);
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, "local a = _G.anch; assert(a.root.Position.Y < a.y1 - 4, 'stayed at ' .. a.root.Position.Y)"),
            None
        );
    }

    /// Studio 0.747 (a playtest, execute_luau on both sides): with the server's
    /// HumanoidRootPart Anchored, the owning client setting its own copy's
    /// Anchored = false and moving it 20 studs up sees it fall back to the
    /// floor; the server's copy stays anchored. The body used to be held by
    /// the server's Anchored, so such a character never moved.
    #[test]
    fn a_root_the_client_unanchors_moves_though_the_server_anchored_it() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1].Character.HumanoidRootPart.Anchored = true"),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                local root = ch.HumanoidRootPart
                assert(root.Anchored, "the server's anchor did not reach the client")
                root.Anchored = false
                ch:PivotTo(ch:GetPivot() + Vector3.new(0, 20, 0))
                _G.unanch = { root = root }
            "#),
            None
        );
        // (Sampled while it falls: a body held at the server's copy, on the
        // floor, would also end up below where the PivotTo put it.)
        tick(&mut game, 5);
        assert_eq!(game.run_luau(Side::Client, "_G.unanch.y1 = _G.unanch.root.Position.Y"), None);
        tick(&mut game, 15);
        assert_eq!(
            game.run_luau(Side::Client, "local a = _G.unanch; assert(a.root.Position.Y < a.y1 - 3, 'held at ' .. a.root.Position.Y .. ' from ' .. a.y1)"),
            None
        );
    }

    /// A first-person view model: the client builds an anchored model under
    /// the Camera and re-points the Motor6D holding a part of its character
    /// (a held tool's handle, joined to the Torso on the server) to the view
    /// model's Torso. On the client the part is in the view model's assembly
    /// and follows it (Studio 0.747 playtest, client side: the client's joints
    /// decide a part's assembly; `pose_client_rejoined`). The body's pose used
    /// to be written over it, so it stood at the character's torso.
    #[test]
    fn a_part_the_client_joins_to_its_view_model_follows_it() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local torso = ch:FindFirstChild("UpperTorso") or ch.Torso
                local h = Instance.new("Part")
                h.Name = "ToolHandle"
                h.Size = Vector3.new(0.5, 0.5, 0.5)
                h.CanCollide = false
                h.Massless = true
                h.CFrame = torso.CFrame * CFrame.new(0, 0, -2)
                local w = Instance.new("Motor6D")
                w.Name = "ToolWeld"
                w.Part0 = torso
                w.Part1 = h
                w.C0 = CFrame.new(0, 0, -2)
                w.Parent = h
                h.Parent = ch
            "#),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                local vm = Instance.new("Model")
                vm.Name = "Viewmodel"
                local root = Instance.new("Part")
                root.Name = "HumanoidRootPart"
                root.Anchored = true
                root.CanCollide = false
                root.CFrame = CFrame.new(100, 50, 100)
                root.Parent = vm
                local torso = Instance.new("Part")
                torso.Name = "Torso"
                torso.CanCollide = false
                torso.CFrame = root.CFrame
                torso.Parent = vm
                local j = Instance.new("Motor6D")
                j.Name = "RootJoint"
                j.Part0 = root
                j.Part1 = torso
                j.Parent = root
                vm.PrimaryPart = root
                vm.Parent = workspace.CurrentCamera
                local h = ch:WaitForChild("ToolHandle")
                h.ToolWeld.Part0 = torso
                _G.vm = { model = vm, handle = h }
            "#),
            None
        );
        tick(&mut game, 5);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local d = (_G.vm.handle.Position - Vector3.new(100, 50, 98)).Magnitude
                assert(d < 1e-3, "handle at " .. tostring(_G.vm.handle.Position))
                _G.vm.model:PivotTo(CFrame.new(200, 60, 100))
            "#),
            None
        );
        tick(&mut game, 3);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local d = (_G.vm.handle.Position - Vector3.new(200, 60, 98)).Magnitude
                assert(d < 1e-3, "handle at " .. tostring(_G.vm.handle.Position))
            "#),
            None
        );
    }

    /// A character can leave the DOM (a replicated delete)
    /// before the Player's next Character replaces it: Play keeps stepping.
    /// The controller used to walk the removed model and panicked the
    /// gameplay thread (`descendants_of`).
    #[test]
    fn a_character_removed_from_the_dom_is_not_stepped() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        let model = game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model).expect("a character");
        // (a replicated delete: no Lua, no respawn)
        if game.doc.dom.get_by_ref(model).is_some() {
            game.doc.dom.destroy(model);
        } else {
            let other = game.play.as_mut().and_then(|s| s.other_doc.as_mut()).expect("the other side's DataModel");
            other.dom.destroy(model);
        }
        tick(&mut game, 5);
        assert!(game.is_playing());
    }

    /// A character welded by a Motor6D to a moving Anchored part stays locked
    /// to that part (no gravity drop) and begins falling once the weld is destroyed.
    #[test]
    fn welded_to_anchored_part_holds_the_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local root = plr.Character.HumanoidRootPart
                local craft = Instance.new("Part")
                craft.Name = "Craft"
                craft.Anchored = true
                craft.CanCollide = false
                craft.Size = Vector3.new(10, 4, 10)
                craft.CFrame = CFrame.new(100, 400, 100)
                craft.Parent = workspace
                root.CFrame = craft.CFrame
                local w = Instance.new("Motor6D")
                w.Name = "CraftWeld"
                w.Part0 = craft
                w.Part1 = root
                w.Parent = root
                _G.craft = { craft = craft, root = root, weld = w }
            "#),
            None
        );
        for step in 1..=60 {
            let x = 100.0 + step as f32 * 2.0;
            assert_eq!(
                game.run_luau(Side::Server, &format!("_G.craft.craft.CFrame = CFrame.new({x}, 400, 100)")),
                None
            );
            tick(&mut game, 1);
        }
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local d = (_G.craft.root.Position - _G.craft.craft.Position).Magnitude
                assert(d < 0.1, "drifted from anchored craft: " .. d .. " pos=" .. tostring(_G.craft.root.Position))
                _G.craft.weld:Destroy()
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                assert(_G.craft.root.Position.Y < 380, "did not fall after weld destroyed: " .. _G.craft.root.Position.Y)
            "#),
            None
        );
    }

    /// A LocalScript welding its character's HumanoidRootPart to the loose
    /// deck it stands on, and the server setting PlatformStand (a game's sit
    /// emote on a car): the two are one assembly rooted at the heavier deck,
    /// so the character stays where the weld holds it and rides with the
    /// deck, and stands on it again when the weld goes. The character used to
    /// stay a body of its own: in PlatformStand it sank through the deck,
    /// dragging the deck down after it, and popped out when the weld went.
    #[test]
    fn a_weld_to_a_loose_deck_carries_the_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(400, 2, 400)
                floor.CFrame = CFrame.new(0, 300, 0)
                floor.Parent = workspace
                local deck = Instance.new("Part")
                deck.Name = "Deck"
                deck.Size = Vector3.new(12, 2, 20)
                deck.CFrame = CFrame.new(0, 302, 0)
                deck.Parent = workspace
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                ch:PivotTo(CFrame.new(0, 307, 0))
                _G.deck = { deck = deck, root = ch.HumanoidRootPart, hum = ch.Humanoid }
            "#),
            None
        );
        tick(&mut game, 90);
        let root = game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.rig.root).expect("a character");
        fn server(game: &Game) -> &rustudio_core::doc::Document {
            let s = game.play.as_ref().expect("playing");
            if s.showing == Side::Client { s.other_doc.as_ref().expect("the server DataModel") } else { &game.doc }
        }
        let deck = server(&game).find_named(server(&game).workspace().unwrap(), "Deck").expect("the deck");
        let at = |game: &Game, r: rbx_dom_weak::types::Ref| rustudio_render::scene::xform_of(server(game), r).expect("a part");
        let stand = at(&game, root).pos.y;
        assert!(stand > 305.0 && stand < 308.0, "standing on the deck at {stand}");
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local deck = workspace:WaitForChild("Deck")
                local w = Instance.new("Weld")
                w.Name = "RideWeld"
                w.Part0 = root
                w.Part1 = deck
                w.C0 = root.CFrame:ToObjectSpace(deck.CFrame)
                w.Parent = root
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.deck.hum.PlatformStand = true"), None);
        tick(&mut game, 90);
        let held = at(&game, root).pos.y;
        assert!((held - stand).abs() < 0.3, "held at {held}, stood at {stand}");
        let d = at(&game, deck);
        assert!((d.pos.y - 302.0).abs() < 0.3, "the deck at {:?}", d.pos);
        let welded = (at(&game, root).pos - d.pos, d.pos.x);
        assert_eq!(game.run_luau(Side::Server, "_G.deck.deck.AssemblyLinearVelocity = Vector3.new(30, 0, 0)"), None);
        tick(&mut game, 20);
        let d = at(&game, deck);
        assert!(d.pos.x > welded.1 + 3.0, "the deck didn't move: {:?}", d.pos);
        assert!(d.rot.y_axis.y > 0.99, "the deck tipped: {:?}", d.rot.y_axis);
        let rode = at(&game, root).pos - d.pos;
        assert!((rode - welded.0).length() < 0.3, "rode at {rode:?}, welded at {:?}", welded.0);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.RideWeld:Destroy()
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.deck.hum.PlatformStand = false"), None);
        tick(&mut game, 60);
        let after = at(&game, root).pos.y;
        assert!((after - stand).abs() < 0.5, "after the weld at {after}, stood at {stand}");
    }

    /// A server script moving its character's parts into a collision group
    /// that doesn't collide with a slab over its head (as a car game puts
    /// its passengers in a group its car bodies don't collide with): the
    /// character's jump goes through the slab, Roblox filtering each part by
    /// its own group. The character's body kept the groups its parts had
    /// when it was built, and the slab stopped the jump.
    #[test]
    fn a_characters_new_collision_group_reaches_its_body() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ps = game:GetService("PhysicsService")
                ps:RegisterCollisionGroup("Riders")
                ps:RegisterCollisionGroup("Roofs")
                ps:CollisionGroupSetCollidable("Riders", "Roofs", false)
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(100, 2, 100)
                floor.CFrame = CFrame.new(0, 300, 0)
                floor.Parent = workspace
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                ch:PivotTo(CFrame.new(0, 305, 0))
                _G.roof = { ch = ch }
            "#),
            None
        );
        tick(&mut game, 60);
        let root = game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.rig.root).expect("a character");
        let y = |game: &Game| {
            let s = game.play.as_ref().expect("playing");
            let d = if s.showing == Side::Client { s.other_doc.as_ref().expect("the server DataModel") } else { &game.doc };
            rustudio_render::scene::xform_of(d, root).expect("the root").pos.y
        };
        let stand = y(&game);
        assert_eq!(
            game.run_luau(Side::Server, &format!(r#"
                local roof = Instance.new("Part")
                roof.Anchored = true
                roof.CollisionGroup = "Roofs"
                roof.Size = Vector3.new(100, 1, 100)
                roof.CFrame = CFrame.new(0, {}, 0)
                roof.Parent = workspace
                for _, p in _G.roof.ch:GetDescendants() do
                    if p:IsA("BasePart") then p.CollisionGroup = "Riders" end
                end
            "#, stand + 3.5)),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid').Jump = true"),
            None
        );
        let mut top = stand;
        for _ in 0..30 {
            tick(&mut game, 1);
            top = top.max(y(&game));
        }
        assert!(top > stand + 4.0, "the jump reached {top} from {stand}, under a roof at {}", stand + 3.5);
    }

    /// A LocalScript mutating a replicated VectorForce on its own character
    /// (e.g. skydiving FlightForce) drives the character's velocity, matching Studio.
    #[test]
    fn client_edits_to_replicated_character_vector_force_act() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                local att = Instance.new("Attachment"); att.Name = "Center"; att.Parent = root
                local vf = Instance.new("VectorForce")
                vf.Name = "FlightForce"
                vf.Attachment0 = att
                vf.RelativeTo = Enum.ActuatorRelativeTo.World
                vf.Force = Vector3.new(0, 0, 0)
                vf.Enabled = true
                vf.Parent = root
                root.CFrame = CFrame.new(0, 500, 0)
                _G.root = root
            "#),
            None
        );
        tick(&mut game, 5);
        // Client sets upward VectorForce countering gravity with +50 studs/s^2 net upward accel.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local vf = root:WaitForChild("FlightForce")
                local mass = root.AssemblyMass
                vf.Force = Vector3.new(0, mass * workspace.Gravity + mass * 50, 0)
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local vy = _G.root.AssemblyLinearVelocity.Y
                assert(vy > 5, "client VectorForce did not reverse freefall: vy=" .. vy)
            "#),
            None
        );
    }
}

#[cfg(test)]
mod presim_mover_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio (probe T26_presim_echo, Studio 2026-11-19): a client's LinearVelocity on
    /// its character, set in RunService.PreSimulation, is solved in that frame's world
    /// steps: PostSimulation reads the write back (6 / 12 on alternate frames, 12.2 /
    /// 6.15 with the Humanoid's floor forces). rustudio read the client's movers before
    /// PreSimulation fired, so it solved the frame before's write (12 → 6.35, 6 →
    /// 11.65), which made Place A' pmove friction act at half rate.
    #[test]
    fn presimulation_mover_write_is_solved_that_frame() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local RunService = game:GetService("RunService")
                local ch = game:GetService("Players").LocalPlayer.Character
                assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
                local root = ch.HumanoidRootPart
                ch:FindFirstChildOfClass("Humanoid").WalkSpeed = 0
                local att = Instance.new("Attachment")
                att.Parent = root
                local lv = Instance.new("LinearVelocity")
                lv.Attachment0 = att
                lv.RelativeTo = Enum.ActuatorRelativeTo.World
                lv.VelocityConstraintMode = Enum.VelocityConstraintMode.Plane
                lv.PrimaryTangentAxis = Vector3.xAxis
                lv.SecondaryTangentAxis = Vector3.zAxis
                lv.ForceLimitsEnabled = false
                lv.Parent = root
                local k, wrote = 0, 0
                _G.echo = {}
                RunService.PreSimulation:Connect(function()
                    k += 1
                    wrote = if k % 2 == 0 then 12 else 6
                    lv.PlaneVelocity = Vector2.new(0, -wrote)
                end)
                RunService.PostSimulation:Connect(function()
                    if k > 0 then
                        table.insert(_G.echo, { k, wrote, -root.AssemblyLinearVelocity.Z })
                    end
                end)
            "#),
            None
        );
        tick(&mut game, 40);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local rows = _G.echo
                assert(#rows >= 30, "only " .. #rows .. " frames")
                local near, bad = 0, {}
                for i = 2, #rows do
                    local w, prev, got = rows[i][2], rows[i - 1][2], rows[i][3]
                    if math.abs(got - w) < math.abs(got - prev) and math.abs(got - w) < 1 then
                        near += 1
                    elseif #bad < 4 then
                        table.insert(bad, string.format("frame %d wrote %g read %.3f", rows[i][1], w, got))
                    end
                end
                assert(near == #rows - 1, near .. " / " .. (#rows - 1) .. " frames read their own write; " .. table.concat(bad, ", "))
            "#),
            None
        );
    }
}

#[cfg(test)]
mod script_moves_player_character_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    fn playing() -> (Game, egui::Context) {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        (game, ctx)
    }

    fn tick(game: &mut Game, ctx: &egui::Context, n: usize) {
        for _ in 0..n {
            game.play_tick(ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    /// A LocalScript that moves its own character out of Workspace (a game
    /// parks a dead player's character in ReplicatedStorage until the
    /// next round brings it back) takes it out of the simulation: it stays
    /// where the script put it, below nothing, without falling past
    /// FallenPartsDestroyHeight and dying. Back in Workspace it is stepped
    /// again from where the script put it. It used to be stepped where it
    /// was parked, fall, and die for good.
    #[test]
    fn a_character_its_client_parks_outside_workspace_is_not_stepped() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 60);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                local parked = Instance.new("Folder")
                parked.Name = "_DEAD_CHARACTERS"
                parked.Parent = game:GetService("ReplicatedStorage")
                ch.Parent = parked
                ch:PivotTo(CFrame.new(0, -450, 0))
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        let dead = |game: &Game| game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.dead);
        assert_eq!(dead(&game), Some(false), "a parked character doesn't fall and die");
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("ReplicatedStorage")._DEAD_CHARACTERS:FindFirstChildOfClass("Model")
                local y = ch.HumanoidRootPart.Position.Y
                assert(math.abs(y + 450) < 0.5, "parked root at y " .. y)
                assert(ch.Humanoid.Health > 0, "health " .. ch.Humanoid.Health)
                ch.Parent = workspace
                ch:PivotTo(CFrame.new(0, 50, 0))
            "#),
            None
        );
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local y = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position.Y
                assert(y < 49 and y > -400, "back in Workspace, root at y " .. y)
            "#),
            None
        );
        assert_eq!(dead(&game), Some(false));
    }

    /// Studio 0.748 (a test place): a server `HumanoidRootPart.CFrame =`
    /// on the player's character stays where it was put on the server and the
    /// owning client. A write that landed
    /// while the world's batch was in flight was overwritten by the stepped pose
    /// (`hum_post`): the character snapped back to where it stood.
    #[test]
    fn server_cframe_of_the_player_character_sticks() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // Enough falling loose parts that the world steps on the solver's workers
        // (`Physics::step_pool`): the write below lands while that batch is in flight.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                for i = 0, 99 do
                    local p = Instance.new("Part")
                    p.Size = Vector3.new(1, 1, 1)
                    p.Position = Vector3.new(-200 + (i % 10) * 8, 300, -200 + (i // 10) * 8)
                    p.Parent = workspace
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 5);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                _G.tp = Vector3.new(40, root.Position.Y, 40)
                root.CFrame = CFrame.new(_G.tp)
            "#),
            None
        );
        // The server keeps it every frame; the client copy has it once the frame
        // in flight is published (an idle direct step skips a display while its
        // batch runs, so how many ticks that takes depends on the machine), and
        // keeps it from then on.
        // Ticks don't wait for the workers: on a slow, busy machine (CI's
        // macOS Intel runner) 120 back-to-back ticks can all run before the
        // batch is published, so wait in wall-clock time (up to ~10 s) and
        // then check 60 more frames.
        let mut client_since = None;
        let mut n = 0;
        while client_since.map_or(n < 2000, |s| n < s + 60) {
            n += 1;
            tick(&mut game, &ctx, 1);
            if client_since.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    local p = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart.Position
                    local d = (p - _G.tp) * Vector3.new(1, 0, 1)
                    assert(d.Magnitude < 0.5, "server root at " .. tostring(p) .. ", put at " .. tostring(_G.tp))
                "#),
                None,
                "server after {n} frames"
            );
            let client = game.run_luau(Side::Client, r#"
                local p = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position
                local d = (p - Vector3.new(40, 0, 40)) * Vector3.new(1, 0, 1)
                assert(d.Magnitude < 0.5, "client root at " .. tostring(p))
            "#);
            match (client, client_since) {
                (None, None) => client_since = Some(n),
                (Some(e), Some(since)) => panic!("client lost it after {n} frames (had it from {since}): {e}"),
                _ => {}
            }
        }
        assert!(client_since.is_some(), "the client never had the server's CFrame");
    }

    /// A server script that moves a joint of the player's R15 character
    /// (its shoulder frame, as a rescale or a script raising the arm does)
    /// re-poses the limb past it on both sides: Part1 sits at
    /// Part0 · frame0 · Transform · frame1⁻¹. The rig was read once, when
    /// the character was taken, and kept posing the arm from the old frame
    /// (1 stud off).
    #[test]
    fn a_joint_a_script_moves_poses_its_limb() {
        let mut game = Game::new(None);
        game.play_rig = Some(rustudio_engine::rig::RigType::R15);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local j = ch:FindFirstChild("RightShoulder", true)
                assert(j, "no RightShoulder")
                if j:IsA("Motor6D") then
                    j.C0 = j.C0 + Vector3.new(0, 1, 0)
                else
                    j.Attachment0.CFrame = j.Attachment0.CFrame + Vector3.new(0, 1, 0)
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 30);
        let check = r#"
            local ch = game:GetService("Players"):GetPlayers()[1].Character
            local j = ch:FindFirstChild("RightShoulder", true)
            local p0, p1, f0, f1
            if j:IsA("Motor6D") then
                p0, p1, f0, f1 = j.Part0, j.Part1, j.C0, j.C1
            else
                p0, p1, f0, f1 = j.Attachment0.Parent, j.Attachment1.Parent, j.Attachment0.CFrame, j.Attachment1.CFrame
            end
            local want = p0.CFrame * f0 * j.Transform * f1:Inverse()
            local off = (want.Position - p1.Position).Magnitude
            assert(off < 0.15, string.format("RightUpperArm %.3f studs off its moved shoulder", off))
        "#;
        assert_eq!(game.run_luau(Side::Server, check), None, "server");
        assert_eq!(game.run_luau(Side::Client, &check.replace(r#"game:GetService("Players"):GetPlayers()[1]"#, "game.Players.LocalPlayer")), None, "client");
    }

    /// A player-owned R6 character whose legs exist only on its client
    /// (e.g. the server's character is a Torso and a root, a
    /// LocalScript builds the limbs) stands on those legs, as in Studio,
    /// where the owning client simulates its character with its own
    /// DataModel. The full hip was read from the server's copy: no legs,
    /// 2 studs short, and the character stood on its torso. Walking, those
    /// legs are posed on the torso before PostSimulation (they read a frame
    /// behind it, 0.37 studs here).
    #[test]
    fn r6_legs_only_the_owning_client_has_hold_the_character_up() {
        let mut game = Game::new(None);
        game.play_rig = Some(rustudio_engine::rig::RigType::R6);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        let height = |game: &mut Game| {
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                local params = RaycastParams.new()
                params.FilterDescendantsInstances = {ch}
                local hit = workspace:Raycast(root.Position, Vector3.new(0, -20, 0), params)
                error(string.format("height %.3f", root.Position.Y - hit.Position.Y))
            "#)
            .and_then(|e| e.split("height ").nth(1).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<f32>().ok()))
            .expect("height")
        };
        let before = height(&mut game);
        assert!((before - 3.0).abs() < 0.2, "R6 root {before} studs over the floor at the start");
        // The server drops the legs; the client puts its own back.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                ch["Left Leg"]:Destroy()
                ch["Right Leg"]:Destroy()
            "#),
            None
        );
        tick(&mut game, &ctx, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                assert(not ch:FindFirstChild("Left Leg"), "the server's removal didn't replicate")
                for _, side in {{"Left", -1}, {"Right", 1}} do
                    local leg = Instance.new("Part")
                    leg.Name = side[1] .. " Leg"
                    leg.Size = Vector3.new(1, 2, 1)
                    leg.CanCollide = false
                    local hip = Instance.new("Motor6D")
                    hip.Name = side[1] .. " Hip"
                    hip.Part0 = ch.Torso
                    hip.Part1 = leg
                    hip.C0 = CFrame.new(side[2] * 0.5, -1, 0)
                    hip.C1 = CFrame.new(0, 1, 0)
                    leg.Parent = ch
                    hip.Parent = ch.Torso
                    if side[1] == "Left" then _G.leftHip = hip end
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 180);
        let after = height(&mut game);
        assert!((after - 3.0).abs() < 0.2, "R6 root {after} studs over the floor on client-only legs (3 with legs)");
        // Walking, the client-only legs are where their hips put them when
        // PostSimulation (Heartbeat) reads them (they lagged the torso by a
        // frame of motion: 0.27 studs at 16 studs/s).
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local RS = game:GetService("RunService")
                local ch = game.Players.LocalPlayer.Character
                local hip = _G.leftHip
                _G.worst, _G.fast, _G.calls, _G.start = 0, 0, 0, ch.HumanoidRootPart.Position
                local function check()
                    _G.calls += 1
                    local want = hip.Part0.CFrame * hip.C0 * hip.Transform * hip.C1:Inverse()
                    _G.worst = math.max(_G.worst, (want.Position - hip.Part1.Position).Magnitude)
                    if ch.HumanoidRootPart.AssemblyLinearVelocity.Magnitude > 8 then _G.fast += 1 end
                end
                RS.PostSimulation:Connect(function()
                    local ok, e = pcall(check)
                    if not ok then _G.err = e end
                end)
                ch.Humanoid:MoveTo(ch.HumanoidRootPart.Position + Vector3.new(0, 0, -200))
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                assert(not _G.err, _G.err)
                assert(_G.fast > 30, "the character didn't walk: " .. _G.fast .. " of " .. _G.calls .. " moved " .. tostring(game.Players.LocalPlayer.Character.HumanoidRootPart.Position - _G.start))
                assert(_G.worst < 0.02, string.format("Left Leg %.3f studs off its hip while walking", _G.worst))
            "#),
            None
        );
    }

    /// Slow frames (1/15 s: the world catches up several ticks at once)
    /// while the character walks and its joints animate: in every frame
    /// the client publishes, each limb is where its joint puts it
    /// (Part0 · C0 · Transform · C1⁻¹).
    #[test]
    fn limbs_stay_on_their_joints_through_catch_up_frames() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                _G.start = ch.HumanoidRootPart.Position
                _G.worst = 0
                -- (Motor6D rigs, and R15 rigs of AnimationConstraints)
                local joints = {}
                for _, d in ch:GetDescendants() do
                    if d:IsA("Motor6D") or d:IsA("AnimationConstraint") then table.insert(joints, d) end
                end
                _G.joints = joints
                -- An Animator's pose, every frame.
                game:GetService("RunService").PreAnimation:Connect(function()
                    local a = math.sin(os.clock() * 9) * 0.7
                    for _, j in joints do j.Transform = CFrame.Angles(a, 0, 0) end
                end)
                ch.Humanoid:MoveTo(ch.HumanoidRootPart.Position + Vector3.new(0, 0, -200))
            "#),
            None
        );
        for _ in 0..40 {
            game.play_tick(&ctx, 1.0 / 15.0, &mut (), true, false);
            assert_eq!(
                game.run_luau(Side::Client, r#"
                    for _, j in _G.joints do
                        local want, part1
                        if j:IsA("Motor6D") then
                            want, part1 = j.Part0.CFrame * j.C0 * j.Transform * j.C1:Inverse(), j.Part1
                        else
                            want, part1 = j.Attachment0.WorldCFrame * j.Transform * j.Attachment1.CFrame:Inverse(), j.Attachment1.Parent
                        end
                        _G.worst = math.max(_G.worst, (want.Position - part1.Position).Magnitude)
                    end
                "#),
                None
            );
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local moved = (game.Players.LocalPlayer.Character.HumanoidRootPart.Position - _G.start).Magnitude
                assert(#_G.joints >= 6, "joints " .. #_G.joints)
                assert(moved > 8, "the character didn't walk: " .. moved)
                assert(_G.worst < 1e-3, string.format("a limb %.4f studs off its joint", _G.worst))
            "#),
            None
        );
    }

    #[test]
    fn local_character_falls_through_a_streamed_out_floor() {
        use rbx_dom_weak::types::{Enum, Variant};
        use rbx_dom_weak::ustr;

        let mut game = Game::new(None);
        let ws = game.doc.workspace().unwrap();
        let props = &mut game.doc.dom.get_by_ref_mut(ws).unwrap().properties;
        props.insert(ustr("StreamingEnabled"), Variant::Bool(true));
        props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        props.insert(ustr("StreamingTargetRadius"), Variant::Int32(128));
        props.insert(ustr("StreamOutBehavior"), Variant::Enum(Enum::from_u32(2)));
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 120);
        assert_eq!(game.run_luau(Side::Client, r#"
            assert(workspace.Baseplate)
            assert(game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y > 0)
        "#), None);
        assert_eq!(game.run_luau(Side::Server, r#"
            local focus = Instance.new("Part")
            focus.Anchored = true
            focus.Position = Vector3.new(4096, 5, 0)
            focus.Parent = workspace
            game.Players:GetPlayers()[1].ReplicationFocus = focus
        "#), None);
        tick(&mut game, &ctx, 350);
        assert_eq!(game.run_luau(Side::Client, r#"
            assert(not workspace:FindFirstChild("Baseplate"))
            assert(game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y < -10)
        "#), None);
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Baseplate.CanCollide)"), None);
    }

    /// Studio 0.748 (a test place's dungeon door: the server fires a RemoteEvent and
    /// the player's LocalScript sets the door's CanCollide false for 2 s): the
    /// player walks through the door, which the server still has solid. The owning
    /// client simulates its character against its own copy of the world.
    /// rustudio's character stopped against the server's door.
    #[test]
    fn client_cancollide_false_lets_the_player_through() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // A wall 12 studs ahead (+X), solid on the server.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                local wall = Instance.new("Part")
                wall.Name = "Door"
                wall.Anchored = true
                wall.Size = Vector3.new(1, 20, 30)
                wall.CFrame = CFrame.new(root.Position + Vector3.new(12, 5, 0))
                wall.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 10);
        let walk = r#"
            local ch = game:GetService("Players").LocalPlayer.Character
            ch.Humanoid:MoveTo(workspace.Door.Position * Vector3.new(1, 0, 1) + Vector3.new(15, ch.HumanoidRootPart.Position.Y, 0))
        "#;
        let past = r#"
            local x = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position.X
            return x > workspace.Door.Position.X + 1
        "#;
        // Solid on both sides: it stops at the wall.
        assert_eq!(game.run_luau(Side::Client, walk), None);
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, &format!("assert(not (function() {past} end)(), 'walked through a solid wall')")),
            None
        );
        // The client opens it: through.
        assert_eq!(game.run_luau(Side::Client, &format!("workspace.Door.CanCollide = false {walk}")), None);
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, &format!("assert((function() {past} end)(), 'stopped at the door the client opened')")),
            None
        );
        // The server still has it solid.
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Door.CanCollide)"), None);
    }

    #[test]
    fn swimming_enter_3d_move_surface_jump_and_exit() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 60);

        // Create a 128x32x128 water pool centered at (0, 26, -120) -> water spans y in [10, 42]
        // plus a raised shore platform right beside it at (0, 40, -192) so we can exit onto land.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                workspace.Terrain:FillBlock(CFrame.new(0, 26, -120), Vector3.new(128, 32, 128), Enum.Material.Water)
                local shore = Instance.new("Part")
                shore.Name = "Shore"
                shore.Anchored = true
                shore.Size = Vector3.new(128, 4, 40)
                shore.CFrame = CFrame.new(0, 41, -204)
                shore.Parent = workspace
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                root.CFrame = CFrame.new(0, 28, -100)
            "#),
            None
        );
        tick(&mut game, &ctx, 30);

        // 1. Entering water transitions cleanly to Swimming and enables limb collisions.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Swimming, "expected Swimming, got " .. tostring(hum:GetState()))
                local arm = ch:FindFirstChild("LeftUpperArm") or ch:FindFirstChild("Left Arm")
                assert(arm and arm.CanCollide, "limbs should be CanCollide=true while Swimming")
            "#),
            None
        );

        // 2. Camera-directed 3D swimming: look level forward (-Z) and swim with Shift-Lock (CameraRelative) enabled.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ugs = UserSettings():GetService("UserGameSettings")
                ugs.RotationType = Enum.RotationType.CameraRelative
                local cam = workspace.CurrentCamera
                cam.CameraType = Enum.CameraType.Scriptable
                cam.CFrame = CFrame.lookAt(Vector3.new(0, 32, -80), Vector3.new(0, 32, -160))
                local ch = game.Players.LocalPlayer.Character
                _G.z0 = ch.HumanoidRootPart.Position.Z
            "#),
            None
        );
        for _ in 0..45 {
            assert_eq!(
                game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid'):Move(Vector3.new(0, 0, -1), true)"),
                None
            );
            tick(&mut game, &ctx, 1);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Swimming, "lost Swimming: " .. tostring(hum:GetState()))
                local moved = _G.z0 - root.Position.Z
                assert(moved > 5.0, "did not swim forward along -Z: moved=" .. moved)
                local up = root.CFrame.UpVector
                assert(up.Z < -0.7, "swimming forward should pitch UpVector toward -Z even in CameraRelative: " .. tostring(up))
            "#),
            None
        );

        // 3. Dive down by pitching the camera 45° downward and holding forward.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local cam = workspace.CurrentCamera
                cam.CFrame = CFrame.lookAt(Vector3.new(0, 40, -100), Vector3.new(0, 20, -120))
                local ch = game.Players.LocalPlayer.Character
                _G.y_before_dive = ch.HumanoidRootPart.Position.Y
            "#),
            None
        );
        for _ in 0..60 {
            assert_eq!(
                game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid'):Move(Vector3.new(0, 0, -1), true)"),
                None
            );
            tick(&mut game, &ctx, 1);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                assert(root.Position.Y < _G.y_before_dive - 3.0,
                    string.format("diving did not descend: %.2f -> %.2f", _G.y_before_dive, root.Position.Y))
                assert(root.CFrame.UpVector.Y < -0.3, "diving should pitch head down: " .. tostring(root.CFrame.UpVector))
                -- Stop moving and hold Jump repeatedly to ascend back to the surface.
                ch:FindFirstChildOfClass("Humanoid"):Move(Vector3.zero, false)
                _G.y_deep = root.Position.Y
            "#),
            None
        );

        // 4. Hold Jump while deeply submerged: ascends smoothly in Swimming without falling/jittering.
        for _ in 0..40 {
            assert_eq!(
                game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid').Jump = true"),
                None
            );
            tick(&mut game, &ctx, 1);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
                assert(y > _G.y_deep + 4.0, string.format("Space underwater did not ascend: %.2f -> %.2f", _G.y_deep, y))
            "#),
            None
        );

        // 5. Settle calmly at the surface (treading water upright), then press Jump to leap cleanly out of water.
        tick(&mut game, &ctx, 180);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Swimming, "expected Swimming at surface: " .. tostring(hum:GetState()))
                assert(root.Position.Y > 40.0 and root.Position.Y < 43.0, "expected surface equilibrium near 42: y=" .. root.Position.Y)
                assert(root.CFrame.UpVector.Y > 0.9, "treading water at surface should be upright: " .. tostring(root.CFrame.UpVector))
                _G.peak_y = root.Position.Y
                _G.left_swim = false
                hum.StateChanged:Connect(function(old, new)
                    if old == Enum.HumanoidStateType.Swimming and new == Enum.HumanoidStateType.Jumping then
                        _G.left_swim = true
                    end
                end)
                hum.Jump = true
            "#),
            None
        );
        for _ in 0..35 {
            tick(&mut game, &ctx, 1);
            assert_eq!(
                game.run_luau(Side::Client, r#"
                    local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
                    if y > _G.peak_y then _G.peak_y = y end
                "#),
                None
            );
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                assert(_G.left_swim, "jumping at water surface must transition Swimming -> Jumping")
                assert(_G.peak_y > 45.0, "surface jump must launch well above water top (42): peak=" .. _G.peak_y)
            "#),
            None
        );

        // 6. Exiting water onto the shore platform transitions cleanly back to Running with limbs CanCollide=false.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                root.CFrame = CFrame.new(0, 47, -204)
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Running, "expected Running on shore, got " .. tostring(hum:GetState()))
                assert(ch.HumanoidRootPart.CFrame.UpVector.Y > 0.95, "should be upright on shore")
                local arm = ch:FindFirstChild("LeftUpperArm") or ch:FindFirstChild("Left Arm")
                assert(arm and not arm.CanCollide, "limbs should return to CanCollide=false after leaving Swimming")
            "#),
            None
        );
    }

    /// A client-created `Massless` sphere welded below `HumanoidRootPart` (used by
    /// custom gravity controllers while `Humanoid.PlatformStand = true`) must
    /// participate in the local character's physics body so the character stands
    /// at its full hip+sphere height instead of sinking its torso into the floor.
    #[test]
    fn client_welded_sphere_supports_platform_stand_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(30, 2, 30)
                floor.CFrame = CFrame.new(500, 100, 0)
                floor.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 2);

        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                hum.PlatformStand = true
                hum.AutoRotate = false

                local model = Instance.new("Model")
                model.Name = "GravityCollider"
                local sphere = Instance.new("Part")
                sphere.Name = "Sphere"
                sphere.Shape = Enum.PartType.Ball
                sphere.Size = Vector3.new(2, 2, 2)
                sphere.Massless = true
                sphere.CanCollide = true
                sphere.CustomPhysicalProperties = PhysicalProperties.new(0.7, 0, 0, 100, 100)
                sphere.CFrame = hrp.CFrame * CFrame.new(0, -2.05, 0)
                sphere.Parent = model

                local weld = Instance.new("Weld")
                weld.C0 = CFrame.new(0, -2.05, 0)
                weld.Part0 = hrp
                weld.Part1 = sphere
                weld.Parent = sphere
                model.Parent = ch

                local att = Instance.new("Attachment")
                att.Parent = hrp
                local ao = Instance.new("AlignOrientation")
                ao.Attachment0 = att
                ao.Mode = Enum.OrientationAlignmentMode.OneAttachment
                ao.MaxTorque = math.huge
                ao.MaxAngularVelocity = math.huge
                ao.Responsiveness = 200
                ao.CFrame = CFrame.identity
                ao.Parent = hrp

                hrp.CFrame = CFrame.new(500, 107, 0)
                hrp.AssemblyLinearVelocity = Vector3.zero
            "#),
            None
        );
        tick(&mut game, &ctx, 60);

        // Floor top is at Y = 101.0; sphere bottom is 3.05 studs below HRP (offset -2.05 - radius 1.0).
        // Without the client-created sphere collider, HRP sinks down to Y ~ 102.0..102.4.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                local sph = ch.GravityCollider.Sphere
                assert(hrp.Position.Y > 103.7 and hrp.Position.Y < 104.4,
                    string.format("expected HRP supported by client welded sphere near Y=104.05, got y=%.3f vy=%.2f st=%s anchored=%s sph_y=%.3f",
                        hrp.Position.Y, hrp.AssemblyLinearVelocity.Y, hum:GetState().Name, tostring(hrp.Anchored), sph.Position.Y))
            "#),
            None
        );
    }

    /// A client LocalScript writing `workspace.Gravity` (e.g. client-side SpaceZone
    /// / low-gravity managers) must govern the local character's fall acceleration
    /// even while the server's `workspace.Gravity` stays at 196.2.
    #[test]
    fn client_workspace_gravity_governs_local_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);

        assert_eq!(
            game.run_luau(Side::Client, r#"
                workspace.Gravity = 20
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                hrp.CFrame = CFrame.new(0, 200, 0)
                hrp.AssemblyLinearVelocity = Vector3.zero
            "#),
            None
        );
        // After 0.5 s (30 frames at 60 Hz):
        // - Under client gravity 20: vy ~ -10 studs/s, drop ~ 2.5 studs (Y ~ 197.5).
        // - Under server gravity 196.2: vy ~ -98 studs/s, drop ~ 24.5 studs (Y ~ 175.5).
        tick(&mut game, &ctx, 30);

        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hrp = game.Players.LocalPlayer.Character.HumanoidRootPart
                local vy = hrp.AssemblyLinearVelocity.Y
                assert(vy > -20 and vy < -4, string.format("expected low-gravity vy near -10, got %.2f", vy))
                assert(hrp.Position.Y > 192, string.format("expected low-gravity drop near 2.5 studs, got Y=%.2f", hrp.Position.Y))
            "#),
            None
        );
    }
}
